//! Diagnostic field paths shared by document decoders and file composition.
use crate::ValuePathSegment;
use std::borrow::Cow;

/// A literal map key must not look like a nested field, index or root.
pub fn key(name: &str) -> Cow<'_, str> {
    if name == "$" {
        return Cow::Borrowed(r"\$");
    }
    if !name.contains(['.', '[', ']', '\\']) {
        return Cow::Borrowed(name);
    }
    let mut out = String::with_capacity(name.len() + 1);
    for c in name.chars() {
        if matches!(c, '.' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    Cow::Owned(out)
}

/// Render a structured path while preserving map keys and array indices.
pub fn from_segments(segments: impl IntoIterator<Item = ValuePathSegment>) -> String {
    let mut field = String::new();
    for (i, segment) in segments.into_iter().enumerate() {
        match segment {
            ValuePathSegment::Key(name) => {
                if i > 0 {
                    field.push('.');
                }
                field.push_str(&key(&name));
            }
            ValuePathSegment::Index(index) => field.push_str(&format!("[{index}]")),
        }
    }
    if field.is_empty() {
        field.push('.');
    }
    field
}

#[cfg(test)]
mod tests {
    use super::*;
    use ValuePathSegment::{Index, Key};

    #[test]
    fn literal_delimiters_cannot_alias_path_segments() {
        let key = |name: &str| Key(name.to_owned());
        assert_eq!(from_segments([key("a.x")]), r"a\.x");
        assert_eq!(from_segments([key("a"), key("x")]), "a.x");
        assert_eq!(from_segments([key("a[0]")]), r"a\[0\]");
        assert_eq!(from_segments([key("a"), Index(0)]), "a[0]");
        assert_eq!(from_segments([key(r"a\.x")]), r"a\\\.x");
        assert_eq!(from_segments([key("$")]), r"\$");
    }
}
