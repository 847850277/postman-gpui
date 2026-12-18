use postman_flow::{
    files::{FileLoader, MergedDocument},
    multi::{self, CompileOptions, FlowDiagnostic, FlowProblem},
};
use std::collections::{BTreeMap, BTreeSet};

const DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
// Leave space for framing and an over-limit individual source.
const INPUT_BYTES: usize = DOCUMENT_BYTES + 64 * 1024;
const MAX_FILES: usize = 64;
const HEADER: &str = "\n--- file ";
type Files = BTreeMap<String, String>;

fn header(line: &str) -> Option<&str> {
    let name = line.strip_suffix('\r').unwrap_or(line);
    (name.len() <= 512 && !name.chars().any(char::is_control)).then_some(name)
}

// Headers are corpus framing only. Pass paths verbatim to FileLoader, including
// invalid paths. A plain document is also a useful single-file graph.
fn split(data: &[u8]) -> Option<(&str, Files)> {
    let source = super::text(data, INPUT_BYTES)?;
    let Some((entry, records)) = source.split_once(HEADER) else {
        return Some((
            "entry.yml",
            Files::from([("entry.yml".into(), source.into())]),
        ));
    };
    let entry = header(entry)?;
    let mut files = Files::new();
    let mut records = records.split(HEADER).peekable();
    while let Some(record) = records.next() {
        // For adjacent headers the separator consumes the first header's
        // newline. A final header still needs a terminating newline.
        let (name, body) = match (record.split_once('\n'), records.peek()) {
            (Some((name, body)), Some(_)) => (name, body.strip_suffix('\r').unwrap_or(body)),
            (Some(pair), None) => pair,
            (None, Some(_)) => (record, ""),
            (None, None) => return None,
        };
        if files.len() == MAX_FILES || files.insert(header(name)?.into(), body.into()).is_some() {
            return None;
        }
    }
    Some((entry, files))
}

fn check_diagnostics(
    names: &BTreeSet<String>,
    merged: &MergedDocument,
    problem: &FlowProblem,
    diagnostics: &[FlowDiagnostic],
) {
    // V1 compiler paths can contain quoted keys. Resolve those against the
    // flat document to get normalized paths without fragment remapping.
    let raw = if matches!(problem, FlowProblem::LegacyCompile(_)) {
        FileLoader::from_memory(Files::new())
            .merge(&merged.yaml, "flat.yml")
            .expect("parsed v1 document must stand alone")
            .diagnostics(problem)
    } else {
        problem.diagnostics()
    };
    assert!(!diagnostics.is_empty());
    assert_eq!(diagnostics.len(), raw.len());
    for (d, original) in diagnostics.iter().zip(raw) {
        let file = d.location.file.as_ref().expect("missing source file");
        assert!(names.contains(file), "diagnostic outside the virtual graph");
        // Walk up from the parser/compiler path, never from the reported
        // source path. Synthetic suffixes such as .parts[0] must survive.
        let field = original.location.field.as_str();
        let mut path = field;
        let (owner, expected) = loop {
            if let Some((owner, source)) = merged.field_origin(path) {
                break (owner, format!("{source}{}", &field[path.len()..]));
            }
            let Some((end, _)) = path
                .rmatch_indices(['.', '['])
                .find(|(i, _)| !path[..*i].ends_with('\\'))
            else {
                // A missing top-level field belongs to the entry document.
                let (entry, _) = merged.field_origin("$").expect("missing root origin");
                break (entry, field.to_owned());
            };
            path = &path[..end];
        };
        assert_eq!(file, owner, "wrong diagnostic file");
        assert_eq!(d.location.field, expected, "wrong diagnostic field");
    }
}

fn compose(entry: &str, files: Files) -> Result<MergedDocument, Vec<FlowDiagnostic>> {
    let names: BTreeSet<_> = files.keys().cloned().collect();
    let merged = FileLoader::from_memory(files)
        .load(entry)
        .map_err(|problem| problem.diagnostics())?;
    assert!(merged.yaml.len() <= DOCUMENT_BYTES);

    let (version, parsed) = multi::parse_versioned_document(&merged.yaml);
    let result = parsed.and_then(|doc| {
        assert_eq!(version, Some(doc.schema_version()));
        doc.compile(&CompileOptions::default())
    });
    if let Err(problem) = result {
        let diagnostics = merged.diagnostics(&problem);
        check_diagnostics(&names, &merged, &problem, &diagnostics);
        return Err(diagnostics);
    }

    // A compiled document must stand alone, even with no fragments available.
    let flat = FileLoader::from_memory(Files::new())
        .merge(&merged.yaml, entry)
        .expect("composed document still needs an include");
    assert!(flat.yaml == merged.yaml);
    Ok(merged)
}

pub fn file_includes(data: &[u8]) {
    if let Some((entry, files)) = split(data) {
        let _ = compose(entry, files);
    }
}

#[cfg(test)]
mod tests;
