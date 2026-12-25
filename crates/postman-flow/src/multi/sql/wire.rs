//! Serialization adapters for sql-flow's authoring types. Connections and
//! runtime profiles deliberately have no wire representation in a document.
use super::*;
use serde::{ser::SerializeMap, Serialize, Serializer};

#[derive(Serialize)]
#[serde(remote = "SqlDialect", rename_all = "snake_case")]
enum Dialect {
    Sqlite,
    #[serde(rename = "mysql")]
    MySql,
    Postgres,
}

#[derive(Serialize)]
#[serde(remote = "WritePolicy")]
struct Policy {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    insert: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    update: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    delete: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    upsert: bool,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    table_allowlist: std::collections::BTreeSet<String>,
}
fn read_only(policy: &WritePolicy) -> bool {
    policy == &WritePolicy::default()
}
#[derive(Serialize)]
#[serde(remote = "DatasourceProfileSpec")]
struct ProfileSpec {
    #[serde(with = "Dialect")]
    dialect: SqlDialect,
    #[serde(skip_serializing_if = "read_only", with = "Policy")]
    write_policy: WritePolicy,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    sensitive: bool,
}
pub(in crate::multi) fn catalog<S: Serializer>(
    v: &Option<BTreeMap<String, DatasourceProfileSpec>>,
    s: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Spec<'a>(#[serde(with = "ProfileSpec")] &'a DatasourceProfileSpec);
    let Some(profiles) = v else {
        return s.serialize_none();
    };
    let mut map = s.serialize_map(Some(profiles.len()))?;
    for (name, profile) in profiles {
        map.serialize_entry(name, &Spec(profile))?;
    }
    map.end()
}

#[derive(Serialize)]
#[serde(remote = "ExecutionMode", rename_all = "snake_case")]
enum Mode {
    ReadOnly,
    Write,
}
fn default_mode(v: &ExecutionMode) -> bool {
    matches!(v, ExecutionMode::ReadOnly)
}
#[derive(Serialize)]
#[serde(remote = "Projection", tag = "kind", rename_all = "snake_case")]
pub(super) enum ProjectionWire {
    Rows,
    FirstRow,
    Scalar,
    RowCount,
    AffectedRows,
    Row { index: usize },
    Column { column: String },
    Cell { row: usize, column: String },
}
#[derive(Serialize)]
#[serde(remote = "Predicate", rename_all = "snake_case")]
pub(super) enum Comparison {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}
#[derive(Serialize)]
#[serde(remote = "ColumnType", rename_all = "snake_case")]
enum Type {
    Bool,
    Int,
    Decimal,
    Timestamp,
    String,
    Bytes,
}
fn columns<S: Serializer>(columns: &BTreeMap<String, ColumnType>, s: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Column(#[serde(with = "Type")] ColumnType);
    let mut map = s.serialize_map(Some(columns.len()))?;
    for (name, ty) in columns {
        map.serialize_entry(name, &Column(*ty))?;
    }
    map.end()
}
fn optional_policy<S: Serializer>(v: &Option<WritePolicy>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(p) => Policy::serialize(p, s),
        None => s.serialize_none(),
    }
}
#[derive(Serialize)]
#[serde(remote = "SqlStepDefinition")]
pub(super) struct QueryFields {
    datasource: String,
    #[serde(with = "Dialect")]
    dialect: SqlDialect,
    sql: String,
    #[serde(with = "Mode", skip_serializing_if = "default_mode")]
    mode: ExecutionMode,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_policy"
    )]
    write_policy: Option<WritePolicy>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    transaction: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", serialize_with = "columns")]
    column_types: BTreeMap<String, ColumnType>,
}
#[derive(Serialize)]
#[serde(remote = "IsolationLevel", rename_all = "snake_case")]
enum Isolation {
    Serializable,
    ReadCommitted,
    RepeatableRead,
}
fn serializable(v: &IsolationLevel) -> bool {
    matches!(v, IsolationLevel::Serializable)
}
#[derive(Serialize)]
#[serde(remote = "TransactionAction", rename_all = "snake_case")]
enum Action {
    Begin,
    Commit,
    Rollback,
}

#[derive(Serialize)]
#[serde(remote = "TransactionStepDefinition")]
pub(in crate::multi) struct Transaction {
    datasource: String,
    #[serde(with = "Dialect")]
    dialect: SqlDialect,
    transaction: String,
    #[serde(with = "Action")]
    action: TransactionAction,
    #[serde(with = "Isolation", skip_serializing_if = "serializable")]
    isolation: IsolationLevel,
    #[serde(with = "Mode", skip_serializing_if = "default_mode")]
    mode: ExecutionMode,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dry_run: bool,
}
