//! The page's accessibility tree as compact text with element refs:
//!
//! ```text
//! [e1] heading "Create account" level=1
//! form
//!   [e2] textbox "Email" required
//!   [e3] textbox "Password" password
//!   [e4] button "Create account"
//! [e5] link "Terms" → /terms
//! text "By signing up you agree"
//! ```
//!
//! Containers without meaning (`generic`, `none`) disappear and their children move up; text that
//! only repeats its control's name is left out; iframes are followed into their documents (also
//! cross-site ones, read through their own CDP sessions). Pure: the caller fetches the trees.

use serde_json::Value;
use std::collections::HashMap;

/// What the DOM says about a node that the accessibility tree does not.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DomInfo {
    pub tag: String,
    /// `type` of an `<input>`.
    pub input_type: Option<String>,
    pub href: Option<String>,
    /// For an `<iframe>`: the frame it holds.
    pub frame_id: Option<String>,
}

/// `(CDP session, backend node id)` → DOM facts.
pub(crate) type DomMap = HashMap<(String, i64), DomInfo>;

/// One frame's accessibility nodes (`Accessibility.getFullAXTree`).
pub(crate) struct AxFrame {
    pub session: String,
    pub frame_id: String,
    pub nodes: Vec<Value>,
}

pub(crate) struct Formatted {
    pub text: String,
    /// Lines left out past `max`.
    pub omitted: usize,
}

const SKIP_ROLES: &[&str] = &["generic", "none", "presentation", "InlineTextBox", "LineBreak", "LabelText", "strong", "emphasis", "Section", "time", "abbr", "Abbr", "MenuListPopup"];

const INTERACTIVE: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "option",
    "checkbox",
    "radio",
    "switch",
    "slider",
    "spinbutton",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "treeitem",
    "Iframe",
    "heading",
    "image",
    "img",
    "PopUpButton",
    "ToggleButton",
    "DisclosureTriangle",
    "summary",
];

fn prop<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get("properties")?.as_array()?.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(name))?.get("value")?.get("value")
}

fn field<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    node.get(name)?.get("value")?.as_str()
}

fn one_line(s: &str, max: usize) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    super::args::short(&collapsed, max)
}

fn quoted(s: &str, max: usize) -> String {
    format!("\"{}\"", one_line(s, max).replace('"', "'"))
}

pub(crate) struct Opts<'a> {
    pub query: Option<&'a str>,
    pub max: usize,
    /// Applied to every name, value and address before it is matched or shown (the session's
    /// secrets come out).
    pub redact: &'a dyn Fn(&str) -> String,
}

struct Walker<'a, 'f> {
    frames: &'a [AxFrame],
    dom: &'a DomMap,
    query: Option<String>,
    max: usize,
    redact: &'a dyn Fn(&str) -> String,
    out: Vec<String>,
    omitted: usize,
    assign: &'f mut dyn FnMut(&str, &str, i64) -> String,
    /// Frames already walked (a frame shown twice would loop).
    seen_frames: Vec<String>,
}

impl Walker<'_, '_> {
    fn push(&mut self, depth: usize, line: String) {
        if self.out.len() >= self.max {
            self.omitted += 1;
            return;
        }
        let indent = if self.query.is_some() { 0 } else { depth.min(20) * 2 };
        self.out.push(format!("{}{line}", " ".repeat(indent)));
    }

    fn frame(&mut self, index: usize, depth: usize) {
        let frame = &self.frames[index];
        self.seen_frames.push(frame.frame_id.clone());
        let by_id: HashMap<&str, &Value> = frame.nodes.iter().filter_map(|n| Some((n.get("nodeId")?.as_str()?, n))).collect();
        // The root: the node without a parent (the document).
        let Some(root) = frame.nodes.iter().find(|n| n.get("parentId").is_none()) else { return };
        self.node(index, root, &by_id, depth, None);
    }

    fn node(&mut self, fi: usize, node: &Value, by_id: &HashMap<&str, &Value>, depth: usize, parent_name: Option<&str>) {
        let session = self.frames[fi].session.clone();
        let frame_id = self.frames[fi].frame_id.clone();
        let role = field(node, "role").unwrap_or("");
        let name = (self.redact)(field(node, "name").unwrap_or(""));
        let name = name.trim();
        let ignored = node.get("ignored").and_then(Value::as_bool).unwrap_or(false);
        let backend = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let info = backend.and_then(|b| self.dom.get(&(session.clone(), b)));
        let mut child_depth = depth;
        let mut own_name = parent_name.map(str::to_owned);
        let skip = ignored || role.is_empty() || role == "RootWebArea" || SKIP_ROLES.contains(&role) || (role == "paragraph" && name.is_empty());
        if !skip {
            if role == "StaticText" {
                let text = name;
                let repeats = parent_name.is_some_and(|p| !p.is_empty() && p.contains(text));
                if !text.is_empty() && !repeats && self.matches(&["text", text]) {
                    self.push(depth, format!("text {}", quoted(text, 200)));
                }
                return;
            }
            let focusable = prop(node, "focusable").and_then(Value::as_bool).unwrap_or(false);
            let wants_ref = backend.is_some() && (INTERACTIVE.contains(&role) || focusable);
            let value = field(node, "value").map(str::to_owned).or_else(|| node.get("value").and_then(|v| v.get("value")).map(|v| v.to_string())).map(|v| (self.redact)(&v));
            let mut line = String::new();
            if wants_ref && let Some(b) = backend {
                line.push_str(&format!("[{}] ", (self.assign)(&session, &frame_id, b)));
            }
            let shown_role = if role == "Iframe" { "iframe" } else { role };
            line.push_str(shown_role);
            if !name.is_empty() {
                line.push(' ');
                line.push_str(&quoted(name, 100));
            }
            let password = info.is_some_and(|i| i.input_type.as_deref() == Some("password"));
            if password {
                line.push_str(" password");
            } else if let Some(v) = value.as_deref().filter(|v| !v.is_empty() && *v != name)
                && role != "link"
            {
                line.push_str(&format!(" value={}", quoted(v, 80)));
            }
            if let Some(level) = prop(node, "level").and_then(Value::as_i64) {
                line.push_str(&format!(" level={level}"));
            }
            match prop(node, "checked").and_then(Value::as_str) {
                Some("true") => line.push_str(" checked"),
                Some("false") => line.push_str(" unchecked"),
                Some("mixed") => line.push_str(" mixed"),
                _ => {}
            }
            for (p, word) in [("disabled", "disabled"), ("required", "required"), ("readonly", "readonly"), ("focused", "focused"), ("selected", "selected")] {
                if prop(node, p).and_then(Value::as_bool) == Some(true) && !(p == "readonly" && role != "textbox") {
                    line.push(' ');
                    line.push_str(word);
                }
            }
            if let Some(e) = prop(node, "expanded").and_then(Value::as_bool) {
                line.push_str(if e { " expanded" } else { " collapsed" });
            }
            if role == "link"
                && let Some(href) = info.and_then(|i| i.href.as_deref())
            {
                line.push_str(&format!(" → {}", one_line(&(self.redact)(href), 100)));
            }
            if self.matches(&[role, name, value.as_deref().unwrap_or("")]) {
                self.push(depth, line);
            }
            child_depth = depth + 1;
            // A field's text shows again as its child: once is enough.
            let said = format!("{name} {}", value.as_deref().unwrap_or("")).trim().to_owned();
            if !said.is_empty() {
                own_name = Some(said);
            }
            if role == "Iframe" {
                if let Some(fid) = info.and_then(|i| i.frame_id.clone())
                    && !self.seen_frames.contains(&fid)
                    && let Some(ci) = self.frames.iter().position(|f| f.frame_id == fid)
                {
                    self.frame(ci, child_depth);
                }
                return;
            }
        }
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            for c in children.iter().filter_map(Value::as_str) {
                if let Some(child) = by_id.get(c) {
                    self.node(fi, child, by_id, child_depth, own_name.as_deref());
                }
            }
        }
    }

    fn matches(&self, parts: &[&str]) -> bool {
        match &self.query {
            None => true,
            Some(q) => parts.iter().any(|p| p.to_lowercase().contains(q)),
        }
    }
}

/// Formats the frames (the first is the page itself). `assign` gives the ref of a node, keeping
/// the one it had in an earlier snapshot.
pub(crate) fn format(frames: &[AxFrame], dom: &DomMap, opts: &Opts<'_>, assign: &mut dyn FnMut(&str, &str, i64) -> String) -> Formatted {
    let mut w = Walker {
        frames,
        dom,
        query: opts.query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty()),
        max: opts.max.max(1),
        redact: opts.redact,
        out: Vec::new(),
        omitted: 0,
        assign,
        seen_frames: Vec::new(),
    };
    if !frames.is_empty() {
        w.frame(0, 0);
    }
    Formatted { text: w.out.join("\n"), omitted: w.omitted }
}

/// Reads `DOM.getDocument` (depth -1, pierce) into DOM facts for `session`.
pub(crate) fn dom_facts(session: &str, root: &Value, out: &mut DomMap) {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if let Some(b) = n.get("backendNodeId").and_then(Value::as_i64) {
            let tag = n.get("nodeName").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            if matches!(tag.as_str(), "input" | "a" | "iframe" | "frame" | "area") {
                let mut info = DomInfo { tag: tag.clone(), ..DomInfo::default() };
                if let Some(attrs) = n.get("attributes").and_then(Value::as_array) {
                    for pair in attrs.chunks(2) {
                        if let [Value::String(k), Value::String(v)] = pair {
                            match k.as_str() {
                                "type" => info.input_type = Some(v.to_ascii_lowercase()),
                                "href" => info.href = Some(v.clone()),
                                _ => {}
                            }
                        }
                    }
                }
                info.frame_id = n.get("frameId").and_then(Value::as_str).map(str::to_owned);
                out.insert((session.to_owned(), b), info);
            }
        }
        for key in ["children", "shadowRoots", "pseudoElements"] {
            if let Some(list) = n.get(key).and_then(Value::as_array) {
                stack.extend(list.iter());
            }
        }
        if let Some(doc) = n.get("contentDocument") {
            stack.push(doc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(id: &str, parent: Option<&str>, role: &str, name: &str, backend: i64, children: &[&str], props: Value) -> Value {
        let mut v = json!({"nodeId": id, "ignored": false, "role": {"type": "role", "value": role}, "name": {"type": "computedString", "value": name},
            "backendDOMNodeId": backend, "childIds": children, "properties": props});
        if let Some(p) = parent {
            v["parentId"] = json!(p);
        }
        v
    }

    fn page() -> (Vec<AxFrame>, DomMap) {
        let main = vec![
            n("1", None, "RootWebArea", "Sign up", 1, &["2", "3", "9", "11"], json!([])),
            n("2", Some("1"), "heading", "Create account", 10, &["21"], json!([{"name": "level", "value": {"type": "integer", "value": 1}}])),
            n("21", Some("2"), "StaticText", "Create account", 0, &[], json!([])),
            n("3", Some("1"), "generic", "", 11, &["4", "5", "6", "7", "8"], json!([])),
            n("4", Some("3"), "textbox", "Email", 13, &[], json!([{"name": "required", "value": {"type": "boolean", "value": true}}, {"name": "focusable", "value": {"type": "boolean", "value": true}}])),
            n("5", Some("3"), "textbox", "Password", 16, &[], json!([])),
            n("6", Some("3"), "checkbox", "Accept terms", 32, &[], json!([{"name": "checked", "value": {"type": "tristate", "value": "false"}}])),
            n("7", Some("3"), "button", "Create account", 33, &["71"], json!([])),
            n("71", Some("7"), "StaticText", "Create account", 0, &[], json!([])),
            n("8", Some("3"), "StaticText", "By signing up you agree", 0, &[], json!([])),
            n("9", Some("1"), "link", "Terms", 34, &[], json!([])),
            n("11", Some("1"), "Iframe", "", 36, &[], json!([])),
        ];
        let inner = vec![n("1", None, "RootWebArea", "", 1, &["2"], json!([])), n("2", Some("1"), "checkbox", "I'm not a robot", 5, &[], json!([]))];
        let mut dom = DomMap::new();
        dom.insert(("S".into(), 16), DomInfo { tag: "input".into(), input_type: Some("password".into()), ..Default::default() });
        dom.insert(("S".into(), 34), DomInfo { tag: "a".into(), href: Some("/terms".into()), ..Default::default() });
        dom.insert(("S".into(), 36), DomInfo { tag: "iframe".into(), frame_id: Some("F2".into()), ..Default::default() });
        (vec![AxFrame { session: "S".into(), frame_id: "F1".into(), nodes: main }, AxFrame { session: "C".into(), frame_id: "F2".into(), nodes: inner }], dom)
    }

    #[test]
    fn formats_a_page_with_refs_and_frames() {
        let (frames, dom) = page();
        let mut refs: Vec<(String, i64)> = Vec::new();
        let mut assign = |s: &str, _f: &str, b: i64| {
            refs.push((s.to_owned(), b));
            format!("e{}", refs.len())
        };
        let f = format(&frames, &dom, &Opts { query: None, max: 100, redact: &same }, &mut assign);
        let expected = "[e1] heading \"Create account\" level=1\n\
[e2] textbox \"Email\" required\n\
[e3] textbox \"Password\" password\n\
[e4] checkbox \"Accept terms\" unchecked\n\
[e5] button \"Create account\"\n\
text \"By signing up you agree\"\n\
[e6] link \"Terms\" → /terms\n\
[e7] iframe\n  [e8] checkbox \"I'm not a robot\"";
        assert_eq!(f.text, expected);
        assert_eq!(refs[7], ("C".to_owned(), 5), "the frame's node belongs to its own session");
        assert_eq!(f.omitted, 0);
    }

    fn same(t: &str) -> String {
        t.to_owned()
    }

    #[test]
    fn secrets_come_out_before_a_query_matches() {
        let secret = "Hunter\"2  is my pass";
        let nodes = vec![
            n("1", None, "RootWebArea", "Echo", 1, &["2", "3", "4"], json!([])),
            n("2", Some("1"), "textbox", "Shown", 5, &[], json!([])),
            n("3", Some("1"), "StaticText", &format!("Your password was {secret}"), 0, &[], json!([])),
            n("4", Some("1"), "link", "Again", 6, &[], json!([])),
        ];
        let mut nodes = nodes;
        nodes[1]["value"] = json!({"type": "string", "value": secret});
        let mut dom = DomMap::new();
        dom.insert(("S".into(), 6), DomInfo { tag: "a".into(), href: Some(format!("/again?p={}", secret.replace(' ', "%20").replace('"', "%22"))), ..Default::default() });
        let frames = vec![AxFrame { session: "S".into(), frame_id: "F1".into(), nodes }];
        let secrets = super::super::secrets::Secrets::default();
        secrets.add(secret);
        let redact = |t: &str| secrets.redact(t);
        let mut assign = |_: &str, _: &str, b: i64| format!("e{b}");
        let all = format(&frames, &dom, &Opts { query: None, max: 100, redact: &redact }, &mut assign);
        assert!(!all.text.contains("Hunter") && !all.text.contains("my pass"), "{}", all.text);
        assert!(all.text.contains("value=\"••••••••\"") && all.text.contains("Your password was ••••••••"), "{}", all.text);
        for probe in ["hunter", "my pass", "Hunter'2"] {
            let f = format(&frames, &dom, &Opts { query: Some(probe), max: 100, redact: &redact }, &mut assign);
            assert!(f.text.is_empty(), "a query is no oracle for the secret ({probe}): {}", f.text);
        }
    }

    #[test]
    fn query_and_max() {
        let (frames, dom) = page();
        let mut k = 0;
        let mut assign = |_: &str, _: &str, _: i64| {
            k += 1;
            format!("e{k}")
        };
        let f = format(&frames, &dom, &Opts { query: Some("ACCOUNT"), max: 100, redact: &same }, &mut assign);
        assert_eq!(f.text, "[e1] heading \"Create account\" level=1\n[e5] button \"Create account\"");
        let mut assign = |_: &str, _: &str, _: i64| "e0".to_owned();
        let f = format(&frames, &dom, &Opts { query: None, max: 3, redact: &same }, &mut assign);
        assert_eq!(f.text.lines().count(), 3);
        assert!(f.omitted >= 5);
    }

    #[test]
    fn reads_dom_facts_through_shadow_roots_and_frames() {
        let doc = json!({"backendNodeId": 1, "nodeName": "#document", "children": [
            {"backendNodeId": 2, "nodeName": "INPUT", "attributes": ["type", "Password", "name", "pw"]},
            {"backendNodeId": 3, "nodeName": "DIV", "shadowRoots": [{"backendNodeId": 4, "nodeName": "#document-fragment", "children": [
                {"backendNodeId": 5, "nodeName": "IFRAME", "frameId": "ABC", "attributes": ["src", "https://challenges.cloudflare.com/x"]}]}]},
            {"backendNodeId": 6, "nodeName": "IFRAME", "contentDocument": {"backendNodeId": 7, "nodeName": "#document", "children": [
                {"backendNodeId": 8, "nodeName": "A", "attributes": ["href", "/x"]}]}}
        ]});
        let mut m = DomMap::new();
        dom_facts("S", &doc, &mut m);
        assert_eq!(m[&("S".to_owned(), 2)].input_type.as_deref(), Some("password"));
        assert_eq!(m[&("S".to_owned(), 5)].frame_id.as_deref(), Some("ABC"));
        assert_eq!(m[&("S".to_owned(), 8)].href.as_deref(), Some("/x"));
    }
}
