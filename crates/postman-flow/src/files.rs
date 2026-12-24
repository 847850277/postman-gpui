//! Static file composition only. The result is ordinary v1/v2 YAML consumed by
//! the existing parser/compiler; execution never knows about imports.
mod edit;
mod merge;
mod prefix;
mod reader;

use crate::multi::{
    self, diagnostic::safe_path, FlowDiagnostic, FlowDiagnosticLocation, FlowProblem,
};
use common_flow::field_path;
pub use edit::{edit_source, SourceEdit};
pub use reader::{relative as relative_path, FileLoader, ReadBudget};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

const LIMIT: usize = multi::yaml::LIMIT;
// A long map key is repeated in every descendant's source and expanded path.
// Bound each index independently of the serialized document size.
const PATH_BUDGET: usize = 16 * 1024 * 1024;

/// One occurrence in the original source, in depth-first expansion order.
/// The same file may have several uses with different prefixes.
pub struct IncludeSite {
    /// Index of the containing include occurrence, or None for an entry import.
    pub parent: Option<usize>,
    pub file: Arc<str>,
    pub field: String,
    pub path: String,
    pub prefix: Option<String>,
}

/// The exact bytes seen by a single expansion, including any malformed
/// fragment read before an error. Source text is deliberately not serializable.
pub struct SourceSnapshot {
    pub files: BTreeMap<String, String>,
    pub includes: Vec<IncludeSite>,
    pub merged: Result<MergedDocument, FlowProblem>,
}

struct Trace<'a> {
    files: BTreeMap<String, String>,
    includes: Vec<IncludeSite>,
    budget: &'a mut ReadBudget,
}

/// Expanded source plus a small, source-only diagnostic map (never runtime values).
pub struct MergedDocument {
    pub yaml: String,
    origins: BTreeMap<String, Origin>,
    expanded: bool,
}

impl MergedDocument {
    pub fn has_includes(&self) -> bool {
        self.expanded
    }

    /// Return the original file and field for an exact path in the merged YAML.
    /// Escape punctuation inside map keys, e.g. `editor.nodes.a\.b.x`.
    /// Compiler-only subfields and data inside literal payloads have no entry.
    pub fn field_origin(&self, field: &str) -> Option<(&str, &str)> {
        let origin = self.origins.get(field)?;
        Some((&origin.file, &origin.field))
    }

    /// Attribute existing parser/compiler diagnostics to their original file and field.
    pub fn diagnostics(&self, problem: &FlowProblem) -> Vec<FlowDiagnostic> {
        let diagnostics = problem.diagnostics();
        diagnostics
            .into_iter()
            .map(|mut d| {
                let field = &d.location.field;
                if let Some((len, origin)) = lookup_origin(field, |path| self.origins.get(path)) {
                    d.location.file = Some(origin.file.to_string());
                    d.location.field = format!("{}{}", safe_path(&origin.field), &field[len..]);
                } else {
                    d.location.file = Some(self.origins["$"].file.to_string());
                }
                if self.expanded {
                    // Serialized merged YAML line numbers do not describe the source file.
                    d.location.line = None;
                    d.location.column = None;
                }
                d
            })
            .collect()
    }

    pub fn describe(&self, problem: &FlowProblem) -> String {
        self.diagnostics(problem)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// Compiler-only suffixes such as .parts[0] may not exist in the YAML.
// Probe the exact path and its parents, independent of the origin map's size.
fn lookup_origin<'a>(
    field: &str,
    mut get: impl FnMut(&str) -> Option<&'a Origin>,
) -> Option<(usize, &'a Origin)> {
    let parents = field
        .rmatch_indices(['.', '['])
        .map(|(i, _)| &field[..i])
        .filter(|parent| !parent.ends_with('\\'));
    std::iter::once(field)
        .chain(parents)
        .find_map(|path| get(path).map(|origin| (path.len(), origin)))
}

#[derive(Clone)]
struct Origin {
    file: Arc<str>,
    field: String,
}
impl Origin {
    fn child(&self, key: &str) -> Self {
        let field = if self.field == "$" {
            key.to_owned()
        } else if key.starts_with('[') {
            format!("{}{key}", self.field)
        } else {
            format!("{}.{key}", self.field)
        };
        Self {
            file: self.file.clone(),
            field,
        }
    }
    fn error(&self, code: &str, message: impl Into<String>) -> FlowProblem {
        FlowDiagnostic {
            code: code.into(),
            location: FlowDiagnosticLocation {
                file: Some(self.file.to_string()),
                field: safe_path(&self.field),
                ..Default::default()
            },
            message: message.into(),
            hint: "Check the source file and include chain.".into(),
        }
        .into()
    }
}

#[derive(Clone, Serialize)]
#[serde(transparent)]
struct Node {
    value: Data,
    #[serde(skip)]
    origin: Origin,
}
#[derive(Clone, Serialize)]
#[serde(untagged)]
enum Data {
    Scalar(Value),
    Array(Vec<Node>),
    Object(BTreeMap<String, Node>),
}
impl Node {
    fn charge(path: &str, origin: &Origin, remaining: &mut usize) -> Result<(), FlowProblem> {
        *remaining = remaining.checked_sub(path.len()).ok_or_else(|| {
            origin.error(
                "DocumentTooLarge",
                "Source paths exceed the indexing budget",
            )
        })?;
        Ok(())
    }

    fn build(value: Value, origin: Origin, remaining: &mut usize) -> Result<Self, FlowProblem> {
        Self::index(value, origin, remaining, false)
    }

    fn index(
        value: Value,
        origin: Origin,
        remaining: &mut usize,
        named_keys: bool,
    ) -> Result<Self, FlowProblem> {
        Self::charge(&origin.field, &origin, remaining)?;
        let value = match value {
            Value::Array(items) => Data::Array(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| Self::build(v, origin.child(&format!("[{i}]")), remaining))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(fields) => {
                // Data within a literal or input default cannot contain DSL
                // references. Index its root once, even for very wide arrays.
                // A user-defined key called "literal" is not an operator.
                let single = fields.len() == 1 && !named_keys;
                let input = origin.field.starts_with("flow.inputs[") && origin.field.ends_with(']');
                Data::Object(
                    fields
                        .into_iter()
                        .map(|(k, v)| {
                            let at = origin.child(&field_path::key(&k));
                            let node = if (input && k == "default")
                                || (single && matches!(k.as_str(), "literal" | "typed"))
                            {
                                Self::charge(&at.field, &at, remaining)?;
                                Node {
                                    value: Data::Scalar(v),
                                    origin: at,
                                }
                            } else {
                                let names = !named_keys
                                    && matches!(
                                        k.as_str(),
                                        "object"
                                            | "params"
                                            | "bindings"
                                            | "apis"
                                            | "datasources"
                                            | "nodes"
                                            | "exports"
                                            | "column_types"
                                    );
                                Self::index(v, at, remaining, names)?
                            };
                            Ok((k, node))
                        })
                        .collect::<Result<_, FlowProblem>>()?,
                )
            }
            scalar => Data::Scalar(scalar),
        };
        Ok(Self { value, origin })
    }
    fn object(&mut self) -> Result<&mut BTreeMap<String, Node>, FlowProblem> {
        match &mut self.value {
            Data::Object(fields) => Ok(fields),
            _ => Err(self.origin.error("IncludeShape", "Expected a mapping")),
        }
    }
    fn array(&mut self) -> Result<&mut Vec<Node>, FlowProblem> {
        match &mut self.value {
            Data::Array(items) => Ok(items),
            _ => Err(self.origin.error("IncludeShape", "Expected a sequence")),
        }
    }
    fn text(&self) -> Option<&str> {
        match &self.value {
            Data::Scalar(Value::String(s)) => Some(s),
            _ => None,
        }
    }
    fn get(&self, key: &str) -> Option<&Self> {
        match &self.value {
            Data::Object(fields) => fields.get(key),
            _ => None,
        }
    }
    fn take(&mut self, key: &str) -> Result<Option<Self>, FlowProblem> {
        Ok(self.object()?.remove(key))
    }
    fn empty(&self, array: bool) -> Self {
        Self {
            origin: self.origin.clone(),
            value: if array {
                Data::Array(vec![])
            } else {
                Data::Object(BTreeMap::new())
            },
        }
    }
    fn same(&self, other: &Self) -> bool {
        // Equality ignores source location and mapping key order, but not sequence order.
        match (&self.value, &other.value) {
            (Data::Scalar(a), Data::Scalar(b)) => a == b,
            (Data::Array(a), Data::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b))
            }
            (Data::Object(a), Data::Object(b)) => {
                a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| a.same(b)))
            }
            _ => false,
        }
    }
    fn origins(
        &self,
        field: &str,
        out: &mut BTreeMap<String, Origin>,
        remaining: &mut usize,
    ) -> Result<(), FlowProblem> {
        Self::charge(field, &self.origin, remaining)?;
        out.insert(field.into(), self.origin.clone());
        match &self.value {
            Data::Object(fields) => {
                for (key, node) in fields {
                    let key = field_path::key(key);
                    node.origins(
                        &if field == "$" {
                            key.into_owned()
                        } else {
                            format!("{field}.{key}")
                        },
                        out,
                        remaining,
                    )?;
                }
            }
            Data::Array(items) => {
                for (i, node) in items.iter().enumerate() {
                    node.origins(&format!("{field}[{i}]"), out, remaining)?;
                }
            }
            Data::Scalar(_) => (),
        }
        Ok(())
    }
}

impl FileLoader {
    /// Resolve an owning entry once. Charge unique source reads, including
    /// fragments and invalid UTF-8, against a caller's shared byte allowance.
    pub fn snapshot(&self, path: &str, budget: &mut ReadBudget) -> Result<SourceSnapshot, String> {
        let source = self.read_limited(path, budget)?;
        let mut trace = Trace {
            files: BTreeMap::new(),
            includes: Vec::new(),
            budget,
        };
        let merged = self.merge_inner(&source, path, Some(&mut trace));
        trace.files.insert(path.into(), source);
        Ok(SourceSnapshot {
            files: trace.files,
            includes: trace.includes,
            merged,
        })
    }

    pub fn load(&self, path: &str) -> Result<MergedDocument, FlowProblem> {
        reader::relative(path).map_err(|e| origin("<entry>").error("IncludeRead", e))?;
        let source = self
            .read(path)
            .map_err(|e| origin(path).error("IncludeRead", e))?;
        self.merge(&source, path)
    }

    /// Resolve an in-memory draft against the same workspace as path-based sources.
    /// `name` is diagnostic context, not a new filesystem root.
    pub fn merge(&self, source: &str, name: &str) -> Result<MergedDocument, FlowProblem> {
        self.merge_inner(source, name, None)
    }

    fn merge_inner(
        &self,
        source: &str,
        name: &str,
        trace: Option<&mut Trace<'_>>,
    ) -> Result<MergedDocument, FlowProblem> {
        let at = origin(name);
        let tree = multi::yaml::read(source).map_err(|p| attach_file(p, &at))?;
        let mut remaining = PATH_BUDGET;
        let mut root = Node::build(tree, at, &mut remaining)?;
        let expanded = merge::has_includes(&root);
        if expanded {
            let version = match root.get("schema_version").map(|v| &v.value) {
                Some(Data::Scalar(Value::Number(n))) if matches!(n.as_u64(), Some(1 | 2)) => {
                    n.as_u64().unwrap()
                }
                _ => {
                    return Err(root
                        .origin
                        .child("schema_version")
                        .error("UnsupportedVersion", "Expected schema_version 1 or 2"))
                }
            };
            root = merge::expand(self, root, version, remaining, trace)?;
        }
        let yaml = if expanded {
            merge::serialize(&root)?
        } else {
            source.to_owned()
        };
        let mut origins = BTreeMap::new();
        let mut remaining = PATH_BUDGET;
        root.origins("$", &mut origins, &mut remaining)?;
        Ok(MergedDocument {
            yaml,
            origins,
            expanded,
        })
    }
}

fn origin(path: &str) -> Origin {
    Origin {
        file: path
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect::<String>()
            .into(),
        field: "$".into(),
    }
}
fn attach_file(problem: FlowProblem, at: &Origin) -> FlowProblem {
    let mut d = problem.diagnostics().remove(0);
    d.location.file = Some(at.file.to_string());
    d.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_lookup_probes_only_real_ancestors_and_stops_at_the_first_match() {
        let source = origin("part.yml");
        let mut probes = Vec::new();
        let field = r"apis.a\.b.request.parts[0]";
        let (len, _) = lookup_origin(field, |path| {
            probes.push(path.to_owned());
            (path == "apis").then_some(&source)
        })
        .unwrap();
        assert_eq!(
            probes,
            [
                field,
                r"apis.a\.b.request.parts",
                r"apis.a\.b.request",
                r"apis.a\.b",
                "apis"
            ]
        );
        assert_eq!(&field[len..], r".a\.b.request.parts[0]");

        let mut count = 0;
        for i in 0..1_000 {
            let field = format!("flow.steps[{i}].id");
            lookup_origin(&field, |_| {
                count += 1;
                Some(&source)
            })
            .unwrap();
        }
        assert_eq!(count, 1_000);
    }
}
