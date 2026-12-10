use common_flow::{calc::Expression, FlowValue, ValueReference};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlDialect {
    Sqlite,
    #[serde(rename = "mysql")]
    MySql,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    ReadOnly,
    Write,
}

/// Deny by default. Entries match the complete write target, including any schema.
/// SQLite ignores ASCII case. MySQL requires exact case for each identifier.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WritePolicy {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    /// ON DUPLICATE KEY UPDATE / ON CONFLICT DO UPDATE can overwrite data.
    /// Requires both insert and update permission, independently of scoped UPDATE.
    pub upsert: bool,
    pub table_allowlist: BTreeSet<String>,
}
impl WritePolicy {
    pub fn insert_only(tables: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            insert: true,
            table_allowlist: tables.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasourceProfileSpec {
    pub dialect: SqlDialect,
    #[serde(default)]
    pub write_policy: WritePolicy,
    /// Mark database-derived outputs sensitive even with public parameters.
    #[serde(default)]
    pub sensitive: bool,
}
#[derive(Debug, Clone, Default)]
pub struct SqlCompileCatalog {
    pub profiles: BTreeMap<String, DatasourceProfileSpec>,
}

/// YAML references are explicit objects, never SQL text interpolation.
/// Native accepts every common-flow expression for programmatic aggregators.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum SqlValueRef {
    Input(InputRef),
    Output(OutputRef),
    Calc(CalcRef),
    Coalesce(CoalesceRef),
    Literal(LiteralRef),
    Typed(TypedRef),
    #[serde(skip)]
    Native(ValueReference),
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputRef {
    pub input: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputRef {
    pub step: String,
    pub output: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalcRef {
    pub calc: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoalesceRef {
    pub coalesce: Vec<SqlValueRef>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiteralRef {
    pub literal: serde_json::Value,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedRef {
    pub typed: serde_json::Value,
}
impl From<ValueReference> for SqlValueRef {
    fn from(value: ValueReference) -> Self {
        Self::Native(value)
    }
}
impl SqlValueRef {
    pub fn literal(value: impl Into<FlowValue>) -> Self {
        ValueReference::literal(value).into()
    }
    pub(crate) fn reference(&self, depth: usize) -> Result<ValueReference, &'static str> {
        if depth > 64 {
            return Err("SqlExpression");
        }
        Ok(match self {
            Self::Input(v) => ValueReference::input(&v.input),
            Self::Output(v) => ValueReference::step_output(&v.step, &v.output),
            Self::Calc(v) => ValueReference::Calc(
                Expression::parse_decimal(&v.calc, Default::default())
                    .map_err(|_| "SqlExpression")?,
            ),
            Self::Coalesce(v) => ValueReference::coalesce(
                v.coalesce
                    .iter()
                    .map(|v| v.reference(depth + 1))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Self::Literal(v) => ValueReference::Literal(FlowValue::from_json(v.literal.clone())),
            Self::Typed(v) => ValueReference::Literal(
                FlowValue::from_typed_json(v.typed.clone()).map_err(|_| "SqlExpression")?,
            ),
            Self::Native(v) => v.clone(),
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum SqlParams {
    Named(BTreeMap<String, SqlValueRef>),
    Positional(Vec<SqlValueRef>),
}
impl Default for SqlParams {
    fn default() -> Self {
        Self::Named(BTreeMap::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Projection {
    Rows,
    FirstRow,
    Scalar,
    RowCount,
    AffectedRows,
    Row { index: usize },
    Column { column: String },
    Cell { row: usize, column: String },
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlExport {
    pub projection: Projection,
    #[serde(default)]
    pub sensitive: bool,
}
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Predicate {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlAssertion {
    pub actual: Projection,
    pub predicate: Predicate,
    pub expected: SqlValueRef,
}

/// Overrides for SQLite's dynamic types and untyped result expressions. Conversion
/// is checked; Decimal never silently converts a binary floating-point cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    Bool,
    Int,
    Decimal,
    Timestamp,
    String,
    Bytes,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlStepDefinition {
    pub datasource: String,
    /// Must agree with the compile catalog and runtime profile.
    pub dialect: SqlDialect,
    pub sql: String,
    #[serde(default)]
    pub params: SqlParams,
    #[serde(default)]
    pub mode: ExecutionMode,
    #[serde(default)]
    pub write_policy: Option<WritePolicy>,
    #[serde(default)]
    pub dry_run: bool,
    /// Attach to an existing explicit transaction; never auto-enlist.
    #[serde(default)]
    pub transaction: Option<String>,
    #[serde(default)]
    pub exports: BTreeMap<String, SqlExport>,
    #[serde(default)]
    pub assertions: Vec<SqlAssertion>,
    #[serde(default)]
    pub column_types: BTreeMap<String, ColumnType>,
}
impl SqlStepDefinition {
    pub fn new(datasource: impl Into<String>, dialect: SqlDialect, sql: impl Into<String>) -> Self {
        Self {
            datasource: datasource.into(),
            dialect,
            sql: sql.into(),
            params: SqlParams::default(),
            mode: ExecutionMode::ReadOnly,
            write_policy: None,
            dry_run: false,
            transaction: None,
            exports: BTreeMap::new(),
            assertions: vec![],
            column_types: BTreeMap::new(),
        }
    }
}
impl fmt::Debug for SqlStepDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqlStepDefinition([SQL and bindings redacted])")
    }
}
/// Lexical call ownership, separate from the user-supplied transaction name.
/// Components are never joined or parsed as a delimiter-encoded string.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TransactionScope(Vec<String>);
impl TransactionScope {
    pub fn child(&self, call: impl Into<String>) -> Self {
        let mut path = self.0.clone();
        path.push(call.into());
        Self(path)
    }
    pub(crate) fn key(&self, name: &str) -> TransactionKey {
        TransactionKey {
            scope: self.clone(),
            name: name.into(),
        }
    }
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TransactionKey {
    scope: TransactionScope,
    name: String,
}

#[derive(Clone)]
pub struct SqlStep {
    pub definition: SqlStepDefinition,
    pub catalog: Arc<SqlCompileCatalog>,
    pub(crate) scope: TransactionScope,
}
impl SqlStep {
    pub fn new(definition: SqlStepDefinition, catalog: Arc<SqlCompileCatalog>) -> Self {
        Self {
            definition,
            catalog,
            scope: TransactionScope::default(),
        }
    }
    pub fn in_scope(mut self, scope: TransactionScope) -> Self {
        self.scope = scope;
        self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationLevel {
    #[default]
    Serializable,
    ReadCommitted,
    RepeatableRead,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionAction {
    Begin,
    Commit,
    Rollback,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionStepDefinition {
    pub datasource: String,
    pub dialect: SqlDialect,
    pub transaction: String,
    pub action: TransactionAction,
    #[serde(default)]
    pub mode: ExecutionMode,
    #[serde(default)]
    pub isolation: IsolationLevel,
    #[serde(default)]
    pub dry_run: bool,
}
#[derive(Clone)]
pub struct TransactionStep {
    pub definition: TransactionStepDefinition,
    pub catalog: Arc<SqlCompileCatalog>,
    pub(crate) scope: TransactionScope,
}
impl TransactionStep {
    pub fn new(definition: TransactionStepDefinition, catalog: Arc<SqlCompileCatalog>) -> Self {
        Self {
            definition,
            catalog,
            scope: TransactionScope::default(),
        }
    }
    pub fn in_scope(mut self, scope: TransactionScope) -> Self {
        self.scope = scope;
        self
    }
}

pub(crate) fn schema() -> serde_json::Value {
    use serde_json::json;
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["datasource", "dialect", "sql"],
        "properties": {
            "datasource": {"type":"string", "minLength":1},
            "dialect": {"enum":["sqlite", "mysql"]},
            "sql": {"type":"string", "minLength":1, "description":"One statement; bind values through params; {{ interpolation is forbidden."},
            "mode": {"enum":["read_only","write"],"default":"read_only"},
            "dry_run": {"type":"boolean","default":false},
            "transaction": {"type":["string","null"]},
            "params": {"oneOf":[{"type":"object","additionalProperties":{"$ref":"#/$defs/sqlValueRef"}},{"type":"array","items":{"$ref":"#/$defs/sqlValueRef"}}]},
            "write_policy":{"$ref":"#/$defs/sqlWritePolicy"},
            "column_types":{"type":"object","additionalProperties":{"enum":["bool","int","decimal","timestamp","string","bytes"]}},
            "exports":{"type":"object","additionalProperties":{"type":"object","required":["projection"],"additionalProperties":false,"properties":{"projection":{"$ref":"#/$defs/sqlProjection"},"sensitive":{"type":"boolean"}}}},
            "assertions":{"type":"array","items":{"type":"object","required":["actual","predicate","expected"],"additionalProperties":false,"properties":{"actual":{"$ref":"#/$defs/sqlProjection"},"predicate":{"enum":["eq","ne","gt","gte","lt","lte"]},"expected":{"$ref":"#/$defs/sqlValueRef"}}}}
        },
        "$defs": {
            "sqlValueRef":{"oneOf":[
                {"type":"object","required":["input"],"additionalProperties":false,"properties":{"input":{"type":"string"}}},
                {"type":"object","required":["step","output"],"additionalProperties":false,"properties":{"step":{"type":"string"},"output":{"type":"string"}}},
                {"type":"object","required":["literal"],"additionalProperties":false,"properties":{"literal":{}}},
                {"type":"object","required":["typed"],"additionalProperties":false,"properties":{"typed":{"type":"object"}}},
                {"type":"object","required":["calc"],"additionalProperties":false,"properties":{"calc":{"type":"string"}}},
                {"type":"object","required":["coalesce"],"additionalProperties":false,"properties":{"coalesce":{"type":"array","minItems":1,"items":{"$ref":"#/$defs/sqlValueRef"}}}}
            ]},
            "sqlProjection":{"oneOf":[
                {"type":"object","required":["kind"],"additionalProperties":false,"properties":{"kind":{"enum":["rows","first_row","scalar","row_count","affected_rows"]}}},
                {"type":"object","required":["kind","index"],"additionalProperties":false,"properties":{"kind":{"const":"row"},"index":{"type":"integer","minimum":0}}},
                {"type":"object","required":["kind","column"],"additionalProperties":false,"properties":{"kind":{"const":"column"},"column":{"type":"string"}}},
                {"type":"object","required":["kind","row","column"],"additionalProperties":false,"properties":{"kind":{"const":"cell"},"row":{"type":"integer","minimum":0},"column":{"type":"string"}}}
            ]},
            "sqlWritePolicy":{"type":["object","null"],"additionalProperties":false,"properties":{"insert":{"type":"boolean"},"update":{"type":"boolean"},"delete":{"type":"boolean"},"upsert":{"type":"boolean"},"table_allowlist":{"type":"array","uniqueItems":true,"items":{"type":"string"}}}}
        }
    })
}

#[cfg(test)]
mod transaction_scope_tests {
    use super::*;

    #[test]
    fn call_components_and_local_names_are_distinct_key_fields() {
        let root = TransactionScope::default();
        let keys = [
            root.key("a::b::owned"),
            root.child("a").key("b::owned"),
            root.child("a::b").key("owned"),
            root.child("a").child("b").key("owned"),
            root.child("a").child("a::b").key("owned"),
        ];
        assert_eq!(keys.into_iter().collect::<BTreeSet<_>>().len(), 5);
        assert!(root.child("a").key("owned") == root.child("a").key("owned"));
    }
}
