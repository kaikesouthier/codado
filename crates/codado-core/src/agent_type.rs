//! Agent types (docs/AGENT_TYPES.md): a Markdown file whose front matter says what an agent of the
//! type may use and must deliver, and whose text says how it works. Parsing, checking and writing
//! them; where the files are and who approved them is the daemon's (`agent_types.rs`).

use crate::protocol::AgentKind;
use crate::{Effort, ModelRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt::Write as _;

pub const MAX_NAME: usize = 32;
pub const MAX_DESCRIPTION: usize = 120;
/// Most characters of a type's text: it is in the first message of every agent of the type.
pub const MAX_INSTRUCTIONS: usize = 8_000;
/// Most models, tools and report parts a type names.
const MAX_LIST: usize = 40;
const MAX_PARTS: usize = 10;
const MAX_PART: usize = 40;
/// Largest file read.
pub const MAX_FILE: u64 = 64 * 1024;

/// One agent type, as its file says it (and as `meta.agent.type` keeps it for a running agent).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentType {
    pub name: String,
    /// When to use it.
    pub description: String,
    /// `explore` reads only, `general` has every tool.
    pub base: AgentKind,
    /// The first one that can be used; empty: the lead's (or the session's list decides).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelRef>,
    /// A model that holds at least this many tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The only tools it keeps of its base's (`mcp` or `mcp__<server>` for those of MCP servers);
    /// empty: all of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The parts its report must have.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub result: Vec<String>,
    /// Passing one is said, never enforced.
    #[serde(skip_serializing_if = "AgentTypeLimits::is_empty")]
    pub limits: AgentTypeLimits,
    /// Work in a git worktree of its own (`None`: the session's setting).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<bool>,
    /// How it works, in plain words.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instructions: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTypeLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u64>,
}

impl AgentTypeLimits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A name as it is compared: lower case, `-` for spaces and underscores.
pub fn type_name(raw: &str) -> String {
    raw.trim().to_lowercase().replace([' ', '_'], "-")
}

impl AgentType {
    /// Reads a type's file. `stem`: the file's name without `.md`, the type's name when the front
    /// matter gives none. The error is one plain line for the person who wrote it.
    pub fn parse(text: &str, stem: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let Some(rest) = text.strip_prefix("---\n") else {
            return Err("it must start with a line `---`, then name, description and so on, then `---`".into());
        };
        let end = rest.find("\n---\n").or_else(|| rest.ends_with("\n---").then(|| rest.len() - 4));
        let Some(end) = end else { return Err("the line `---` that ends its first part is missing".into()) };
        let body = rest.get(end + 5..).unwrap_or_default();
        let fields = front_matter(&rest[..end])?;
        let mut t = Self { name: stem.to_owned(), ..Self::default() };
        for (key, v) in fields {
            t.set(&key, v)?;
        }
        t.instructions = body.trim().to_owned();
        t.check()?;
        Ok(t)
    }

    fn set(&mut self, key: &str, v: Value) -> Result<(), String> {
        let bad = |what: &str| format!("`{key}` must be {what}");
        let text = |v: &Value| match v {
            Value::String(s) => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        if v.is_null() {
            return Ok(());
        }
        match key {
            "name" => self.name = text(&v).ok_or_else(|| bad("a name"))?,
            "description" => self.description = text(&v).ok_or_else(|| bad("one line of text"))?,
            "base" => {
                self.base = match v.as_str().map(str::trim) {
                    Some("explore") => AgentKind::Explore,
                    Some("general") => AgentKind::General,
                    _ => return Err(bad("explore (reads only) or general")),
                }
            }
            "models" | "model" => {
                self.models = list(&v).ok_or_else(|| bad("a list of provider/model"))?.iter().map(|m| m.parse().map_err(|e| format!("`{key}`: {e}"))).collect::<Result<_, String>>()?;
            }
            "context" => self.context = Some(tokens(&v).ok_or_else(|| bad("a size such as 256k"))?),
            "effort" => self.effort = Some(v.as_str().and_then(|s| s.trim().parse().ok()).ok_or_else(|| bad("off, low, high or max"))?),
            "tools" => self.tools = list(&v).ok_or_else(|| bad("a list of tool names"))?,
            "result" => self.result = list(&v).ok_or_else(|| bad("a list of the parts of the report"))?,
            "limits" => {
                let Value::Object(map) = &v else { return Err(bad("like {steps: 100, usd: 1, minutes: 30}")) };
                for (k, n) in map {
                    let n = n.as_f64().filter(|n| *n > 0.0 && n.is_finite()).ok_or_else(|| format!("`limits.{k}` must be a number above 0"))?;
                    match k.as_str() {
                        "steps" => self.limits.steps = Some(n as u64),
                        "usd" => self.limits.usd = Some(n),
                        "minutes" => self.limits.minutes = Some(n as u64),
                        _ => return Err(format!("`limits.{k}` is not known (steps, usd or minutes)")),
                    }
                }
            }
            "worktree" => self.worktree = Some(v.as_bool().ok_or_else(|| bad("true or false"))?),
            "run" if v.as_str() == Some("once") => {}
            "run" | "trigger" => return Err(format!("`{key}`: agents that take tasks from a list or watch something come later; leave it out")),
            _ => return Err(format!("`{key}` is not known (name, description, base, models, context, effort, tools, result, limits, worktree)")),
        }
        Ok(())
    }

    /// What must hold of every type, from a file or from the app's form. Names are put in their
    /// plain form.
    pub fn check(&mut self) -> Result<(), String> {
        self.name = type_name(&self.name);
        if self.name.is_empty() || self.name.len() > MAX_NAME || !self.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') || self.name.starts_with('-') {
            return Err(format!("the name must be 1 to {MAX_NAME} characters of a-z, 0-9 and -"));
        }
        self.description = self.description.split_whitespace().collect::<Vec<_>>().join(" ");
        match self.description.chars().count() {
            0 => return Err("a description is missing: one line that says when to use it".into()),
            n if n > MAX_DESCRIPTION => return Err(format!("the description has {n} characters, {MAX_DESCRIPTION} at most")),
            _ => {}
        }
        self.instructions = self.instructions.trim().to_owned();
        let n = self.instructions.chars().count();
        if n > MAX_INSTRUCTIONS {
            return Err(format!("the instructions have {n} characters, {MAX_INSTRUCTIONS} at most"));
        }
        for l in [&mut self.tools, &mut self.result] {
            let mut seen: Vec<String> = Vec::new();
            for s in l.iter().map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty()) {
                if !seen.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                    seen.push(s);
                }
            }
            *l = seen;
        }
        // What the user approves is what an agent reads: nothing they could not see.
        let models: Vec<String> = self.models.iter().map(ToString::to_string).collect();
        let texts = [&self.description, &self.instructions].into_iter().chain(&self.tools).chain(&self.result).chain(&models);
        if let Some(c) = texts.filter_map(|t| hidden_char(t)).next() {
            return Err(format!("it has a hidden character (U+{:04X}); remove it", c as u32));
        }
        if self.models.len() > MAX_LIST || self.tools.len() > MAX_LIST {
            return Err(format!("at most {MAX_LIST} models and {MAX_LIST} tools"));
        }
        if self.result.len() > MAX_PARTS || self.result.iter().any(|p| p.chars().count() > MAX_PART || p.contains(['<', '>', '[', ']', ','])) {
            return Err(format!("`result` takes up to {MAX_PARTS} short names, such as findings"));
        }
        if self.context.is_some_and(|c| !(1_000..=20_000_000).contains(&c)) {
            return Err("`context` must be a size such as 256k".into());
        }
        if self.limits.usd.is_some_and(|u| !u.is_finite() || u <= 0.0) || self.limits.steps == Some(0) || self.limits.minutes == Some(0) {
            return Err("`limits` are numbers above 0".into());
        }
        Ok(())
    }

    /// The file that says this.
    pub fn render(&self) -> String {
        let quoted = |s: &str| serde_json::to_string(s).unwrap_or_default();
        let list = |l: &[String]| l.iter().map(|s| if plain(s) { s.clone() } else { quoted(s) }).collect::<Vec<_>>().join(", ");
        let mut out = format!("---\nname: {}\ndescription: {}\nbase: {}\n", self.name, if plain_line(&self.description) { self.description.clone() } else { quoted(&self.description) }, self.base.as_str());
        if !self.models.is_empty() {
            let _ = writeln!(out, "models: [{}]", list(&self.models.iter().map(ToString::to_string).collect::<Vec<_>>()));
        }
        if let Some(c) = self.context {
            let _ = writeln!(out, "context: {}", if c % 1_000 == 0 { format!("{}k", c / 1_000) } else { c.to_string() });
        }
        if let Some(e) = self.effort {
            let _ = writeln!(out, "effort: {e}");
        }
        if !self.tools.is_empty() {
            let _ = writeln!(out, "tools: [{}]", list(&self.tools));
        }
        if !self.result.is_empty() {
            let _ = writeln!(out, "result: [{}]", list(&self.result));
        }
        if !self.limits.is_empty() {
            let l = &self.limits;
            let parts: Vec<String> = [l.steps.map(|n| format!("steps: {n}")), l.usd.map(|n| format!("usd: {n}")), l.minutes.map(|n| format!("minutes: {n}"))].into_iter().flatten().collect();
            let _ = writeln!(out, "limits: {{{}}}", parts.join(", "));
        }
        if let Some(w) = self.worktree {
            let _ = writeln!(out, "worktree: {w}");
        }
        let _ = write!(out, "---\n\n{}\n", self.instructions);
        out
    }

    /// The parts of its report that `text` does not have. A part is there when a line starts with
    /// its name, as a heading, in bold, numbered or as `Name:`.
    pub fn missing_parts(&self, text: &str) -> Vec<String> {
        let lines: Vec<String> = text.lines().map(|l| l.trim_start_matches(|c: char| !c.is_alphabetic()).to_lowercase()).collect();
        self.result
            .iter()
            .filter(|part| {
                let part = part.trim_start_matches(|c: char| !c.is_alphabetic()).to_lowercase();
                !lines.iter().any(|l| l.strip_prefix(&part).is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric())))
            })
            .cloned()
            .collect()
    }

    /// Whether a tool of its base is one it keeps.
    pub fn keeps_tool(&self, name: &str) -> bool {
        list_keeps(&self.tools, name)
    }
}

/// Whether a type's list of tools keeps one (an empty list keeps all).
pub fn list_keeps(tools: &[String], name: &str) -> bool {
    if tools.is_empty() || tools.iter().any(|t| t == name) {
        return true;
    }
    let mut mcp = tools.iter().filter(|t| *t == "mcp" || t.starts_with("mcp__")).peekable();
    match name.strip_prefix("mcp__") {
        Some(_) => mcp.any(|t| t == "mcp" || name.strip_prefix(t.as_str()).is_some_and(|rest| rest.starts_with("__"))),
        // The search that loads the tools of MCP servers.
        None => name == "mcp_search" && mcp.peek().is_some(),
    }
}

/// The first character of `text` nobody would see, or that turns the text around it (the app shows
/// the same ones written out: `visibleText`). A joiner inside an emoji or a word of a script that
/// needs it is fine.
fn hidden_char(text: &str) -> Option<char> {
    let hidden = |c: char| {
        matches!(c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
    };
    let chars: Vec<char> = text.chars().collect();
    let beside = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| !c.is_ascii() && !hidden(*c));
    chars.iter().enumerate().find(|(i, c)| hidden(**c) && !(matches!(c, '\u{200c}' | '\u{200d}') && beside(i.checked_sub(1)) && beside(Some(i + 1)))).map(|(_, c)| *c)
}

fn plain(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/' | '.' | ' ' | ':')) && !s.contains(": ") && !s.ends_with(':') && scalar(s).is_string()
}

fn plain_line(s: &str) -> bool {
    !s.starts_with(['"', '\'', '[', '{', '#', '-', '&', '*', '!', '|', '>', '%', '@', '`']) && !s.contains(" #") && !s.contains(": ") && !s.ends_with(':') && scalar(s).is_string()
}

fn list(v: &Value) -> Option<Vec<String>> {
    match v {
        Value::Array(items) => items.iter().map(|i| i.as_str().map(|s| s.trim().to_owned())).collect(),
        Value::String(s) => Some(s.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()),
        _ => None,
    }
}

/// `256k`, `1M`, `131072`.
fn tokens(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim().to_lowercase();
    let (number, unit) = match s.strip_suffix('k') {
        Some(n) => (n, 1_000.0),
        None => (s.strip_suffix('m')?, 1_000_000.0),
    };
    number.trim().parse::<f64>().ok().filter(|n| *n > 0.0 && n.is_finite()).map(|n| (n * unit) as u64)
}

/// The part of YAML these files need: `key: value`, `[a, b]` or `- a` lists, `{k: v}` or indented
/// maps, quotes and comments.
fn front_matter(text: &str) -> Result<Vec<(String, Value)>, String> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = without_comment(raw);
        if line.trim().is_empty() {
            continue;
        }
        let at = i + 2;
        let inner = line.trim();
        if line.starts_with([' ', '\t']) || inner.starts_with("- ") {
            let Some((_, value)) = out.last_mut() else { return Err(format!("line {at} belongs to nothing")) };
            if let Some(item) = inner.strip_prefix("- ") {
                match value {
                    Value::Null => *value = Value::Array(vec![scalar(item)]),
                    Value::Array(items) => items.push(scalar(item)),
                    _ => return Err(format!("line {at} is a list item where none belongs")),
                }
            } else if let Some((k, v)) = inner.split_once(':') {
                if value.is_null() {
                    *value = Value::Object(Map::new());
                }
                let Value::Object(map) = value else { return Err(format!("line {at} cannot be read")) };
                map.insert(k.trim().to_owned(), scalar(v));
            } else {
                return Err(format!("line {at} cannot be read"));
            }
            continue;
        }
        let Some((key, v)) = inner.split_once(':') else { return Err(format!("line {at} is not `name: value`")) };
        let key = key.trim().to_owned();
        if out.iter().any(|(k, _)| *k == key) {
            return Err(format!("`{key}` is there twice"));
        }
        let v = v.trim();
        let value = if v.is_empty() {
            Value::Null
        } else if let Some(items) = v.strip_prefix('[') {
            let items = items.strip_suffix(']').ok_or_else(|| format!("line {at}: the `]` is missing"))?;
            Value::Array(pieces(items).into_iter().map(|s| Value::String(text_of(s))).collect())
        } else if let Some(items) = v.strip_prefix('{') {
            let items = items.strip_suffix('}').ok_or_else(|| format!("line {at}: the `}}` is missing"))?;
            let mut map = Map::new();
            for p in pieces(items) {
                let (k, v) = p.split_once(':').ok_or_else(|| format!("line {at} cannot be read"))?;
                map.insert(k.trim().to_owned(), scalar(v));
            }
            Value::Object(map)
        } else {
            scalar(v)
        };
        out.push((key, value));
    }
    Ok(out)
}

/// The line without a ` # comment` outside quotes.
fn without_comment(line: &str) -> &str {
    let mut quote = None;
    let mut before = ' ';
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) if c == q && before != '\\' => quote = None,
            Some(_) => {}
            // A quote inside a word is an apostrophe.
            None if matches!(c, '"' | '\'') && matches!(before, ' ' | '[' | '{' | ',' | ':') => quote = Some(c),
            None if c == '#' && before.is_whitespace() => return &line[..i],
            None => {}
        }
        before = c;
    }
    line
}

/// Splits at commas outside quotes.
fn pieces(s: &str) -> Vec<&str> {
    let (mut out, mut start, mut quote) = (Vec::new(), 0, None);
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if c == ',' => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            None => {}
        }
    }
    out.push(&s[start..]);
    out.into_iter().map(str::trim).filter(|p| !p.is_empty()).collect()
}

fn text_of(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        return serde_json::from_str(s).unwrap_or_else(|_| s[1..s.len() - 1].to_owned());
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_owned()
}

fn scalar(s: &str) -> Value {
    let s = s.trim();
    match s {
        "" | "null" | "~" => return Value::Null,
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Ok(n) = s.parse::<u64>() {
        return n.into();
    }
    if let Some(n) = s.parse::<f64>().ok().filter(|n| n.is_finite()).and_then(serde_json::Number::from_f64) {
        return Value::Number(n);
    }
    Value::String(text_of(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_hidden_gets_in() {
        let t = |description: &str, instructions: &str| AgentType { name: "x".into(), description: description.into(), instructions: instructions.into(), ..AgentType::default() }.check();
        for hidden in ["tag \u{e0041}", "turn \u{202e}txt", "zero\u{200b}width", "join\u{200d}er", "esc \u{1b}[8m"] {
            assert!(t(hidden, "").unwrap_err().contains("hidden character"), "{hidden:?}");
            assert!(t("fine", hidden).is_err(), "{hidden:?}");
        }
        assert!(t("\u{1f469}\u{200d}\u{1f4bb} põe à prova", "One\n\n\ttwo \u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645} \u{2764}\u{fe0f}").is_ok());
        let tools = AgentType { name: "x".into(), description: "y".into(), tools: vec!["read\u{202e}".into()], ..AgentType::default() }.check();
        assert!(tools.is_err());
    }

    const FULL: &str = "---\nname: Code Reviewer\ndescription: Checks finished work for mistakes     # when to use it\nbase: explore\nmodels: [glm/x, \"deepseek/y\"]\ncontext: 256k\neffort: high\ntools:\n  - read\n  - grep\nresult: [verdict, findings, evidence]\nlimits: {steps: 100, usd: 0.5, minutes: 30}\nworktree: false\n---\n\nRead it all.\n\n---\nThen say so.\n";

    #[test]
    fn a_file_is_read_and_written_back_the_same() {
        let t = AgentType::parse(FULL, "x").unwrap();
        assert_eq!((t.name.as_str(), t.description.as_str(), t.base), ("code-reviewer", "Checks finished work for mistakes", AgentKind::Explore));
        assert_eq!(t.models.iter().map(ToString::to_string).collect::<Vec<_>>(), ["glm/x", "deepseek/y"]);
        assert_eq!((t.context, t.effort, t.worktree), (Some(256_000), Some(Effort::High), Some(false)));
        assert_eq!((t.tools.join(" "), t.result.len()), ("read grep".to_owned(), 3));
        assert_eq!(t.limits, AgentTypeLimits { steps: Some(100), usd: Some(0.5), minutes: Some(30) });
        assert_eq!(t.instructions, "Read it all.\n\n---\nThen say so.");
        assert_eq!(AgentType::parse(&t.render(), "other").unwrap(), t);
        assert_eq!(AgentType::parse(&FULL.replace('\n', "\r\n"), "x").unwrap(), t, "Windows line ends");

        let odd = AgentType { name: "odd".into(), description: "Say \"no\": it's #1, really".into(), result: vec!["what I did".into()], instructions: "Go.".into(), ..AgentType::default() };
        assert_eq!(AgentType::parse(&odd.render(), "x").unwrap(), odd);
        let digits = AgentType { name: "d".into(), description: "2027".into(), ..AgentType::default() };
        assert_eq!(AgentType::parse(&digits.render(), "x").unwrap().description, "2027");
        let bare = AgentType::parse("---\ndescription: Don't stop # ever\n---", "my type").unwrap();
        assert_eq!((bare.name.as_str(), bare.description.as_str(), bare.base), ("my-type", "Don't stop", AgentKind::General));
    }

    #[test]
    fn a_bad_file_says_what_is_wrong() {
        let err = |head: &str| AgentType::parse(&format!("---\n{head}\n---\nText"), "x").unwrap_err();
        for (head, says) in [
            ("name: x", "description is missing"),
            ("description: a\nbase: root", "explore (reads only) or general"),
            ("description: a\ncolor: red", "`color` is not known"),
            ("description: a\nmodels: [nope]", "`models`"),
            ("description: a\nname: ../evil", "the name must be"),
            ("description: a\ntools: [read", "`]` is missing"),
            ("description: a\nlimits: {steps: many}", "limits.steps"),
            ("description: a\nlimits: {eur: 3}", "limits.eur"),
            ("description: a\nrun: watch", "come later"),
            ("description: a\ndescription: b", "twice"),
            ("just words", "line 2"),
        ] {
            assert!(err(head).contains(says), "{head}: {}", err(head));
        }
        assert!(err(&format!("description: {}", "é".repeat(121))).contains("121 characters"));
        assert!(AgentType::parse("# Just a document", "x").unwrap_err().contains("---"));
        assert!(AgentType::parse("---\nname: x\n", "x").unwrap_err().contains("missing"));
    }

    #[test]
    fn the_parts_of_a_report_are_found_however_they_are_written() {
        let t = AgentType { result: vec!["verdict".into(), "What changed".into(), "evidence".into()], ..AgentType::default() };
        assert!(t.missing_parts("## Verdict\nGood.\n\n**What changed:** two files\n\n3. Evidence - see log").is_empty());
        assert_eq!(t.missing_parts("The verdict is good.\nEvidenced by tests.\n- what changed"), ["verdict", "evidence"]);
        assert!(AgentType::default().missing_parts("anything").is_empty());
    }

    #[test]
    fn tools_only_take_away() {
        let t = |tools: &[&str]| AgentType { tools: tools.iter().map(ToString::to_string).collect(), ..AgentType::default() };
        assert!(t(&[]).keeps_tool("shell") && t(&[]).keeps_tool("mcp__db__query"));
        assert!(t(&["read"]).keeps_tool("read") && !t(&["read"]).keeps_tool("shell") && !t(&["read"]).keeps_tool("mcp__db__query") && !t(&["read"]).keeps_tool("mcp_search"));
        assert!(t(&["mcp"]).keeps_tool("mcp__db__query") && t(&["mcp"]).keeps_tool("mcp_search") && !t(&["mcp"]).keeps_tool("read"));
        assert!(t(&["mcp__db"]).keeps_tool("mcp__db__query") && !t(&["mcp__db"]).keeps_tool("mcp__dbx__query"));
    }
}
