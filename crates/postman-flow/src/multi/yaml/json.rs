//! Native JSON string decoding, with bounded, duplicate-rejecting collections.
//! Numeric expression operands are normalized separately from the original text.
use super::{get_paths, too_deep, FlowProblem, Location, Value, LIMIT, MAX_DEPTH};
use serde::de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde::Deserializer;
use std::{cell::Cell, fmt};

pub(crate) fn read(source: &str) -> Result<Value, FlowProblem> {
    let at = Location::at("$");
    if source.len() > LIMIT {
        return Err(size_error(&at).into());
    }
    let mut d = serde_json::Deserializer::from_str(source);
    let mut value = read_value(&mut d)
        .and_then(|value| d.end().map(|()| value))
        .map_err(|e| {
            let mut at = at.clone();
            at.line = Some(e.line());
            at.column = Some(e.column());
            let reason = e.to_string();
            if reason.starts_with("DuplicateKey") {
                at.error(
                    "DuplicateKey",
                    "Duplicate JSON mapping key",
                    "Define each property only once.",
                )
            } else if reason.starts_with("NestingLimit") || reason.contains("recursion limit") {
                too_deep(&at)
            } else if reason.starts_with("DocumentTooLarge") {
                size_error(&at)
            } else {
                at.error(
                    "Syntax",
                    "Invalid JSON syntax",
                    "Check strings, numbers and collection delimiters.",
                )
            }
        })?;
    if value
        .get("schema_version")
        .is_none_or(|v| v.as_u64() == Some(2))
    {
        get_paths::normalize_json(source, &mut value)?;
    }
    Ok(value)
}

// Some valid JSON (e.g. escaped surrogate pairs) cannot be scanned by libyaml.
// Walk only the root keys, skipping complete values so nested names never match.
pub(super) fn version_location(source: &str) -> Option<(usize, usize)> {
    let mut rest = source.trim_start().strip_prefix('{')?;
    loop {
        rest = rest.trim_start();
        let mut key = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        if key.next()?.ok()? == "schema_version" {
            let before = &source[..source.len() - rest.len()];
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next()?.chars().count() + 1;
            return Some((line, column));
        }
        rest = rest[key.byte_offset()..].trim_start().strip_prefix(':')?;
        let mut value =
            serde_json::Deserializer::from_str(rest).into_iter::<&serde_json::value::RawValue>();
        value.next()?.ok()?;
        rest = rest[value.byte_offset()..].trim_start().strip_prefix(',')?;
    }
}

fn size_error(at: &Location) -> super::super::FlowDiagnostic {
    at.error(
        "DocumentTooLarge",
        "Document exceeds 2 MiB",
        "Reduce the document size.",
    )
}

// Also used by non-JSON Serde formats. Their original text is unavailable, so
// bound decoded keys, strings and nodes as well as collection nesting.
pub(crate) fn read_value<'de, D: Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
    Read {
        depth: 0,
        remaining: &Cell::new(LIMIT),
    }
    .deserialize(d)
}

#[derive(Clone, Copy)]
struct Read<'a> {
    depth: usize,
    remaining: &'a Cell<usize>,
}
impl Read<'_> {
    fn charge<E: Error>(&self, bytes: usize) -> Result<(), E> {
        let remaining = self
            .remaining
            .get()
            .checked_sub(bytes)
            .ok_or_else(|| E::custom("DocumentTooLarge"))?;
        self.remaining.set(remaining);
        Ok(())
    }

    fn child(self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self
        }
    }
}
impl<'de> DeserializeSeed<'de> for Read<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        if self.depth > MAX_DEPTH {
            return Err(D::Error::custom("NestingLimit"));
        }
        self.charge(1)?;
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Read<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a bounded JSON-compatible value")
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("NonFiniteNumber"))
    }
    fn visit_str<E: Error>(self, value: &str) -> Result<Value, E> {
        self.charge(value.len())?;
        Ok(Value::String(value.into()))
    }
    fn visit_string<E: Error>(self, value: String) -> Result<Value, E> {
        self.charge(value.len())?;
        Ok(Value::String(value))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(value) = seq.next_element_seed(self.child())? {
            items.push(value);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            self.charge(key.len())?;
            if fields.contains_key(&key) {
                return Err(A::Error::custom("DuplicateKey"));
            }
            fields.insert(key, map.next_value_seed(self.child())?);
        }
        Ok(Value::Object(fields))
    }
}
