//! Recover numeric get-path and transform-limit spellings before f64 conversion.
//! Only selected numeric scalars are read as text; literals and input defaults retain
//! their existing representation. The second pass also follows YAML aliases.
use super::*;
use crate::multi::expr::get_path::index;
use serde::{
    de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{collections::BTreeMap, fmt};

#[derive(Default)]
struct Selection {
    numeric: bool,
    invalid: bool,
    children: BTreeMap<String, Self>,
}

impl Selection {
    fn document(value: &Value) -> Self {
        let mut selected = Self::default();
        if let Some(apis) = value.get("apis") {
            selected.insert("apis", Self::dictionary(apis));
        }
        if let Some(flow) = value.get("flow") {
            let mut fields = Self::default();
            for key in ["steps", "outputs"] {
                if let Some(value) = flow.get(key) {
                    fields.insert(key, Self::expressions(value));
                }
            }
            selected.insert("flow", fields);
        }
        selected
    }
    fn insert(&mut self, key: impl Into<String>, child: Self) {
        if child.numeric || child.invalid || !child.children.is_empty() {
            self.children.insert(key.into(), child);
        }
    }

    fn dictionary(value: &Value) -> Self {
        let mut selected = Self::default();
        if let Some(fields) = value.as_object() {
            for (key, value) in fields {
                selected.insert(key, Self::expressions(value));
            }
        }
        selected
    }

    fn expressions(value: &Value) -> Self {
        let mut selected = Self::default();
        match value {
            Value::Object(fields) => {
                if fields.len() == 1 {
                    // These subtrees are data, even if they contain get-shaped maps.
                    if fields.contains_key("literal") || fields.contains_key("typed") {
                        return selected;
                    }
                    if let Some(object) = fields.get("object") {
                        selected.insert("object", Self::dictionary(object));
                        return selected;
                    }
                    for kind in ["map", "filter"] {
                        if let Some(transform) = fields.get(kind).and_then(Value::as_object) {
                            let mut body = Self::default();
                            if let Some(limit) = transform.get("max_items") {
                                body.insert(
                                    "max_items",
                                    Self {
                                        numeric: limit.is_f64(),
                                        invalid: !limit.is_number(),
                                        ..Self::default()
                                    },
                                );
                            }
                            for field in ["items", "value", "where"] {
                                if let Some(value) = transform.get(field) {
                                    body.insert(field, Self::expressions(value));
                                }
                            }
                            selected.insert(kind, body);
                            return selected;
                        }
                    }
                    if let Some(get) = fields.get("get").filter(|v| v.get("value").is_some()) {
                        let mut body = Self::default();
                        if let Some(path) = get.get("path").and_then(Value::as_array) {
                            let mut segments = Self::default();
                            for (ix, segment) in path.iter().enumerate() {
                                if segment.is_f64() {
                                    segments.insert(
                                        ix.to_string(),
                                        Self {
                                            numeric: true,
                                            ..Self::default()
                                        },
                                    );
                                }
                            }
                            body.insert("path", segments);
                        }
                        for field in ["value", "default"] {
                            if let Some(value) = get.get(field) {
                                body.insert(field, Self::expressions(value));
                            }
                        }
                        selected.insert("get", body);
                        return selected;
                    }
                }
                for (key, value) in fields {
                    let child =
                        if matches!(key.as_str(), "bindings" | "params") && value.is_object() {
                            Self::dictionary(value)
                        } else {
                            Self::expressions(value)
                        };
                    selected.insert(key, child);
                }
            }
            Value::Array(items) => {
                for (ix, value) in items.iter().enumerate() {
                    selected.insert(ix.to_string(), Self::expressions(value));
                }
            }
            _ => (),
        }
        selected
    }
}

pub(super) fn normalize(source: &str, value: &mut Value) -> Result<(), FlowProblem> {
    let selected = Selection::document(value);
    if selected.children.is_empty() {
        return Ok(());
    }
    Read {
        value,
        selected: &selected,
        json: false,
    }
    .deserialize(yaml_serde::Deserializer::from_str(source))
    .map_err(|_| diagnostic("Syntax", &Location::at("$")).into())
}

pub(super) fn normalize_json(source: &str, value: &mut Value) -> Result<(), FlowProblem> {
    let selected = Selection::document(value);
    if selected.children.is_empty() {
        return Ok(());
    }
    Read {
        value,
        selected: &selected,
        json: true,
    }
    .deserialize(&mut serde_json::Deserializer::from_str(source))
    .map_err(|_| diagnostic("Syntax", &Location::at("$")).into())
}

struct Read<'a> {
    value: &'a mut Value,
    selected: &'a Selection,
    json: bool,
}

impl<'de> DeserializeSeed<'de> for Read<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        if self.selected.invalid {
            // Validate the original scalar type before further Serde decoding.
            // Non-numeric wire values must never be coerced into item limits.
            IgnoredAny::deserialize(d)?;
            *self.value = Value::Null;
            Ok(())
        } else if self.selected.numeric {
            let spelling = if self.json {
                Box::<serde_json::value::RawValue>::deserialize(d)?
                    .get()
                    .to_owned()
            } else {
                String::deserialize(d)?
            };
            // Null is invalid in paths and limits. Let the ordinary decoder report
            // InvalidGetPath / InvalidExpression with its step/API/source location.
            *self.value = index(&spelling).map(Value::from).unwrap_or(Value::Null);
            Ok(())
        } else {
            d.deserialize_any(self)
        }
    }
}

impl<'de> Visitor<'de> for Read<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("the previously validated collection")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if let Some(selected) = self.selected.children.get(&key) {
                map.next_value_seed(Read {
                    value: &mut self.value[&key],
                    selected,
                    json: self.json,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        for (ix, value) in self
            .value
            .as_array_mut()
            .expect("selected sequence")
            .iter_mut()
            .enumerate()
        {
            if let Some(selected) = self.selected.children.get(&ix.to_string()) {
                sequence.next_element_seed(Read {
                    value,
                    selected,
                    json: self.json,
                })?;
            } else {
                sequence.next_element::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}
