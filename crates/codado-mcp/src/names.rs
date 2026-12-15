//! Names the model sees, and `${VAR}` expansion in server settings.

use sha2::{Digest, Sha256};

/// The prefix of every MCP tool name.
pub const PREFIX: &str = "mcp__";
/// Providers refuse longer tool names.
pub const MAX_TOOL_NAME: usize = 64;

/// `[A-Za-z0-9_-]`, anything else becomes `_`.
pub fn sanitize(part: &str) -> String {
    let s: String = part.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    if s.is_empty() { "_".to_owned() } else { s }
}

/// `mcp__<server>__<tool>`, at most 64 characters: a longer name keeps its start and ends with a
/// short hash of the whole, so two long names stay apart.
pub fn qualify(server: &str, tool: &str) -> String {
    let full = format!("{PREFIX}{}__{}", sanitize(server), sanitize(tool));
    if full.len() <= MAX_TOOL_NAME {
        return full;
    }
    let hash = hex::encode(&Sha256::digest(full.as_bytes())[..4]);
    format!("{}_{hash}", &full[..MAX_TOOL_NAME - hash.len() - 1])
}

/// Whether `name` is an MCP tool name.
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// The server part of a qualified name (`mcp__<server>__...`), as written in the name.
pub fn server_of(qualified: &str) -> Option<&str> {
    let rest = qualified.strip_prefix(PREFIX)?;
    let end = rest.find("__")?;
    Some(&rest[..end]).filter(|s| !s.is_empty())
}

/// The pattern of a rule that allows every tool of a server: `mcp__<server>__*`.
pub fn server_pattern(server: &str) -> String {
    format!("{PREFIX}{}__*", sanitize(server))
}

/// A server name codado accepts: 1 to 32 characters of `a-z`, `A-Z`, `0-9`, `-` and `_`, with no
/// `__` and no `_` at either end, so the server part of `mcp__<server>__<tool>` is unambiguous (a
/// rule for every tool of `a` never covers a server `a__b`).
pub fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.contains("__")
        && !name.starts_with('_')
        && !name.ends_with('_')
}

/// Why a `${...}` reference could not be expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpandError {
    /// `${NAME}` is not set and has no default.
    Unset(String),
    /// `${NAME}` may not be used here (a project server asking for one of codado's own secrets).
    Forbidden(String),
    /// `${` without a closing `}`, or an empty name.
    Malformed,
}

impl std::fmt::Display for ExpandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unset(n) => write!(f, "the variable {n} is not set"),
            Self::Forbidden(n) => write!(f, "the variable {n} holds one of codado's own secrets and is not available to project servers"),
            Self::Malformed => f.write_str("a ${...} reference is not closed"),
        }
    }
}

/// Expands `${NAME}` and `${NAME:-default}` (the default when NAME is unset or empty). `$` alone
/// and `$$` stay as written. `lookup` returns `Err` for a name that may not be used.
pub fn expand(text: &str, lookup: &dyn Fn(&str) -> Result<Option<String>, ExpandError>) -> Result<String, ExpandError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else { return Err(ExpandError::Malformed) };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((n, d)) => (n.trim(), Some(d)),
            None => (inner.trim(), None),
        };
        if name.is_empty() {
            return Err(ExpandError::Malformed);
        }
        match (lookup(name)?.filter(|v| !v.is_empty()), default) {
            (Some(v), _) => out.push_str(&v),
            (None, Some(d)) => out.push_str(d),
            (None, None) => return Err(ExpandError::Unset(name.to_owned())),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The names `${...}` references in `text` use.
pub fn referenced_vars(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else { break };
        let inner = &after[..end];
        let name = inner.split_once(":-").map_or(inner, |(n, _)| n).trim();
        if !name.is_empty() {
            out.push(name.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized_and_kept_short() {
        assert_eq!(qualify("github", "create_issue"), "mcp__github__create_issue");
        assert_eq!(qualify("my server", "do.thing"), "mcp__my_server__do_thing");
        let long = qualify("a-very-long-server-name-here", "and_an_even_longer_tool_name_that_goes_on_and_on");
        assert_eq!(long.len(), MAX_TOOL_NAME);
        assert_ne!(long, qualify("a-very-long-server-name-here", "and_an_even_longer_tool_name_that_goes_on_and_on_2"));
        assert_eq!(server_of("mcp__github__create_issue"), Some("github"));
        assert_eq!(server_of("read"), None);
        assert_eq!(server_pattern("github"), "mcp__github__*");
        assert!(valid_server_name("git-hub_2"));
        assert!(!valid_server_name("a b") && !valid_server_name("") && !valid_server_name(&"x".repeat(33)));
        assert!(!valid_server_name("a__b") && !valid_server_name("_a") && !valid_server_name("a_"));
        assert_eq!(server_of(&qualify("a-b_c", "x__y")), Some("a-b_c"));
    }

    #[test]
    fn references_expand_with_defaults_and_errors() {
        let env = |n: &str| -> Result<Option<String>, ExpandError> {
            match n {
                "HOME" => Ok(Some("/home/u".into())),
                "EMPTY" => Ok(Some(String::new())),
                "SECRET" => Err(ExpandError::Forbidden(n.into())),
                _ => Ok(None),
            }
        };
        assert_eq!(expand("${HOME}/x", &env).unwrap(), "/home/u/x");
        assert_eq!(expand("a ${MISSING:-b} c", &env).unwrap(), "a b c");
        assert_eq!(expand("${EMPTY:-d}", &env).unwrap(), "d");
        assert_eq!(expand("$5 and $$", &env).unwrap(), "$5 and $$");
        assert_eq!(expand("${MISSING}", &env), Err(ExpandError::Unset("MISSING".into())));
        assert_eq!(expand("${SECRET:-x}", &env), Err(ExpandError::Forbidden("SECRET".into())));
        assert_eq!(expand("${OPEN", &env), Err(ExpandError::Malformed));
        assert_eq!(referenced_vars("Bearer ${TOKEN} ${X:-y}"), vec!["TOKEN", "X"]);
    }
}
