//! Finding captchas on a page, telling whether they passed, and the page scripts that hand a
//! solved token to the page.
//!
//! Detection reads the DOM through the DevTools protocol with shadow roots pierced (Turnstile
//! draws its iframe inside a closed shadow root no page script can open): the widgets' iframes
//! (`challenges.cloudflare.com`, `google.com/recaptcha/…/anchor`, `hcaptcha.com …frame=checkbox`),
//! their `data-sitekey` containers, their response fields, and the marks of the Cloudflare
//! "Just a moment" page. Pure: the caller fetches the document.

use super::solver::Kind;
use serde_json::Value;

/// A widget's iframe on the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub backend: i64,
    pub src: String,
}

/// What is on the page.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Detected {
    pub kind: Option<Kind>,
    pub site_key: Option<String>,
    /// The widget's own iframe (its checkbox), when it has one.
    pub widget: Option<Frame>,
    /// A challenge iframe (reCAPTCHA's image grid, hCaptcha's puzzle), when present.
    pub challenge: Option<Frame>,
    /// A response field already holds a token.
    pub passed: bool,
    /// `data-action` of the widget.
    pub action: Option<String>,
    /// `data-callback` of the widget (a global function name).
    pub callback: Option<String>,
    /// `backendNodeId`s of Turnstile response inputs (filled through the protocol: they may sit
    /// in a closed shadow root).
    pub turnstile_inputs: Vec<i64>,
    /// The widget's own checkbox (a `checkbox` input or a `role="checkbox"` element that names
    /// itself as the check), when the page's DOM exposes it. A widget that exposes one can be
    /// clicked rather than solved; `None` when it draws its box where the page's DOM cannot see it
    /// (a cross-origin frame), which is why the click itself goes through the accessibility tree.
    pub checkbox: Option<i64>,
}

impl Detected {
    pub(crate) fn found(&self) -> bool {
        self.kind.is_some()
    }

    /// One line for the model.
    pub(crate) fn describe(&self) -> String {
        let Some(kind) = self.kind else { return "No captcha found on the page.".to_owned() };
        let mut s = format!("Captcha on this page: {}", kind.label());
        if let Some(k) = &self.site_key {
            s.push_str(&format!(", site key {}", super::args::short(k, 14)));
        }
        s.push_str(if self.passed {
            " — passed."
        } else if self.challenge.is_some() {
            " — a challenge (images or puzzle) is open."
        } else {
            " — waiting."
        });
        s
    }
}

fn attrs(n: &Value) -> Vec<(&str, &str)> {
    n.get("attributes")
        .and_then(Value::as_array)
        .map(|a| a.chunks(2).filter_map(|p| Some((p.first()?.as_str()?, p.get(1)?.as_str()?))).collect())
        .unwrap_or_default()
}

fn attr<'a>(n: &'a Value, name: &str) -> Option<&'a str> {
    n.get("attributes")?.as_array()?.chunks(2).find(|p| p.first().and_then(Value::as_str) == Some(name))?.get(1)?.as_str()
}

/// Whether a checkbox says it is the browser check's own ("Verify you are human", "I'm not a
/// robot", a Turnstile or reCAPTCHA box): a page's own box ("Remember me") says nothing of the
/// kind, and is never clicked in its place.
fn names_the_check(n: &Value) -> bool {
    let words = ["verify", "human", "robot", "captcha", "turnstile", "recaptcha", "challenge"];
    ["aria-label", "title", "name", "id", "class"].iter().any(|k| {
        attr(n, k).is_some_and(|v| {
            let v = v.to_ascii_lowercase();
            words.iter().any(|w| v.contains(w))
        })
    })
}

/// The titles Cloudflare's interstitial ("Just a moment…", "Attention Required!") shows.
fn is_moment(title: &str) -> bool {
    let t = title.trim().to_lowercase();
    t.starts_with("just a moment") || t.starts_with("attention required")
}

fn turnstile_key(s: &str) -> Option<String> {
    s.split(['/', '?', '&', '=', '#']).find(|seg| seg.len() >= 18 && seg.as_bytes()[1] == b'x' && (b'0'..=b'3').contains(&seg.as_bytes()[0]) && seg[2..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).map(str::to_owned)
}

fn query_param(src: &str, name: &str) -> Option<String> {
    let q = src.split_once('?').map(|(_, q)| q).unwrap_or("");
    let q = q.replace('#', "&");
    q.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_owned()).filter(|v| !v.is_empty())
}

fn hash_param(src: &str, name: &str) -> Option<String> {
    let h = src.split_once('#').map(|(_, h)| h)?;
    h.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_owned()).filter(|v| !v.is_empty())
}

/// An element with a `data-sitekey` (a widget's container).
#[derive(Clone)]
struct KeyedWidget {
    class: String,
    key: String,
    action: Option<String>,
    callback: Option<String>,
    size: Option<String>,
}

/// Reads a document from `DOM.getDocument {depth: -1, pierce: true}`.
pub(crate) fn detect(doc: &Value) -> Detected {
    let mut d = Detected::default();
    let mut interstitial = false;
    let mut title = String::new();
    let mut turnstile: Option<Frame> = None;
    let mut anchor: Option<(Frame, bool, bool)> = None; // frame, invisible, enterprise
    let mut bframe: Option<Frame> = None;
    let mut hcap: Option<Frame> = None;
    let mut hcap_challenge: Option<Frame> = None;
    let mut v3: Option<(String, bool)> = None;
    let mut sitekey_attr: Vec<KeyedWidget> = Vec::new();
    let mut recaptcha_passed = false;
    let mut stack = vec![doc];
    let mut in_title = false;
    while let Some(n) = stack.pop() {
        let name = n.get("nodeName").and_then(Value::as_str).unwrap_or("").to_ascii_uppercase();
        let backend = n.get("backendNodeId").and_then(Value::as_i64).unwrap_or(0);
        match name.as_str() {
            "IFRAME" => {
                let src = attr(n, "src").unwrap_or("").to_owned();
                let f = Frame { backend, src: src.clone() };
                if src.contains("challenges.cloudflare.com") {
                    turnstile.get_or_insert(f);
                } else if src.contains("/recaptcha/") && src.contains("/anchor") {
                    let invisible = query_param(&src, "size").as_deref() == Some("invisible");
                    anchor.get_or_insert((f, invisible, src.contains("/enterprise/")));
                } else if src.contains("/recaptcha/") && src.contains("/bframe") {
                    bframe.get_or_insert(f);
                } else if src.contains("hcaptcha.com") && src.contains("frame=checkbox") {
                    if attr(n, "data-hcaptcha-response").is_some_and(|v| !v.is_empty()) {
                        d.passed = true;
                    }
                    hcap.get_or_insert(f);
                } else if src.contains("hcaptcha.com") && src.contains("frame=challenge") {
                    hcap_challenge.get_or_insert(f);
                }
            }
            "INPUT" if attr(n, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox")) => {
                if names_the_check(n) {
                    d.checkbox.get_or_insert(backend);
                }
            }
            "DIV" | "SPAN" | "BUTTON" if attr(n, "role") == Some("checkbox") => {
                if names_the_check(n) {
                    d.checkbox.get_or_insert(backend);
                }
            }
            "SCRIPT" => {
                if let Some(src) = attr(n, "src") {
                    if src.contains("/cdn-cgi/challenge-platform/") && !src.contains("/turnstile/") {
                        interstitial = true;
                    }
                    if (src.contains("recaptcha/api.js") || src.contains("recaptcha/enterprise.js"))
                        && let Some(k) = query_param(src, "render").filter(|k| k != "explicit" && k != "onload")
                    {
                        v3 = Some((k, src.contains("enterprise.js")));
                    }
                }
            }
            "INPUT" => {
                let n_attr = attr(n, "name").unwrap_or("");
                if n_attr == "cf-turnstile-response" || (n_attr.ends_with("_response") && attr(n, "id").is_some_and(|i| i.starts_with("cf-chl-widget"))) {
                    d.turnstile_inputs.push(backend);
                    if attr(n, "value").is_some_and(|v| v.len() > 20) {
                        d.passed = true;
                    }
                }
            }
            "TITLE" => in_title = true,
            "#text" if in_title => {
                title = n.get("nodeValue").and_then(Value::as_str).unwrap_or("").trim().to_owned();
                in_title = false;
            }
            _ => {}
        }
        if let Some(key) = attr(n, "data-sitekey") {
            let class = attr(n, "class").unwrap_or("").to_owned();
            sitekey_attr.push(KeyedWidget {
                class,
                key: key.to_owned(),
                action: attr(n, "data-action").map(str::to_owned),
                callback: attr(n, "data-callback").map(str::to_owned),
                size: attr(n, "data-size").map(str::to_owned),
            });
        }
        if name == "TEXTAREA" && attr(n, "name") == Some("g-recaptcha-response") && attrs(n).iter().any(|(k, v)| *k == "value" && v.len() > 20) {
            recaptcha_passed = true;
        }
        if name == "#text"
            && let Some(t) = n.get("nodeValue").and_then(Value::as_str)
            && t.contains("_cf_chl_opt")
        {
            interstitial = true;
        }
        for key in ["children", "shadowRoots"] {
            if let Some(list) = n.get(key).and_then(Value::as_array) {
                // Reverse so the walk keeps document order (first iframe wins).
                stack.extend(list.iter().rev());
            }
        }
        if let Some(doc) = n.get("contentDocument") {
            stack.push(doc);
        }
    }
    let is_moment = is_moment(&title);
    let attr_for = |needle: &str| sitekey_attr.iter().find(|w| w.class.contains(needle)).cloned();
    if (interstitial && (turnstile.is_some() || is_moment)) || (is_moment && turnstile.is_some()) {
        d.kind = Some(Kind::CloudflareChallenge);
        d.site_key = turnstile.as_ref().and_then(|f| turnstile_key(&f.src));
        d.widget = turnstile;
    } else if let Some(f) = turnstile.clone().or_else(|| attr_for("cf-turnstile").map(|_| Frame { backend: 0, src: String::new() })) {
        d.kind = Some(Kind::Turnstile);
        let a = attr_for("cf-turnstile");
        d.site_key = a.as_ref().map(|a| a.key.clone()).or_else(|| turnstile_key(&f.src));
        d.action = a.as_ref().and_then(|a| a.action.clone());
        d.callback = a.as_ref().and_then(|a| a.callback.clone());
        d.widget = turnstile;
    } else if let Some((f, invisible, enterprise)) = anchor.clone().filter(|(_, inv, _)| !inv || v3.is_none()) {
        d.kind = Some(Kind::RecaptchaV2 { invisible, enterprise });
        let a = attr_for("g-recaptcha");
        d.site_key = query_param(&f.src, "k").or_else(|| a.as_ref().map(|a| a.key.clone()));
        d.action = a.as_ref().and_then(|a| a.action.clone());
        d.callback = a.as_ref().and_then(|a| a.callback.clone());
        d.challenge = bframe;
        d.widget = (!invisible).then_some(f);
        d.passed |= recaptcha_passed;
    } else if let Some(f) = hcap.clone().or_else(|| attr_for("h-captcha").map(|_| Frame { backend: 0, src: String::new() })) {
        d.kind = Some(Kind::HCaptcha);
        d.site_key = hash_param(&f.src, "sitekey").or_else(|| attr_for("h-captcha").map(|a| a.key));
        d.challenge = hcap_challenge;
        d.widget = hcap;
    } else if let Some((key, enterprise)) = v3 {
        d.kind = Some(Kind::RecaptchaV3 { enterprise });
        d.site_key = Some(key);
        d.passed |= recaptcha_passed;
    } else if let Some(a) = attr_for("g-recaptcha") {
        d.kind = Some(Kind::RecaptchaV2 { invisible: a.size.as_deref() == Some("invisible"), enterprise: false });
        d.site_key = Some(a.key);
        d.action = a.action;
        d.callback = a.callback;
        d.passed |= recaptcha_passed;
    }
    if d.widget.as_ref().is_some_and(|w| w.backend == 0) {
        d.widget = None;
    }
    // The box is only used with a widget on the page; a backend id of 0 names nothing.
    d.checkbox = d.checkbox.filter(|b| *b != 0 && d.kind.is_some());
    d
}

/// Isolated-world check of the response fields script-set values live in (a textarea's value is
/// not an attribute): `true` when a reCAPTCHA or hCaptcha token is there.
pub(crate) const TOKEN_PRESENT_JS: &str = r#"(() => {
  const long = (e) => (e && typeof e.value === 'string' && e.value.length > 20);
  return [...document.querySelectorAll('textarea[name="g-recaptcha-response"], textarea[name="h-captcha-response"], input[name="cf-turnstile-response"]')].some(long);
})()"#;

/// Main-world script (one argument: `[token, kind, callbackName]`) that hands a solved token to
/// the page: fills every response field and calls the widget's callback (`data-callback`, the
/// callback registered with `grecaptcha.render` or `turnstile.render`). Returns what it did.
pub(crate) fn inject_js(token: &str, kind: Kind, callback: Option<&str>) -> String {
    let args = serde_json::json!([token, kind.id(), callback.unwrap_or("")]);
    format!(
        r#"(([token, kind, cbName]) => {{
  const did = [];
  const fill = (sel) => document.querySelectorAll(sel).forEach((e) => {{ e.value = token; did.push('field'); }});
  if (kind.startsWith('recaptcha')) {{
    fill('textarea[name="g-recaptcha-response"], textarea.g-recaptcha-response');
    if (kind === 'recaptcha_v3') {{
      for (const g of [window.grecaptcha, window.grecaptcha && window.grecaptcha.enterprise]) {{
        if (g) {{ g.execute = () => Promise.resolve(token); g.getResponse = () => token; did.push('execute'); }}
      }}
    }}
  }} else if (kind === 'hcaptcha') {{
    fill('textarea[name="h-captcha-response"], textarea[name="g-recaptcha-response"]');
  }} else {{
    fill('input[name="cf-turnstile-response"]');
  }}
  const call = (f) => {{ try {{ f(token); did.push('callback'); return true; }} catch (e) {{ did.push('callback failed: ' + e); return true; }} }};
  const named = (n) => n && n.split('.').reduce((o, k) => (o ? o[k] : undefined), window);
  if (cbName && typeof named(cbName) === 'function') {{ call(named(cbName)); return did; }}
  const cfg = window.___grecaptcha_cfg;
  if (kind.startsWith('recaptcha') && cfg && cfg.clients) {{
    const seen = new Set();
    const walk = (o, depth) => {{
      if (!o || typeof o !== 'object' || depth > 5 || seen.has(o)) return false;
      seen.add(o);
      for (const k of Object.keys(o)) {{
        const v = o[k];
        if (k === 'callback') {{
          if (typeof v === 'function') return call(v);
          if (typeof v === 'string' && typeof named(v) === 'function') return call(named(v));
        }}
        if (walk(v, depth + 1)) return true;
      }}
      return false;
    }};
    for (const c of Object.values(cfg.clients)) if (walk(c, 0)) break;
  }}
  return did;
}})({args})"#
    )
}

/// The hand-off bar (isolated world; one argument, the message). It lives in a closed shadow root
/// the page's scripts cannot reach, and is found again by a reference only codado's world holds
/// (a page element with the same id changes nothing). A click counts only when it is real (not
/// one a page script fakes) and lands on the bar as the user sees it: on top at that point, the
/// bar and the page around it neither hidden nor see-through. `window.__codadoHandoff` holds the
/// answer for the poll.
///
/// Until the user takes the page over (`taken`), the bar offers that too: codado then lets go of
/// the page (see `engine::let_go`) and the bar says so.
pub(crate) fn handoff_bar_js(message: &str, taken: bool) -> String {
    let msg = serde_json::to_string(message).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"((msg, taken) => {{
  if (window.__codadoHandoff) return window.__codadoHandoff;
  const mode = taken ? 'taken' : 'watched';
  let host = window.__codadoHandoffHost;
  if (host && host.isConnected && host.__codadoMode === mode) return null;
  if (host) host.remove();
  host = document.createElement('div');
  host.id = '__codado_handoff';
  host.__codadoMode = mode;
  host.setAttribute('style', 'all:initial;display:block;position:fixed;z-index:2147483647;left:50%;top:8px;transform:translateX(-50%)');
  const root = host.attachShadow({{mode: 'closed'}});
  const bar = document.createElement('div');
  bar.setAttribute('style', 'all:initial;display:flex;gap:10px;align-items:center;padding:8px 10px 8px 14px;background:#1f2937;color:#f9fafb;border-radius:10px;box-shadow:0 6px 24px rgba(0,0,0,.35);font:14px system-ui,-apple-system,Segoe UI,sans-serif;max-width:90vw');
  const seen = (e, b) => {{
    if (!e.isTrusted || !host.isConnected || document.elementFromPoint(e.clientX, e.clientY) !== host) return false;
    const r = b.getBoundingClientRect();
    if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) return false;
    for (let el = host; el; el = el.parentElement) {{
      const s = getComputedStyle(el);
      if (s.display === 'none' || s.visibility !== 'visible' || Number(s.opacity) < 0.99 || (el !== host && (s.filter !== 'none' || s.clipPath !== 'none'))) return false;
    }}
    return true;
  }};
  const text = document.createElement('span');
  text.textContent = taken
    ? 'codado stopped watching this page: ' + msg + '. If a check keeps verifying, reload the page.'
    : 'codado is waiting: ' + msg;
  text.setAttribute('style', 'all:initial;color:#f9fafb;font:14px system-ui,-apple-system,Segoe UI,sans-serif');
  const button = (label, value, primary, title) => {{
    const b = document.createElement('button');
    b.textContent = label;
    if (title) b.title = title;
    b.setAttribute('style', 'all:initial;cursor:pointer;padding:5px 12px;border-radius:7px;font:600 13px system-ui,-apple-system,Segoe UI,sans-serif;' + (primary ? 'background:#3b82f6;color:#fff' : 'background:#374151;color:#e5e7eb'));
    b.addEventListener('click', (e) => {{ if (!seen(e, b)) return; window.__codadoHandoff = value; host.remove(); }}, true);
    return b;
  }};
  bar.append(text, button('Done', 'done', true));
  if (!taken) bar.append(button('Take over', 'takeover', false, 'codado stops watching this page until you press Done (checks like Cloudflare\'s need it), and in the app the window comes out of the pane'));
  bar.append(button('Skip', 'skip', false));
  root.append(bar);
  document.documentElement.appendChild(host);
  window.__codadoHandoffHost = host;
  return null;
}})({msg}, {taken})"#
    )
}

/// Isolated-world removal of the bar (codado's own; a page element with its id stays).
pub(crate) const HANDOFF_CLEANUP_JS: &str = "(() => { const h = window.__codadoHandoffHost; if (h) h.remove(); window.__codadoHandoffHost = null; return true; })()";


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn el(name: &str, backend: i64, attrs: &[&str], children: Vec<Value>) -> Value {
        json!({"nodeName": name, "backendNodeId": backend, "attributes": attrs, "children": children})
    }

    fn page(body: Vec<Value>, title: &str) -> Value {
        json!({"nodeName": "#document", "backendNodeId": 1, "children": [
            el("HTML", 2, &[], vec![
                el("HEAD", 3, &[], vec![json!({"nodeName": "TITLE", "backendNodeId": 4, "children": [{"nodeName": "#text", "backendNodeId": 5, "nodeValue": title}]})]),
                el("BODY", 6, &[], body),
            ])
        ]})
    }

    #[test]
    fn turnstile_in_a_closed_shadow_root() {
        let widget = json!({"nodeName": "DIV", "backendNodeId": 10, "attributes": ["class", "cf-turnstile", "data-sitekey", "0x4AAAAAAABkMYinukE8nzY", "data-callback", "onOk"],
            "shadowRoots": [{"nodeName": "#document-fragment", "backendNodeId": 11, "shadowRootType": "closed", "children": [
                el("IFRAME", 12, &["src", "https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/b/turnstile/if/ov2/av0/rcv/abc/0x4AAAAAAABkMYinukE8nzY/light/fbE/new/normal/auto/"], vec![])
            ]}],
            "children": [el("INPUT", 13, &["type", "hidden", "name", "cf-turnstile-response", "id", "cf-chl-widget-x_response"], vec![])]});
        let d = detect(&page(vec![widget], "Sign up"));
        assert_eq!(d.kind, Some(Kind::Turnstile));
        assert_eq!(d.site_key.as_deref(), Some("0x4AAAAAAABkMYinukE8nzY"));
        assert_eq!(d.widget.as_ref().map(|w| w.backend), Some(12));
        assert_eq!((d.callback.as_deref(), d.passed), (Some("onOk"), false));
        assert_eq!(d.turnstile_inputs, vec![13]);
        assert!(d.describe().contains("Cloudflare Turnstile") && d.describe().contains("waiting"));
        // A token in the field: passed.
        let widget = el("DIV", 10, &["class", "cf-turnstile", "data-sitekey", "1x00000000000000000000AA"], vec![el("INPUT", 13, &["name", "cf-turnstile-response", "value", "XXXX.DUMMY.TOKEN.XXXX.0123456789"], vec![])]);
        let d = detect(&page(vec![widget], "x"));
        assert!(d.passed && d.kind == Some(Kind::Turnstile) && d.widget.is_none());
    }

    #[test]
    fn the_widgets_checkbox_is_clicked_where_it_is_drawn() {
        // A widget whose box the page's DOM exposes: its centre is the target, wherever it sits.
        let widget = el(
            "DIV",
            10,
            &["class", "cf-turnstile", "data-sitekey", "0x4AAAAAAABkMYinukE8nzY"],
            vec![
                el("IFRAME", 11, &["src", "https://challenges.cloudflare.com/turnstile/if/abc/0x4AAAAAAABkMYinukE8nzY/light/normal/x"], vec![]),
                json!({"nodeName": "#document-fragment", "backendNodeId": 12, "shadowRootType": "open", "children": [
                    el("INPUT", 14, &["type", "checkbox", "aria-label", "Verify you are human"], vec![])
                ]}),
            ],
        );
        let d = detect(&page(vec![widget], "Sign up"));
        assert_eq!((d.kind, d.checkbox, d.widget.as_ref().map(|w| w.backend)), (Some(Kind::Turnstile), Some(14), Some(11)));
        // Its box too.
        let widget = el(
            "DIV",
            20,
            &["class", "h-captcha", "data-sitekey", "10000000-ffff-ffff-ffff-000000000001"],
            vec![el("IFRAME", 21, &["src", "https://newassets.hcaptcha.com/captcha/v1/x/static/hcaptcha.html#frame=checkbox"], vec![]), el("DIV", 22, &["role", "checkbox", "aria-label", "I am human"], vec![])],
        );
        assert_eq!(detect(&page(vec![widget], "x")).checkbox, Some(22));
        // A page's own checkbox ("Remember me"), before the widget: never clicked in its place.
        let widget = el(
            "DIV",
            20,
            &["class", "cf-turnstile", "data-sitekey", "0x4AAAAAAABkMYinukE8nzY"],
            vec![el("INPUT", 23, &["type", "checkbox", "name", "remember"], vec![]), el("IFRAME", 21, &["src", "https://challenges.cloudflare.com/turnstile/if/x"], vec![])],
        );
        assert_eq!(detect(&page(vec![widget], "Sign in")).checkbox, None);
        // A widget drawn entirely in a closed shadow root: no element to centre, the frame's edge
        // is the fallback.
        let widget = json!({"nodeName": "DIV", "backendNodeId": 30, "attributes": ["class", "cf-turnstile", "data-sitekey", "0x4AAAAAAABkMYinukE8nzY"],
            "shadowRoots": [{"nodeName": "#document-fragment", "backendNodeId": 31, "shadowRootType": "closed", "children": [
                el("IFRAME", 32, &["src", "https://challenges.cloudflare.com/turnstile/if/abc/0x4AAAAAAABkMYinukE8nzY/light/normal/x"], vec![])
            ]}], "children": [el("INPUT", 33, &["type", "hidden", "name", "cf-turnstile-response"], vec![])]});
        let d = detect(&page(vec![widget], "x"));
        assert_eq!((d.checkbox, d.widget.as_ref().map(|w| w.backend)), (None, Some(32)));
    }

    #[test]
    fn the_just_a_moment_page() {
        let body = vec![
            el("SCRIPT", 20, &[], vec![json!({"nodeName": "#text", "backendNodeId": 21, "nodeValue": "window._cf_chl_opt={cvId:'3'}"})]),
            el("DIV", 22, &[], vec![el("IFRAME", 23, &["src", "https://challenges.cloudflare.com/cdn-cgi/challenge-platform/h/g/turnstile/if/ov2/av0/rcv0/0/xyz/0x4AAAAAAADnPIDROrmt1Wwj/light/normal"], vec![])]),
            el("SCRIPT", 24, &["src", "/cdn-cgi/challenge-platform/h/g/orchestrate/chl_page/v1?ray=1"], vec![]),
        ];
        let d = detect(&page(body, "Just a moment..."));
        assert_eq!(d.kind, Some(Kind::CloudflareChallenge));
        assert_eq!(d.site_key.as_deref(), Some("0x4AAAAAAADnPIDROrmt1Wwj"));
    }

    #[test]
    fn recaptcha_v2_v3_and_hcaptcha() {
        let anchor = el("IFRAME", 30, &["src", "https://www.google.com/recaptcha/api2/anchor?ar=1&k=6LeIxAcTAAAAAJcZVRqyHh71UMIEGNQ_MXjiZKhI&co=x&size=normal"], vec![]);
        let bframe = el("IFRAME", 31, &["src", "https://www.google.com/recaptcha/api2/bframe?hl=en&k=6LeIx"], vec![]);
        let d = detect(&page(vec![el("DIV", 29, &["class", "g-recaptcha", "data-sitekey", "6LeIxAcTAAAAAJcZVRqyHh71UMIEGNQ_MXjiZKhI", "data-callback", "done"], vec![anchor]), bframe], "Form"));
        assert_eq!(d.kind, Some(Kind::RecaptchaV2 { invisible: false, enterprise: false }));
        assert_eq!(d.site_key.as_deref(), Some("6LeIxAcTAAAAAJcZVRqyHh71UMIEGNQ_MXjiZKhI"));
        assert_eq!((d.callback.as_deref(), d.challenge.as_ref().map(|c| c.backend)), (Some("done"), Some(31)));
        let d = detect(&page(vec![el("SCRIPT", 40, &["src", "https://www.google.com/recaptcha/api.js?render=6Lc_v3KEY"], vec![]), el("IFRAME", 41, &["src", "https://www.google.com/recaptcha/api2/anchor?k=6Lc_v3KEY&size=invisible"], vec![])], "x"));
        assert_eq!((d.kind, d.site_key.as_deref()), (Some(Kind::RecaptchaV3 { enterprise: false }), Some("6Lc_v3KEY")));
        let d = detect(&page(vec![el("IFRAME", 50, &["src", "https://newassets.hcaptcha.com/captcha/v1/abc/static/hcaptcha.html#frame=checkbox&id=0&sitekey=10000000-ffff-ffff-ffff-000000000001"], vec![])], "x"));
        assert_eq!((d.kind, d.site_key.as_deref()), (Some(Kind::HCaptcha), Some("10000000-ffff-ffff-ffff-000000000001")));
        assert!(!detect(&page(vec![el("P", 60, &[], vec![])], "Hello")).found());
    }

    #[test]
    fn scripts_carry_their_arguments_as_json() {
        let js = inject_js("tok\"en", Kind::Turnstile, Some("window.onOk"));
        assert!(js.contains(r#"["tok\"en","turnstile","window.onOk"]"#), "{js}");
        assert!(handoff_bar_js("solve \"it\"", false).contains(r#""solve \"it\"""#));
        assert!(handoff_bar_js("x", false).ends_with("(\"x\", false)") && handoff_bar_js("x", true).ends_with("(\"x\", true)"));
        // The bar is out of the page's reach, and a press counts only on the bar as it is seen.
        let bar = handoff_bar_js("x", false);
        assert!(bar.contains("attachShadow({mode: 'closed'})") && bar.contains("e.isTrusted") && bar.contains("elementFromPoint") && bar.contains("s.opacity"), "{bar}");
        assert!(!bar.contains("getElementById") && !HANDOFF_CLEANUP_JS.contains("getElementById"), "found by codado's own reference, never by id");
    }
}
