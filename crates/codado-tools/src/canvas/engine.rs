//! The browser behind the canvas: one hidden Chromium, apart from the `browser` tool's (own
//! profile, no sign-ins), started on the first look and ended after a quiet while. Each look is a
//! private window of its own, gone when it is done. A design's files are handed to the page by
//! codado itself (`http://canvas.localhost/`), so they need no server and can reach nothing else on
//! the disk; from the network a page gets only what usual font and library hosts give.

use crate::browser::cdp::{CLOSED_EVENT, CdpError, Connection, Event};
use crate::browser::keys;
use crate::browser::launch::{self, Found, Process};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use url::Url;

/// Where a design's own files are, as its page sees it.
pub(super) const HOST: &str = "canvas.localhost";
/// The hidden browser ends after this long without a look.
const IDLE: Duration = Duration::from_secs(180);
/// A page gets this long to load; then it is shown as it is.
const LOAD: Duration = Duration::from_secs(12);
/// Measuring a page takes at most this long.
const CHECK: Duration = Duration::from_secs(15);
/// Nothing on the way for this long: loaded.
const QUIET: Duration = Duration::from_millis(350);
/// Once it has loaded, a page that keeps asking for things gets this long.
const BUSY: Duration = Duration::from_secs(3);
/// Largest file handed to a page.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// A picture of a page is at most this tall (a longer page comes in pieces).
pub(super) const PIECE: u32 = 1600;
pub(super) const MAX_PIECES: u32 = 4;

/// Hosts a design may load from: fonts, script and style libraries, stand-in photos. Only to read,
/// and none of them passes on what it is asked for, so a page cannot carry anything out.
pub(super) const REMOTE: &[&str] = &[
    "fonts.googleapis.com",
    "fonts.gstatic.com",
    "api.fontshare.com",
    "cdn.fontshare.com",
    "use.typekit.net",
    "p.typekit.net",
    "rsms.me",
    "cdn.jsdelivr.net",
    "unpkg.com",
    "esm.sh",
    "cdnjs.cloudflare.com",
    "cdn.tailwindcss.com",
    "images.unsplash.com",
    "picsum.photos",
    "fastly.picsum.photos",
    "placehold.co",
];

/// Kinds of files a page may be made of.
const WEB_FILES: &[&str] = &[
    "html", "htm", "css", "js", "mjs", "json", "svg", "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "bmp", "woff", "woff2", "ttf", "otf", "mp4", "webm", "mp3", "ogg",
    "wav", "txt", "md", "csv", "wasm", "glb", "gltf", "hdr", "map", "xml", "webmanifest",
];

#[derive(Clone, Debug)]
pub(super) enum Source {
    /// A file, and the folder its page may load from.
    File { root: PathBuf, path: PathBuf },
    /// A page of a development server on this computer.
    Local(Url),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Size {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub phone: bool,
}

pub(super) struct Look {
    pub source: Source,
    pub size: Size,
    pub dark: bool,
    pub whole: bool,
    pub outline: bool,
    pub daemon_port: Option<u16>,
    /// What to do on the page, with a picture after each.
    pub steps: Vec<Step>,
    /// The same, as the model wrote them.
    pub said: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    /// To a share of the way down, a pixel, or an element.
    Share(f64),
    Pixel(f64),
    To(String),
    Click(String),
    Hover(String),
    /// A field and its value, as written: where the one ends is for the page to say.
    Set(String),
    Key(String),
    Wait(u64),
    /// A close-up of an element.
    Zoom(String),
    /// Six moments of this many ms after a fresh load, on one sheet.
    Film(u64),
}

pub(super) struct Shot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The step it was taken after.
    pub after: Option<String>,
}

/// What a step changed, beyond its picture.
pub(super) struct After {
    pub step: String,
    /// Problems that were not there before.
    pub problems: Vec<String>,
    /// For a model that cannot see: what is there now and was not, and what is gone.
    pub now: Vec<String>,
    pub gone: Vec<String>,
}

#[derive(Default)]
pub(super) struct Seen {
    pub shots: Vec<Shot>,
    pub checks: Value,
    pub after: Vec<After>,
    /// Console errors and uncaught exceptions.
    pub errors: Vec<String>,
    /// What the page asked for and did not get.
    pub missing: Vec<String>,
    pub slow: bool,
}

type Pages = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Event>>>>;

struct Engine {
    conn: Arc<Connection>,
    process: Mutex<Process>,
    exe: PathBuf,
    pages: Pages,
    used: Mutex<Instant>,
    busy: std::sync::atomic::AtomicUsize,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.conn.shut();
        self.process.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
}

static ENGINE: tokio::sync::Mutex<Option<Arc<Engine>>> = tokio::sync::Mutex::const_new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends the hidden browser (the daemon stops).
pub(super) async fn shutdown() {
    if let Some(e) = ENGINE.lock().await.take() {
        close(e).await;
    }
}

async fn close(e: Arc<Engine>) {
    let _ = e.conn.call_with_timeout("Browser.close", json!({}), None, Duration::from_secs(2)).await;
    let _ = tokio::task::spawn_blocking(move || {
        let mut p = lock(&e.process);
        if !p.wait_exit(3000) {
            p.kill();
        }
    })
    .await;
}

async fn engine(found: &Found, data_dir: &Path, offline: bool) -> Result<Arc<Engine>, String> {
    let mut slot = ENGINE.lock().await;
    if let Some(e) = slot.as_ref() {
        if !e.conn.is_closed() && e.exe == found.path {
            *lock(&e.used) = Instant::now();
            return Ok(e.clone());
        }
        let old = slot.take().unwrap();
        close(old).await;
    }
    let (exe, dir) = (found.path.clone(), data_dir.join("canvas"));
    let pages: Pages = Arc::default();
    let sink = pages.clone();
    let root: Arc<std::sync::OnceLock<std::sync::Weak<Connection>>> = Arc::default();
    let say = root.clone();
    let own: Mutex<HashMap<String, String>> = Mutex::default();
    let start = move || {
        launch::launch(
            &exe,
            &dir.join("profile"),
            true,
            offline,
            false,
            &dir.join("browser.log"),
            if offline { None } else { Some(no_other_names()) },
            Arc::new(move |ev: Event| {
                let mut pages = lock(&sink);
                if ev.method == CLOSED_EVENT {
                    pages.clear();
                    return;
                }
                // A new window, held until told: each look has one; any more were opened by its page,
                // which nothing would stand around.
                if ev.session.is_none() {
                    let (p, Some(conn)) = (&ev.params, say.get().and_then(std::sync::Weak::upgrade)) else { return };
                    if ev.method != "Target.attachedToTarget" {
                        return;
                    }
                    let id = |k: &str| p["targetInfo"][k].as_str().unwrap_or_default().to_owned();
                    let (context, target) = (id("browserContextId"), id("targetId"));
                    // Said again when the look attaches to it.
                    if *lock(&own).entry(context.clone()).or_insert_with(|| target.clone()) == target {
                        conn.notify("Runtime.runIfWaitingForDebugger", json!({}), p["sessionId"].as_str());
                        return;
                    }
                    conn.notify("Target.closeTarget", json!({"targetId": target}), None);
                    if let Some(tx) = pages.get(&context) {
                        let _ = tx.send(ev);
                    }
                    return;
                }
                if let Some(tx) = ev.session.as_ref().and_then(|s| pages.get(s)) {
                    let _ = tx.send(ev);
                }
            }),
        )
    };
    let launched = tokio::task::spawn_blocking(start).await.map_err(|e| format!("Error: {e}"))??;
    let _ = root.set(Arc::downgrade(&launched.conn));
    let e = Arc::new(Engine {
        conn: launched.conn,
        process: Mutex::new(launched.process),
        exe: found.path.clone(),
        pages,
        used: Mutex::new(Instant::now()),
        busy: 0.into(),
    });
    e.conn.call("Browser.getVersion", json!({}), None).await.map_err(|err| format!("Error: {} did not start ({err}).", found.name))?;
    let hold = json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "page"}]});
    e.conn.call("Target.setAutoAttach", hold, None).await.map_err(|err| format!("Error: {} did not start ({err}).", found.name))?;
    *slot = Some(e.clone());
    drop(slot);
    tokio::spawn(end_when_idle(Arc::downgrade(&e)));
    Ok(e)
}

async fn end_when_idle(e: std::sync::Weak<Engine>) {
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let Some(e) = e.upgrade() else { return };
        if e.busy.load(std::sync::atomic::Ordering::SeqCst) > 0 || lock(&e.used).elapsed() < IDLE {
            continue;
        }
        let mut slot = ENGINE.lock().await;
        if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &e)) && lock(&e.used).elapsed() >= IDLE {
            slot.take();
            drop(slot);
            close(e).await;
            return;
        }
    }
}

struct Busy(Arc<Engine>);

impl Drop for Busy {
    fn drop(&mut self) {
        *lock(&self.0.used) = Instant::now();
        self.0.busy.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A private window; closing it ends everything of the look.
struct Window {
    conn: Arc<Connection>,
    pages: Pages,
    context: String,
    session: String,
    /// Frames of the page that run in a process of their own.
    frames: Mutex<Vec<String>>,
}

impl Drop for Window {
    fn drop(&mut self) {
        let mut pages = lock(&self.pages);
        pages.remove(&self.session);
        pages.remove(&self.context);
        lock(&self.frames).iter().for_each(|f| drop(pages.remove(f)));
        drop(pages);
        self.conn.notify("Target.disposeBrowserContext", json!({"browserContextId": self.context}), None);
    }
}

fn say(e: CdpError) -> String {
    format!("Error: the canvas could not show this: {e}.")
}

pub(super) async fn look(found: &Found, data_dir: &Path, offline: bool, what: &Look) -> Result<Seen, String> {
    // A browser that went away between two looks (killed, crashed) starts again once.
    match attempt(found, data_dir, offline, what).await {
        Err(Failed::Gone) => match attempt(found, data_dir, offline, what).await {
            Ok(s) => Ok(s),
            Err(Failed::Gone) => Err("Error: the canvas's browser closed while showing this page. Simplify the page (endless loops, huge canvases) and look again.".into()),
            Err(Failed::Said(e)) => Err(e),
        },
        Err(Failed::Said(e)) => Err(e),
        Ok(s) => Ok(s),
    }
}

enum Failed {
    Gone,
    Said(String),
}

impl From<CdpError> for Failed {
    fn from(e: CdpError) -> Self {
        match e {
            CdpError::Closed => Failed::Gone,
            e => Failed::Said(say(e)),
        }
    }
}

async fn attempt(found: &Found, data_dir: &Path, offline: bool, what: &Look) -> Result<Seen, Failed> {
    let e = match engine(found, data_dir, offline).await {
        Ok(e) => e,
        // Right after another one has closed, its profile may still be held for a moment.
        Err(_) => {
            tokio::time::sleep(Duration::from_millis(700)).await;
            engine(found, data_dir, offline).await.map_err(Failed::Said)?
        }
    };
    e.busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _busy = Busy(e.clone());
    let conn = e.conn.clone();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let context = text(&conn.call("Target.createBrowserContext", json!({"disposeOnDetach": true}), None).await?, "browserContextId");
    let mut win = Window { conn: conn.clone(), pages: e.pages.clone(), context: context.clone(), session: String::new(), frames: Mutex::default() };
    let target = text(&conn.call("Target.createTarget", json!({"url": "about:blank", "browserContextId": context}), None).await?, "targetId");
    win.session = text(&conn.call("Target.attachToTarget", json!({"targetId": target, "flatten": true}), None).await?, "sessionId");
    let (tx, mut events) = mpsc::unbounded_channel();
    lock(&e.pages).extend([(win.session.clone(), tx.clone()), (context.clone(), tx)]);
    let s = Some(win.session.as_str());

    let Size { width, height, phone, .. } = what.size.clone();
    let metrics = |h: u32| json!({"width": width, "height": h, "deviceScaleFactor": 1, "mobile": phone});
    for (method, params) in [
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        ("Log.enable", json!({})),
        ("Emulation.setDeviceMetricsOverride", metrics(height)),
        ("Emulation.setTouchEmulationEnabled", json!({"enabled": phone})),
        ("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": if what.dark { "dark" } else { "light" }}]})),
        ("Browser.setDownloadBehavior", json!({"behavior": "deny", "browserContextId": context})),
        ("Emulation.setScrollbarsHidden", json!({"hidden": true})),
    ]
    .into_iter()
    .chain(fences())
    {
        conn.call(method, params, if method.starts_with("Browser.") { None } else { s }).await?;
    }

    let url = match &what.source {
        Source::File { root, path } => page_url(root, path),
        Source::Local(u) => u.to_string(),
    };
    let mut seen = Seen::default();
    let nav = conn.call("Page.navigate", json!({"url": url}), s);
    tokio::pin!(nav);
    let began = Instant::now();
    let (mut answered, mut loaded) = (false, None::<Instant>);
    let mut last = Instant::now();
    loop {
        // A page that never stops asking for something is not waited for until it does.
        let wait = if let (true, Some(at)) = (answered, loaded) { QUIET.saturating_sub(last.elapsed()).min(BUSY.saturating_sub(at.elapsed())) } else { LOAD.saturating_sub(began.elapsed()) };
        if wait.is_zero() || began.elapsed() >= LOAD {
            seen.slow = loaded.is_none();
            break;
        }
        tokio::select! {
            r = &mut nav, if !answered => {
                answered = true;
                let r = r?;
                if let Some(err) = r["errorText"].as_str().filter(|t| !t.is_empty()) {
                    return Err(Failed::Said(match &what.source {
                        Source::Local(u) => format!("Error: {u} did not open ({err}). Is the development server running? Start it in the background with the shell tool first."),
                        Source::File { path, .. } => format!("Error: {} did not open ({err}).", path.display()),
                    }));
                }
            }
            ev = events.recv() => {
                let Some(ev) = ev else { return Err(Failed::Gone) };
                match ev.method.as_str() {
                    "Page.loadEventFired" => loaded = loaded.or(Some(Instant::now())),
                    "Fetch.requestPaused" => last = Instant::now(),
                    _ => {}
                }
                handle(&win, ev, what, &mut seen).await;
            }
            () = tokio::time::sleep(wait) => {}
        }
    }
    // What still comes while the page is measured (pictures that load when scrolled to).
    let opts = json!({"phone": phone, "width": width, "dark": what.dark, "outline": what.outline});
    let checks = check(&conn, s, &opts);
    let result = match serve_while(checks, &mut events, &win, what, &mut seen).await {
        // Too much to measure, or a script that holds the page: then nothing can be drawn either.
        Err(Failed::Said(_)) if !seen.slow && free(&conn, s).await => {
            add(&mut seen.errors, "the page is too large or too busy to be measured, so nothing was checked".into());
            json!({"page": height, "problems": []})
        }
        Err(Failed::Said(_)) => {
            let errors = if seen.errors.is_empty() { String::new() } else { format!(" Script errors: {}", seen.errors.join("; ")) };
            return Err(Failed::Said(format!("Error: a script on this page never stops running, so it cannot be shown. Look for an endless loop or far too much drawing.{errors}")));
        }
        r => r?,
    };
    seen.checks = result;
    let samples = seen.checks["samples"].take();
    let faint = over_pictures(&conn, s, &samples, false);
    let faint = serve_while(faint, &mut events, &win, what, &mut seen).await?;
    if let Some(list) = seen.checks["problems"].as_array_mut() {
        list.extend(faint);
    }

    let page = seen.checks["page"].as_u64().unwrap_or(0).clamp(u64::from(height), 60_000) as u32;
    let pieces: Vec<(u32, u32)> = if what.whole && page > height {
        // Pieces as tall as they may be, at most four: a longer page is shown from its top.
        let piece = PIECE.max(height);
        (0..page.div_ceil(piece).min(MAX_PIECES)).map(|i| (i * piece, piece.min(page - i * piece))).collect()
    } else {
        vec![(0, height)]
    };
    for (y, h) in pieces {
        let clip = json!({"x": 0, "y": y, "width": width, "height": h, "scale": 1});
        let shot = conn.call("Page.captureScreenshot", json!({"format": "png", "clip": clip, "captureBeyondViewport": what.whole}), s);
        let r = serve_while(shot, &mut events, &win, what, &mut seen).await?;
        let png = B64.decode(r["data"].as_str().unwrap_or_default()).map_err(|_| Failed::Said("Error: the canvas got no picture of this page.".into()))?;
        seen.shots.push(Shot { png, width, height: h, after: None });
    }
    if what.steps.is_empty() {
        return Ok(seen);
    }
    // Faint and small text is the same news at every stop, whatever its numbers there.
    let id = |p: &Value| if p["kind"] == "small" || p["kind"] == "contrast" { format!("{} {}", p["kind"], p["where"]) } else { line(p) };
    let mut known: Vec<String> = seen.checks["problems"].as_array().into_iter().flatten().map(id).collect();
    let mut here: Vec<String> = Vec::new();
    let opts = |step: &Step| {
        let mut o = opts.clone();
        o["view"] = json!(true);
        o["moving"] = json!(matches!(step, Step::Wait(_) | Step::Film(_)));
        o
    };
    if what.outline {
        let start = opts(&Step::Share(0.0));
        let first = check(&conn, s, &start);
        here = outline(&serve_while(first, &mut events, &win, what, &mut seen).await?);
    }
    for (step, said) in what.steps.iter().zip(&what.said) {
        let problem = |why: String| format!("step \"{said}\": {why}");
        let fail = |_| Failed::Said("Error: the canvas got no picture of this page.".into());
        if let Step::Film(ms) = step {
            let (png, width, height, times) = serve_while(film(&conn, s, *ms, (width, height)), &mut events, &win, what, &mut seen).await?;
            seen.shots.push(Shot { png, width, height, after: Some(format!("{said}, at {times} s")) });
        } else {
            let clip = match serve_while(act(&conn, s, step), &mut events, &win, what, &mut seen).await? {
                Err(why) => {
                    add(&mut seen.errors, problem(why));
                    continue;
                }
                Ok(Done::Yes) => None,
                Ok(Done::But(why)) => {
                    add(&mut seen.errors, problem(why));
                    None
                }
                Ok(Done::Part(clip)) => Some(clip),
            };
            let (mut params, mut w, mut h) = (json!({"format": "png"}), width, height);
            if let Some(c) = &clip {
                params["clip"] = json!({"x": c[0], "y": c[1], "width": c[2], "height": c[3], "scale": c[4]});
                (w, h) = ((c[2] * c[4]).round() as u32, (c[3] * c[4]).round() as u32);
            }
            let shot = conn.call("Page.captureScreenshot", params, s);
            let r = serve_while(shot, &mut events, &win, what, &mut seen).await?;
            let png = B64.decode(r["data"].as_str().unwrap_or_default()).map_err(fail)?;
            seen.shots.push(Shot { png, width: w, height: h, after: Some(said.clone()) });
            // A close-up changes nothing.
            if clip.is_some() {
                continue;
            }
        }
        let asked = async {
            let v = check(&conn, s, &opts(step)).await?;
            let mut list = v["problems"].as_array().cloned().unwrap_or_default();
            if !matches!(step, Step::Wait(_) | Step::Film(_)) {
                list.extend(over_pictures(&conn, s, &v["samples"], true).await?);
            }
            Ok((v, list))
        };
        let (v, list) = serve_while(asked, &mut events, &win, what, &mut seen).await?;
        let mut after = After { step: said.clone(), problems: list.iter().filter(|p| !known.contains(&id(p))).map(line).collect(), now: vec![], gone: vec![] };
        known.extend(list.iter().map(id));
        if what.outline {
            let now = outline(&v);
            after.now = now.iter().filter(|l| !here.contains(l)).cloned().collect();
            let still = |l: &str| now.iter().any(|n| n.split(" at ").next() == l.split(" at ").next());
            if !matches!(step, Step::Share(_) | Step::Pixel(_) | Step::To(_)) {
                after.gone = here.iter().filter(|l| !still(l)).cloned().collect();
            }
            here = now;
        }
        seen.after.push(after);
    }
    Ok(seen)
}

/// A problem as it is told: what, and where.
pub(super) fn line(p: &Value) -> String {
    let (t, w) = (p["text"].as_str().unwrap_or_default(), p["where"].as_str().unwrap_or_default());
    if w.is_empty() { t.to_owned() } else { format!("{t} [{w}]") }
}

fn outline(checks: &Value) -> Vec<String> {
    checks["outline"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_owned)).collect()
}

/// Runs code in the page and returns its value.
async fn eval(conn: &Connection, s: Option<&str>, code: String) -> Result<Value, CdpError> {
    let r = conn.call_with_timeout("Runtime.evaluate", json!({"expression": code, "awaitPromise": true, "returnByValue": true}), s, CHECK).await?;
    Ok(r["result"]["value"].clone())
}

/// What is measurably wrong; null when the page could not be measured.
async fn check(conn: &Connection, s: Option<&str>, opts: &Value) -> Result<Value, CdpError> {
    let v = eval(conn, s, format!("({})({opts})", include_str!("checks.js").trim())).await?;
    Ok(v.as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null))
}

/// Texts over pictures and gradients: the picture without its texts says what is behind each.
async fn over_pictures(conn: &Connection, s: Option<&str>, samples: &Value, view: bool) -> Result<Vec<Value>, CdpError> {
    let samples: Vec<&Value> = samples.as_array().into_iter().flatten().collect();
    if samples.is_empty() {
        return Ok(vec![]);
    }
    let mut stops: Vec<i64> = samples.iter().filter_map(|v| v["at"].as_i64()).collect();
    stops.sort_unstable();
    stops.dedup();
    stops.truncate(8);
    eval(
        conn,
        s,
        "(()=>{const e=document.createElementNS('http://www.w3.org/1999/xhtml','style');e.id='codado-hide';e.textContent='*{transition:none!important;color:transparent!important;-webkit-text-fill-color:transparent!important}text,tspan,textPath{fill:transparent!important}';(document.head||document.documentElement).append(e)})()".into(),
    )
    .await?;
    let mut out = Vec::new();
    for at in stops {
        if !view {
            eval(conn, s, format!("(async()=>{{scrollTo({{top:{at},behavior:'instant'}});await new Promise(r=>setTimeout(r,120))}})()")).await?;
        }
        let r = conn.call("Page.captureScreenshot", json!({"format": "png"}), s).await?;
        let png = B64.decode(r["data"].as_str().unwrap_or_default()).unwrap_or_default();
        let here: Vec<Value> = samples.iter().filter(|v| v["at"] == at).map(|v| (*v).clone()).collect();
        let found = tokio::task::spawn_blocking(move || image::load_from_memory(&png).map(|i| faint(&i.to_rgb8(), &here)).unwrap_or_default()).await.unwrap_or_default();
        out.extend(found);
    }
    let back = if view { "" } else { "scrollTo({top:0,behavior:'instant'});" };
    eval(conn, s, format!("(async()=>{{const e=document.getElementById('codado-hide');if(e){{e.textContent='*{{transition:none!important}}';await new Promise(r=>{{requestAnimationFrame(()=>requestAnimationFrame(r));setTimeout(r,200)}});e.remove()}}{back}await new Promise(r=>setTimeout(r,60))}})()")).await?;
    Ok(grouped(out))
}

/// One line per colour, the worst first.
fn grouped(mut found: Vec<Value>) -> Vec<Value> {
    let ratio = |v: &Value| v["ratio"].as_f64().unwrap_or(0.0) / v["need"].as_f64().unwrap_or(1.0);
    found.sort_by(|a, b| ratio(a).total_cmp(&ratio(b)));
    let mut out: Vec<(Value, usize)> = Vec::new();
    for v in found {
        match out.iter_mut().find(|(o, _)| o["c"] == v["c"] && o["need"] == v["need"]) {
            Some((_, n)) => *n += 1,
            None => out.push((v, 1)),
        }
    }
    out.into_iter()
        .take(6)
        .map(|(v, n)| {
            let t = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
            let more = if n > 1 { format!(" and {} more", n - 1) } else { String::new() };
            let text = format!("\"{}\"{more}: {} over a picture or gradient (about {}) is {:.1}:1 in part, needs {}:1", t("text"), t("seen"), t("behind"), v["ratio"].as_f64().unwrap_or(0.0), v["need"]);
            json!({"kind": "contrast", "text": text, "where": v["where"]})
        })
        .collect()
}

/// The samples whose text is too close in brightness to what is behind it, over a good part of it.
pub(super) fn faint(img: &image::RgbImage, samples: &[Value]) -> Vec<Value> {
    let lum = |c: [f64; 3]| {
        let f = |v: f64| {
            let v = v / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    };
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let mut out = Vec::new();
    for v in samples {
        let (c, a, need) = ([n(&v["c"][0]), n(&v["c"][1]), n(&v["c"][2])], n(&v["a"]), n(&v["need"]));
        let (mut ratios, mut all) = (Vec::new(), [0.0; 3]);
        for iy in 0..5 {
            for ix in 0..16 {
                let (x, y) = (n(&v["x"]) + n(&v["w"]) * (f64::from(ix) + 0.5) / 16.0, n(&v["y"]) + n(&v["h"]) * (f64::from(iy) + 0.5) / 5.0);
                if x < 0.0 || y < 0.0 || x >= f64::from(img.width()) || y >= f64::from(img.height()) {
                    continue;
                }
                let p = img.get_pixel(x as u32, y as u32).0.map(f64::from);
                let (t, b) = (lum([0, 1, 2].map(|i| c[i] * a + p[i] * (1.0 - a))), lum(p));
                ratios.push((t.max(b) + 0.05) / (t.min(b) + 0.05));
                (0..3).for_each(|i| all[i] += p[i]);
            }
        }
        if ratios.is_empty() {
            continue;
        }
        let low = ratios.iter().filter(|r| **r < need * 0.95).count();
        if low * 4 > ratios.len() {
            ratios.sort_by(f64::total_cmp);
            let hex = |c: [f64; 3]| c.iter().fold("#".to_owned(), |s, v| s + &format!("{:02x}", v.round() as u8));
            let behind = all.map(|v| v / ratios.len() as f64);
            let shown = [0, 1, 2].map(|i| c[i] * a + behind[i] * (1.0 - a));
            out.push(json!({"text": v["text"], "where": v["where"], "c": [v["c"], v["a"]], "need": need, "seen": hex(shown), "behind": hex(behind), "ratio": ratios[ratios.len() / 8]}));
        }
    }
    out
}

/// A fresh load, caught at six moments: a sheet of three by two, and when each was taken.
async fn film(conn: &Connection, s: Option<&str>, ms: u64, (width, height): (u32, u32)) -> Result<(Vec<u8>, u32, u32, String), CdpError> {
    eval(conn, s, "scrollTo(0,0);window.codadoOld=1".into()).await?;
    conn.call("Page.reload", json!({}), s).await?;
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(6) {
        // While the old page goes there may be nobody to ask.
        match eval(conn, s, "!window.codadoOld&&document.readyState!=='loading'".into()).await {
            Ok(Value::Bool(true)) => break,
            Err(CdpError::Closed) => return Err(CdpError::Closed),
            _ => tokio::time::sleep(Duration::from_millis(15)).await,
        }
    }
    let start = Instant::now();
    let cell = (400.0 / f64::from(width)).min(1.0);
    let (mut frames, mut times) = (Vec::new(), Vec::new());
    for i in 0..6 {
        tokio::time::sleep_until((start + Duration::from_millis(ms * i / 5)).into()).await;
        times.push(format!("{:.1}", start.elapsed().as_secs_f64()));
        let r = conn.call("Page.captureScreenshot", json!({"format": "jpeg", "quality": 85}), s).await?;
        frames.push(B64.decode(r["data"].as_str().unwrap_or_default()).unwrap_or_default());
    }
    let (w, h) = ((f64::from(width) * cell).round().max(1.0) as u32, (f64::from(height) * cell).round().max(1.0) as u32);
    let sheet = tokio::task::spawn_blocking(move || {
        let mut sheet = image::RgbImage::from_pixel(w * 3 + 16, h * 2 + 8, image::Rgb([128, 128, 128]));
        for (i, f) in frames.iter().enumerate() {
            if let Ok(img) = image::load_from_memory(f) {
                let small = image::imageops::resize(&img.to_rgb8(), w, h, image::imageops::FilterType::Triangle);
                image::imageops::replace(&mut sheet, &small, i64::from((i as u32 % 3) * (w + 8)), i64::from((i as u32 / 3) * (h + 8)));
            }
        }
        let mut png = std::io::Cursor::new(Vec::new());
        let _ = sheet.write_to(&mut png, image::ImageFormat::Png);
        png.into_inner()
    })
    .await
    .unwrap_or_default();
    Ok((sheet, w * 3 + 16, h * 2 + 8, times.join(", ")))
}

enum Done {
    Yes,
    /// Done, but not as meant.
    But(String),
    /// Only this part is to be shown: x, y, width, height, scale.
    Part([f64; 5]),
}

/// Does one step and lets the page react. `Err` says why it could not.
async fn act(conn: &Connection, s: Option<&str>, step: &Step) -> Result<Result<Done, String>, CdpError> {
    // An element by selector, or by the words on it, in view: [left, top, width, height, what lies on its middle].
    let find = |sel: &str| {
        let sel = json!(sel);
        format!(
            "(async()=>{{let e;try{{e=document.querySelector({sel})}}catch{{}}if(!e){{const t={sel}.trim().replace(/^[\"'](.*)[\"']$/,'$1').toLowerCase();e=[...document.querySelectorAll('a,button,summary,label,[role=button],[role=tab]')].find(x=>x.textContent.trim().replace(/\\s+/g,' ').toLowerCase()===t)}}if(!e)return null;\
             const q=()=>e.getBoundingClientRect();let r=q();if(r.top<0||r.bottom>innerHeight||r.left<0||r.right>innerWidth){{e.scrollIntoView({{block:r.height>innerHeight?'start':'center',inline:'nearest',behavior:'instant'}});await new Promise(d=>setTimeout(d,150));r=q()}}\
             const o=document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);return [r.left,r.top,r.width,r.height,o&&o!==e&&!e.contains(o)&&!o.contains(e)&&!(o.labels&&[...o.labels].includes(e))?o.tagName.toLowerCase()+(o.id?'#'+o.id:typeof o.className==='string'&&o.className.trim()?'.'+o.className.trim().split(/\\s+/)[0]:''):'',scrollX,scrollY,innerWidth,innerHeight]}})()"
        )
    };
    let missing = |sel: &str| Ok(Err(format!("nothing on the page matches {sel}")));
    let mouse = async |kind: &str, at: (f64, f64)| {
        let pressed = kind != "mouseMoved";
        conn.call("Input.dispatchMouseEvent", json!({"type": kind, "x": at.0, "y": at.1, "button": if pressed { "left" } else { "none" }, "clickCount": u8::from(pressed)}), s).await
    };
    let mut done = Done::Yes;
    // Long enough for a scene that eases after the scroll, and for a menu to open.
    let mut pause = Duration::from_millis(900);
    match step {
        Step::Share(p) => drop(eval(conn, s, format!("scrollTo({{top:(document.documentElement.scrollHeight-innerHeight)*{},behavior:'instant'}})", p / 100.0)).await?),
        Step::Pixel(y) => drop(eval(conn, s, format!("scrollTo({{top:{y},behavior:'instant'}})")).await?),
        Step::To(sel) => {
            let code = format!("(()=>{{let e;try{{e=document.querySelector({0})}}catch{{}}if(!e)return false;e.scrollIntoView({{block:'start',behavior:'instant'}});return true}})()", json!(sel));
            if eval(conn, s, code).await? != json!(true) {
                return missing(sel);
            }
        }
        Step::Click(sel) | Step::Hover(sel) | Step::Zoom(sel) => {
            let at = eval(conn, s, find(sel)).await?;
            let n = |i: usize| at[i].as_f64().unwrap_or(0.0);
            if at.is_null() {
                return missing(sel);
            }
            if matches!(step, Step::Zoom(_)) {
                // With some room around it, no more than the window shows.
                let (l, t) = ((n(0) - 24.0).max(0.0), (n(1) - 24.0).max(0.0));
                let (w, h) = ((n(0) + n(2) + 24.0).min(n(7)) - l, (n(1) + n(3) + 24.0).min(n(8)) - t);
                if n(2) < 1.0 || n(3) < 1.0 || w < 1.0 || h < 1.0 {
                    return Ok(Err(format!("{sel} has no size, so there is nothing to see")));
                }
                return Ok(Ok(Done::Part([l + n(5), t + n(6), w, h, (1000.0 / w.max(h)).clamp(1.0, 4.0)])));
            }
            let middle = (n(0) + n(2) / 2.0, n(1) + n(3) / 2.0);
            if let Some(o) = at[4].as_str().filter(|o| !o.is_empty()) {
                done = Done::But(format!("{o} lies on top of it and got the {}", if matches!(step, Step::Click(_)) { "click" } else { "pointer" }));
            }
            mouse("mouseMoved", middle).await?;
            if matches!(step, Step::Click(_)) {
                mouse("mousePressed", middle).await?;
                mouse("mouseReleased", middle).await?;
            }
        }
        Step::Set(text) => {
            let code = format!("({})({})", SET.trim(), json!(text));
            if let Some(why) = eval(conn, s, code).await?.as_str() {
                return Ok(Err(why.to_owned()));
            }
        }
        Step::Key(key) => {
            let chords = match keys::parse_chords(key) {
                Ok(c) => c,
                Err(e) => return Ok(Err(e.trim_start_matches("Error: ").to_owned())),
            };
            for event in chords.iter().flat_map(keys::press_events) {
                conn.call("Input.dispatchKeyEvent", event, s).await?;
            }
        }
        Step::Wait(ms) => pause = Duration::from_millis(*ms),
        Step::Film(_) => {}
    }
    tokio::time::sleep(pause).await;
    // What a script changed is drawn once two frames have passed, however busy the computer is.
    eval(conn, s, "new Promise(r=>{requestAnimationFrame(()=>requestAnimationFrame(()=>r()));setTimeout(r,1500)})".into()).await?;
    Ok(Ok(done))
}

/// `SELECTOR VALUE`, `SELECTOR = VALUE`: the longest start that is a field of the page is the
/// selector. Set as a user would, so that React and others notice. Returns what went wrong.
const SET: &str = r#"(text) => {
  const field = (sel) => { try { const e = document.querySelector(sel); return e && ('value' in e || e.isContentEditable) ? e : null; } catch { return null; } };
  const cuts = [...text.matchAll(/\s*=\s*|\s+/g)].map((m) => [m.index, m.index + m[0].length]).filter((c) => c[0] > 0).reverse();
  let e, value;
  for (const [a, b] of cuts) { e = field(text.slice(0, a)); if (e) { value = text.slice(b).replace(/^(=|to)\s+/, '').replace(/^(["'])(.*)\1$/, '$2'); break; } }
  if (!e) return field(text) ? 'no value given' : 'no field of the page matches ' + text;
  e.scrollIntoView({ block: 'nearest', behavior: 'instant' });
  if (/^(checkbox|radio)$/.test(e.type)) {
    const on = !/^(false|off|0|no|unchecked)$/i.test(value);
    if (e.checked !== on) e.click();
    return e.checked === on ? null : 'it did not change';
  }
  if (e.tagName === 'BUTTON') return 'this is a button: click it';
  if (e.isContentEditable) e.textContent = value;
  else {
    if (e.tagName === 'SELECT') { const o = [...e.options].find((o) => o.value === value) || [...e.options].find((o) => o.text.trim().toLowerCase() === value.trim().toLowerCase()); if (!o) return 'it has no option ' + value; value = o.value; }
    const d = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), 'value');
    if (d && d.set) d.set.call(e, value); else e.value = value;
  }
  for (const t of ['input', 'change']) e.dispatchEvent(new Event(t, { bubbles: true }));
  return null;
}"#;

/// Waits for `call` while the page's requests are answered.
async fn serve_while<T>(
    call: impl Future<Output = Result<T, CdpError>>,
    events: &mut mpsc::UnboundedReceiver<Event>,
    win: &Window,
    what: &Look,
    seen: &mut Seen,
) -> Result<T, Failed> {
    tokio::pin!(call);
    loop {
        tokio::select! {
            r = &mut call => return Ok(r?),
            ev = events.recv() => {
                let Some(ev) = ev else { return Err(Failed::Gone) };
                handle(win, ev, what, seen).await;
            }
        }
    }
}

/// Whether the page still answers once what runs in it was ended.
async fn free(conn: &Connection, s: Option<&str>) -> bool {
    let _ = conn.call_with_timeout("Runtime.terminateExecution", json!({}), s, Duration::from_secs(2)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    conn.call_with_timeout("Runtime.evaluate", json!({"expression": "1"}), s, Duration::from_secs(3)).await.is_ok()
}

/// What stands around a page and each of its frames: every request is asked about, WebRTC (which
/// asks nobody) is gone, and frames and windows it opens are held until they have the same.
fn fences() -> [(&'static str, Value); 3] {
    const NO_RTC: &str = "for(const k of ['RTCPeerConnection','webkitRTCPeerConnection','RTCDataChannel','RTCIceCandidate','RTCSessionDescription'])delete globalThis[k]";
    [
        ("Page.addScriptToEvaluateOnNewDocument", json!({"source": NO_RTC, "runImmediately": true})),
        ("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "iframe"}]})),
        ("Fetch.enable", json!({"patterns": [{"urlPattern": "*"}]})),
    ]
}

/// What the page or one of its frames does or asks for.
async fn handle(win: &Window, ev: Event, what: &Look, seen: &mut Seen) {
    let conn = &win.conn;
    let session = ev.session.as_deref().unwrap_or(&win.session);
    let p = &ev.params;
    match ev.method.as_str() {
        "Fetch.requestPaused" => answer(conn, session, p, what, seen).await,
        "Target.attachedToTarget" => {
            let (info, child) = (&p["targetInfo"], p["sessionId"].as_str().unwrap_or_default());
            if info["type"] != "iframe" {
                let url = info["url"].as_str().filter(|u| !u.is_empty()).map(|u| format!(" ({})", crate::text::cut_line(u, 120))).unwrap_or_default();
                add(&mut seen.errors, format!("step: this opens a new window{url}, which the canvas does not show"));
                // Behind another window a page is not drawn.
                conn.notify("Page.bringToFront", json!({}), Some(&win.session));
                return;
            }
            let tx = lock(&win.pages).get(&win.session).cloned();
            if let Some(tx) = tx {
                lock(&win.pages).insert(child.to_owned(), tx);
                lock(&win.frames).push(child.to_owned());
            }
            for (method, params) in [("Page.enable", json!({})), ("Runtime.enable", json!({}))].into_iter().chain(fences()).chain([("Runtime.runIfWaitingForDebugger", json!({}))]) {
                conn.notify(method, params, Some(child));
            }
        }
        // Nobody is there to answer. A question is not agreed to: it may be about deleting something.
        "Page.javascriptDialogOpening" => {
            let (kind, text) = (p["type"].as_str().unwrap_or("alert"), p["message"].as_str().unwrap_or_default());
            let yes = matches!(kind, "alert" | "beforeunload");
            conn.notify("Page.handleJavaScriptDialog", json!({"accept": yes}), Some(session));
            if kind != "beforeunload" {
                add(&mut seen.errors, format!("step: the page asked with a {kind}() box, which was {}: \"{}\"", if yes { "closed" } else { "answered with Cancel" }, crate::text::cut_line(text, 160)));
            }
        }
        _ => note(&ev, seen),
    }
}

/// What a design's own page may do, told to the browser too: as in the app's pane
/// (apps/desktop/electron/canvas-files.ts). Requests that `answer` sees are left to it, as it says why.
fn csp() -> String {
    let hosts: String = REMOTE.iter().map(|h| format!(" https://{h}")).collect();
    format!(
        "default-src http: https: data: blob: 'unsafe-inline' 'unsafe-eval'; connect-src http://{HOST} data: blob:{hosts}; frame-src http://{HOST} data: blob:; object-src 'none'; form-action 'none'; sandbox allow-scripts allow-forms"
    )
}

/// Names the hidden browser does not even look up: every one but this computer's and [`REMOTE`]'s.
fn no_other_names() -> String {
    format!("--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE localhost , EXCLUDE *.localhost , EXCLUDE 127.* , EXCLUDE ::1 , EXCLUDE [::1]{}", REMOTE.iter().map(|h| format!(" , EXCLUDE {h}")).collect::<String>())
}

fn add(list: &mut Vec<String>, text: String) {
    if list.len() < 12 && !list.contains(&text) {
        list.push(text);
    }
}

fn note(ev: &Event, seen: &mut Seen) {
    let p = &ev.params;
    let cut = |t: &str| crate::text::cut_line(t.lines().next().unwrap_or_default(), 240).to_string();
    match ev.method.as_str() {
        "Runtime.exceptionThrown" => {
            let d = &p["exceptionDetails"];
            let text = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("error");
            add(&mut seen.errors, format!("{} (line {})", cut(text), d["lineNumber"].as_u64().unwrap_or(0) + 1));
        }
        "Runtime.consoleAPICalled" if p["type"] == "error" => {
            let args: Vec<String> = p["args"].as_array().into_iter().flatten().filter_map(|a| a["value"].as_str().or(a["description"].as_str()).map(str::to_owned)).collect();
            add(&mut seen.errors, cut(&args.join(" ")));
        }
        // Failed requests are listed by `answer`, with the reason.
        "Log.entryAdded" if p["entry"]["level"] == "error" && p["entry"]["source"] != "network" => {
            let text = p["entry"]["text"].as_str().unwrap_or_default();
            // Stopped by `csp`, which the browser says twice for some.
            if !text.contains("Content Security Policy") {
                add(&mut seen.errors, cut(text));
            } else if let Some(url) = text.split('\'').nth(1).filter(|u| u.contains("://")) {
                add(&mut seen.missing, not_loaded(url));
            }
        }
        _ => {}
    }
}

/// Gives the page what it asks for, or says no.
async fn answer(conn: &Arc<Connection>, session: &str, p: &Value, what: &Look, seen: &mut Seen) {
    let id = p["requestId"].as_str().unwrap_or_default();
    let raw = p["request"]["url"].as_str().unwrap_or_default();
    let method = p["request"]["method"].as_str().unwrap_or("GET");
    let go_on = || conn.notify("Fetch.continueRequest", json!({"requestId": id}), Some(session));
    let refuse = || conn.notify("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}), Some(session));
    let Ok(url) = Url::parse(raw) else {
        refuse();
        return;
    };
    if matches!(url.scheme(), "data" | "blob" | "about") {
        go_on();
        return;
    }
    if let Source::File { root, .. } = &what.source
        && url.host_str() == Some(HOST)
    {
        let (root, path) = (root.clone(), url.path().to_owned());
        let asked = path.clone();
        match tokio::task::spawn_blocking(move || file(&root, &path)).await.unwrap_or(Err("could not be read")) {
            Ok((mime, body)) => {
                let headers = json!([{"name": "Content-Type", "value": mime}, {"name": "Cache-Control", "value": "no-store"}, {"name": "Access-Control-Allow-Origin", "value": "*"}, {"name": "Content-Security-Policy", "value": csp()}, {"name": "X-DNS-Prefetch-Control", "value": "off"}]);
                conn.notify("Fetch.fulfillRequest", json!({"requestId": id, "responseCode": 200, "responseHeaders": headers, "body": B64.encode(&body)}), Some(session));
            }
            Err(why) => {
                if asked != "/favicon.ico" {
                    add(&mut seen.missing, format!("{} {why}", percent(&asked)));
                }
                conn.notify("Fetch.fulfillRequest", json!({"requestId": id, "responseCode": 404, "responseHeaders": [{"name": "Access-Control-Allow-Origin", "value": "*"}], "body": ""}), Some(session));
            }
        }
        return;
    }
    if allowed(&url, method, what) {
        go_on();
    } else {
        add(&mut seen.missing, not_loaded(raw));
        refuse();
    }
}

fn not_loaded(url: &str) -> String {
    format!("{} was not loaded: the canvas loads a design's own files and the usual font and library hosts only. Keep a copy next to the page.", crate::text::cut_line(url, 120))
}

/// Whether a page may ask the network for `url`.
pub(super) fn allowed(url: &Url, method: &str, what: &Look) -> bool {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    if url.scheme() == "https" && url.port().is_none() && matches!(method, "GET" | "HEAD" | "OPTIONS") && REMOTE.contains(&host.as_str()) {
        return true;
    }
    // A development page talks to the servers next to it, never to codado. (A WebSocket is not asked
    // about here: the daemon turns away every page but its own, by Origin and token.)
    matches!(what.source, Source::Local(_)) && is_local(url) && (what.daemon_port.is_none() || url.port_or_known_default() != what.daemon_port)
}

/// A page on this computer (`localhost`, a loopback address).
pub(super) fn is_local(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

fn percent(path: &str) -> String {
    percent_encoding::percent_decode_str(path).decode_utf8_lossy().trim_start_matches('/').to_owned()
}

/// The file behind a page's request, when it is one a page may have: inside the design's folder
/// (links followed), of a kind pages are made of, hidden and secret files never.
pub(super) fn file(root: &Path, path: &str) -> Result<(String, Vec<u8>), &'static str> {
    let rel = percent(path);
    let asked = root.join(rel.replace('\\', "/"));
    if rel.split(['/', '\\']).any(|p| p == ".." || p.contains(':') || (p.starts_with('.') && p.len() > 1)) {
        return Err("is outside the design's folder or hidden");
    }
    let (real, root) = (crate::real_path(&asked), crate::real_path(root));
    // Also hidden by what it really is: a link, or the short name Windows gives it (`PRIVAT~1`).
    let hidden = real.strip_prefix(&root).is_ok_and(|r| r.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
    if !crate::is_within(&real, &root) || hidden || crate::is_secret_file(&real) {
        return Err("is outside the design's folder or hidden");
    }
    let ext = real.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !WEB_FILES.contains(&ext.as_str()) {
        return Err("is not a file a page can use");
    }
    let meta = std::fs::metadata(&real).map_err(|_| "was not found")?;
    if !meta.is_file() {
        return Err("was not found");
    }
    if meta.len() > MAX_FILE {
        return Err("is too large");
    }
    let mime = mime_guess::from_path(&real).first_raw().unwrap_or("application/octet-stream");
    let mime = if mime.starts_with("text/") || mime.ends_with("javascript") || mime == "application/json" { format!("{mime}; charset=utf-8") } else { mime.to_owned() };
    Ok((mime, std::fs::read(&real).map_err(|_| "could not be read")?))
}

pub(super) fn page_url(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut url = Url::parse(&format!("http://{HOST}/")).expect("a fixed address");
    if let Ok(mut parts) = url.path_segments_mut() {
        parts.clear().extend(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    }
    url.to_string()
}
