use super::{
    diagnostic::{decode, safe_id},
    expr::Expr,
    yaml, FlowDiagnosticLocation as Location, FlowProblem,
};
pub(super) mod wire;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use sql_flow::*;
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
};

/// Preserve sql-flow's definition and checks, adapting the expression-bearing fields
/// and enforcing the v2 wire shape for SQL projections.
#[derive(Serialize)]
pub(super) struct Query {
    #[serde(flatten, serialize_with = "wire::QueryFields::serialize")]
    base: SqlStepDefinition,
    #[serde(skip_serializing_if = "Params::is_empty")]
    params: Params,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    exports: BTreeMap<String, Export>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    assertions: Vec<Assertion>,
}
#[derive(Serialize)]
#[serde(untagged)]
enum Params {
    Named(BTreeMap<String, Expr>),
    Positional(Vec<Expr>),
}
impl Params {
    fn is_empty(&self) -> bool {
        matches!(self,Self::Named(m) if m.is_empty())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Assertion {
    #[serde(
        deserialize_with = "projection",
        serialize_with = "wire::ProjectionWire::serialize"
    )]
    actual: Projection,
    #[serde(serialize_with = "wire::Comparison::serialize")]
    predicate: Predicate,
    expected: Expr,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    #[serde(
        deserialize_with = "projection",
        serialize_with = "wire::ProjectionWire::serialize"
    )]
    projection: Projection,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sensitive: bool,
}

fn projection<'de, D: Deserializer<'de>>(d: D) -> Result<Projection, D::Error> {
    use serde::de::Error;
    let wire = serde_json::Value::deserialize(d)?;
    let projection = Projection::deserialize(&wire).map_err(D::Error::custom)?;
    // Serde ignores trailing fields on internally tagged unit variants.
    let fields = match projection {
        Projection::Row { .. } | Projection::Column { .. } => 2,
        Projection::Cell { .. } => 3,
        _ => 1,
    };
    if !wire.as_object().is_some_and(|m| m.len() == fields) {
        return Err(D::Error::custom("unexpected field in SQL projection"));
    }
    Ok(projection)
}

impl Query {
    pub(super) fn parse(
        mut fields: Map<String, Value>,
        at: &Location,
    ) -> Result<Self, FlowProblem> {
        let exports = fields
            .remove("exports")
            .map(|v| decode(v, &at.child("exports")))
            .transpose()?
            .unwrap_or_default();
        let assertions = fields
            .remove("assertions")
            .map(|v| decode(v, &at.child("assertions")))
            .transpose()?
            .unwrap_or_default();
        let params = match fields.remove("params") {
            Some(v @ Value::Array(_)) => Params::Positional(decode(v, &at.child("params"))?),
            Some(v) => Params::Named(decode(v, &at.child("params"))?),
            None => Params::Named(Default::default()),
        };
        Ok(Self {
            base: decode(Value::Object(fields), at)?,
            params,
            exports,
            assertions,
        })
    }
    pub(super) fn parameter_names(&self) -> Option<Vec<String>> {
        match &self.params {
            Params::Named(m) if !m.is_empty() => Some(m.keys().cloned().collect()),
            _ => None,
        }
    }
    pub(super) fn inspection(&self) -> (usize, Vec<String>) {
        (
            self.assertions.len(),
            self.exports.keys().cloned().collect(),
        )
    }
    pub fn definition(self) -> SqlStepDefinition {
        SqlStepDefinition {
            exports: self
                .exports
                .into_iter()
                .map(|(k, e)| {
                    (
                        k,
                        SqlExport {
                            projection: e.projection,
                            sensitive: e.sensitive,
                        },
                    )
                })
                .collect(),
            params: match self.params {
                Params::Named(v) => SqlParams::Named(
                    v.into_iter()
                        .map(|(k, e)| (k, e.into_ref().into()))
                        .collect(),
                ),
                Params::Positional(v) => {
                    SqlParams::Positional(v.into_iter().map(|e| e.into_ref().into()).collect())
                }
            },
            assertions: self
                .assertions
                .into_iter()
                .map(|a| SqlAssertion {
                    actual: a.actual,
                    predicate: a.predicate,
                    expected: a.expected.into_ref().into(),
                })
                .collect(),
            ..self.base
        }
    }
}

pub fn validate_datasource_catalog(
    expected: &SqlCompileCatalog,
    configured: &SqlCompileCatalog,
) -> Result<(), FlowProblem> {
    for (name, spec) in &expected.profiles {
        let at = Location::at("datasources").child(safe_id(name).as_deref().unwrap_or("[key]"));
        if name.trim().is_empty() {
            return Err(super::diagnostic::diagnostic("InvalidName", &at).into());
        }
        let actual = configured.profiles.get(name).ok_or_else(|| {
            at.error(
                "SqlDatasource",
                "Datasource is missing from the host catalog",
                "Use a configured profile or register its metadata on the host.",
            )
        })?;
        if actual.dialect != spec.dialect {
            return Err(at
                .child("dialect")
                .error(
                    "SqlDatasource",
                    "Datasource has a different dialect",
                    "Match the dialect in the host catalog.",
                )
                .into());
        }
        if spec.sensitive && !actual.sensitive {
            return Err(at
                .child("sensitive")
                .error(
                    "SqlDatasource",
                    "Datasource must be configured as sensitive",
                    "Mark this profile sensitive on the host.",
                )
                .into());
        }
        if !write_policy_covers(&actual.write_policy, &spec.write_policy) {
            return Err(at.child("write_policy").error("SqlWriteDenied","Host policy does not cover the document's write policy","Restrict operations and table_allowlist to the permissions granted by the host.").into());
        }
    }
    Ok(())
}

fn write_policy_covers(actual: &WritePolicy, required: &WritePolicy) -> bool {
    (!required.insert || actual.insert)
        && (!required.update || actual.update)
        && (!required.delete || actual.delete)
        && (!required.upsert || actual.upsert)
        && required.table_allowlist.is_subset(&actual.table_allowlist)
}

/// Host-only connection file entries. Values are decoded directly into redacted profiles.
#[derive(Default, Deserialize)]
#[serde(transparent)]
pub struct DatasourceProfiles(BTreeMap<String, Profile>);
impl DatasourceProfiles {
    /// Register private connection strings with the embedding host's output redactor
    /// while resolving profiles. The runtime receives only redacted profile objects.
    pub fn resolve(
        self,
        base: &Path,
        mut protect: impl FnMut(&str),
    ) -> Result<DatasourceConfig, String> {
        let mut config = DatasourceConfig::default();
        for (name, profile) in self.0 {
            config.insert(name, profile, base, &mut protect)?;
        }
        Ok(config)
    }
}

/// Connection details are retained only inside sql-flow's redacted profiles and lazy pools.
#[derive(Default, Clone)]
pub struct DatasourceConfig {
    profiles: BTreeMap<String, DatasourceProfile>,
}
impl fmt::Debug for DatasourceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatasourceConfig")
            .field("profile_count", &self.profiles.len())
            .finish_non_exhaustive()
    }
}
impl DatasourceConfig {
    /// Load distinct host profiles, retaining metadata-only entries for offline checks.
    /// Only profiles with connection details enter the runtime.
    pub fn load_catalog(
        files: &[PathBuf],
        mut protect: impl FnMut(&str),
    ) -> Result<(Self, SqlCompileCatalog), String> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Entry {
            Metadata(DatasourceProfileSpec),
            Connection(Profile),
        }
        let mut config = Self::default();
        let mut catalog = SqlCompileCatalog::default();
        for path in files {
            let source =
                fs::read_to_string(path).map_err(|_| "cannot read datasource configuration")?;
            let file = read_profiles::<Entry>(&source)?;
            let base = path.parent().unwrap_or(Path::new("."));
            for (name, entry) in file {
                if name.trim().is_empty() || catalog.profiles.contains_key(&name) {
                    return Err("empty or duplicate datasource name".into());
                }
                let spec = match entry {
                    Entry::Metadata(spec) => spec,
                    Entry::Connection(profile) => {
                        config.insert(name.clone(), profile, base, &mut protect)?;
                        config.profiles[&name].spec().clone()
                    }
                };
                catalog.profiles.insert(name, spec);
            }
        }
        Ok((config, catalog))
    }

    pub fn load(files: &[PathBuf], overrides: &[String]) -> Result<Self, String> {
        let mut config = Self::default();
        for path in files {
            let source =
                fs::read_to_string(path).map_err(|_| "cannot read datasource configuration")?;
            config.add_file(&source, path.parent().unwrap_or_else(|| Path::new(".")))?;
        }
        for spec in overrides {
            let (name, value) = spec
                .split_once('=')
                .ok_or("expected --datasource name={profile}")?;
            let profile = yaml::read(value)
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .ok_or("invalid datasource override")?;
            config.insert(name.into(), profile, Path::new("."), &mut |_| {})?;
        }
        Ok(config)
    }
    pub fn add_file(&mut self, source: &str, base: &Path) -> Result<(), String> {
        let file = read_profiles::<Profile>(source)?;
        let mut next = self.clone();
        for (name, profile) in file {
            next.insert(name, profile, base, &mut |_| {})?;
        }
        *self = next;
        Ok(())
    }
    fn insert(
        &mut self,
        name: String,
        profile: Profile,
        base: &Path,
        protect: &mut impl FnMut(&str),
    ) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("empty datasource name".into());
        }
        let postgres = matches!(profile, Profile::Postgres(_));
        let (p, sensitive) = match profile {
            Profile::Sqlite {
                path,
                write_policy,
                sensitive,
            } => {
                if path.as_os_str().is_empty() {
                    return Err("empty SQLite datasource path".into());
                }
                protect(&path.to_string_lossy());
                let path = std::path::absolute(base.join(path))
                    .map_err(|_| "cannot resolve SQLite datasource path")?;
                protect(&path.to_string_lossy());
                (DatasourceProfile::sqlite(path, write_policy), sensitive)
            }
            Profile::Mysql(connection) | Profile::Postgres(connection) => {
                let url = match (connection.url, connection.url_env) {
                    (Some(url), None) => url,
                    (None, Some(var)) => std::env::var(&var)
                        .map_err(|_| "datasource environment variable is unavailable")?,
                    _ => {
                        return Err("database profile requires exactly one of url or url_env".into())
                    }
                };
                protect(&url);
                let policy = connection.write_policy;
                let profile = if postgres {
                    DatasourceProfile::postgres(SensitiveString::new(url), policy)
                        .map_err(|_| "invalid PostgreSQL datasource URL")?
                } else {
                    validate_mysql_url(&url)?;
                    DatasourceProfile::mysql(SensitiveString::new(url), policy)
                };
                (profile, connection.sensitive)
            }
        };
        self.profiles
            .insert(name, if sensitive { p.sensitive() } else { p });
        Ok(())
    }
    pub fn runtime(&self) -> SqlRuntime {
        SqlRuntime::new(self.profiles.clone())
    }
}

fn read_profiles<T: serde::de::DeserializeOwned>(
    source: &str,
) -> Result<BTreeMap<String, T>, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File<T> {
        datasources: BTreeMap<String, T>,
    }
    yaml::read(source)
        .ok()
        .and_then(|v| serde_json::from_value::<File<T>>(v).ok())
        .map(|file| file.datasources)
        .ok_or_else(|| "invalid datasource configuration".into())
}

#[derive(Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case", deny_unknown_fields)]
enum Profile {
    Sqlite {
        path: PathBuf,
        #[serde(default)]
        write_policy: WritePolicy,
        #[serde(default)]
        sensitive: bool,
    },
    Mysql(ServerProfile),
    Postgres(ServerProfile),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerProfile {
    #[serde(default, deserialize_with = "explicit_url")]
    url: Option<String>,
    #[serde(default, deserialize_with = "explicit_url")]
    url_env: Option<String>,
    #[serde(default)]
    write_policy: WritePolicy,
    #[serde(default)]
    sensitive: bool,
}
fn validate_mysql_url(v: &str) -> Result<(), &'static str> {
    if url::Url::parse(v).is_ok_and(|u| u.scheme() == "mysql" && u.host().is_some()) {
        Ok(())
    } else {
        Err("invalid MySQL datasource URL")
    }
}
fn explicit_url<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
