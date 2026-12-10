use serde_json::Value;

/// Explicit v2 subset. The v1 compiler and borrowed single-value resolver stay unchanged.
#[derive(Clone, Debug)]
pub struct BoundedJsonPath {
    source: String,
    segments: Vec<Segment>,
    multiple: bool,
}
#[derive(Clone, Debug)]
enum Segment {
    Key(String),
    Index(usize),
    Wildcard,
}

impl BoundedJsonPath {
    pub fn compile(path: &str) -> Result<Self, String> {
        if path.len() > 4096 {
            return Err("JSONPath exceeds 4096 bytes".into());
        }
        let mut rest = path.strip_prefix('$').ok_or("JSONPath must start with $")?;
        let mut segments = vec![];
        let mut multiple = false;
        while !rest.is_empty() {
            if segments.len() >= 64 {
                return Err("JSONPath exceeds 64 segments".into());
            }
            if let Some(tail) = rest.strip_prefix('.') {
                let end = tail.find(['.', '[']).unwrap_or(tail.len());
                let key = &tail[..end];
                if key.is_empty() || key.contains(['*', ']', '?']) {
                    return Err("unsupported JSONPath selector".into());
                }
                segments.push(Segment::Key(key.into()));
                rest = &tail[end..];
            } else if let Some(tail) = rest.strip_prefix('[') {
                if let Some(tail) = tail.strip_prefix("*]") {
                    segments.push(Segment::Wildcard);
                    multiple = true;
                    rest = tail;
                    continue;
                }
                if tail.starts_with('"') {
                    let mut json = serde_json::Deserializer::from_str(tail).into_iter::<String>();
                    let key = json
                        .next()
                        .ok_or("missing quoted key")?
                        .map_err(|_| "invalid quoted key")?;
                    rest = tail[json.byte_offset()..]
                        .strip_prefix(']')
                        .ok_or("missing closing bracket")?;
                    segments.push(Segment::Key(key));
                } else if let Some(tail) = tail.strip_prefix('\'') {
                    let mut key = String::new();
                    let mut chars = tail.char_indices();
                    let mut end = None;
                    while let Some((i, c)) = chars.next() {
                        match c {
                            '\'' => {
                                end = Some(i + 1);
                                break;
                            }
                            '\\' => match chars.next() {
                                Some((_, c @ ('\\' | '\''))) => key.push(c),
                                _ => return Err("unsupported quoted key escape".into()),
                            },
                            c if c.is_control() => {
                                return Err("control character in quoted key".into())
                            }
                            c => key.push(c),
                        }
                    }
                    rest = tail[end.ok_or("unterminated quoted key")?..]
                        .strip_prefix(']')
                        .ok_or("missing closing bracket")?;
                    segments.push(Segment::Key(key));
                } else {
                    let end = tail.find(']').ok_or("missing closing bracket")?;
                    let digits = &tail[..end];
                    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("unsupported JSONPath selector".into());
                    }
                    segments.push(Segment::Index(
                        digits.parse().map_err(|_| "array index exceeds range")?,
                    ));
                    rest = &tail[end + 1..];
                }
            } else {
                return Err("unsupported JSONPath syntax".into());
            }
        }
        Ok(Self {
            source: path.into(),
            segments,
            multiple,
        })
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn is_multiple(&self) -> bool {
        self.multiple
    }
    /// Wildcards return an array (including zero/one matches); ordinary paths
    /// return a single value or None. Object wildcard keys use lexical order.
    pub fn select(&self, root: &Value) -> Result<Option<Value>, String> {
        let current = self.select_nodes(
            root,
            |value, segment, next| {
                match segment {
                    Segment::Key(k) => next.extend(value.get(k)),
                    Segment::Index(i) => next.extend(value.get(*i)),
                    Segment::Wildcard => match value {
                        Value::Array(v) => {
                            selection_limit(next.len(), v.len())?;
                            next.extend(v);
                        }
                        Value::Object(v) => {
                            selection_limit(next.len(), v.len())?;
                            let mut fields = v.iter().collect::<Vec<_>>();
                            fields.sort_unstable_by(|a, b| a.0.cmp(b.0));
                            next.extend(fields.into_iter().map(|(_, v)| v));
                        }
                        _ => (),
                    },
                }
                Ok(())
            },
            |value| {
                let mut budget = Budget(0);
                serde_json::to_writer(&mut budget, value)
                    .map_err(|_| "JSONPath selection byte budget exhausted".to_owned())?;
                Ok(budget.0)
            },
        )?;
        Ok(if self.multiple {
            Some(Value::Array(current.into_iter().cloned().collect()))
        } else {
            current.first().map(|v| (*v).clone())
        })
    }

    /// Select original JSON fragments, without converting number tokens to f64.
    /// The same traversal, cardinality and result byte budgets apply. Callers
    /// bound the source document and choose how to decode the selected values.
    pub fn select_raw<'a>(
        &self,
        root: &'a serde_json::value::RawValue,
    ) -> Result<Vec<&'a serde_json::value::RawValue>, String> {
        use serde_json::value::RawValue;
        self.select_nodes(
            root,
            |value, segment, next| {
                let source = value.get();
                if source.starts_with('{') {
                    let fields: std::collections::BTreeMap<String, &RawValue> =
                        serde_json::from_str(source).map_err(|_| "JSON object selection failed")?;
                    match segment {
                        Segment::Key(k) => next.extend(fields.get(k.as_str()).copied()),
                        Segment::Wildcard => {
                            selection_limit(next.len(), fields.len())?;
                            next.extend(fields.into_values());
                        }
                        _ => (),
                    }
                } else if source.starts_with('[') {
                    let values: Vec<&RawValue> =
                        serde_json::from_str(source).map_err(|_| "JSON array selection failed")?;
                    match segment {
                        Segment::Index(i) => next.extend(values.get(*i).copied()),
                        Segment::Wildcard => {
                            selection_limit(next.len(), values.len())?;
                            next.extend(values);
                        }
                        _ => (),
                    }
                }
                Ok(())
            },
            |value| Ok(value.get().len()),
        )
    }

    fn select_nodes<'a, T: ?Sized>(
        &self,
        root: &'a T,
        mut children: impl FnMut(&'a T, &Segment, &mut Vec<&'a T>) -> Result<(), String>,
        mut bytes: impl FnMut(&T) -> Result<usize, String>,
    ) -> Result<Vec<&'a T>, String> {
        let mut current = vec![root];
        let mut visited = 0usize;
        for segment in &self.segments {
            let mut next = vec![];
            for value in current {
                visited += 1;
                if visited > 100_000 {
                    return Err("JSONPath traversal budget exhausted".into());
                }
                children(value, segment, &mut next)?;
                selection_limit(0, next.len())?;
            }
            current = next;
        }
        let mut total = 0usize;
        for value in &current {
            total = total.saturating_add(bytes(value)?);
            if total > 2 * 1024 * 1024 {
                return Err("JSONPath selection byte budget exhausted".into());
            }
        }
        Ok(current)
    }
}
fn selection_limit(current: usize, additional: usize) -> Result<(), String> {
    if current.saturating_add(additional) > 10_000 {
        Err("JSONPath selection budget exhausted".into())
    } else {
        Ok(())
    }
}
struct Budget(usize);
impl std::io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        if self.0 > 2 * 1024 * 1024 {
            Err(std::io::Error::other("selection byte budget"))
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn bounded_selection_cardinality_quoted_keys_and_missing_values() {
        let root = json!({"a.b":[{"v":null},{"v":2}],"o":{"z":2,"a":1}});
        for (path, expected) in [
            ("$['a.b'][1].v", Some(json!(2))),
            (r#"$["a.b"][0].v"#, Some(Value::Null)),
            ("$['a.b'][*].v", Some(json!([null, 2]))),
            ("$.missing", None),
            ("$.missing[*]", Some(json!([]))),
            ("$.o[*]", Some(json!([1, 2]))),
        ] {
            assert_eq!(
                BoundedJsonPath::compile(path)
                    .unwrap()
                    .select(&root)
                    .unwrap(),
                expected
            );
        }
        for path in [
            "$..v",
            "$[?(@.x)]",
            "$[0:2]",
            "$[0,1]",
            "$[-1]",
            "$['unclosed]",
            "$.*",
        ] {
            assert!(BoundedJsonPath::compile(path).is_err());
        }
        assert!(BoundedJsonPath::compile(&format!("${}", ".x".repeat(65))).is_err());
        assert!(BoundedJsonPath::compile("$[*]")
            .unwrap()
            .select(&json!(vec![0; 10_001]))
            .is_err());
        assert!(BoundedJsonPath::compile("$")
            .unwrap()
            .select(&json!("x".repeat(2 * 1024 * 1024)))
            .is_err());
        assert!(super::super::JsonPath::compile("$['a.b']").is_err());
    }
}
