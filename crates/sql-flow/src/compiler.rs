use crate::{
    model::*,
    observation::SqlOperation,
    runtime::{CompiledQuery, CompiledTransaction},
};
use common_flow::{
    Diagnostic, DiagnosticCode, DiagnosticLocation, DomainStep, OutputSpec, Reads, StepContract,
};
use sqlparser::{
    ast::*,
    dialect::{Dialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect},
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
    sync::Arc,
};

pub(crate) const BUILTINS: [&str; 5] =
    ["rows", "first_row", "scalar", "row_count", "affected_rows"];

pub(crate) fn diagnostic(code: &'static str, at: &DiagnosticLocation) -> Diagnostic {
    let (field, message, hint) = match code {
        "SqlInterpolation" => ("sql", "SQL text interpolation is forbidden", "replace {{...}} with :name and bind its value in params"),
        "SqlParameters" => ("params", "SQL placeholders and bindings do not match", "bind each :name once in params. SQLite and MySQL also allow @name, $name or a positional ? array"),
        "SqlDatasource" => ("datasource", "datasource is absent or its dialect does not match", "register profile metadata and use its declared dialect"),
        "SqlReadOnly" => ("mode", "read_only permits only queries", "use explicit write mode with a permitted datasource write policy"),
        "SqlWhereRequired" => ("sql", "UPDATE and DELETE require WHERE", "add a scoped predicate; WHERE is supplementary to least-privilege DB roles"),
        "SqlTableDenied" => ("sql", "SQL table is restricted or outside the write allowlist", "avoid system tables and allow the exact qualified write target in the datasource policy"),
        "SqlWriteDenied" => ("write_policy", "statement or conflict action is denied by write policy", "enable the required operation; overwriting upserts require insert, update and upsert"),
        "SqlStatementCount" => ("sql", "exactly one statement is required", "split SQL into separate steps and bind parameters"),
        "SqlSyntax" => ("sql", "SQL syntax is invalid for the declared dialect", "check the statement syntax; parser details are suppressed to protect literals"),
        "SqlUnsafeSyntax" => ("sql", "unsupported or potentially stateful SQL syntax", "use SELECT or permitted INSERT/UPDATE/DELETE; administrative statements, executable comments, locking reads, and unapproved functions are forbidden"),
        "SqlTransaction" => ("transaction", "invalid transaction configuration", "use a nonempty scope; SQLite supports serializable isolation; step dry_run cannot join a transaction (set dry_run on begin)"),
        "SqlExport" => ("exports", "invalid or reserved export name", "use a nonempty name distinct from rows, first_row, scalar, row_count and affected_rows"),
        _ => ("params", "invalid SQL value expression", "use a valid common-flow reference, typed literal, or decimal calc expression"),
    };
    Diagnostic {
        code: DiagnosticCode::Domain(code.into()),
        location: at.child(field),
        message: message.into(),
        hint: Some(hint.into()),
    }
}

impl DomainStep for SqlStep {
    fn compile(&self, at: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        self.compile_inner()
            .map_err(|code| vec![diagnostic(code, at)])
    }
}
impl SqlStep {
    fn compile_inner(&self) -> Result<StepContract, &'static str> {
        let d = &self.definition;
        if d.datasource.trim().is_empty() {
            return Err("SqlDatasource");
        }
        let spec = self
            .catalog
            .profiles
            .get(&d.datasource)
            .filter(|s| s.dialect == d.dialect)
            .ok_or("SqlDatasource")?;
        if d.transaction.as_ref().is_some_and(|s| s.trim().is_empty())
            || (d.dry_run && d.transaction.is_some())
        {
            return Err("SqlTransaction");
        }
        let binding = bind_sql(&d.sql, &d.params, d.dialect)?;
        let operation = validate_sql(&binding.sql, d.mode, d.dialect, &spec.write_policy)?;
        if let Some(policy) = &d.write_policy {
            validate_sql(&binding.sql, d.mode, d.dialect, policy)?;
        }
        let mut reads = binding.reads;
        // Keep contract order (including assert_10 before assert_2) and the
        // source position separately. A read can fail before we execute SQL.
        let mut read_names: BTreeMap<_, _> = reads.keys().cloned().map(|key| (key, None)).collect();
        for (i, assertion) in d.assertions.iter().enumerate() {
            let name = format!("assert_{i}");
            reads.insert(name.clone(), assertion.expected.reference(0)?);
            read_names.insert(name, Some(i));
        }
        let mut writes = BUILTINS
            .into_iter()
            .map(|n| {
                (
                    n.into(),
                    OutputSpec {
                        sensitive: spec.sensitive,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for (name, export) in &d.exports {
            if name.trim().is_empty() || writes.contains_key(name) {
                return Err("SqlExport");
            }
            writes.insert(
                name.clone(),
                OutputSpec {
                    sensitive: spec.sensitive || export.sensitive,
                },
            );
        }
        let unverified_dependencies = reads
            .values()
            .any(crate::inspection::has_unverified_dependencies);
        Ok(StepContract {
            reads,
            writes,
            executor: Arc::new(CompiledQuery {
                definition: d.clone(),
                sql: binding.sql,
                operation,
                unverified_dependencies,
                order: binding.order,
                read_names,
                spec: spec.clone(),
            }),
        })
    }
}
impl DomainStep for TransactionStep {
    fn compile(&self, at: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        let d = &self.definition;
        let error = if !self
            .catalog
            .profiles
            .get(&d.datasource)
            .is_some_and(|p| p.dialect == d.dialect)
        {
            Some("SqlDatasource")
        } else if d.transaction.trim().is_empty()
            || (d.dialect == SqlDialect::Sqlite && d.isolation != IsolationLevel::Serializable)
            || (d.action != TransactionAction::Begin
                && (d.dry_run
                    || d.mode != ExecutionMode::ReadOnly
                    || d.isolation != IsolationLevel::Serializable))
        {
            Some("SqlTransaction")
        } else {
            None
        };
        if let Some(code) = error {
            return Err(vec![diagnostic(code, at)]);
        }
        Ok(StepContract {
            reads: BTreeMap::new(),
            writes: BTreeMap::new(),
            executor: Arc::new(CompiledTransaction(d.clone())),
        })
    }
}

struct Binding {
    sql: String,
    order: Vec<String>,
    reads: Reads,
}
fn reject_interpolation(sql: &str) -> Result<(), &'static str> {
    if sql.contains("{{") || sql.contains("}}") {
        return Err("SqlInterpolation");
    }
    Ok(())
}
// A dollar quote must start at a token boundary. In particular, $1 is never
// an input parameter and a dollar sign inside an identifier is ambiguous here.
fn dollar_literal_len(chars: &[char]) -> Result<usize, &'static str> {
    let tag = chars[1..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
        .count();
    if chars.get(tag + 1) != Some(&'$') || chars[1].is_ascii_digit() {
        return Err("SqlParameters");
    }
    let (delimiter, rest) = chars.split_at(tag + 2);
    rest.windows(delimiter.len())
        .position(|w| w == delimiter)
        .map(|len| len + 2 * delimiter.len())
        .ok_or("SqlSyntax")
}
/// Lexical rewriting is separate from AST validation: quoted strings/identifiers
/// never become bind markers. Ambiguous backslash quoting and executable comments
/// are rejected, so parsing cannot disagree with server SQL modes about boundaries.
fn bind_sql(
    source: &str,
    params: &SqlParams,
    dialect: SqlDialect,
) -> Result<Binding, &'static str> {
    reject_interpolation(source)?;
    if source.len() > 1024 * 1024 {
        return Err("SqlUnsafeSyntax");
    }
    let c: Vec<char> = source.chars().collect();
    let postgres = dialect == SqlDialect::Postgres;
    if postgres && matches!(params, SqlParams::Positional(_)) {
        return Err("SqlParameters");
    }
    let mut sql = String::new();
    let mut names = Vec::new();
    let mut positional = 0;
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '`' if postgres => return Err("SqlUnsafeSyntax"),
            ':' if postgres && c.get(i + 1) == Some(&':') => {
                sql.push_str("::");
                i += 2;
            }
            '?' | '@' if postgres => return Err("SqlParameters"),
            ':' | '$' if postgres && i > 0 && (c[i - 1].is_alphanumeric() || c[i - 1] == '_') => {
                return Err("SqlParameters");
            }
            '$' if postgres => {
                let end = i + dollar_literal_len(&c[i..])?;
                sql.extend(&c[i..end]);
                i = end;
            }
            '\'' | '"' | '`' | '[' => {
                let start = c[i];
                if start == '[' && dialect != SqlDialect::Sqlite {
                    return Err("SqlUnsafeSyntax");
                }
                let end = if start == '[' { ']' } else { start };
                sql.push(start);
                i += 1;
                let mut closed = false;
                while i < c.len() {
                    if c[i] == '\\' {
                        return Err("SqlUnsafeSyntax");
                    }
                    sql.push(c[i]);
                    if c[i] == end {
                        if c.get(i + 1) == Some(&end) && start != '[' {
                            sql.push(end);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("SqlSyntax");
                }
            }
            '-' if c.get(i + 1) == Some(&'-') => {
                if dialect == SqlDialect::MySql && c.get(i + 2).is_some_and(|v| !v.is_whitespace())
                {
                    return Err("SqlUnsafeSyntax");
                }
                // PostgreSQL ends a line comment at either CR or LF. Consuming
                // the following predicate here could broaden a write.
                while i < c.len() && c[i] != '\n' && !(postgres && c[i] == '\r') {
                    i += 1;
                }
                sql.push('\n');
            }
            '#' if dialect == SqlDialect::MySql => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                sql.push('\n');
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                if !postgres && matches!(c.get(i + 2), Some('!' | 'M' | 'm')) {
                    return Err("SqlUnsafeSyntax");
                }
                i += 2;
                let mut depth = 1;
                while depth > 0 {
                    match c.get(i..i + 2) {
                        Some(['/', '*']) if postgres => {
                            depth += 1;
                            i += 2;
                        }
                        Some(['/', '*']) => return Err("SqlUnsafeSyntax"),
                        Some(['*', '/']) => {
                            depth -= 1;
                            i += 2;
                        }
                        Some(_) => i += 1,
                        None => return Err("SqlSyntax"),
                    }
                }
                sql.push(' ');
            }
            '?' => {
                if c.get(i + 1).is_some_and(|v| v.is_ascii_digit()) {
                    return Err("SqlParameters");
                }
                names.push(None);
                positional += 1;
                sql.push('?');
                i += 1;
            }
            ':' | '@' | '$' => {
                i += 1;
                let start = i;
                if !c
                    .get(i)
                    .is_some_and(|v| v.is_ascii_alphabetic() || *v == '_')
                {
                    return Err("SqlParameters");
                }
                while c
                    .get(i)
                    .is_some_and(|v| v.is_ascii_alphanumeric() || *v == '_')
                {
                    i += 1;
                }
                names.push(Some(c[start..i].iter().collect::<String>()));
                if postgres {
                    if names.len() > u16::MAX as usize {
                        return Err("SqlParameters");
                    }
                    sql.push('$');
                    sql.push_str(&names.len().to_string());
                } else {
                    sql.push('?');
                }
            }
            v => {
                sql.push(v);
                i += 1;
            }
        }
    }
    let mut reads = BTreeMap::new();
    let order = match params {
        SqlParams::Named(values) => {
            if positional != 0 {
                return Err("SqlParameters");
            }
            let used = names
                .iter()
                .filter_map(Option::as_ref)
                .cloned()
                .collect::<BTreeSet<_>>();
            if used != values.keys().cloned().collect() {
                return Err("SqlParameters");
            }
            let mut locals = BTreeMap::new();
            for (index, (name, value)) in values.iter().enumerate() {
                let local = format!("param_{index}");
                reads.insert(local.clone(), value.reference(0)?);
                locals.insert(name, local);
            }
            names
                .iter()
                .map(|name| locals[name.as_ref().expect("named marker")].clone())
                .collect()
        }
        SqlParams::Positional(values) => {
            if names.len() != positional || values.len() != positional {
                return Err("SqlParameters");
            }
            let mut order = Vec::new();
            for (i, value) in values.iter().enumerate() {
                let key = format!("param_{i}");
                reads.insert(key.clone(), value.reference(0)?);
                order.push(key);
            }
            order
        }
    };
    Ok(Binding { sql, order, reads })
}

pub(crate) fn validate_sql(
    sql: &str,
    mode: ExecutionMode,
    dialect: SqlDialect,
    policy: &WritePolicy,
) -> Result<SqlOperation, &'static str> {
    reject_interpolation(sql)?;
    let parser_dialect: &dyn Dialect = match dialect {
        SqlDialect::Sqlite => &SQLiteDialect {},
        SqlDialect::MySql => &MySqlDialect {},
        SqlDialect::Postgres => &PostgreSqlDialect {},
    };
    // Some administrative syntax is not represented by this parser version.
    // Reject it explicitly rather than exposing a misleading dialect parse error.
    let tokens = Tokenizer::new(parser_dialect, sql)
        .tokenize()
        .map_err(|_| "SqlSyntax")?;
    if let Some(Token::Word(word)) = tokens.iter().find(|t| !matches!(t, Token::Whitespace(_))) {
        if word.quote_style.is_none()
            && [
                "PRAGMA",
                "ATTACH",
                "DETACH",
                "DROP",
                "ALTER",
                "TRUNCATE",
                "CREATE",
                "GRANT",
                "REVOKE",
                "SET",
                "LOAD",
                "BEGIN",
                "START",
                "COMMIT",
                "ROLLBACK",
                "SAVEPOINT",
                "RELEASE",
            ]
            .contains(&word.value.to_ascii_uppercase().as_str())
        {
            return Err(if mode == ExecutionMode::ReadOnly {
                "SqlReadOnly"
            } else {
                "SqlUnsafeSyntax"
            });
        }
    }
    let statements = Parser::parse_sql(parser_dialect, sql).map_err(|_| "SqlSyntax")?;
    if statements.len() != 1 {
        return Err("SqlStatementCount");
    }
    let statement = &statements[0];
    if !matches!(statement, Statement::Query(_)) && mode == ExecutionMode::ReadOnly {
        return Err("SqlReadOnly");
    }
    let operation = match statement {
        Statement::Query(query) => {
            let mut body = query.body.as_ref();
            while let SetExpr::Query(inner) = body {
                body = inner.body.as_ref();
            }
            match body {
                SetExpr::Values(_) => SqlOperation::Values,
                _ => SqlOperation::Select,
            }
        }
        Statement::Insert(insert) => {
            if !policy.insert
                || insert.overwrite
                || insert.replace_into
                || insert.or.is_some_and(|v| {
                    !matches!(
                        v,
                        SqliteOnConflict::Ignore
                            | SqliteOnConflict::Abort
                            | SqliteOnConflict::Fail
                            | SqliteOnConflict::Rollback
                    )
                })
            {
                return Err("SqlWriteDenied");
            }
            table_allowed(&insert.table_name, dialect, policy)?;
            let overwrites = match &insert.on {
                None => false,
                Some(OnInsert::OnConflict(v)) => !matches!(v.action, OnConflictAction::DoNothing),
                Some(OnInsert::DuplicateKeyUpdate(_)) => true,
                _ => return Err("SqlUnsafeSyntax"),
            };
            if overwrites && !(policy.upsert && policy.update) {
                return Err("SqlWriteDenied");
            }
            SqlOperation::Insert
        }
        Statement::Update {
            table,
            selection,
            from,
            or,
            ..
        } => {
            if selection.is_none() {
                return Err("SqlWhereRequired");
            }
            if !policy.update {
                return Err("SqlWriteDenied");
            }
            if from.is_some() || or.is_some() {
                return Err("SqlUnsafeSyntax");
            }
            target_allowed(table, dialect, policy)?;
            SqlOperation::Update
        }
        Statement::Delete(delete) => {
            if delete.selection.is_none() {
                return Err("SqlWhereRequired");
            }
            if !policy.delete {
                return Err("SqlWriteDenied");
            }
            if !delete.tables.is_empty() || delete.using.is_some() {
                return Err("SqlUnsafeSyntax");
            }
            let (FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables)) =
                &delete.from;
            if tables.len() != 1 {
                return Err("SqlUnsafeSyntax");
            }
            target_allowed(&tables[0], dialect, policy)?;
            SqlOperation::Delete
        }
        _ => return Err("SqlUnsafeSyntax"),
    };
    if let ControlFlow::Break(code) = statement.visit(&mut SafetyVisitor {
        statements: 0,
        dialect,
    }) {
        return Err(code);
    }
    Ok(operation)
}
fn postgres_relation_allowed(table: &ObjectName) -> bool {
    // PostgreSQL implicitly searches pg_catalog, even when it isn't listed in
    // search_path. Reject unqualified catalog names and truncated identifiers.
    table.0.len() <= 2
        && table.0.iter().all(|part| {
            let name = part.value.to_ascii_lowercase();
            name.len() <= 63
                && !name.contains('.')
                && !matches!(name.as_str(), "pg_catalog" | "information_schema")
                && !name.starts_with("pg_temp")
                && !name.starts_with("pg_toast")
                && !(table.0.len() == 1 && name.starts_with("pg_"))
        })
}
fn table_allowed(
    table: &ObjectName,
    dialect: SqlDialect,
    policy: &WritePolicy,
) -> Result<(), &'static str> {
    if dialect == SqlDialect::Postgres && !postgres_relation_allowed(table) {
        return Err("SqlTableDenied");
    }
    // Disallow ambiguous dotted identifiers and system schemas/tables.
    if table.0.iter().any(|v| {
        let folded = v.value.to_ascii_lowercase();
        v.value.contains('.')
            || folded.starts_with("sqlite_")
            || matches!(
                folded.as_str(),
                "mysql" | "sys" | "information_schema" | "performance_schema"
            )
    }) {
        return Err("SqlTableDenied");
    }
    let name = table
        .0
        .iter()
        .map(|v| {
            if dialect == SqlDialect::Postgres && v.quote_style.is_none() {
                v.value.to_ascii_lowercase()
            } else {
                v.value.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    let allowed = match dialect {
        SqlDialect::Sqlite => policy
            .table_allowlist
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&name)),
        SqlDialect::MySql | SqlDialect::Postgres => policy.table_allowlist.contains(&name),
    };
    if allowed {
        Ok(())
    } else {
        Err("SqlTableDenied")
    }
}
fn target_allowed(
    table: &TableWithJoins,
    dialect: SqlDialect,
    policy: &WritePolicy,
) -> Result<(), &'static str> {
    if !table.joins.is_empty() {
        return Err("SqlUnsafeSyntax");
    }
    match &table.relation {
        TableFactor::Table {
            name, args: None, ..
        } => table_allowed(name, dialect, policy),
        _ => Err("SqlUnsafeSyntax"),
    }
}
fn safe_set(body: &SetExpr) -> bool {
    match body {
        SetExpr::Select(s) => s.into.is_none(),
        SetExpr::Query(_) | SetExpr::Values(_) => true,
        SetExpr::SetOperation { left, right, .. } => safe_set(left) && safe_set(right),
        _ => false,
    }
}
struct SafetyVisitor {
    statements: usize,
    dialect: SqlDialect,
}
impl Visitor for SafetyVisitor {
    type Break = &'static str;
    fn pre_visit_statement(&mut self, _: &Statement) -> ControlFlow<Self::Break> {
        self.statements += 1;
        if self.statements > 1 {
            ControlFlow::Break("SqlUnsafeSyntax")
        } else {
            ControlFlow::Continue(())
        }
    }
    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        if !query.locks.is_empty() || !safe_set(&query.body) {
            ControlFlow::Break("SqlUnsafeSyntax")
        } else {
            ControlFlow::Continue(())
        }
    }
    fn pre_visit_table_factor(&mut self, table: &TableFactor) -> ControlFlow<Self::Break> {
        match table {
            TableFactor::Table { name, .. }
                if self.dialect == SqlDialect::Postgres && !postgres_relation_allowed(name) =>
            {
                ControlFlow::Break("SqlTableDenied")
            }
            TableFactor::Table {
                args: None, name, ..
            } if !name
                .0
                .iter()
                .any(|v| v.value.to_ascii_lowercase().starts_with("pragma_")) =>
            {
                ControlFlow::Continue(())
            }
            TableFactor::Derived { .. } | TableFactor::NestedJoin { .. } => {
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break("SqlUnsafeSyntax"),
        }
    }
    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        if self.dialect == SqlDialect::Postgres {
            if let Expr::Cast {
                data_type: DataType::Custom(name, _),
                ..
            } = expr
            {
                if !postgres_relation_allowed(name) {
                    return ControlFlow::Break("SqlUnsafeSyntax");
                }
            }
        }
        if let Expr::Function(function) = expr {
            // Prevent UDFs, file access, advisory locks, and session mutations even in SELECT.
            const FUNCTIONS: &[&str] = &[
                "count",
                "sum",
                "max",
                "min",
                "avg",
                "total",
                "coalesce",
                "ifnull",
                "nullif",
                "abs",
                "round",
                "floor",
                "ceil",
                "ceiling",
                "length",
                "char_length",
                "lower",
                "upper",
                "trim",
                "ltrim",
                "rtrim",
                "substr",
                "substring",
                "concat",
                "replace",
                "hex",
                "date",
                "datetime",
                "strftime",
                "json_extract",
                "json_type",
                "json_valid",
                "values",
            ];
            if function.name.0.len() != 1
                || (self.dialect == SqlDialect::Postgres
                    && function.name.0[0].quote_style.is_some())
                || !FUNCTIONS.contains(&function.name.0[0].value.to_ascii_lowercase().as_str())
            {
                return ControlFlow::Break("SqlUnsafeSyntax");
            }
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_the_inner_operation_of_parenthesized_queries() {
        for (statement, operation) in [
            ("(VALUES (1))", SqlOperation::Values),
            ("((VALUES (1)))", SqlOperation::Values),
            ("((SELECT 1))", SqlOperation::Select),
        ] {
            assert_eq!(
                validate_sql(
                    statement,
                    ExecutionMode::ReadOnly,
                    SqlDialect::Postgres,
                    &WritePolicy::default()
                ),
                Ok(operation)
            );
        }
    }

    #[test]
    fn write_targets_respect_the_dialects_identifier_case() {
        let policy = WritePolicy {
            update: true,
            delete: true,
            ..WritePolicy::insert_only(["Items", "App.Items"])
        };
        for sql in [
            "INSERT INTO Items VALUES (1)",
            "INSERT INTO `Items` VALUES (1)",
            "INSERT INTO `App`.`Items` VALUES (1)",
            "UPDATE App.Items SET id = 2 WHERE id = 1",
            "DELETE FROM Items WHERE id = 1",
        ] {
            assert_eq!(
                validate_sql(sql, ExecutionMode::Write, SqlDialect::MySql, &policy)
                    .map(SqlOperation::is_query),
                Ok(false),
                "{sql}"
            );
        }
        for sql in [
            "INSERT INTO items VALUES (1)",
            "UPDATE items SET id = 2 WHERE id = 1",
            "DELETE FROM items WHERE id = 1",
            "INSERT INTO app.Items VALUES (1)",
            "UPDATE App.items SET id = 2 WHERE id = 1",
        ] {
            assert_eq!(
                validate_sql(sql, ExecutionMode::Write, SqlDialect::MySql, &policy),
                Err("SqlTableDenied"),
                "{sql}"
            );
            assert_eq!(
                validate_sql(sql, ExecutionMode::Write, SqlDialect::Sqlite, &policy)
                    .map(SqlOperation::is_query),
                Ok(false),
                "{sql}"
            );
        }
    }

    #[test]
    fn system_and_ambiguous_identifiers_are_denied_even_when_allowlisted() {
        for (target, entry) in [
            ("MYSQL.user", "MYSQL.user"),
            ("Information_Schema.tables", "Information_Schema.tables"),
            ("Performance_Schema.threads", "Performance_Schema.threads"),
            ("SyS.metrics", "SyS.metrics"),
            ("main.SQLITE_master", "main.SQLITE_master"),
            ("sqlite_sequence", "sqlite_sequence"),
            ("`App.Items`", "App.Items"),
        ] {
            let policy = WritePolicy::insert_only([entry]);
            let sql = format!("INSERT INTO {target} VALUES (1)");
            for dialect in [SqlDialect::Sqlite, SqlDialect::MySql] {
                assert_eq!(
                    validate_sql(&sql, ExecutionMode::Write, dialect, &policy),
                    Err("SqlTableDenied"),
                    "{dialect:?} {target}"
                );
            }
        }
    }

    #[test]
    fn lexical_binding_is_exact_and_does_not_touch_quotes_or_comments() {
        let params = SqlParams::Named(BTreeMap::from([
            ("a".into(), SqlValueRef::literal(1_i64)),
            ("b".into(), SqlValueRef::literal(2_i64)),
        ]));
        let b = bind_sql(
            "SELECT ':no', \"@no\", :b, @a, $b /* :no */ -- :no\n",
            &params,
            SqlDialect::Sqlite,
        )
        .unwrap();
        assert_eq!(b.order, ["param_1", "param_0", "param_1"]);
        assert!(b.sql.contains("':no', \"@no\", ?, ?, ?"));
        for sql in [
            "SELECT ?1",
            "SELECT :missing",
            "SELECT ?",
            "SELECT @@version",
            "SELECT '{{secret}}'",
        ] {
            assert!(bind_sql(sql, &params, SqlDialect::Sqlite).is_err());
        }
        for sql in [
            "SELECT 1 /*! ; DROP TABLE t */",
            "SELECT 1 /*M! DROP TABLE t */",
            "SELECT 'a\\\' :a'",
        ] {
            assert!(bind_sql(sql, &SqlParams::default(), SqlDialect::MySql).is_err());
        }
    }
    #[test]
    fn postgres_parameters_preserve_casts_and_literals() {
        let params = SqlParams::Named([("id".into(), SqlValueRef::literal(7_i64))].into());
        let d = SqlDialect::Postgres;
        let b = bind_sql(
            r#"SELECT ':a''?', "$1", $$:unused$$, $tag$'?$1$tag$
            FROM items WHERE id = :id::bigint OR parent_id = :id /*markers /* :foo */ $1 */ -- ?
            "#,
            &params,
            d,
        )
        .unwrap();
        assert!(b
            .sql
            .contains(r#"':a''?', "$1", $$:unused$$, $tag$'?$1$tag$"#));
        assert!(b.sql.contains("id = $1::bigint OR parent_id = $2"));
        assert_eq!(b.order, ["param_0", "param_0"]);
        assert_eq!(
            validate_sql(&b.sql, ExecutionMode::ReadOnly, d, &WritePolicy::default()),
            Ok(SqlOperation::Select)
        );
        for sql in [
            "SELECT :id, $1",
            "SELECT :id, ?",
            "SELECT :id, @id",
            "SELECT $id",
            "SELECT :missing",
            "SELECT 1",
            "SELECT :id, '{{value}}'",
            "SELECT :id, $$oops",
            "SELECT :id, $x$oops$y$",
            "SELECT 'x\\' :id'",
            "SELECT foo:id",
            "SELECT :id /* /* */",
            "SELECT :id, $1$xx$1$",
        ] {
            assert!(bind_sql(sql, &params, d).is_err(), "{sql}");
        }
        assert!(bind_sql(
            "SELECT ?",
            &SqlParams::Positional(vec![SqlValueRef::literal(1_i64)]),
            d
        )
        .is_err());
    }

    #[test]
    fn postgres_line_comments_preserve_predicates_after_cr_lf_and_crlf() {
        let params = SqlParams::Named([("id".into(), SqlValueRef::literal(1_i64))].into());
        for end in ["\r", "\n", "\r\n"] {
            let sql =
                format!("UPDATE items SET n = 1 WHERE active -- ignore :unused{end}AND id = :id");
            let binding = bind_sql(&sql, &params, SqlDialect::Postgres).unwrap();
            assert_eq!(
                binding.sql.split_whitespace().collect::<Vec<_>>().join(" "),
                "UPDATE items SET n = 1 WHERE active AND id = $1"
            );
            assert_eq!(binding.order, ["param_0"]);
        }
    }

    #[test]
    fn postgres_rejects_unsafe_statements_even_nested_or_in_write_mode() {
        let d = SqlDialect::Postgres;
        let policy = WritePolicy {
            update: true,
            delete: true,
            upsert: true,
            ..WritePolicy::insert_only(["items"])
        };
        for sql in [
            "WITH t AS (DELETE FROM items RETURNING *) SELECT * FROM t",
            "WITH t AS (UPDATE items SET id=1 WHERE true RETURNING *) SELECT * FROM t",
            "WITH t AS (INSERT INTO items VALUES (1) RETURNING id) SELECT id FROM t",
            "SELECT * INTO scratch FROM items",
            "SELECT 1 UNION SELECT 2 INTO scratch",
            "SELECT * FROM (SELECT * FROM items FOR UPDATE) AS s",
            "SELECT * FROM items FOR SHARE",
            "SELECT 1; SELECT 2",
            "COPY items TO STDOUT",
            "DO $$BEGIN END$$",
            "CREATE TABLE scratch(id int)",
            "SET ROLE admin",
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "SELECT pg_sleep(1)",
            "SELECT 1::pg_catalog.int8",
            "SELECT pg_catalog.count(*)",
            r#"SELECT "COUNT"(*)"#,
            "INSERT INTO items SELECT nextval('seq')",
            "SELECT * FROM pg_class",
            "UPDATE items SET id=2",
            "DELETE FROM items",
            "UPDATE items SET id=2 FROM others WHERE true",
            "DELETE FROM items USING others WHERE true",
        ] {
            assert!(
                validate_sql(sql, ExecutionMode::Write, d, &policy).is_err(),
                "{sql}"
            );
        }
        for schema in [
            "pg_catalog",
            "PG_CATALOG",
            "information_schema",
            "pg_toast",
            "pg_toast_temp_1",
            "pg_temp",
            "pg_temp_3",
        ] {
            let policy = WritePolicy::insert_only([format!("{schema}.items")]);
            for sql in [
                format!("SELECT * FROM {schema}.items"),
                format!(r#"SELECT 1 WHERE EXISTS(SELECT 1 FROM "{schema}".items)"#),
                format!("INSERT INTO {schema}.items VALUES (1)"),
                format!(r#"INSERT INTO "{schema}".items VALUES (1)"#),
            ] {
                assert_eq!(
                    validate_sql(&sql, ExecutionMode::Write, d, &policy),
                    Err("SqlTableDenied"),
                    "{sql}"
                );
            }
        }
    }

    #[test]
    fn postgres_target_case_qualification_and_conflict_permissions() {
        let d = SqlDialect::Postgres;
        let insert = WritePolicy::insert_only(["app.items"]);
        let check =
            |sql: &str, policy: &WritePolicy| validate_sql(sql, ExecutionMode::Write, d, policy);
        let ignore = "INSERT INTO App.Items VALUES (1) ON CONFLICT DO NOTHING";
        assert_eq!(check(ignore, &insert), Ok(SqlOperation::Insert));
        assert_eq!(
            validate_sql(ignore, ExecutionMode::ReadOnly, d, &insert),
            Err("SqlReadOnly")
        );
        for target in [r#"app."Items""#, r#""app.items""#, "items", "other.items"] {
            assert_eq!(
                check(&format!("INSERT INTO {target} VALUES (1)"), &insert),
                Err("SqlTableDenied")
            );
        }
        assert_eq!(
            check(
                r#"INSERT INTO app."Items" VALUES(1)"#,
                &WritePolicy::insert_only(["app.Items"])
            ),
            Ok(SqlOperation::Insert)
        );
        for flags in 0..8 {
            let policy = WritePolicy {
                insert: flags & 1 != 0,
                update: flags & 2 != 0,
                upsert: flags & 4 != 0,
                ..insert.clone()
            };
            assert_eq!(check(ignore, &policy).is_ok(), policy.insert);
            for value in ["items.id", "excluded.id"] {
                let sql = format!(
                    "INSERT INTO app.items VALUES (1) ON CONFLICT (id) DO UPDATE SET id = {value}"
                );
                assert_eq!(check(&sql, &policy).is_ok(), flags == 7);
            }
        }
    }
}
