use postman_flow::{
    files::{FileLoader, MergedDocument},
    multi::{self, CompileOptions, FlowDiagnostic},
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
        let (name, body) = record.split_once('\n')?;
        let body = if records.peek().is_some() {
            body.strip_suffix('\r').unwrap_or(body)
        } else {
            body
        };
        if files.len() == MAX_FILES || files.insert(header(name)?.into(), body.into()).is_some() {
            return None;
        }
    }
    Some((entry, files))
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
        assert!(!diagnostics.is_empty());
        for d in &diagnostics {
            let file = d.location.file.as_ref().expect("missing source file");
            assert!(names.contains(file), "diagnostic outside the virtual graph");
        }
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
