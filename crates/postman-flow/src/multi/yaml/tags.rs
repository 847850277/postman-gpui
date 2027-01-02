//! yaml_serde exposes local tags in Value but erases unknown URI tags. Inspect the
//! expanded event tags using its underlying parser before converting to the JSON DSL.
use libyaml_rs as sys;
use std::{ffi::CStr, mem::MaybeUninit, ptr};

struct Parser(*mut sys::yaml_parser_t);
impl Drop for Parser {
    fn drop(&mut self) {
        // SAFETY: constructed only after initialization; storage and input outlive this guard.
        unsafe { sys::yaml_parser_delete(self.0) }
    }
}

pub(super) fn scan(source: &str) -> Result<Option<(usize, usize)>, String> {
    let mut version = None;
    let mut depth = 0;
    let mut key = true;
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
            // Track root mapping keys, ignoring nested keys and scalar values.
            match event.type_ {
                sys::YAML_MAPPING_START_EVENT | sys::YAML_SEQUENCE_START_EVENT => {
                    if depth == 1 {
                        key = !key;
                    }
                    depth += 1;
                }
                sys::YAML_MAPPING_END_EVENT | sys::YAML_SEQUENCE_END_EVENT => depth -= 1,
                sys::YAML_SCALAR_EVENT | sys::YAML_ALIAS_EVENT if depth == 1 => {
                    // Scalar values are length-delimited and may contain NUL.
                    if key
                        && event.type_ == sys::YAML_SCALAR_EVENT
                        && std::slice::from_raw_parts(
                            event.data.scalar.value,
                            event.data.scalar.length as usize,
                        ) == b"schema_version"
                    {
                        let mark = event.start_mark;
                        version = Some((mark.line as usize + 1, mark.column as usize + 1));
                    }
                    key = !key;
                }
                _ => {}
            }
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
            sys::yaml_event_delete(event);
            if !allowed {
                return Err("custom YAML tags are unsupported".into());
            }
            if end {
                return Ok(version);
            }
        }
    }
}
