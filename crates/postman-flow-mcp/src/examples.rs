//! Built-in examples are resolved without consulting the host's workspace.
mod catalog;

use super::*;
use multi::StepKind;
use postman_flow::files::FileLoader;
use std::sync::OnceLock;

struct Definition {
    id: &'static str,
    description: &'static str,
    features: &'static [&'static str],
    setup: &'static [&'static str],
    // The only mapping between topics and example IDs, used in both directions.
    topics: &'static [&'static str],
    source: Source,
}

enum Source {
    Yaml(&'static str),
    Split {
        entry: &'static str,
        files: &'static [(&'static str, &'static str)],
    },
}

impl Source {
    fn parse(&self) -> Result<Document, String> {
        match self {
            Self::Yaml(yaml) => multi::parse_document(yaml).map_err(|p| details(&p)),
            Self::Split { entry, files } => {
                if files.len() > 5
                    || files.iter().map(|(_, text)| text.len()).sum::<usize>() > 64 * 1024
                {
                    return Err("bundled example exceeds 5 files or 64 KiB".into());
                }
                let loader = FileLoader::from_memory(
                    files
                        .iter()
                        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
                        .collect(),
                );
                let merged = loader.load(entry).map_err(|p| details(&p))?;
                multi::parse_document(&merged.yaml).map_err(|p| details(&p))
            }
        }
    }
}

struct Entry {
    info: ExampleInfo,
    domains: DomainSet,
    document: Value,
    source: &'static Source,
    original: bool,
}

impl Entry {
    fn matches(&self, query: &str) -> bool {
        let info = &self.info;
        [info.id, info.description, &info.flow_name]
            .into_iter()
            .chain(info.features.iter().copied())
            .chain(info.topics.iter().copied())
            .chain(info.domains.iter().map(String::as_str))
            .chain(info.required_profiles.iter().map(String::as_str))
            .any(|s| s.to_ascii_lowercase().contains(query))
    }

    fn fetch(&self) -> GetExampleOutput {
        let (entry_path, files) = match self.source {
            Source::Yaml(_) => (None, BTreeMap::new()),
            Source::Split { entry, files } => (Some(*entry), files.iter().copied().collect()),
        };
        GetExampleOutput {
            info: self.info.clone(),
            document: self.document.clone(),
            entry_path,
            files,
        }
    }
}

// The host's compile options are immutable. Share the result across lookups
// and server clones, never between hosts with different policies.
#[derive(Default)]
pub(super) struct Catalog {
    entries: OnceLock<Result<Vec<Entry>, String>>,
}

impl Definition {
    // Omit examples that the current host cannot compile. Broken embedded
    // sources, on the other hand, are authoring errors in this crate.
    fn compile(
        &'static self,
        server: &FlowMcpServer,
        original: bool,
    ) -> Result<Option<Entry>, String> {
        let doc = self.source.parse()?;
        let summary = doc.summary();
        let yaml = multi::write_document_yaml(&doc).map_err(|p| details(&p))?;
        // Compilation checks nested steps, domain gates and the full catalog,
        // including profile dialects, sensitivity and write restrictions.
        let Ok(plan) = doc.compile(&server.options) else {
            return Ok(None);
        };
        let document: Value = yaml_serde::from_str(&yaml).map_err(|_| "invalid bundled example")?;
        let required_profiles: Vec<_> = document
            .get("datasources")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|map| map.keys().cloned())
            .collect();
        let domains = DomainSet {
            http: summary.schema_version == 1
                || document.get("apis").is_some()
                || plan.steps().values().any(|s| s.kind == StepKind::Http),
            sql: document.get("datasources").is_some(),
        };
        let required_inputs: Vec<_> = summary
            .inputs
            .into_iter()
            .filter(|i| i.required)
            .map(|i| i.name)
            .collect();
        let run_requirements = self.run_requirements(
            server.policy.is_some(),
            domains,
            !required_inputs.is_empty(),
        );
        Ok(Some(Entry {
            original,
            domains,
            source: &self.source,
            document,
            info: ExampleInfo {
                id: self.id,
                description: self.description,
                flow_name: summary.name,
                schema_version: summary.schema_version,
                domains: policy::names(domains),
                features: self.features,
                topics: self.topics,
                required_profiles,
                required_inputs,
                run_requirements,
            },
        }))
    }

    fn run_requirements(
        &self,
        execution_enabled: bool,
        domains: DomainSet,
        needs_inputs: bool,
    ) -> Vec<&'static str> {
        let mut run_requirements = Vec::new();
        if !execution_enabled {
            run_requirements.push("enable_execution");
            if domains.sql {
                run_requirements.push("configure_profiles");
            }
        }
        if domains.http {
            if !cfg!(feature = "http-client") {
                run_requirements.push("http_client");
            }
            run_requirements.push("allowlisted_target");
        }
        run_requirements.extend_from_slice(self.setup);
        if needs_inputs {
            run_requirements.push("supply_inputs");
        }
        run_requirements
    }
}

fn build(server: &FlowMcpServer) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (original, definitions) in [(true, catalog::ORIGINAL), (false, catalog::ADDITIONAL)] {
        for def in definitions {
            if let Some(entry) = def.compile(server, original)? {
                entries.push(entry);
            }
        }
    }
    Ok(entries)
}

fn eligible(
    server: &FlowMcpServer,
    version: Option<u64>,
    domains: DomainSet,
) -> Result<impl Iterator<Item = &Entry>, String> {
    let entries = server
        .examples
        .entries
        .get_or_init(|| build(server))
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(entries.iter().filter(move |e| {
        version.is_none_or(|v| v == e.info.schema_version) && domains.contains(e.domains)
    }))
}

pub(super) fn for_topic(
    server: &FlowMcpServer,
    version: u64,
    domains: DomainSet,
    key: &str,
) -> Result<Vec<&'static str>, String> {
    Ok(eligible(server, Some(version), domains)?
        .filter(|e| e.info.topics.contains(&key))
        .map(|e| e.info.id)
        .collect())
}

pub(super) fn legacy(server: &FlowMcpServer) -> Result<ExamplesOutput, String> {
    let examples = eligible(server, None, server.options.domains)?
        .filter(|e| e.original)
        .map(|e| FlowExample {
            name: e.info.id.into(),
            description: e.info.description.into(),
            flow_name: e.info.flow_name.clone(),
            document: e.document.clone(),
        })
        .collect();
    Ok(ExamplesOutput { examples })
}

pub(super) fn list(
    server: &FlowMcpServer,
    args: ListExamplesArguments,
) -> Result<ExamplesOutput<ListedExample>, String> {
    let examples = if !args.index
        && args.query.is_none()
        && args.scope.schema_version.is_none()
        && args.scope.domains.is_none()
    {
        legacy(server)?
            .examples
            .into_iter()
            .map(ListedExample::Full)
            .collect()
    } else {
        let domains = server.selected_domains(&args.scope)?;
        let query = args
            .query
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        eligible(server, args.scope.schema_version, domains)?
            .filter(|e| query.is_empty() || e.matches(&query))
            .map(|e| ListedExample::Index(e.info.clone()))
            .collect()
    };
    Ok(ExamplesOutput { examples })
}

pub(super) fn get(
    server: &FlowMcpServer,
    args: GetExampleArguments,
) -> Result<GetExampleOutput, String> {
    let domains = server.selected_domains(&args.scope)?;
    let mut alternatives = Vec::new();
    for example in eligible(server, args.scope.schema_version, domains)? {
        if example.info.id == args.id {
            return Ok(example.fetch());
        }
        alternatives.push(example.info.id);
    }
    if alternatives.is_empty() {
        return Err("No examples match this scope and host limits. Check get_capabilities or use get_dsl_help for syntax examples.".into());
    }
    Err(format!(
        "Unknown or unavailable example ID. Available IDs: {}",
        alternatives.join(", ")
    ))
}
