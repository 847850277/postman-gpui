//! Read-only workspace discovery. Never serialize syntax trees or compiler
//! messages as metadata. The only source-bearing fields are opt-in YAML.
use super::*;
use multi::FlowDiagnosticLocation;
use postman_flow::files::{relative_path, ReadBudget, SourceSnapshot};
use sha2::{Digest, Sha256};

pub(super) const READ_BYTES: usize = 8 * 1024 * 1024;
const MAX_CANDIDATES: usize = 256;
const MAX_LOCATIONS: usize = 128;
const MAX_DIAGNOSTICS: usize = 32;

fn protected(server: &FlowMcpServer, label: &str) -> bool {
    label.contains("://") || server.protected_text(label)
}

pub(super) fn public(server: &FlowMcpServer, label: &str) -> bool {
    label.len() <= workspace::MAX_PATH
        && !label.chars().any(char::is_control)
        && !protected(server, label)
}

impl FlowMcpServer {
    pub(super) fn protected_text(&self, text: &str) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|p| p.secrets.contains_protected_text(text))
    }
}

pub(super) fn list(
    server: &FlowMcpServer,
    args: ListFlowsArguments,
) -> Result<ListFlowsOutput, String> {
    let limit = args.limit.unwrap_or(25);
    if !(1..=100).contains(&limit) {
        return Err("limit must be between 1 and 100".into());
    }
    let query = args.query.unwrap_or_default();
    if query.len() > workspace::MAX_PATH {
        return Err("query is too long".into());
    }
    let query = query.to_lowercase();
    let scan = server.workspace.scan(args.directory.as_deref())?;
    let mut out = ListFlowsOutput {
        flows: vec![],
        next_offset: None,
        truncated: scan.truncated || scan.inaccessible != 0,
        inaccessible: scan.inaccessible,
    };
    let mut budget = ReadBudget::new(READ_BYTES);
    // The offset counts sorted candidates, including non-matches. This lets a
    // sparse name query resume without opening all preceding files again.
    for (index, path) in scan.paths.into_iter().enumerate().skip(args.offset) {
        if out.flows.len() == limit
            || index - args.offset >= MAX_CANDIDATES
            || budget.remaining() == 0
            || budget.exceeded()
        {
            out.next_offset = Some(index);
            out.truncated |= out.flows.len() != limit;
            break;
        }
        if !public(server, &path) {
            out.truncated = true;
            continue;
        }
        let path_matches = query.is_empty() || path.to_lowercase().contains(&query);
        let before = budget.remaining();
        let info = match server.workspace.snapshot(&path, &mut budget) {
            // A partial graph at a page boundary may fit on a fresh page.
            // Retry only if earlier candidates consumed part of the budget.
            Ok(_) if before < READ_BYTES && budget.exceeded() => {
                out.truncated = true;
                out.next_offset = Some(index);
                break;
            }
            Ok(snapshot) => {
                let entry = inspect(server, &path, &snapshot, &budget);
                out.truncated |= entry.info.valid.is_none() || entry.name_omitted();
                if !path_matches && !entry.matches_name(server, &query) {
                    continue;
                }
                entry.info
            }
            Err(_) if budget.exceeded() => {
                out.truncated = true;
                out.next_offset = Some(index);
                break;
            }
            Err(_) => {
                out.inaccessible += 1;
                if !path_matches {
                    continue;
                }
                WorkspaceFlow {
                    path,
                    schema_version: None,
                    domains: vec![],
                    flow_name: None,
                    valid: None,
                    error_code: Some("SourceUnavailable".into()),
                }
            }
        };
        out.flows.push(info);
    }
    Ok(out)
}

struct Inspection {
    info: WorkspaceFlow,
    tree: Value,
    validation: ValidateFlowOutput,
}

impl Inspection {
    fn name_omitted(&self) -> bool {
        self.info.flow_name.is_none() && self.tree["flow"]["name"].is_string()
    }

    fn matches_name(&self, server: &FlowMcpServer, query: &str) -> bool {
        // Long or multiline names can match without being displayed. Check
        // the entire name for protected text before testing any substring.
        self.tree["flow"]["name"].as_str().is_some_and(|name| {
            !protected(server, name)
                && !name
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                && name.to_lowercase().contains(query)
        })
    }
}

fn inspect(
    server: &FlowMcpServer,
    path: &str,
    snapshot: &SourceSnapshot,
    budget: &ReadBudget,
) -> Inspection {
    let entry = &snapshot.files[path];
    let text = snapshot.merged.as_ref().map_or(entry, |m| &m.yaml);
    // Even a schema error can leave a useful name, version and domain set.
    let tree = multi::read_document_tree(text).unwrap_or_default();
    let limited = budget.exceeded() || !analysis::budget::fits(&tree);
    let validation = if limited {
        ValidateFlowOutput {
            valid: false,
            schema_version: tree["schema_version"].as_u64(),
            summary: None,
            canonical_yaml: None,
            diagnostics: vec![FlowDiagnostic {
                code: "AnalysisLimit".into(),
                location: FlowDiagnosticLocation {
                    file: Some(path.into()),
                    field: "$".into(),
                    ..Default::default()
                },
                message: "Workspace analysis budget exhausted".into(),
                hint: "Reduce the source graph or simplify repeated templates.".into(),
            }],
        }
    } else {
        server.validate_merged(entry, &snapshot.merged)
    };
    let mut domains = DomainSet {
        http: validation.schema_version == Some(1) || tree.get("apis").is_some(),
        sql: tree.get("datasources").is_some(),
    };
    visit_steps(
        &tree["flow"]["steps"],
        "flow.steps",
        &mut |step, _| match step["kind"].as_str() {
            Some("http" | "api") => domains.http = true,
            Some("sql" | "sql_transaction") => domains.sql = true,
            _ => (),
        },
    );
    let info = WorkspaceFlow {
        path: path.into(),
        flow_name: tree["flow"]["name"]
            .as_str()
            .filter(|n| public(server, n))
            .map(str::to_owned),
        schema_version: validation.schema_version,
        domains: policy::names(domains),
        valid: (!limited).then_some(validation.valid),
        error_code: validation.diagnostics.first().map(|d| d.code.clone()),
    };
    Inspection {
        info,
        tree,
        validation,
    }
}

fn visit_steps(steps: &Value, field: &str, visit: &mut impl FnMut(&Value, &str)) {
    if let Some(steps) = steps.as_array() {
        for (index, step) in steps.iter().enumerate() {
            let path = format!("{field}[{index}]");
            visit(step, &path);
            if let Some(children) = step.get("steps") {
                visit_steps(children, &format!("{path}.steps"), visit);
            }
        }
    }
}

// Frame each path and byte sequence separately. The ordered set of original
// sources changes even on comment-only edits to a shared fragment.
pub(super) fn revision(path: &str, files: &BTreeMap<String, String>) -> String {
    let mut hash = Sha256::new();
    for part in
        std::iter::once(path).chain(files.iter().flat_map(|(p, s)| [p.as_str(), s.as_str()]))
    {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("sha256:{:x}", hash.finalize())
}

pub(super) fn source_revision(source: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(source.as_bytes()))
}

pub(super) fn include_site(
    server: &FlowMcpServer,
    site: &postman_flow::files::IncludeSite,
) -> Option<FlowInclude> {
    if server.workspace.loader.is_excluded(&site.path)
        || !public(server, &site.file)
        || !public(server, &site.path)
        || site.prefix.as_deref().is_some_and(|p| !public(server, p))
    {
        return None;
    }
    Some(FlowInclude {
        path: site.path.clone(),
        prefix: site.prefix.clone(),
        location: FlowDiagnosticLocation {
            file: Some(site.file.to_string()),
            field: multi::safe_field_path(&site.field),
            ..Default::default()
        },
    })
}

pub(super) fn read(
    server: &FlowMcpServer,
    args: ReadFlowArguments,
) -> Result<ReadFlowOutput, String> {
    if args.include_source && !server.allow_source_read {
        return Err(
            "source access is disabled by the host. Omit include_source for metadata.".into(),
        );
    }
    if !public(server, &args.path) {
        return Err("entry path is unavailable".into());
    }
    let mut budget = ReadBudget::new(READ_BYTES);
    let snapshot = server.workspace.snapshot(&args.path, &mut budget)?;
    let source_path = match args.fragment {
        Some(fragment)
            if fragment != args.path
                && public(server, &fragment)
                && relative_path(&fragment).is_ok()
                && snapshot.files.contains_key(&fragment) =>
        {
            fragment
        }
        Some(_) => return Err("fragment must be a loaded include of the specified entry".into()),
        None => args.path.clone(),
    };
    let inspection = inspect(server, &args.path, &snapshot, &budget);
    // The loader stops at the first import error. A digest over the visited
    // prefix cannot identify later siblings for a revision-bound edit.
    let revision = snapshot
        .merged
        .is_ok()
        .then(|| revision(&args.path, &snapshot.files));
    let mut truncated = revision.is_none() || inspection.name_omitted();
    let Inspection {
        info,
        tree,
        mut validation,
    } = inspection;
    let source = &snapshot.files[&source_path];
    if args.include_source
        && (server.protected_text(source)
            || validation
                .canonical_yaml
                .as_deref()
                .is_some_and(|yaml| server.protected_text(yaml)))
    {
        return Err("source contains protected host data".into());
    }
    truncated |= info.valid.is_none() || validation.diagnostics.len() > MAX_DIAGNOSTICS;
    validation.diagnostics.truncate(MAX_DIAGNOSTICS);
    sanitize_diagnostics(server, &mut validation.diagnostics);
    let mut includes = vec![];
    for site in &snapshot.includes {
        if let Some(info) = include_site(server, site) {
            includes.push(info);
        } else {
            truncated = true;
        }
    }
    let mut locations = vec![];
    if let Ok(merged) = &snapshot.merged {
        visit_steps(&tree["flow"]["steps"], "flow.steps", &mut |step, field| {
            let Some((file, original)) = merged.field_origin(field) else {
                return;
            };
            if locations.len() == MAX_LOCATIONS
                || !public(server, file)
                || field.len() > workspace::MAX_PATH
            {
                truncated = true;
                return;
            }
            let id = step["id"].as_str();
            let step_id = id.filter(|id| public(server, id)).map(str::to_owned);
            truncated |= id.is_some() && step_id.is_none();
            locations.push(Site {
                field: field.into(),
                step_id,
                file: Some(file.into()),
                source_field: Some(multi::safe_field_path(original)),
            });
        });
    }
    Ok(ReadFlowOutput {
        info,
        includes,
        locations,
        truncated,
        diagnostics: validation.diagnostics,
        revision,
        source_revision: source_revision(source),
        source_path,
        source_yaml: args.include_source.then(|| source.clone()),
        merged_yaml: validation.canonical_yaml.filter(|_| args.include_source),
    })
}

// Only return categorical errors and source coordinates. Parser and compiler
// messages can contain quoted data or the text of an include chain.
pub(super) fn sanitize_diagnostics(server: &FlowMcpServer, diagnostics: &mut [FlowDiagnostic]) {
    for d in diagnostics {
        let loc = &mut d.location;
        loc.file.take_if(|file| !public(server, file));
        loc.api_id = None;
        loc.step_id.take_if(|id| !public(server, id));
        loc.field = multi::safe_field_path(&loc.field);
        if !public(server, &loc.field) {
            loc.field = "$".into();
        }
        if d.code != "AnalysisLimit" {
            d.message = "Flow source is invalid".into();
            d.hint = if d.code.starts_with("Include") {
                "Check the include path, prefix and source file under the workspace root."
            } else {
                "Check this source location against the Flow schema and host capabilities."
            }
            .into();
        }
    }
}
