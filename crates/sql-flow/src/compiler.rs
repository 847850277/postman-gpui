use crate::{
    model::*,
    runtime::{CompiledQuery, CompiledTransaction},
};
use common_flow::{
    Diagnostic, DiagnosticCode, DiagnosticLocation, DomainStep, OutputSpec, Reads, StepContract,
};
use sqlparser::{
    ast::*,
    dialect::{Dialect, MySqlDialect, SQLiteDialect},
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
        "SqlInterpolation" => ("sql", "SQL text interpolation is forbidden", "replace {{...}} with :name or ? and bind its value in params"),
        "SqlParameters" => ("params", "SQL placeholders and bindings do not match", "use either named :name/@name/$name bindings or positional ? bindings; supply every binding exactly once in params"),
        "SqlDatasource" => ("datasource", "datasource is absent or its dialect does not match", "register profile metadata and use its declared dialect"),
        "SqlReadOnly" => ("mode", "read_only permits only queries", "use explicit write mode with a permitted datasource write policy"),
        "SqlWhereRequired" => ("sql", "UPDATE and DELETE require WHERE", "add a scoped predicate; WHERE is supplementary to least-privilege DB roles"),
        "SqlTableDenied" => ("sql", "write target is outside the table allowlist", "allow the exact qualified table name in the datasource policy"),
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
        validate_sql(&binding.sql, d.mode, d.dialect, &spec.write_policy)?;
        if let Some(policy) = &d.write_policy {
            validate_sql(&binding.sql, d.mode, d.dialect, policy)?;
        }
        let mut reads = binding.reads;
        for (i, assertion) in d.assertions.iter().enumerate() {
            reads.insert(format!("assert_{i}"), assertion.expected.reference(0)?);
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
        let read_names = reads.keys().cloned().collect();
        Ok(StepContract {
            reads,
            writes,
            executor: Arc::new(CompiledQuery {
                definition: d.clone(),
                transaction: d.transaction.as_ref().map(|name| self.scope.key(name)),
                sql: binding.sql,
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
            executor: Arc::new(CompiledTransaction {
                definition: d.clone(),
                transaction: self.scope.key(&d.transaction),
            }),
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
    let mut sql = String::new();
    let mut names = Vec::new();
    let mut positional = 0;
    let mut i = 0;
    while i < c.len() {
        match c[i] {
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
                while i < c.len() && c[i] != '\n' {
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
                if matches!(c.get(i + 2), Some('!' | 'M' | 'm')) {
                    return Err("SqlUnsafeSyntax");
                }
                i += 2;
                while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                    if c[i] == '/' && c[i + 1] == '*' {
                        return Err("SqlUnsafeSyntax");
                    }
                    i += 1;
                }
                if i + 1 >= c.len() {
                    return Err("SqlSyntax");
                }
                i += 2;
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
                sql.push('?');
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
) -> Result<bool, &'static str> {
    reject_interpolation(sql)?;
    let parser_dialect: &dyn Dialect = match dialect {
        SqlDialect::Sqlite => &SQLiteDialect {},
        SqlDialect::MySql => &MySqlDialect {},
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
    let is_query = matches!(statement, Statement::Query(_));
    if !is_query && mode == ExecutionMode::ReadOnly {
        return Err("SqlReadOnly");
    }
    match statement {
        Statement::Query(_) => {}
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
        }
        _ => return Err("SqlUnsafeSyntax"),
    }
    if let ControlFlow::Break(code) = statement.visit(&mut SafetyVisitor { statements: 0 }) {
        return Err(code);
    }
    Ok(is_query)
}
fn table_allowed(
    table: &ObjectName,
    dialect: SqlDialect,
    policy: &WritePolicy,
) -> Result<(), &'static str> {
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
        .map(|v| v.value.as_str())
        .collect::<Vec<_>>()
        .join(".");
    let allowed = match dialect {
        SqlDialect::Sqlite => policy
            .table_allowlist
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&name)),
        SqlDialect::MySql => policy.table_allowlist.contains(&name),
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
                validate_sql(sql, ExecutionMode::Write, SqlDialect::MySql, &policy),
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
                validate_sql(sql, ExecutionMode::Write, SqlDialect::Sqlite, &policy),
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
}
