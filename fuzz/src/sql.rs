//! Compile only. No runtime, profile credentials or driver handles.
use common_flow::{Diagnostic, DiagnosticCode, DiagnosticLocation, DomainStep, StepContract};
use sql_flow::{
    DatasourceProfileSpec, ExecutionMode, SqlCompileCatalog, SqlDialect, SqlParams, SqlStep,
    SqlStepDefinition, SqlValueRef, WritePolicy,
};
use std::sync::Arc;

const LIMIT: usize = 256;
const DIALECTS: [SqlDialect; 3] = [SqlDialect::Sqlite, SqlDialect::MySql, SqlDialect::Postgres];

pub(super) fn step(definition: SqlStepDefinition, profile: DatasourceProfileSpec) -> SqlStep {
    let catalog = SqlCompileCatalog {
        profiles: [("demo".into(), profile)].into(),
    };
    SqlStep::new(definition, Arc::new(catalog))
}

pub(super) fn compile(query: &SqlStep) -> Result<StepContract, Vec<Diagnostic>> {
    query.compile(&DiagnosticLocation::root("flow.steps[0]"))
}

fn policy(flags: u8) -> WritePolicy {
    let mut policy = WritePolicy {
        insert: flags & 1 != 0,
        update: flags & 2 != 0,
        delete: flags & 4 != 0,
        upsert: flags & 8 != 0,
        ..Default::default()
    };
    if flags & 16 != 0 {
        policy.table_allowlist.insert("Items".into());
    }
    if flags & 32 != 0 {
        policy.table_allowlist.insert("App.Items".into());
    }
    policy
}

fn check(
    definition: &SqlStepDefinition,
    mode: ExecutionMode,
    catalog: &WritePolicy,
    local: Option<&WritePolicy>,
) -> Result<(), String> {
    let mut d = definition.clone();
    d.mode = mode;
    d.write_policy = local.cloned();
    let profile = DatasourceProfileSpec {
        dialect: d.dialect,
        write_policy: catalog.clone(),
        sensitive: false,
    };
    match compile(&step(d, profile)) {
        Ok(_) => Ok(()),
        Err(errors) => {
            let DiagnosticCode::Domain(code) = &errors[0].code else {
                panic!("SQL rejection must carry a domain diagnostic");
            };
            assert!(code.starts_with("Sql"));
            Err(code.clone())
        }
    }
}

fn raw(dialect: SqlDialect, sql: &str) -> SqlStepDefinition {
    let mut d = SqlStepDefinition::new("demo", dialect, sql);
    let id = || SqlValueRef::literal(7_i64);
    d.params = match sql.lines().next() {
        Some("-- named") => SqlParams::Named([("id".into(), id())].into()),
        Some("-- one") => SqlParams::Positional(vec![id()]),
        Some("-- two") => SqlParams::Positional(vec![id(), id()]),
        _ => SqlParams::default(),
    };
    d
}

// Build one statement whose operation, target and scope are known before
// rendering. Never infer permissions by parsing arbitrary SQL a second time.
fn known_write(dialect: SqlDialect, variant: u8, flags: u8) {
    let operation = variant & 3;
    let qualified = variant & 4 != 0;
    let case_change = variant & 8 != 0;
    let quote = |name: &str| match (variant >> 4 & 3, dialect) {
        (_, SqlDialect::Postgres) => format!("\"{name}\""),
        (0, _) => name.to_owned(),
        (1, SqlDialect::Sqlite) => format!("[{name}]"),
        (2, SqlDialect::Sqlite) => format!("\"{name}\""),
        _ => format!("`{name}`"),
    };
    let mut table = quote(if case_change { "items" } else { "Items" });
    if qualified {
        table = format!("{}.{table}", quote("App"));
    }
    let scoped = variant & 64 != 0;
    let predicate = if scoped {
        " WHERE id = :id"
    } else {
        " /* WHERE */"
    };
    let (sql, required) = match operation {
        0 => (format!("INSERT INTO {table} (id) VALUES (:id)"), 1),
        1 => (format!("UPDATE {table} SET n = 2{predicate}"), 2),
        2 => (format!("DELETE FROM {table}{predicate}"), 4),
        _ => {
            let clause = match dialect {
                SqlDialect::Sqlite | SqlDialect::Postgres => "ON CONFLICT (id) DO UPDATE SET n = 2",
                SqlDialect::MySql => "ON DUPLICATE KEY UPDATE n = 2",
            };
            (
                format!("INSERT INTO {table} (id) VALUES (:id) {clause}"),
                1 | 2 | 8,
            )
        }
    };
    let needs_where = matches!(operation, 1 | 2);
    let d = if needs_where && !scoped {
        raw(dialect, &sql)
    } else {
        raw(dialect, &format!("-- named\n{sql}"))
    };
    let full = policy(0xff);
    let restrictive = policy(flags);
    let scope_ok = !needs_where || scoped;
    let case_ok = !case_change || dialect == SqlDialect::Sqlite;
    let table_bit = if qualified { 32 } else { 16 };
    let allowed = scope_ok && case_ok && flags & table_bit != 0 && flags & required == required;
    use ExecutionMode::{ReadOnly, Write};
    assert_eq!(check(&d, ReadOnly, &full, None).unwrap_err(), "SqlReadOnly");
    assert!(check(&d, Write, &WritePolicy::default(), None).is_err());
    let open = check(&d, Write, &full, None);
    if !scope_ok {
        assert_eq!(open.unwrap_err(), "SqlWhereRequired");
    } else if !case_ok {
        assert_eq!(open.unwrap_err(), "SqlTableDenied");
    } else {
        open.expect("permitted write");
    }
    assert_eq!(check(&d, Write, &restrictive, Some(&full)).is_ok(), allowed);
    assert_eq!(check(&d, Write, &full, Some(&restrictive)).is_ok(), allowed);
    let mut batch = d;
    batch.sql.push_str("; SELECT 1");
    assert_eq!(
        check(&batch, Write, &full, None).unwrap_err(),
        "SqlStatementCount"
    );
}

pub fn sql_policy(data: &[u8]) {
    let Some(sql) = super::text(data, LIMIT) else {
        return;
    };
    let variant = data.first().copied().unwrap_or(0);
    let flags = data.iter().fold(0u8, |bits, &b| bits.rotate_left(1) ^ b);
    use ExecutionMode::{ReadOnly, Write};
    for dialect in DIALECTS {
        known_write(dialect, variant, flags);
        let d = raw(dialect, sql);
        let full = policy(0xff);
        let limited = policy(flags);
        let read = check(&d, ReadOnly, &full, None).is_ok();
        let deny = check(&d, Write, &WritePolicy::default(), None).is_ok();
        let open = check(&d, Write, &full, None).is_ok();
        let restricted = check(&d, Write, &limited, None).is_ok();
        assert_eq!(read, deny, "default-deny only admits queries");
        assert!(!read || restricted);
        assert!(!restricted || open);
        assert_eq!(check(&d, Write, &full, Some(&limited)).is_ok(), restricted);
        assert_eq!(check(&d, Write, &limited, Some(&full)).is_ok(), restricted);
    }
}

#[cfg(test)]
mod tests;
