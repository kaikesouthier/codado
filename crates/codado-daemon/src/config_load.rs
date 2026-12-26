//! Loading config.toml and .env files.

use anyhow::Context;
use codado_core::config::{Config, ProfileKind, ProviderConfig};
use std::collections::BTreeMap;
use std::path::Path;

/// Environment variable listing (comma-separated) the variables this process loaded from .env
/// files. The shell tool strips them from child processes so secrets never leak into commands.
pub const LOADED_SECRETS_VAR: &str = "CODADO_LOADED_SECRETS";

/// Optional extra .env file (in addition to `<config_dir>/.env`).
pub const ENV_FILE_VAR: &str = "CODADO_ENV_FILE";

/// Loads `config_dir/config.toml` (missing file = defaults; parse errors are returned), then
/// loads `config_dir/.env` and `$CODADO_ENV_FILE` into the process environment. Variables that are
/// already set stay as they are, except for the keys in `config_dir/.env`: that is where codado
/// saves a key the user enters, and an old one in the system's environment must not come back
/// at the next start (see [`is_saved_key`]).
pub fn load(config_dir: &Path) -> anyhow::Result<Config> {
    let config = load_config_file(&config_dir.join("config.toml"))?;

    let mut set = Vec::new();
    tighten_env_file(&config_dir.join(".env"));
    set.extend(load_env_file(&config_dir.join(".env"), false, |name| is_saved_key(name, &config))?);
    if let Some(extra) = std::env::var_os(ENV_FILE_VAR).filter(|v| !v.is_empty()) {
        set.extend(load_env_file(Path::new(&extra), true, |_| false)?);
    }
    record_loaded(&set);
    Ok(config)
}

/// Parses one config.toml. A missing file yields the defaults.
pub fn load_config_file(path: &Path) -> anyhow::Result<Config> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    parse_config(&text).with_context(|| format!("invalid configuration in {}", path.display()))
}

/// Parses config.toml contents (a leading UTF-8 BOM is tolerated).
///
/// A parse error names the line and column and says what is wrong, but never quotes the source:
/// the TOML library's own message prints the offending line, which may hold an API key or a header
/// value, and error text ends up in logs, notices and terminals.
///
/// `[providers]` extends the built-in providers (`deepseek`, `glm`, `openrouter`) rather than
/// replacing them: an entry with a new name adds a provider; an entry named after a built-in one
/// changes only the fields it sets, and the others keep following codado's defaults; an entry
/// that names another `profile` than the built-in one is a provider of its own and replaces it;
/// `enabled = false` removes a provider. Files of earlier versions, which spelled out every
/// built-in entry in full, read as before.
pub fn parse_config(text: &str) -> anyhow::Result<Config> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut config = toml::from_str::<Config>(text).map_err(|e| anyhow::anyhow!(describe_toml_error(text, &e)))?;
    let raw = toml::from_str::<toml::Table>(text).map_err(|e| anyhow::anyhow!(describe_toml_error(text, &e)))?;
    if let Some(toml::Value::Table(entries)) = raw.get("providers") {
        config.providers = with_builtin_providers(entries, std::mem::take(&mut config.providers))?;
    }
    Ok(config)
}

/// The entry a `[providers.<id>]` table of `profile` changes field by field: the built-in
/// provider `id` when it has that profile, else the defaults of every entry.
pub fn provider_base(id: &str, profile: ProfileKind) -> ProviderConfig {
    Config::default().providers.remove(id).filter(|b| b.profile == profile).unwrap_or_default()
}

/// The providers of a file whose `[providers]` table is `raw` (parsed as `parsed`), on top of the
/// built-in ones (see [`parse_config`]).
fn with_builtin_providers(
    raw: &toml::Table,
    parsed: BTreeMap<String, ProviderConfig>,
) -> anyhow::Result<BTreeMap<String, ProviderConfig>> {
    let mut out = Config::default().providers;
    for (id, cfg) in parsed {
        let entry = raw.get(&id).and_then(toml::Value::as_table);
        match entry.and_then(|e| e.get("enabled")) {
            None | Some(toml::Value::Boolean(true)) => {}
            Some(toml::Value::Boolean(false)) => {
                out.remove(&id);
                continue;
            }
            Some(_) => anyhow::bail!("providers.{id}.enabled: expected true or false"),
        }
        let merged = match (out.get(&id), entry) {
            (Some(builtin), Some(entry)) if !entry.contains_key("profile") || builtin.profile == cfg.profile => {
                let mut table = match toml::Value::try_from(builtin) {
                    Ok(toml::Value::Table(t)) => t,
                    _ => anyhow::bail!("providers.{id}: the built-in entry cannot be read"),
                };
                for (k, v) in entry.iter().filter(|(k, _)| k.as_str() != "enabled") {
                    table.insert(k.clone(), v.clone());
                }
                // The fields already passed the typed parse above, so this cannot fail on a value
                // (and its message would not quote one anyway).
                toml::Value::Table(table)
                    .try_into::<ProviderConfig>()
                    .map_err(|_| anyhow::anyhow!("providers.{id}: cannot be combined with the built-in entry"))?
            }
            _ => cfg,
        };
        out.insert(id, merged);
    }
    Ok(out)
}

/// Values shorter than this are not worth hiding from a message (and replacing them would mangle
/// the surrounding words).
const MIN_REDACTED_VALUE_LEN: usize = 4;

/// `line L, column C: <message>` without any text of the source. The message of a serde error can
/// repeat the value it rejected (`invalid type: string "sk-...", expected u32`): the text under the
/// error's span is cut out of it.
fn describe_toml_error(text: &str, e: &toml::de::Error) -> String {
    let mut message = e.message().to_owned();
    let mut place = String::new();
    if let Some(span) = e.span() {
        if let Some(covered) = text.get(span.clone()) {
            let value = covered.trim().trim_matches(['"', '\'']);
            // A bad key name is worth showing; a bad value is not.
            let keeps_name = message.starts_with("unknown field") || message.starts_with("missing field");
            if !keeps_name && value.len() >= MIN_REDACTED_VALUE_LEN {
                message = message.replace(value, "<value>");
            }
        }
        let before = text.get(..span.start).unwrap_or("");
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
        place = format!("line {line}, column {column}: ");
    }
    // A rejected enum value is quoted in a form the span replacement above does not always catch.
    const VARIANT: &str = "unknown variant `";
    if let Some(i) = message.find(VARIANT)
        && let Some(j) = message[i + VARIANT.len()..].find('`')
    {
        message = format!("{}unknown variant{}", &message[..i], &message[i + VARIANT.len() + j + 1..]);
    }
    format!("{place}{message}")
}

/// On Unix, codado's `.env` holds API keys: one that group or others can read (made by hand, or
/// under a loose umask) is made owner-only (0600), and the log says so. Returns the mode it had
/// when it changed it. Elsewhere it does nothing.
fn tighten_env_file(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).ok()?;
        let mode = meta.permissions().mode() & 0o777;
        if !meta.is_file() || mode & 0o077 == 0 || !codado_tools::privdir::owned_by_current_user(&meta) {
            return None;
        }
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Ok(()) => {
                tracing::warn!("{} could be read by other users (mode {mode:o}); it holds keys, so it is now owner-only (0600)", path.display());
                Some(mode)
            }
            Err(e) => {
                tracing::warn!("{} can be read by other users (mode {mode:o}) and could not be made owner-only: {e}", path.display());
                None
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether a variable of codado's own `.env` holds a key or token (by its name, or because a
/// provider names it in `api_key_env`), so that its value there wins over the environment's.
/// Anything else in the file (a proxy, a path) still gives way to the environment.
fn is_saved_key(name: &str, config: &Config) -> bool {
    let upper = name.to_ascii_uppercase();
    ["_KEY", "_TOKEN", "_SECRET"].iter().any(|s| upper.ends_with(s))
        || upper.starts_with("CODADO_MCP_")
        || config.providers.values().filter_map(|p| p.api_key_env.as_deref()).any(|v| {
            let v = v.trim();
            if cfg!(windows) { v.eq_ignore_ascii_case(name) } else { v == name }
        })
}

/// Loads one .env file into the environment and returns the names it set. A variable that is
/// already set is replaced only when `wins` says so and the file's value is not empty. A missing
/// file is an error only when `required`.
fn load_env_file(path: &Path, required: bool, wins: impl Fn(&str) -> bool) -> anyhow::Result<Vec<String>> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("cannot read env file {}", path.display())),
    };
    let mut set = Vec::new();
    for (key, value) in parse_env_file(&text) {
        let current = std::env::var_os(&key);
        if current.is_some() && (value.trim().is_empty() || !wins(&key)) {
            continue;
        }
        // `set_var` panics on a NUL byte (and the panic message prints the whole value) and the
        // system refuses over-long values. Such an entry is skipped; only its name is reported.
        if let Some(why) = unusable_value(&value) {
            tracing::warn!("skipping {key} from {}: its value {why}", path.display());
            continue;
        }
        // SAFETY: called once at daemon startup before any tool process is spawned; std's own
        // environment accessors synchronize with set_var, and the daemon does not read the
        // environment from foreign (C) code concurrently.
        unsafe { std::env::set_var(&key, &value) };
        if current.is_some_and(|c| !c.is_empty() && c != *value) {
            tracing::info!("{key} is also set in the environment; the key saved in {} is used", path.display());
        }
        set.push(key);
    }
    Ok(set)
}

/// The longest value the operating system accepts for an environment variable, in UTF-16 units
/// (the Windows limit, which is also a sane bound everywhere else).
const MAX_ENV_VALUE_UNITS: usize = 32_767;

/// Why `value` cannot go into the process environment, or `None` when it can. Never contains the
/// value.
fn unusable_value(value: &str) -> Option<&'static str> {
    if value.contains('\0') {
        Some("contains a NUL byte")
    } else if value.len() > MAX_ENV_VALUE_UNITS && value.encode_utf16().count() > MAX_ENV_VALUE_UNITS {
        Some("is too long")
    } else {
        None
    }
}

fn record_loaded(names: &[String]) {
    if names.is_empty() {
        return;
    }
    let mut all: Vec<String> = std::env::var(LOADED_SECRETS_VAR)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    for n in names {
        if !all.iter().any(|a| a == n) {
            all.push(n.clone());
        }
    }
    // SAFETY: see load_env_file.
    unsafe { std::env::set_var(LOADED_SECRETS_VAR, all.join(",")) };
}

/// Parses a dotenv file (KEY=VALUE, optional quotes, `#` comments, `export ` prefix).
///
/// - Double-quoted values support `\n`, `\r`, `\t`, `\"` and `\\` escapes and may span lines.
/// - Single-quoted values are literal and may span lines.
/// - Unquoted values are trimmed and end at a ` #` comment.
/// - Lines without `=` or with an invalid key are skipped. Later duplicates win.
pub fn parse_env_file(contents: &str) -> Vec<(String, String)> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut lines = contents.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    while let Some(raw) = lines.next() {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export").filter(|r| r.starts_with([' ', '\t'])).map_or(line, str::trim_start);
        let Some((key, rest)) = line.split_once('=') else { continue };
        let key = key.trim();
        if !valid_key(key) {
            continue;
        }
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(q @ ('"' | '\'' | '`')) => parse_quoted(&rest[1..], q, &mut lines),
            _ => parse_unquoted(rest),
        };
        if let Some(existing) = out.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value;
        } else {
            out.push((key.to_owned(), value));
        }
    }
    out
}

fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn parse_unquoted(rest: &str) -> String {
    let mut end = rest.len();
    let bytes = rest.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') {
            end = i;
            break;
        }
    }
    rest[..end].trim().to_owned()
}

/// Parses a quoted value starting right after the opening quote; continues onto following
/// lines until the closing quote. An unterminated quote takes everything up to the end of
/// the file (minus the quote).
fn parse_quoted<'a>(first: &'a str, quote: char, lines: &mut impl Iterator<Item = &'a str>) -> String {
    let mut value = String::new();
    let mut segment = first;
    loop {
        let mut chars = segment.char_indices().peekable();
        while let Some((_, c)) = chars.next() {
            if c == quote {
                return value;
            }
            if quote == '"' && c == '\\' {
                match chars.peek().map(|&(_, n)| n) {
                    Some('n') => value.push('\n'),
                    Some('r') => value.push('\r'),
                    Some('t') => value.push('\t'),
                    Some('"') => value.push('"'),
                    Some('\\') => value.push('\\'),
                    Some(other) => {
                        value.push('\\');
                        value.push(other);
                    }
                    None => {
                        value.push('\\');
                        continue;
                    }
                }
                chars.next();
                continue;
            }
            value.push(c);
        }
        match lines.next() {
            Some(next) => {
                value.push('\n');
                segment = next;
            }
            None => return value,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{Effort, ModelRef, PermissionMode};

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn dotenv_basic_forms() {
        let parsed = parse_env_file(
            "# comment\n\nA=1\nexport B = two words \nC=\"quoted # not comment\"\nD='single $X \\n'\nE=val # trailing\nF=\nG=a=b\n",
        );
        assert_eq!(
            parsed,
            kv(&[
                ("A", "1"),
                ("B", "two words"),
                ("C", "quoted # not comment"),
                ("D", "single $X \\n"),
                ("E", "val"),
                ("F", ""),
                ("G", "a=b"),
            ])
        );
    }

    #[test]
    fn dotenv_crlf_bom_escapes_and_multiline() {
        let parsed = parse_env_file("\u{feff}KEY=v\r\nESC=\"a\\nb\\t\\\"c\\\\\"\r\nML=\"line1\r\nline2\"\r\nSQ='x\ny'\n");
        assert_eq!(
            parsed,
            kv(&[("KEY", "v"), ("ESC", "a\nb\t\"c\\"), ("ML", "line1\nline2"), ("SQ", "x\ny")])
        );
    }

    #[test]
    fn dotenv_skips_garbage_and_handles_duplicates() {
        let parsed = parse_env_file("no equals here\n1BAD=x\n=empty\nexporter=keep\nexport\tT=tab\nDUP=1\nDUP=2\n  # indented comment\n");
        assert_eq!(parsed, kv(&[("exporter", "keep"), ("T", "tab"), ("DUP", "2")]));
    }

    #[test]
    fn dotenv_unterminated_quote_and_unicode() {
        assert_eq!(parse_env_file("U=\"héllo ✓"), kv(&[("U", "héllo ✓")]));
        assert_eq!(parse_env_file("U=日本語 # c"), kv(&[("U", "日本語")]));
        assert_eq!(parse_env_file("H=a#b"), kv(&[("H", "a#b")]));
        assert!(parse_env_file("").is_empty());
    }

    #[test]
    fn config_missing_file_is_default_and_errors_have_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = load_config_file(&dir.path().join("config.toml")).unwrap();
        assert_eq!(cfg, Config::default());

        let path = dir.path().join("config.toml");
        std::fs::write(&path, "default_model = 42\n").unwrap();
        let err = format!("{:#}", load_config_file(&path).unwrap_err());
        assert!(err.contains("config.toml"), "{err}");
    }

    #[test]
    fn toml_errors_never_quote_the_source() {
        let secret = "sk-live-0123456789abcdef";
        for text in [
            format!("[providers.x]\napi_key = \"{secret}\"\nmax_retries = \"{secret}\"\n"),
            format!("permission_mode = \"{secret}\"\n"),
            format!("[providers.x]\napi_key = \"{secret}\n"),
            format!("[providers.x]\nheaders = {{ Authorization = \"Bearer {secret}\" \n"),
            format!("[providers.x]\napi_key = {secret}\n"),
        ] {
            let err = format!("{:#}", parse_config(&text).unwrap_err());
            assert!(!err.contains(secret), "{err}");
            assert!(err.starts_with("line "), "{err}");
            assert!(!err.contains('^') && !err.contains('|'), "no source snippet in {err}");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), format!("limits = \"{secret}\"\n")).unwrap();
        let err = format!("{:#}", load_config_file(&dir.path().join("config.toml")).unwrap_err());
        assert!(err.contains("config.toml") && !err.contains(secret), "{err}");
        let err = format!("{:#}", parse_config("[limits]\nmax_steps = \"seven\"\n").unwrap_err());
        assert!(err.starts_with("line 2, column "), "{err}");
    }

    #[test]
    fn unusable_env_values_are_skipped_without_being_printed() {
        let dir = tempfile::tempdir().unwrap();
        let unique = format!("CODADO_TEST_BAD_{}", std::process::id());
        let (nul, long, fine) = (format!("{unique}_NUL"), format!("{unique}_LONG"), format!("{unique}_FINE"));
        std::fs::write(
            dir.path().join(".env"),
            format!("{nul}=secret-a\0tail\n{long}={}\n{fine}=ok\n", "x".repeat(40_000)),
        )
        .unwrap();
        let set = load_env_file(&dir.path().join(".env"), false, |_| false).unwrap();
        assert_eq!(set, vec![fine.clone()]);
        assert!(std::env::var_os(&nul).is_none() && std::env::var_os(&long).is_none());
        assert_eq!(std::env::var(&fine).unwrap(), "ok");
        assert_eq!(unusable_value("a\0b"), Some("contains a NUL byte"));
        // Counted in UTF-16 units: 20 000 two-byte characters fit, 20 000 astral ones do not.
        assert_eq!(unusable_value(&"é".repeat(20_000)), None);
        assert_eq!(unusable_value(&"😀".repeat(20_000)), Some("is too long"));
    }

    #[test]
    fn config_partial_toml_merges_defaults() {
        let cfg = parse_config(
            "\u{feff}default_model = \"glm/glm-5.3\"\ndefault_effort = \"max\"\npermission_mode = \"accept_edits\"\n[limits]\nmax_steps = 7\n[providers.local]\nbase_url = \"http://localhost:1234/v1\"\n",
        )
        .unwrap();
        assert_eq!(cfg.default_model, ModelRef::new("glm", "glm-5.3"));
        assert_eq!(cfg.default_effort, Effort::Max);
        assert_eq!(cfg.permission_mode, PermissionMode::AcceptEdits);
        assert_eq!(cfg.limits.max_steps, 7);
        // Keys the file leaves out keep their defaults.
        assert_eq!(cfg.limits.delta_flush_ms, Config::default().limits.delta_flush_ms);
        assert_eq!(cfg.providers["local"].base_url, "http://localhost:1234/v1");
        assert!(parse_config("default_model = \"nope\"").is_err());
    }

    #[test]
    fn providers_extend_the_built_in_ones() {
        let builtin = Config::default().providers;
        // A new name adds a provider next to the built-in ones.
        let cfg = parse_config("[providers.local]\nbase_url = \"http://localhost:1234/v1\"\n").unwrap();
        assert_eq!(cfg.providers.len(), builtin.len() + 1);
        for (id, b) in &builtin {
            assert_eq!(&cfg.providers[id], b, "{id}");
        }
        // A built-in name changes only the fields it sets (its profile spelled out or not).
        for text in ["[providers.openrouter]\ncurate_models = false\n", "[providers.openrouter]\nprofile = \"openrouter\"\ncurate_models = false\n"] {
            let cfg = parse_config(text).unwrap();
            assert_eq!(cfg.providers["openrouter"], ProviderConfig { curate_models: false, ..builtin["openrouter"].clone() }, "{text}");
        }
        // Another profile: a provider of its own under that name, without the built-in's fields.
        let cfg = parse_config("[providers.openrouter]\nprofile = \"openai_compat\"\nbase_url = \"https://or.example/v1\"\n").unwrap();
        assert_eq!(cfg.providers["openrouter"], ProviderConfig { base_url: "https://or.example/v1".into(), ..ProviderConfig::default() });
        // `enabled = false` removes one, built-in or not; anything but a boolean is an error.
        let cfg = parse_config("[providers.glm]\nenabled = false\n[providers.local]\nbase_url = \"http://localhost:1/v1\"\nenabled = false\n").unwrap();
        assert!(!cfg.providers.contains_key("glm") && !cfg.providers.contains_key("local"), "{:?}", cfg.providers.keys());
        assert_eq!(parse_config("[providers.glm]\nenabled = true\n").unwrap().providers["glm"], builtin["glm"]);
        let e = parse_config("[providers.glm]\nenabled = \"no\"\n").unwrap_err().to_string();
        assert!(e.contains("providers.glm.enabled"), "{e}");
        assert_eq!(parse_config("[providers]\n").unwrap().providers, builtin);
        // A bad value in an entry is reported with its place, as before.
        let e = parse_config("[providers.openrouter]\nmax_retries = \"sk-not-a-number-1234\"\n").unwrap_err().to_string();
        assert!(e.starts_with("line 2") && !e.contains("sk-not-a-number"), "{e}");
    }

    #[test]
    fn files_of_earlier_versions_read_as_before() {
        // Earlier versions wrote every provider in effect out in full on the first add, through
        // `toml::to_string` (a changed OpenRouter filter, a removed `glm`, an added provider).
        let mut providers = Config::default().providers;
        providers.remove("glm");
        providers.get_mut("openrouter").unwrap().model_filter = vec!["z-ai/".into()];
        providers.insert("groq".into(), ProviderConfig { preset: Some("groq".into()), base_url: "https://api.groq.com/openai/v1".into(), api_key_env: Some("GROQ_API_KEY".into()), ..ProviderConfig::default() });
        let mut table = toml::Table::new();
        table.insert("providers".into(), toml::Value::try_from(&providers).unwrap());
        let old = toml::to_string(&table).unwrap();
        let cfg = parse_config(&old).unwrap();
        for (id, p) in &providers {
            assert_eq!(&cfg.providers[id], p, "{id}");
        }
        // The one thing that reads differently: a built-in provider such a file leaves out is
        // back (removing it now writes `enabled = false`).
        assert_eq!(cfg.providers["glm"], Config::default().providers["glm"]);
    }

    #[test]
    fn env_files_do_not_override_and_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let unique = format!("CODADO_TEST_{}", std::process::id());
        let preset = format!("{unique}_PRESET");
        let fresh = format!("{unique}_FRESH");
        // SAFETY: test-only, unique variable names.
        unsafe { std::env::set_var(&preset, "original") };
        std::fs::write(dir.path().join(".env"), format!("{preset}=fromfile\n{fresh}=secret\n")).unwrap();
        let set = load_env_file(&dir.path().join(".env"), false, |_| false).unwrap();
        assert_eq!(set, vec![fresh.clone()]);
        assert_eq!(std::env::var(&preset).unwrap(), "original");
        assert_eq!(std::env::var(&fresh).unwrap(), "secret");
        record_loaded(&set);
        let loaded = std::env::var(LOADED_SECRETS_VAR).unwrap();
        assert!(loaded.split(',').any(|n| n == fresh), "{loaded}");
        assert!(!loaded.split(',').any(|n| n == preset));

        assert!(load_env_file(&dir.path().join("missing.env"), false, |_| false).unwrap().is_empty());
        let err = format!("{:#}", load_env_file(&dir.path().join("missing.env"), true, |_| false).unwrap_err());
        assert!(err.contains("missing.env"), "{err}");
    }

    #[test]
    fn a_key_saved_in_codado_wins_over_an_old_one_in_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let unique = format!("CODADO_TEST_WINS_{}", std::process::id());
        let name = |s: &str| format!("{unique}{s}");
        let (key, named, other, empty) = (name("_API_KEY"), name("_NAMED"), name("_PROXY"), name("_EMPTY_API_KEY"));
        for v in [&key, &named, &other, &empty] {
            // SAFETY: test-only, unique variable names.
            unsafe { std::env::set_var(v, "old") };
        }
        std::fs::write(dir.path().join("config.toml"), format!("[providers.x]\nbase_url = \"http://localhost:1/v1\"\napi_key_env = \"{named}\"\n")).unwrap();
        std::fs::write(dir.path().join(".env"), format!("{key}=\"new\"\n{named}=new\n{other}=new\n{empty}=\n")).unwrap();
        load(dir.path()).unwrap();
        let value = |v: &str| std::env::var(v).unwrap();
        assert_eq!((value(&key), value(&named)), ("new".to_owned(), "new".to_owned()));
        // Not a key, or nothing saved: the environment's value stays.
        assert_eq!((value(&other), value(&empty)), ("old".to_owned(), "old".to_owned()));
        // The replaced ones are kept from child processes like any key codado loaded.
        let loaded = std::env::var(LOADED_SECRETS_VAR).unwrap();
        assert!(loaded.split(',').any(|n| n == key) && loaded.split(',').any(|n| n == named), "{loaded}");
        assert!(!loaded.split(',').any(|n| n == other || n == empty), "{loaded}");
    }

    #[test]
    fn an_env_file_others_can_read_is_made_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        std::fs::write(&env, "K=v\n").unwrap();
        assert_eq!(tighten_env_file(&dir.path().join("missing")), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(tighten_env_file(&env), Some(0o644));
            assert_eq!(std::fs::metadata(&env).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Owner-only already (or not Unix): left alone.
        assert_eq!(tighten_env_file(&env), None);
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "K=v\n");
    }
}
