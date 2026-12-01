//! Shared credential-name policy, aligned with postman-flow.
pub(crate) fn sensitive_name(name: &str) -> bool {
    // This standard CORS header describes policy, not credentials. In
    // particular, its "true" value must not become a global echo pattern.
    if name.eq_ignore_ascii_case("access-control-allow-credentials") {
        return false;
    }
    // Recognize credential words, including snake/kebab/camel case, without
    // treating metadata such as token_count or unrelated words as credentials.
    let mut separated = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    let mut previous = None::<char>;
    while let Some(ch) = chars.next() {
        if !ch.is_ascii_alphanumeric() {
            separated.push('_');
        } else {
            if ch.is_ascii_uppercase()
                && previous.is_some_and(|p| {
                    p.is_ascii_lowercase()
                        || p.is_ascii_uppercase()
                            && chars.peek().is_some_and(char::is_ascii_lowercase)
                })
            {
                separated.push('_');
            }
            separated.push(ch.to_ascii_lowercase());
        }
        previous = Some(ch);
    }
    let words: Vec<_> = separated.split('_').filter(|s| !s.is_empty()).collect();
    matches!(
        words.concat().as_str(),
        "authorization"
            | "proxyauthorization"
            | "cookie"
            | "cookies"
            | "setcookie"
            | "session"
            | "sessionid"
            | "apikey"
            | "secretkey"
    ) || matches!(
        words.last().copied(),
        Some(
            "token"
                | "tokens"
                | "secret"
                | "secrets"
                | "password"
                | "passwords"
                | "credential"
                | "credentials"
                | "apikey"
        )
    ) || words.ends_with(&["api", "key"])
        || words.ends_with(&["secret", "key"])
        || words.ends_with(&["private", "key"])
        || words.ends_with(&["secret", "access", "key"])
        || words.ends_with(&["password", "hash"])
        || words.ends_with(&["token", "value"])
        || words.ends_with(&["secret", "value"])
        || words.ends_with(&["session", "id"])
}
