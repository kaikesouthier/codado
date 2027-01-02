//! `canvas`: looking at a design (docs/CANVAS_PLAN.md). Renders a page, an SVG or a picture from
//! the workspace (or a development page on this computer) in a hidden browser, and returns what it
//! looks like together with what is measurably wrong: text that is cut off, covered or too faint,
//! pictures and fonts that did not load, a page that scrolls sideways. A model that cannot see
//! pictures gets the layout in words. `guide: true` returns how to design well.

mod engine;
#[cfg(test)]
mod tests;

use crate::args::{normalize_args, parse_args};
use crate::ctx::ToolCtx;
use crate::{PermissionInfo, Tool, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::{SessionId, ToolOutput};
use engine::{Look, MAX_PIECES, Seen, Size, Source, Step};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use url::Url;

pub const NAME: &str = "canvas";

const GUIDE: &str = include_str!("guide.md");
const MAX_SIZES: usize = 4;
/// Pictures of steps in one call, over all sizes.
const MAX_STEPS: usize = 8;
/// Longest picture side that is shown at its own size.
const SIDE: u32 = 4000;

pub struct CanvasTool;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct CanvasArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sizes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    full_page: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dark: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steps: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guide: Option<bool>,
}

const ALIASES: &[(&str, &str)] = &[
    ("file", "path"),
    ("file_path", "path"),
    ("filename", "path"),
    ("url", "path"),
    ("size", "sizes"),
    ("viewport", "sizes"),
    ("viewports", "sizes"),
    ("whole_page", "full_page"),
    ("fullPage", "full_page"),
    ("dark_mode", "dark"),
    ("actions", "steps"),
    ("scroll", "steps"),
];

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "What to look at: an .html, .svg or picture file, or a page of a development server on this computer (http://localhost:5173/)"},
            "sizes": {"type": "array", "items": {"type": "string"}, "description": "Window sizes to see it at, up to 4: desktop (1440x900, the default), laptop (1280x720), tablet (820x1180), phone (390x844), or WIDTHxHEIGHT such as 1080x1350"},
            "full_page": {"type": "boolean", "description": "The whole length of the page, not only what the window shows first"},
            "dark": {"type": "boolean", "description": "As a computer set to dark mode shows it"},
            "steps": {"type": "array", "items": {"type": "string"}, "description": "See the page while it is used: one picture after each step, in order. `scroll 50%`, `scroll 2400`, `scroll #prices`, `click .menu`, `hover .card`, `set #range 80`, `key Escape`, `wait 400`; `zoom .logo` is a close-up of an element, `film 1500` shows how the page comes in (six moments of a fresh load). Each step is checked too. Use it for anything that moves, opens or changes with the scroll"},
            "guide": {"type": "boolean", "description": "Return the design guide. Read it once before designing something new"}
        },
        "additionalProperties": false
    })
}

/// What a session last looked at, so `write` and `edit` can say it changed.
static SHOWN: LazyLock<Mutex<HashMap<SessionId, PathBuf>>> = LazyLock::new(Mutex::default);

/// After a change to what a session has on its canvas: a word to look again. Empty otherwise.
pub(crate) fn reminder(session: &SessionId, changed: &Path) -> &'static str {
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(shown) = shown.get(session) else { return "" };
    let part = |p: &Path| p.extension().is_some_and(|e| ["html", "htm", "css", "svg", "js", "mjs"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    if shown == changed || (part(changed) && shown.parent().is_some_and(|d| crate::is_within(changed, d))) {
        " This is on the canvas: look at it again with canvas once the changes are in."
    } else {
        ""
    }
}

/// The session is gone.
pub fn forget_session(session: &SessionId) {
    SHOWN.lock().unwrap_or_else(|e| e.into_inner()).remove(session);
}

/// Ends the hidden browser (the daemon stops).
pub async fn shutdown() {
    engine::shutdown().await;
}

fn size(text: &str) -> Result<Size, String> {
    let t = text.trim().to_ascii_lowercase();
    let named = |name: &str, width, height, phone| Ok(Size { name: name.to_owned(), width, height, phone });
    match t.as_str() {
        "desktop" => return named("desktop", 1440, 900, false),
        "laptop" => return named("laptop", 1280, 720, false),
        "tablet" => return named("tablet", 820, 1180, false),
        "phone" | "mobile" => return named("phone", 390, 844, true),
        _ => {}
    }
    let sides: Vec<u32> = t.replace("px", "").split(['x', '×', '*']).filter_map(|p| p.trim().parse().ok()).collect();
    match sides[..] {
        [w, h] if (16..=SIDE).contains(&w) && (16..=SIDE).contains(&h) => named(&format!("{w}x{h}"), w, h, w <= 480 && h > w),
        _ => Err(format!("Error: `{text}` is not a size. Use desktop, laptop, tablet, phone or WIDTHxHEIGHT (16 to {SIDE} each), for example 1080x1350.")),
    }
}

/// `scroll 50%`, `click .menu` … as written by the model.
fn step(text: &str) -> Result<Step, String> {
    let t = text.trim();
    let (verb, rest) = t.split_once([' ', ':']).map_or((t, ""), |(v, r)| (v, r.trim()));
    let position = |p: &str| -> Option<Step> {
        if let Some(n) = p.strip_suffix('%') {
            return n.trim().parse().ok().filter(|n| (0.0..=100.0).contains(n)).map(Step::Share);
        }
        match p {
            "top" => Some(Step::Share(0.0)),
            "bottom" | "end" => Some(Step::Share(100.0)),
            _ => p.trim_end_matches("px").parse().ok().filter(|n: &f64| n.is_finite() && *n >= 0.0).map(Step::Pixel),
        }
    };
    let bad = || format!("Error: `{text}` is not a step. Use `scroll 50%`, `scroll 2400`, `scroll #id`, `click SELECTOR`, `hover SELECTOR`, `set SELECTOR VALUE`, `key Escape`, `wait 400` (ms, up to 5000), `zoom SELECTOR` or `film 1500`.");
    let some = |v: fn(String) -> Step| if rest.is_empty() { Err(bad()) } else { Ok(v(rest.to_owned())) };
    match verb.to_ascii_lowercase().as_str() {
        "scroll" | "scrollto" if !rest.is_empty() => {
            let p = rest.strip_prefix("to ").unwrap_or(rest).trim();
            Ok(position(p).unwrap_or_else(|| Step::To(p.to_owned())))
        }
        "click" | "tap" => some(Step::Click),
        "hover" => some(Step::Hover),
        "key" | "press" => some(Step::Key),
        "zoom" | "closeup" => some(Step::Zoom),
        "set" if rest.contains([' ', '=']) => some(Step::Set),
        "film" | "record" => match rest.trim_end_matches("ms").trim() {
            "" => Ok(Step::Film(1500)),
            n => n.parse().ok().filter(|n| (200..=6000).contains(n)).map(Step::Film).ok_or_else(bad),
        },
        "wait" => rest.trim_end_matches("ms").trim().parse().ok().filter(|n| (1..=5000).contains(n)).map(Step::Wait).ok_or_else(bad),
        _ => position(t).ok_or_else(bad),
    }
}

/// A page on this computer, when the path is an address.
fn address(path: &str) -> Option<Result<Url, String>> {
    let p = path.trim();
    let url = if p.contains("://") {
        Url::parse(p).ok()?
    } else if p.starts_with("localhost:") || p.starts_with("127.0.0.1:") {
        Url::parse(&format!("http://{p}")).ok()?
    } else {
        return None;
    };
    Some(if engine::is_local(&url) {
        Ok(url)
    } else {
        Err("Error: canvas shows files and development pages on this computer (http://localhost:…). For a page on the web use webfetch, or browser when it is on.".to_owned())
    })
}

fn parsed(input: &Value) -> Option<CanvasArgs> {
    parse_args::<CanvasArgs>(NAME, listed(input.clone()), &schema(), ALIASES).ok()
}

/// Whether the call clicks, types or sets something on a page of a server.
fn acts_on_an_app(input: &Value) -> bool {
    let Some(a) = parsed(input) else { return false };
    a.path.is_some_and(|p| address(&p).is_some()) && a.steps.unwrap_or_default().iter().any(|s| matches!(step(s), Ok(Step::Click(_) | Step::Set(_) | Step::Key(_))))
}

/// `canvas` of read-only agents: it looks at the page of a running app and does not use it.
pub struct ReadOnlyCanvas;

#[async_trait]
impl Tool for ReadOnlyCanvas {
    fn spec(&self) -> ToolSpec {
        CanvasTool.spec()
    }
    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }
    fn title(&self, input: &Value) -> Option<String> {
        CanvasTool.title(input)
    }
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        CanvasTool.permission(input, ctx)
    }
    fn normalize(&self, input: Value) -> Result<Value, String> {
        CanvasTool.normalize(input)
    }
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        CanvasTool.target_paths(input, ctx)
    }
    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        if acts_on_an_app(&input) {
            return ToolOutput::error("Error: you only look: click, set and key would change something in this running app. Use scroll, hover, zoom, film and wait, or look at a file.");
        }
        CanvasTool.run(input, ctx).await
    }
}

/// `sizes: "phone"` and `"desktop, phone"` mean the list.
fn listed(mut input: Value) -> Value {
    if let Some(map) = input.as_object_mut() {
        for key in ["sizes", "size", "viewport", "viewports", "steps", "actions", "scroll"] {
            if let Some(Value::String(s)) = map.get(key)
                && !s.trim_start().starts_with('[')
            {
                let mut list: Vec<String> = Vec::new();
                for part in s.split([',', '\n']).map(str::trim) {
                    // A comma inside a step: `set #q 1,2`, `click .a, .b`.
                    let own = !matches!(key, "steps" | "actions" | "scroll") || step(part).is_ok_and(|s| !matches!(s, Step::Pixel(_)) || part.starts_with("scroll"));
                    match list.last_mut() {
                        Some(before) if !own => *before = format!("{before},{}{part}", if s.contains(", ") { " " } else { "" }),
                        _ => list.push(part.to_owned()),
                    }
                }
                map.insert(key.to_owned(), json!(list));
            }
        }
    }
    input
}

#[async_trait]
impl Tool for CanvasTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.to_owned(),
            description: "Look at a design while you make it: renders an .html or .svg file (or a page of a local \
                development server) and returns a picture of it plus what is measurably wrong: text that is cut off, \
                covered, overlapping or too faint, pictures and fonts that did not load, sideways scrolling, script \
                errors. The user sees the same page live in their canvas pane. Use it for anything visual: pages, \
                interfaces, posters, logos, slides, diagrams, illustrations. For something new, call it once with \
                `guide: true` first and follow the guide; then write the file, look at it, name what is weakest, fix \
                that and look again until a look finds nothing worth changing. Pages that move, scroll through \
                scenes or react to the user are seen with `steps`. Never call visual work finished \
                without having looked at its final state. Pages load their own folder's files and the usual font and \
                library hosts (Google Fonts, jsDelivr, unpkg, cdnjs, Unsplash); other addresses are not loaded."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    /// Using a page of a running app can change what it keeps; a file's page has nothing to change.
    fn kind_for(&self, input: &Value) -> ToolKind {
        if acts_on_an_app(input) { ToolKind::Mutating } else { ToolKind::ReadOnly }
    }

    fn title(&self, input: &Value) -> Option<String> {
        let a = parsed(input)?;
        if a.path.is_none() && a.guide == Some(true) {
            return Some("design guide".to_owned());
        }
        let sizes = a.sizes.filter(|s| !s.is_empty()).map(|s| format!(" · {}", s.join(", "))).unwrap_or_default();
        Some(format!("{}{sizes}", a.path?))
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let raw = parsed(input).and_then(|a| a.path).unwrap_or_default();
        let detail = if address(&raw).is_some() { raw.clone() } else { ctx.resolve(&raw).display().to_string() };
        PermissionInfo { title: format!("Look at {raw}"), pattern: Some(detail.clone()), detail }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<CanvasArgs>(NAME, listed(input), &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let a = parsed(input)?;
        Some(match a.path {
            Some(p) if address(&p).is_none() => vec![ctx.resolve(&p)],
            _ => vec![],
        })
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: CanvasArgs = match parse_args(NAME, listed(input), &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(path) = args.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) else {
            return if args.guide == Some(true) {
                ToolOutput::ok(GUIDE)
            } else {
                ToolOutput::error("Error: `path` is missing. Pass the .html or .svg file to look at (or `guide: true` for the design guide).")
            };
        };
        let sizes: Vec<Size> = match args.sizes.as_deref().filter(|s| !s.is_empty()).unwrap_or(&["desktop".to_owned()]).iter().map(|s| size(s)).collect() {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        if sizes.len() > MAX_SIZES {
            return ToolOutput::error(format!("Error: at most {MAX_SIZES} sizes at once."));
        }
        let source = match address(path) {
            Some(Ok(url)) => Source::Local(url),
            Some(Err(e)) => return ToolOutput::error(e),
            None => match file_source(&ctx, path) {
                Ok(s) => s,
                Err(e) => return ToolOutput::error(e),
            },
        };
        let said = args.steps.clone().unwrap_or_default();
        let steps: Vec<Step> = match said.iter().map(|s| step(s)).collect() {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        if steps.len() * sizes.len() > MAX_STEPS {
            return ToolOutput::error(format!("Error: {} steps at {} sizes are too many pictures at once. At most {MAX_STEPS} together.", steps.len(), sizes.len()));
        }
        let settings = &ctx.policy.browser;
        let (Some(found), Some(data_dir)) = (settings.find_browser(), settings.data_dir()) else {
            return ToolOutput::error(
                "Error: the canvas needs Chrome, Edge, Brave or Chromium, and this computer has none. The user can install one in Settings › Browser. Until then, check the design by reading its code, and tell the user it was not looked at.",
            );
        };
        let mut looks = Vec::new();
        for size in &sizes {
            let look = Look {
                source: source.clone(),
                size: size.clone(),
                dark: args.dark.unwrap_or(false),
                whole: args.full_page.unwrap_or(false),
                outline: !ctx.supports_images,
                daemon_port: settings.daemon_port(),
                steps: steps.clone(),
                said: said.clone(),
            };
            let seen = tokio::select! {
                r = engine::look(&found, &data_dir, settings.offline(), &look) => r,
                () = ctx.cancel.cancelled() => return ToolOutput::error("Stopped."),
            };
            match seen {
                Ok(s) => looks.push((size.clone(), s)),
                Err(e) => return ToolOutput::error(e),
            }
        }
        if let Source::File { path, .. } = &source {
            SHOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(ctx.session_id.clone(), path.clone());
        }
        let mut out = report(&ctx, path, &source, &args, looks).await;
        if args.guide == Some(true) {
            out.content = format!("{GUIDE}\n---\n\n{}", out.content);
        }
        out
    }
}

/// The file to show and the folder its page may load from: the workspace for a file inside it,
/// else the file's own folder.
fn file_source(ctx: &ToolCtx, path: &str) -> Result<Source, String> {
    let full = ctx.resolve(path);
    if crate::is_network_path(&full) {
        return Err(crate::access::network_path_error(&full));
    }
    let real = crate::real_path(&full);
    if !real.is_file() {
        return Err(format!("Error: {} does not exist. Write the file first, then look at it.", full.display()));
    }
    let cwd = crate::real_path(&ctx.cwd);
    let root = if crate::is_within(&real, &cwd) { cwd } else { real.parent().unwrap_or(&real).to_path_buf() };
    let rel = real.strip_prefix(&root).unwrap_or(&real).to_string_lossy().replace('\\', "/");
    if let Err(why) = engine::file(&root, &rel.split('/').map(|p| percent_encoding::utf8_percent_encode(p, percent_encoding::NON_ALPHANUMERIC).to_string()).collect::<Vec<_>>().join("/")) {
        return Err(format!("Error: {} {why}. canvas shows .html, .svg and picture files.", full.display()));
    }
    Ok(Source::File { root, path: real })
}

async fn report(ctx: &ToolCtx, shown: &str, source: &Source, args: &CanvasArgs, looks: Vec<(Size, Seen)>) -> ToolOutput {
    let mut text = String::new();
    let (mut shots, mut attachments, mut problems) = (Vec::new(), Vec::new(), 0usize);
    let mut title = String::new();
    let stem = Path::new(shown).file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|_| matches!(source, Source::File { .. })).unwrap_or_else(|| "page".into());
    let many = looks.len() > 1;
    for (size, seen) in &looks {
        let c = &seen.checks;
        if title.is_empty() {
            title = c["title"].as_str().unwrap_or_default().to_owned();
        }
        let page = c["page"].as_u64().unwrap_or(0);
        let _ = write!(text, "{}{shown} at {}{}", if text.is_empty() { "" } else { "\n" }, size.name, if size.name.contains('x') { String::new() } else { format!(" ({}x{})", size.width, size.height) });
        if page > u64::from(size.height) {
            let _ = write!(text, ", the page is {page}px long");
            if args.full_page != Some(true) {
                text.push_str(" (the picture shows its top; full_page: true shows all of it)");
            } else if page > u64::from(engine::PIECE.max(size.height) * MAX_PIECES) {
                let _ = write!(text, " (the pictures show the first {}px)", engine::PIECE.max(size.height) * MAX_PIECES);
            }
        }
        text.push_str(".\n");
        if c["scrolls"] == true && args.steps.is_none() {
            text.push_str("Part of this page stays in place while the rest scrolls, so one picture does not show what the user sees on the way: look with steps, such as [\"scroll 25%\", \"scroll 50%\", \"scroll 75%\"].\n");
        }
        for (i, shot) in seen.shots.iter().enumerate() {
            let name = match &shot.after {
                // Said in the name too: that is what stands next to each picture.
                Some(step) => format!("{stem}-{}-after-{}.png", size.name, step.chars().map(|c| if c.is_ascii_alphanumeric() || "%.#_".contains(c) { c } else { '-' }).take(40).collect::<String>()),
                None => format!("{stem}-{}{}.png", size.name, if seen.shots.len() > 1 { format!("-{}", i + 1) } else { String::new() }),
            };
            match ctx.blobs.create_attachment(Some(&ctx.session_id), &name, "image/png", &shot.png, None).await {
                Ok(meta) => {
                    shots.push(json!({"size": size.name, "width": shot.width, "height": shot.height, "piece": i, "after": shot.after, "attachment_id": meta.id}));
                    attachments.push(meta);
                }
                Err(e) => {
                    let _ = writeln!(text, "The picture could not be kept: {e}");
                }
            }
        }
        problems += describe(&mut text, seen, many && !std::ptr::eq(seen, &looks[0].1), ctx.supports_images);
    }
    if problems == 0 {
        text.push_str("The checks found nothing wrong. They do not judge the design");
        text.push_str(if ctx.supports_images { ": look at the picture for that.\n" } else { ".\n" });
    }
    if !ctx.supports_images {
        text.push_str("You cannot see pictures, so judge by the measurements above: sizes, gaps, alignment (shared left edges) and contrast. The user sees the page itself in their canvas pane.\n");
    }
    let path = match source {
        Source::File { path, .. } => path.display().to_string(),
        Source::Local(u) => u.to_string(),
    };
    let root = match source {
        Source::File { root, .. } => Some(root.display().to_string()),
        Source::Local(_) => None,
    };
    let (content, truncated) = crate::truncate_middle(text.trim_end(), ctx.limits.tool_output_chars, "fix these first");
    let mut out = ToolOutput::ok(content).with_metadata(json!({
        "canvas": {"path": path, "root": root, "title": title, "dark": args.dark.unwrap_or(false), "full_page": args.full_page.unwrap_or(false), "shots": shots, "problems": problems}
    }));
    out.truncated = truncated;
    out.attachments = attachments;
    out
}

/// What one look found, in words. Returns how many problems.
fn describe(text: &mut String, seen: &Seen, brief: bool, sees: bool) -> usize {
    let c = &seen.checks;
    let mut n = 0;
    if c.is_null() {
        text.push_str("The page was still busy (an endless loop?), so it could not be checked.\n");
        n += 1;
    }
    if seen.slow {
        text.push_str("The page had not finished loading after 12 s; this is how it looked then.\n");
        n += 1;
    }
    let list: Vec<String> = c["problems"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| format!("- {}", engine::line(p)))
        // Listed below with the reason.
        .filter(|l| !(l.starts_with("- a picture did not load") && seen.missing.iter().any(|m| m.split(' ').next().is_some_and(|f| l.contains(f)))))
        .chain(seen.missing.iter().map(|m| format!("- {m}")))
        .chain(seen.errors.iter().map(|e| if e.starts_with("step \"") { format!("- {e}") } else if let Some(t) = e.strip_prefix("step: ") { format!("- {t}") } else { format!("- script error: {e}") }))
        .collect();
    if !list.is_empty() {
        n += list.len();
        let _ = writeln!(text, "To fix:\n{}", list.join("\n"));
        if let Some(more) = c["more"].as_u64() {
            let _ = writeln!(text, "- and {more} more like these");
        }
    }
    for a in &seen.after {
        n += a.problems.len();
        if !a.problems.is_empty() {
            let _ = writeln!(text, "After \"{}\", to fix:\n- {}", a.step, a.problems.join("\n- "));
        }
        if sees {
            continue;
        }
        let some = |list: &[String], most: usize| format!("{}{}", list.iter().take(most).map(|l| format!("\n  {l}")).collect::<String>(), if list.len() > most { format!("\n  and {} more", list.len() - most) } else { String::new() });
        if a.now.is_empty() && a.gone.is_empty() {
            let _ = writeln!(text, "After \"{}\": nothing moved, appeared or disappeared.", a.step);
        } else {
            let gone = if a.gone.is_empty() { String::new() } else { format!("\n Gone:{}", some(&a.gone, 6)) };
            let _ = writeln!(text, "After \"{}\", new or moved in the window:{}{gone}", a.step, some(&a.now, 12));
        }
    }
    let names = |v: &Value| v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned).or_else(|| x.as_f64().map(|f| f.to_string()))).collect::<Vec<_>>();
    if brief {
        let outline = names(&c["outline"]);
        if !outline.is_empty() {
            let _ = writeln!(text, "What is where at this size:\n{}", outline[..outline.len().min(25)].join("\n"));
        }
        return n;
    }
    let shown = |l: &[String]| format!("{}{}", l[..l.len().min(14)].join(", "), if l.len() > 14 { " …" } else { "" });
    let s = &c["styles"];
    let (fonts, sizes, colours) = (names(&s["fonts"]), names(&s["sizes"]), names(&s["colours"]));
    if !fonts.is_empty() {
        let _ = writeln!(text, "In use: fonts {}; text sizes {} px; text colours {}.", fonts.join(", "), shown(&sizes), shown(&colours));
        if sizes.len() > 9 {
            let _ = writeln!(text, "- {} text sizes are many: a fixed scale of 5 to 7 reads calmer.", sizes.len());
        }
    }
    let outline = names(&c["outline"]);
    if !outline.is_empty() {
        let _ = writeln!(text, "What is where (left,top widthxheight):\n{}", outline.join("\n"));
    }
    n
}
