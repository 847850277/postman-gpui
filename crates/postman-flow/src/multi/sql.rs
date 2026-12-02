use super::{expr::Expr, yaml};
use serde::{Deserialize, Deserializer};
use sql_flow::*;
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
};

/// Preserve sql-flow's definition and checks, adapting the expression-bearing fields
/// and enforcing the v2 wire shape for SQL projections.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    #[serde(default)]
    exports: BTreeMap<String, Export>,
    #[serde(default)]
    params: Params,
    #[serde(default)]
    assertions: Vec<Assertion>,
    #[serde(flatten)]
    base: SqlStepDefinition,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Params {
    Named(BTreeMap<String, Expr>),
    Positional(Vec<Expr>),
}
impl Default for Params {
    fn default() -> Self {
        Self::Named(BTreeMap::new())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assertion {
    #[serde(deserialize_with = "projection")]
    actual: Projection,
    predicate: Predicate,
    expected: Expr,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    #[serde(deserialize_with = "projection")]
    projection: Projection,
    #[serde(default)]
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
                Params::Named(v) => {
                    SqlParams::Named(v.into_iter().map(|(k, e)| (k, e.0.into())).collect())
                }
                Params::Positional(v) => {
                    SqlParams::Positional(v.into_iter().map(|e| e.0.into()).collect())
                }
            },
            assertions: self
                .assertions
                .into_iter()
                .map(|a| SqlAssertion {
                    actual: a.actual,
                    predicate: a.predicate,
                    expected: a.expected.0.into(),
                })
                .collect(),
            ..self.base
        }
    }
}

pub(super) fn validate_catalog(
    expected: &SqlCompileCatalog,
    configured: &SqlCompileCatalog,
) -> Result<(), String> {
    for (name, spec) in &expected.profiles {
        let actual = configured.profiles.get(name).ok_or_else(|| {
            format!("datasource '{name}' is missing from the runtime configuration")
        })?;
        if actual.dialect != spec.dialect {
            return Err(format!("datasource '{name}' has a different dialect"));
        }
        if spec.sensitive && !actual.sensitive {
            return Err(format!(
                "datasource '{name}' must be configured as sensitive"
            ));
        }
        if !write_policy_covers(&actual.write_policy, &spec.write_policy) {
            return Err(format!(
                "datasource '{name}' does not cover the document's write policy"
            ));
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
            config.insert(name.into(), profile, Path::new("."))?;
        }
        Ok(config)
    }
    pub fn add_file(&mut self, source: &str, base: &Path) -> Result<(), String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            datasources: BTreeMap<String, Profile>,
        }
        let file: File = yaml::read(source)
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or("invalid datasource configuration")?;
        let mut next = self.clone();
        for (name, profile) in file.datasources {
            next.insert(name, profile, base)?;
        }
        *self = next;
        Ok(())
    }
    fn insert(&mut self, name: String, profile: Profile, base: &Path) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("empty datasource name".into());
        }
        let (p, sensitive) = match profile {
            Profile::Sqlite {
                path,
                write_policy,
                sensitive,
            } => {
                if path.as_os_str().is_empty() {
                    return Err("empty SQLite datasource path".into());
                }
                let path = std::path::absolute(base.join(path))
                    .map_err(|_| "cannot resolve SQLite datasource path")?;
                (DatasourceProfile::sqlite(path, write_policy), sensitive)
            }
            Profile::Mysql {
                url,
                url_env,
                write_policy,
                sensitive,
            } => {
                let url = match (url, url_env) {
                    (Some(url), None) => url,
                    (None, Some(var)) => {
                        let raw = std::env::var(&var)
                            .map_err(|_| "datasource environment variable is unavailable")?;
                        validate_mysql_url(&raw)?;
                        SensitiveString::from_env(&var)
                            .map_err(|_| "datasource environment variable is unavailable")?
                    }
                    _ => return Err("MySQL profile requires exactly one of url or url_env".into()),
                };
                (DatasourceProfile::mysql(url, write_policy), sensitive)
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
    Mysql {
        #[serde(default, deserialize_with = "secret_url")]
        url: Option<SensitiveString>,
        url_env: Option<String>,
        #[serde(default)]
        write_policy: WritePolicy,
        #[serde(default)]
        sensitive: bool,
    },
}
fn validate_mysql_url(v: &str) -> Result<(), &'static str> {
    if url::Url::parse(v).is_ok_and(|u| u.scheme() == "mysql" && u.host().is_some()) {
        Ok(())
    } else {
        Err("invalid MySQL datasource URL")
    }
}
fn secret_url<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SensitiveString>, D::Error> {
    let raw = String::deserialize(d)?;
    validate_mysql_url(&raw).map_err(serde::de::Error::custom)?;
    Ok(Some(SensitiveString::new(raw)))
}
