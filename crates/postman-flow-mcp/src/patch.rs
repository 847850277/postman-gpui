//! Revision-bound single-file edits. A preview is stateless: applying it
//! rebuilds the same candidate from a fresh, complete workspace snapshot.
use super::*;
use discovery::{include_site, public, revision, source_revision, READ_BYTES};
use postman_flow::files::{
    edit_source, FileLoader, IncludeSite, ReadBudget, SourceEdit, SourceSnapshot,
};

const STALE: &str = "stale or incomplete source graph, reread with read_flow and preview again";
const PREVIEW: &str = "preview this patch first, then supply its preview_revision with apply=true";
const MAX_OPERATIONS: usize = 16;
const MAX_PATCH_BYTES: usize = 64 * 1024;

pub(super) fn run(
    server: &FlowMcpServer,
    args: PatchFlowArguments,
) -> Result<PatchFlowOutput, String> {
    if !public(server, &args.path) || !public(server, &args.source_path) {
        return Err("select a public source_path through read_flow".into());
    }
    if args.apply != args.preview_revision.is_some() {
        return Err(PREVIEW.into());
    }
    if !(1..=MAX_OPERATIONS).contains(&args.operations.len())
        || serde_json::to_vec(&args.operations).map_or(true, |b| b.len() > MAX_PATCH_BYTES)
    {
        return Err("expected 1 to 16 operations totaling at most 64 KiB".into());
    }
    let snapshot = server
        .workspace
        .snapshot(&args.path, &mut ReadBudget::new(READ_BYTES))?;
    if snapshot.merged.is_err() || revision(&args.path, &snapshot.files) != args.revision {
        return Err(STALE.into());
    }
    let source = snapshot
        .files
        .get(&args.source_path)
        .ok_or("source_path must be the entry or a loaded fragment, select it with read_flow")?;
    if source_revision(source) != args.source_revision {
        return Err(
            "stale source_revision, reread the selected source_path and preview again".into(),
        );
    }

    server
        .workspace
        .loader
        .check_distinct_sources(&snapshot.files)?;
    let affected_uses = affected_uses(server, &snapshot.includes, &args.source_path)?;
    let (edited, changes) = edit(server, source, &args.operations)?;
    if edited == *source {
        return Err("patch would leave the source unchanged".into());
    }

    // Only files actually read by this entry exist in the candidate loader.
    // Recomposition must not introduce, remove or redirect imports.
    let mut files = snapshot.files;
    let original = files
        .insert(args.source_path.clone(), edited)
        .expect("selected a loaded source");
    let candidate = FileLoader::from_memory(files)
        .snapshot(&args.path, &mut ReadBudget::new(READ_BYTES))
        .map_err(|_| "cannot load patched entry within the workspace limits")?;
    if !snapshot
        .includes
        .iter()
        .map(import)
        .eq(candidate.includes.iter().map(import))
    {
        return Err("patch would change includes or prefixes, edit a concrete source field".into());
    }
    validate(server, &candidate)?;
    let preview_revision = revision(&args.path, &candidate.files);
    let proposed = &candidate.files[&args.source_path];
    let (revision, source_revision) = if args.apply {
        if args.preview_revision.as_ref() != Some(&preview_revision) {
            return Err(PREVIEW.into());
        }
        server.workspace.replace(&args.source_path, proposed, || {
            server
                .workspace
                .loader
                .check_distinct_sources(&candidate.files)?;
            // All imports are unchanged in the candidate. Compare their exact
            // bytes, then check the destination last, immediately before rename.
            // Do not expand or compile the graph inside the publication lock.
            for (path, expected) in &candidate.files {
                if path != &args.source_path
                    && server.workspace.loader.read(path).as_ref() != Ok(expected)
                {
                    return Err(STALE.into());
                }
            }
            if server.workspace.loader.read(&args.source_path).as_ref() != Ok(&original) {
                return Err(STALE.into());
            }
            Ok(())
        })?;
        (preview_revision.clone(), source_revision(proposed))
    } else {
        (args.revision, args.source_revision)
    };
    Ok(PatchFlowOutput {
        applied: args.apply,
        path: args.path,
        source_path: args.source_path,
        revision,
        source_revision,
        preview_revision,
        changes,
        affected_uses,
    })
}

// Inserting a step may shift a later include's index, but never its identity.
fn import(site: &IncludeSite) -> (Option<usize>, &str, &str, Option<&str>) {
    (site.parent, &site.file, &site.path, site.prefix.as_deref())
}

fn affected_uses(
    server: &FlowMcpServer,
    sites: &[IncludeSite],
    target: &str,
) -> Result<Vec<PatchUse>, String> {
    let visible = |site: &IncludeSite| {
        include_site(server, site).ok_or("cannot preview a protected include site")
    };
    let mut uses = Vec::new();
    for site in sites.iter().filter(|s| s.path == target) {
        let mut ancestors = Vec::new();
        let mut parent = site.parent;
        while let Some(index) = parent {
            let outer = &sites[index];
            ancestors.push(visible(outer)?);
            parent = outer.parent;
        }
        ancestors.reverse();
        uses.push(PatchUse {
            site: visible(site)?,
            ancestors,
        });
    }
    Ok(uses)
}

fn edit(
    server: &FlowMcpServer,
    source: &str,
    ops: &[PatchOperation],
) -> Result<(String, Vec<PatchChange>), String> {
    let mut edited = source.to_owned();
    let mut changes = vec![];
    let mut work = READ_BYTES;
    for (index, operation) in ops.iter().enumerate() {
        work = work
            .checked_sub(edited.len())
            .ok_or("patch exceeds 8 MiB of input, split the operations")?;
        let (op, field, change) = match operation {
            PatchOperation::Replace { field, value } => {
                ("replace", field, SourceEdit::Replace(value))
            }
            PatchOperation::InsertStep { field, step } => {
                ("insert_step", field, SourceEdit::InsertStep(step))
            }
            PatchOperation::RemoveStep { field } => ("remove_step", field, SourceEdit::RemoveStep),
        };
        if !public(server, field) || multi::safe_field_path(field) != *field || field == "$" {
            return Err(format!(
                "operation {} needs a public source field from read_flow",
                index + 1
            ));
        }
        edited = edit_source(&edited, field, change)
            .map_err(|e| format!("operation {} failed: {e}", index + 1))?;
        changes.push(PatchChange {
            op,
            field: field.clone(),
        });
    }
    Ok((edited, changes))
}

fn validate(server: &FlowMcpServer, candidate: &SourceSnapshot) -> Result<(), String> {
    let merged = candidate
        .merged
        .as_ref()
        .map_err(|problem| diagnostic(server, problem.diagnostics()))?;
    let tree = multi::read_document_tree(&merged.yaml)
        .map_err(|problem| diagnostic(server, merged.diagnostics(&problem)))?;
    if !analysis::budget::fits(&tree) {
        return Err("patched flow exceeds the analysis budget, simplify the patch".into());
    }
    multi::parse_document(&merged.yaml)
        .and_then(|doc| doc.compile(&server.options))
        .map(|_| ())
        .map_err(|problem| diagnostic(server, merged.diagnostics(&problem)))
}

fn diagnostic(server: &FlowMcpServer, mut errors: Vec<FlowDiagnostic>) -> String {
    errors.truncate(8);
    discovery::sanitize_diagnostics(server, &mut errors);
    for error in &mut errors {
        error.location.step_id = None;
    }
    format!(
        "patch does not validate, correct the indicated source fields and preview again: {}",
        serde_json::to_string(&errors).expect("serializable diagnostics")
    )
}
