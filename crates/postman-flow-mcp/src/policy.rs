//! Configuration is read at server startup. Only metadata leaves this module.
use crate::{DatasourceCapabilities, DatasourceCapability};
use postman_flow::{
    multi::{CompileOptions, DatasourceProfiles, DomainSet},
    sql::{DatasourceProfileSpec, SqlCompileCatalog, SqlDialect, SqlRuntime},
};
use serde::{de::Error, Deserialize, Deserializer};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const DEFAULT_MAX_STEPS: usize = 256;

#[derive(Clone, Debug)]
pub struct FlowMcpConfig {
    pub root: PathBuf,
    pub max_steps: usize,
    pub domains: DomainSet,
    pub datasources: Vec<PathBuf>,
    pub allow_source_read: bool,
    pub enable_run: bool,
    pub policy: Option<PathBuf>,
}
impl Default for FlowMcpConfig {
    fn default() -> Self {
        Self {
            root: ".".into(),
            max_steps: DEFAULT_MAX_STEPS,
            domains: DomainSet::ALL,
            datasources: vec![],
            allow_source_read: false,
            enable_run: false,
            policy: None,
        }
    }
}

pub fn parse_domains<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<DomainSet, String> {
    let mut set = DomainSet::NONE;
    let mut none = false;
    for name in names {
        match name.trim() {
            "http" => set.http = true,
            "sql" => set.sql = true,
            "none" => none = true,
            _ => return Err("unknown domain (expected http, sql or none)".into()),
        }
    }
    if none && set != DomainSet::NONE {
        return Err("none must be the only domain".into());
    }
    Ok(set)
}
pub(crate) fn names(set: DomainSet) -> Vec<String> {
    [(set.http, "http"), (set.sql, "sql")]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, s)| s.to_owned())
        .collect()
}

// A path or connection string is never a public datasource alias.
pub(crate) fn disclose_profile(name: &str, policy: Option<&HostSecurityPolicy>) -> bool {
    !name.contains(['/', '\\', ':', '@'])
        && !name.chars().any(char::is_control)
        && !policy.is_some_and(|p| p.secrets.is_sensitive("", &serde_json::Value::from(name)))
}

pub(crate) fn datasource_capabilities(
    options: &CompileOptions,
    policy: Option<&HostSecurityPolicy>,
) -> DatasourceCapabilities {
    if !options.domains.sql {
        return DatasourceCapabilities::Disabled;
    }
    // A static catalog can be narrower than the runtime catalog, even for the same name.
    let Some(catalog) = &options.catalog else {
        return DatasourceCapabilities::FlowDeclared;
    };
    let mut profiles = BTreeMap::new();
    for (name, spec) in &catalog.profiles {
        if !disclose_profile(name, policy) {
            continue;
        }
        profiles.insert(name.clone(), DatasourceCapability::from(spec));
    }
    DatasourceCapabilities::Restricted {
        truncated: profiles.len() < catalog.profiles.len(),
        profiles,
    }
}

impl From<&DatasourceProfileSpec> for DatasourceCapability {
    fn from(spec: &DatasourceProfileSpec) -> Self {
        let writes = &spec.write_policy;
        let mut allowed_operations = vec!["select"];
        if !writes.table_allowlist.is_empty() {
            for (allowed, operation) in [
                (writes.insert, "insert"),
                (writes.update, "update"),
                (writes.delete, "delete"),
                (writes.insert && writes.update && writes.upsert, "upsert"),
            ] {
                if allowed {
                    allowed_operations.push(operation);
                }
            }
        }
        Self {
            dialect: match spec.dialect {
                SqlDialect::Sqlite => "sqlite",
                SqlDialect::MySql => "mysql",
            },
            sensitive: spec.sensitive,
            allowed_operations,
        }
    }
}

fn policy_domains<'de, D: Deserializer<'de>>(d: D) -> Result<DomainSet, D::Error> {
    let names = Vec::<String>::deserialize(d)?;
    parse_domains(names.iter().map(String::as_str)).map_err(D::Error::custom)
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Budgets {
    pub max_steps: usize,
    pub max_request_timeout_ms: u64,
    pub run_timeout_ms: u64,
}
impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_steps: 64,
            max_request_timeout_ms: 10_000,
            run_timeout_ms: 30_000,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scheme {
    Http,
    Https,
}
impl Scheme {
    fn name(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
    fn port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpAllowRule {
    schemes: Vec<Scheme>,
    host: String,
    #[serde(default)]
    ports: Vec<u16>,
    #[serde(default)]
    pub(crate) allow_redirects: bool,
}
impl HttpAllowRule {
    fn validate(&self) -> Result<(), String> {
        if self.schemes.is_empty() {
            return Err("each HTTP allowlist rule requires at least one scheme".into());
        }
        // URL host parsing canonicalizes IPs and normalizes ASCII case. Require
        // the rule itself to be one exact host, without URL components or globs.
        let canonical = url::Host::parse(&self.host).ok().map(|h| h.to_string());
        let legal = self
            .host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
        if !legal || !canonical.is_some_and(|s| s.eq_ignore_ascii_case(&self.host)) {
            return Err(
                "each HTTP allowlist rule requires an exact ASCII hostname or IP address".into(),
            );
        }
        Ok(())
    }
    pub(crate) fn matches(&self, url: &url::Url) -> bool {
        url.host_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&self.host))
            && self.schemes.iter().any(|scheme| {
                scheme.name() == url.scheme()
                    && url.port_or_known_default().is_some_and(|port| {
                        if self.ports.is_empty() {
                            port == scheme.port()
                        } else {
                            self.ports.contains(&port)
                        }
                    })
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(default, deserialize_with = "policy_domains")]
    domains: DomainSet,
    #[serde(default)]
    http_allowlist: Vec<HttpAllowRule>,
    #[serde(default)]
    datasources: DatasourceProfiles,
    #[serde(default)]
    budgets: Budgets,
}

#[derive(Debug)]
pub struct HostSecurityPolicy {
    pub(crate) secrets: postman_flow::protocol::HttpInspector,
    pub(crate) domains: DomainSet,
    pub(crate) http_allowlist: Vec<HttpAllowRule>,
    pub(crate) sql: SqlRuntime,
    pub(crate) budgets: Budgets,
}
impl HostSecurityPolicy {
    pub fn load(path: &Path) -> Result<Self, String> {
        let source = fs::read_to_string(path).map_err(|_| "cannot read host policy file")?;
        let wire: yaml_serde::Value =
            yaml_serde::from_str(&source).map_err(|_| "invalid host policy document")?;
        let file: PolicyFile =
            yaml_serde::from_value(wire).map_err(|_| "invalid host policy fields or values")?;
        if file.budgets.max_steps == 0
            || file.budgets.max_request_timeout_ms == 0
            || file.budgets.run_timeout_ms == 0
        {
            return Err("all host resource budgets must be greater than zero".into());
        }
        for rule in &file.http_allowlist {
            rule.validate()?;
        }
        let mut secrets = postman_flow::protocol::HttpInspector::default();
        let sql = file
            .datasources
            .resolve(path.parent().unwrap_or(Path::new(".")), |private| {
                secrets.protect(private)
            })?
            .runtime();
        for profile in sql.catalog().profiles.values() {
            let p = &profile.write_policy;
            if (p.insert || p.update || p.delete || p.upsert)
                && (p.table_allowlist.is_empty()
                    || p.table_allowlist
                        .iter()
                        .any(|t| t.trim().is_empty() || t.contains('*')))
            {
                return Err(
                    "writable profiles require an explicit table_allowlist of exact names".into(),
                );
            }
        }
        Ok(Self {
            secrets,
            domains: file.domains,
            http_allowlist: file.http_allowlist,
            sql,
            budgets: file.budgets,
        })
    }
}

pub(crate) fn static_catalog(files: &[PathBuf]) -> Result<Option<Arc<SqlCompileCatalog>>, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        datasources: BTreeMap<String, DatasourceProfileSpec>,
    }
    if files.is_empty() {
        return Ok(None);
    }
    let mut catalog = SqlCompileCatalog::default();
    for path in files {
        let source =
            fs::read_to_string(path).map_err(|_| "cannot read datasource metadata file")?;
        // YAML Value rejects duplicate mapping keys before BTreeMap can overwrite them.
        let wire: yaml_serde::Value =
            yaml_serde::from_str(&source).map_err(|_| "invalid datasource metadata document")?;
        let file: File = yaml_serde::from_value(wire).map_err(|_| {
            "invalid datasource metadata (only dialect, write_policy and sensitive are allowed)"
        })?;
        for (name, profile) in file.datasources {
            if name.trim().is_empty() || catalog.profiles.insert(name, profile).is_some() {
                return Err("empty or duplicate datasource name in static catalog".into());
            }
        }
    }
    Ok(Some(Arc::new(catalog)))
}
