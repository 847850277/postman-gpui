//! yaml_serde exposes local tags in Value but erases unknown URI tags. Inspect the
//! expanded event tags using its underlying parser before converting to the JSON DSL.
use libyaml_rs as sys;
use std::{ffi::CStr, mem::MaybeUninit, ptr};

const MAX_EVENTS: usize = 131_072;

struct Parser(*mut sys::yaml_parser_t);
impl Drop for Parser {
    fn drop(&mut self) {
        // SAFETY: constructed only after initialization; storage and input outlive this guard.
        unsafe { sys::yaml_parser_delete(self.0) }
    }
}

pub(crate) enum Kind {
    Scalar(String),
    BlockScalar,
    Map,
    List { inline: bool },
    End,
}

pub(crate) struct Event {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

pub(super) fn validate_tags(source: &str) -> Result<(), String> {
    scan(source, None)
}

/// Record byte marks using the same scanner that decodes the DSL. Do not
/// infer boundaries from indentation or scalar text (which can be repeated).
pub(crate) fn positions(source: &str) -> Result<Vec<Event>, String> {
    if super::is_json(source) {
        return json_positions(source);
    }
    let mut events = Vec::new();
    scan(source, Some(&mut events))?;
    Ok(events)
}

/// The complete document has already passed the JSON decoder. Let serde_json
/// consume individual scalars too, so surrogate pairs and escaped quotes stay
/// in their original byte spans while mapping keys use decoded strings.
fn json_positions(source: &str) -> Result<Vec<Event>, String> {
    use serde_json::{value::RawValue, Deserializer};
    let mut out = Vec::new();
    let mut end = 0;
    while let Some(&byte) = source.as_bytes().get(end) {
        let start = end;
        end += 1;
        let kind = match byte {
            b':' | b',' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            b'{' => Kind::Map,
            b'[' => Kind::List { inline: true },
            b'}' | b']' => Kind::End,
            _ => {
                let mut scalar = Deserializer::from_str(&source[start..]).into_iter::<&RawValue>();
                let raw = scalar
                    .next()
                    .and_then(Result::ok)
                    .ok_or("invalid JSON scalar")?;
                end = start + raw.get().len();
                Kind::Scalar(if byte == b'"' {
                    serde_json::from_str(raw.get()).map_err(|_| "invalid JSON string")?
                } else {
                    String::new()
                })
            }
        };
        if out.len() >= MAX_EVENTS {
            return Err("too many JSON events to patch".into());
        }
        out.push(Event { kind, start, end });
    }
    Ok(out)
}

fn scan(source: &str, mut events: Option<&mut Vec<Event>>) -> Result<(), String> {
    let mut storage = MaybeUninit::<sys::yaml_parser_t>::uninit();
    // SAFETY: storage stays at this address until after Parser::drop. libyaml borrows the
    // immutable UTF-8 input for this call. Each initialized event is deleted before reuse.
    unsafe {
        if sys::yaml_parser_initialize(storage.as_mut_ptr()).fail {
            return Err("could not initialize YAML parser".into());
        }
        let parser = Parser(storage.as_mut_ptr());
        sys::yaml_parser_set_input_string(parser.0, source.as_ptr(), source.len() as u64);
        loop {
            let mut slot = MaybeUninit::<sys::yaml_event_t>::uninit();
            if sys::yaml_parser_parse(parser.0, slot.as_mut_ptr()).fail {
                return Err("invalid YAML document".into());
            }
            let event = slot.assume_init_mut();
            let end = event.type_ == sys::YAML_STREAM_END_EVENT;
            // Only access the union member selected by the event discriminant.
            let tag = match event.type_ {
                sys::YAML_SCALAR_EVENT => event.data.scalar.tag,
                sys::YAML_MAPPING_START_EVENT => event.data.mapping_start.tag,
                sys::YAML_SEQUENCE_START_EVENT => event.data.sequence_start.tag,
                _ => ptr::null_mut(),
            };
            // A non-null event tag is a NUL-terminated string owned by the event.
            let allowed = tag.is_null()
                || matches!(
                    CStr::from_ptr(tag.cast()).to_bytes(),
                    b"!" | b"tag:yaml.org,2002:str"
                        | b"tag:yaml.org,2002:null"
                        | b"tag:yaml.org,2002:bool"
                        | b"tag:yaml.org,2002:int"
                        | b"tag:yaml.org,2002:float"
                        | b"tag:yaml.org,2002:map"
                        | b"tag:yaml.org,2002:seq"
                );
            let result = match &mut events {
                None => Ok(()),
                Some(out) => record(event, !tag.is_null(), out),
            };
            sys::yaml_event_delete(event);
            result?;
            if !allowed {
                return Err("custom YAML tags are unsupported".into());
            }
            if end {
                return Ok(());
            }
        }
    }
}

// SAFETY: called only for an initialized event before yaml_event_delete.
// Each union access follows the discriminant. No borrowed bytes escape.
unsafe fn record(
    event: &sys::yaml_event_t,
    tagged: bool,
    out: &mut Vec<Event>,
) -> Result<(), String> {
    let unsupported = "edit a plain YAML source without aliases, anchors or explicit tags";
    if tagged || out.len() >= MAX_EVENTS {
        return Err(if tagged {
            unsupported
        } else {
            "too many YAML events to patch"
        }
        .into());
    }
    let kind = match event.type_ {
        sys::YAML_ALIAS_EVENT => return Err(unsupported.into()),
        sys::YAML_SCALAR_EVENT => {
            let s = event.data.scalar;
            if !s.anchor.is_null() {
                return Err(unsupported.into());
            }
            if matches!(
                s.style,
                sys::YAML_LITERAL_SCALAR_STYLE | sys::YAML_FOLDED_SCALAR_STYLE
            ) {
                Kind::BlockScalar
            } else {
                let bytes = std::slice::from_raw_parts(s.value, s.length as usize);
                Kind::Scalar(
                    std::str::from_utf8(bytes)
                        .map_err(|_| "invalid scalar")?
                        .to_owned(),
                )
            }
        }
        sys::YAML_MAPPING_START_EVENT => {
            if !event.data.mapping_start.anchor.is_null() {
                return Err(unsupported.into());
            }
            Kind::Map
        }
        sys::YAML_SEQUENCE_START_EVENT => {
            let seq = event.data.sequence_start;
            if !seq.anchor.is_null() {
                return Err(unsupported.into());
            }
            Kind::List {
                inline: seq.style == sys::YAML_FLOW_SEQUENCE_STYLE,
            }
        }
        sys::YAML_MAPPING_END_EVENT | sys::YAML_SEQUENCE_END_EVENT => Kind::End,
        _ => return Ok(()),
    };
    out.push(Event {
        kind,
        start: event.start_mark.index as usize,
        end: event.end_mark.index as usize,
    });
    Ok(())
}
