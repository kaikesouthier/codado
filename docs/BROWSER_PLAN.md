# Browser — plan

A built-in tool, `browser`, that drives a real web browser: open pages, read them as text or as an
element tree with refs, click, type, fill forms, take screenshots, manage tabs and downloads. It
can sign up for and log into accounts for the user, and get past captchas there: by handing the
window to the user, or (opt-in, paid, asked per solve) through a solving service. And it serves
web development: the page's console and uncaught errors, its network requests, JavaScript on local
development pages, and phone, tablet and dark-mode emulation (§3, "Web development").

Goals, in order: **safe** (it acts as the user on real sites, with real logins), **reliable**
(actions land on the element the model meant, and it knows what happened), **fast** (one call per
step, no subprocess per action). The `desktop` tool ([DESKTOP_CONTROL_PLAN.md](DESKTOP_CONTROL_PLAN.md))
is the model: one batched tool, element refs, screenshots as attachments, opt-in, per-target grants.

Status: built (December 2026), with the user's decisions of §9. Code in
`crates/codado-tools/src/browser/` (the tool), `crates/codado-daemon/src/permissions.rs`
(`evaluate_browser`) and `settings.rs` (the Settings commands); end-to-end tests in
`crates/codado-tools/tests/it/browser_e2e.rs` run headless and offline against a local page server
and a stand-in solving service. Differences from the plan as written: the free captcha path waits
5 s before it clicks a widget's checkbox (then 15 s for it to clear), and a session's first tab
always opens a window of its own (headless too). The web development actions (`console`,
`network`, `evaluate`, `viewport`) came later the same month, in `browser/devtools.rs`, and then
the browser in the app (§11, decision 7): a live view in a pane of the desktop app, a pop-out
window, and windows opened on the monitor codado is on (`browser/view.rs`, `browser/window.rs`).

---

## 1. Engine

**Chromium-family browsers over the Chrome DevTools Protocol (CDP).** Edge ships with Windows
10/11 (but can be removed: on this PC only a helper of it is left), and Chrome, Brave, Chromium and
Vivaldi work the same. Firefox removed its CDP support in 2024 and WebDriver BiDi would be a second
protocol for one browser: not now. Checked here: headless Brave (Chromium 159) and Playwright's
Chromium answer over the pipe on Windows.

- **Own CDP client, no new crate.** CDP is JSON messages; the client is a few hundred lines on
  `serde_json` and `tokio` (sessions, request ids, events). `chromiumoxide` and `headless_chrome`
  bring tens of thousands of lines of generated bindings for the ~40 methods we use.
- **Pipe, not port.** The browser is started with `--remote-debugging-pipe`: the protocol runs over
  two anonymous pipes handed to the browser as file descriptors 3 and 4 (on Windows through the C
  runtime's handle inheritance, as Playwright does). There is no TCP port, so no other program or
  other user on the machine can attach to a browser that holds the user's logins.
- **Its own profile directory**, under codado's data directory, never the user's everyday browser
  profile (Chrome 136+ refuses remote debugging there anyway, and its cookies are the user's).
- **One browser process for the daemon**, started on first use and closed after 10 idle minutes,
  inside a Job Object (Windows) or process group (Linux) so it never outlives the daemon. Each
  session gets its own window and sees only its own tabs.
- **Which browser** (decision 1): an installed one, found in the usual places in the order Chrome,
  Edge, Brave, Chromium (`[browser] path` overrides; Settings shows which one), with an optional
  download of Chrome for Testing (stable 159 today: a 210 MB zip, into codado's data directory) from a Settings
  button when none is found (Linux servers). The agent never downloads a browser by itself.
- **Visible or headless** (decision 2). Headless needs no display and never shows a window, but it
  cannot hand a challenge to the user in a window (with the app open, the pane shows it: §11),
  and sites (Cloudflare in particular) challenge headless browsers more often. No stealth tricks either way: no fingerprint spoofing, no patched
  `navigator`, no fake user agent.

### The desktop app's own Chromium (option, not built; decision 7)

The desktop app is Electron, so it already ships a Chromium. One more engine option is a
visible "agent browser" pane inside the app, driven over CDP through `webContents.debugger` in a
session partition of its own (never the app's), falling back to the engine above when the app is
not open.

- **For it.** It needs no download and no installed browser. The user watches and takes over
  inside codado, not in a separate window, so a login or captcha hand-off happens where they
  already are.
- **It exists only while the app runs.** The TUI, `codado run`, scheduled work and a closed app
  still need the engine above, so it is a second engine, not a replacement.
- **Two profiles.** The pane's partition and the browser's profile directory keep separate cookies
  and storage, so a sign-in made in one is missing from the other. Decision 3 (one shared profile)
  would hold only per engine. Cookies can be copied over CDP; local storage and IndexedDB cannot
  be.
- **Browser-level calls.** `webContents.debugger` speaks to one page (child frames included,
  through `sessionId`), not to a browser. The engine also uses browser-level calls:
  - `Target.createTarget` and `createBrowserContext` for tabs and private windows;
  - `Browser.setDownloadBehavior` and the download events;
  - `Browser.close`.
  
  The app would have to stand in for those with views and Electron's session APIs, and the daemon
  would need a channel to the app to carry CDP frames. Two windows, or the app closing mid-call,
  need rules too. The daemon's CDP client already reads and writes any stream, so the cost sits
  in the app.
- **Detection and freshness.** Sites see Electron in the user agent, and detection scripts can tell
  it apart even with the string changed. So the free captcha path passes less often than in
  Chrome or Brave. Its Chromium is only as fresh as the last app release, while an installed
  browser updates itself.
- **Not needed on this PC.** It has no Chrome and no working Edge, but it does have Brave, which the
  engine finds and the end-to-end tests run on. A PC with no Chromium-family browser at all gets
  the Chrome for Testing download.

**A lighter way to the same benefit: a live view in the app of the browser codado already runs.**
Chosen (decision 7) and built: §11.
`Page.startScreencast` streams the tab's frames to an app pane. The user's mouse and keys go back
through `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent` and `Input.insertText`.

- It keeps one engine and one profile, and works whether the browser has a window or not.
- Hand-offs would then work **headless** too: today they are refused there.
- The frames and keys pass through the daemon, which already holds the browser, and are never
  written to the transcript.
- The TUI and the CLI keep the real window.

## 2. Profiles and logins (decision 3)

Recommended: **one persistent codado profile.** The user (or the agent) signs in once and every
later session is signed in too: cookies and site storage live in the profile, encrypted by the
browser as usual (DPAPI on Windows, the keyring or a basic store on Linux).

- `private: true` on a call gives the session a throwaway context instead (CDP browser context,
  like an incognito window: nothing shared, nothing kept). `explore` agents are always private.
  Downloads are set per context (`Browser.setDownloadBehavior` with its `browserContextId`): saved
  like the profile's, and refused in the read-only variant's. The context is disposed when its last
  tab closes or the session's state leaves memory.
- Settings › Browser: which browser, the profile's size, **Sign out everywhere** (deletes the
  profile), and per-site data removal later.
- The alternative is a profile per project folder (logins stay with the project) or per session
  (nothing persists, so every session signs in again).

## 3. The tool

```jsonc
browser {
  "tab": "t2",                 // optional: one of this session's tabs (default: the current one)
  "private": false,            // optional: throwaway context, no logins (see §2)
  "actions": [                 // in order; the call stops at the first failure
    { "action": "navigate", "url": "https://example.com/signup" },
    { "action": "fill", "ref": "e4", "value": "me@example.com" },
    { "action": "click", "ref": "e9" },
    { "action": "wait_for", "text": "Check your email" }
  ],
  "snapshot": true,            // end with the page's element tree (default true)
  "screenshot": false          // attach a screenshot of the viewport (default false)
}
```

The schema names the actions and arguments in one line each; `guide: true` returns what they all do
(`crates/codado-tools/src/browser/guide.md`), so that the explanations cost nothing until a model asks.

| action | arguments | notes |
|---|---|---|
| `navigate` | `url` | `http(s)` only; waits for the load |
| `back`, `forward`, `reload` | — | |
| `snapshot` | `query?`, `max?` | the accessibility tree, compact, with refs `e1…`; iframes included |
| `text` | `offset?` | the page as Markdown (the `webfetch` converter), paged |
| `screenshot` | `full_page?`, `ref?`, `save?` | mid-batch capture; the end-of-batch one is the flag. `save` also writes it as a new .png in the working directory (never over a file: `name-2.png`); asked every time where writes are asked, not for read-only agents |
| `click` | `ref` or `at`, `button?`, `count?`, `modifiers?` | scrolled into view, refused when covered |
| `hover` | `ref` or `at` | |
| `type` | `text`, `ref?` | real key events into the focused field (or `ref`) |
| `fill` | `ref`, `value` | clears the field, then sets it |
| `select` | `ref`, `option` or `options` | `<select>` and listboxes, by label or value |
| `check` | `ref`, `on?` | check boxes, radios, switches |
| `key` | `keys` (`"enter"`, `"ctrl+a"`, `"tab tab"`), `repeat?` | |
| `scroll` | `ref` or `direction`, `amount?` | |
| `upload` | `ref`, `paths` | files leave the machine: the paths go through the read rules |
| `tabs`, `new_tab` (`url?`), `switch_tab` (`tab`), `close_tab` (`tab?`) | | only this session's tabs |
| `dialog` | `accept`, `text?` | answers an `alert`/`confirm`/`prompt` |
| `downloads` | — | this session's downloads and where they were saved |
| `wait` | `ms` (≤ 10000) | `wait_for` is preferred |
| `wait_for` | `text` / `gone` / `url` / `ref`, `timeout_ms?` | |
| `captcha` | `method`: `auto` (free, default) / `solve` (paid service) / `handoff` (the user) | see §5 |
| `handoff` | `message` | the user does something in the window (a code, a password), then hands back |
| `console` | `level?` (`error`, `warning`…), `all?` | the page's console messages and uncaught errors since the last look |
| `network` | `url?` (substring), `status?` (`404`, `4xx`, `failed`, `pending`), `resource?` (`xhr`, `fetch`, `script`…), `all?`; or `id` | the tab's requests since the last look; `id` (`r12`) gives one with its headers and response body |
| `evaluate` | `expression` | JavaScript in the page, its value as JSON; **local development pages only** |
| `viewport` | `preset?` (`mobile`, `tablet`, `desktop`), `width?`, `height?`, `scale?`, `mobile?`, `touch?`, `color_scheme?` (`light`, `dark`); or `reset` | per tab, until reset |

- **Snapshot**: `Accessibility.getFullAXTree` for the page and each iframe (cross-site ones
  through auto-attached sessions), interesting nodes only, one line each:
  `[e12] textbox "Email" value="" required`, `[e13] button "Create account"`,
  `[e14] link "Terms" → /terms`. Refs stay valid until the page changes; a stale ref fails with a
  clear message. Capped (default 200 lines, `query` filters). Works for text-only models.
- **Acting**: clicks and keys are real input events (`Input.dispatchMouseEvent`,
  `Input.dispatchKeyEvent`), so pages see trusted events; the target is scrolled into view and its
  centre hit-tested first (*"e9 is covered by 'Cookie banner'"*).
- **Settle** after each acting action: navigation and network quiet (500 ms without requests, 5 s
  at most). The result then says **what changed**: new URL or title, a tab opened, a dialog, a
  download, the focused field, a captcha that appeared. Fixed sleeps are rarely needed.
- **Screenshots** are PNG attachments like `read` and `desktop`, scaled to 1568 px / 1.15 MP;
  coordinates (`at`) are pixels of the latest image. None is taken while the page shows a password
  codado typed (decision 4, §4).
- **Downloads** go to a per-session folder in codado's data directory that the model may read
  (as with the shell tool's saved outputs); the result names the file. Names are made inert before
  saving: no path parts, Windows device names (`CON`, `COM1`, `LPT¹`, `CONIN$`…) and names Windows
  acts on (`desktop.ini`, `autorun.inf`) get a `download-` prefix, and files that act when their
  folder is shown or follow a link when opened (`.lnk`, `.url`, `.scf`, `.library-ms`,
  `.searchConnector-ms`…) a `.download` suffix. A download over 1 GB is cancelled
  in the browser and reported as stopped.
- **JavaScript** runs only on local development pages (below), never on a public site: there it
  could read every cookie, and a hostile page could talk the model into that. **Not built**:
  browser extensions, Firefox.

### Web development

For the agent that builds or studies a web app: what the page logged and threw, what it fetched,
the value of an expression, and how it looks on a phone or in dark mode.

- **Console** (`console`): messages (`console.log` and the rest, with `%s` formats and object
  previews such as `{answer: 42}`), uncaught errors and rejections (with up to 5 stack frames),
  and the browser's own entries (a failed resource load). Each read returns what came since the
  last one, with a marker where the tab moved to another page; 500 kept per tab. Listening
  (`Runtime.enable`) is something page scripts can detect, and anti-bot scripts look for it, so it
  turns on by itself only on local development pages, before their first script runs. On other
  sites it turns on at the first `console` read (and stays on for that tab); the browser then
  replays what the page had logged so far. **After each acting action** the result names the
  uncaught errors the page threw (*"The page threw: Uncaught TypeError: …"*, three at most, then a
  count), and the call's metadata counts them (`errors`, shown as "2 page errors" on the cards).
- **Network** (`network`): every request of the tab (the protocol's network events are on for
  the settle wait anyway), 500 kept: method, address, status or failure (`net::ERR_…`), resource
  type, MIME type, size and time, still-pending ones listed again once they end. Filters by
  address substring, status (`404`, `4xx`, `failed`, `pending`) and type. `id` gives one request
  with its request and response headers and its response body (text; the first 20,000 characters,
  the whole of it saved to the session's saved-output folder). **Headers that carry credentials
  are never shown**: only headers on a list of plain ones (content type and length, caching,
  CORS, `sec-fetch-*`, request and trace ids, rate limits, `location`…) are shown, every other one
  (cookies, `authorization`, `Ocp-Apim-Subscription-Key`, `x-functions-key`, any custom header) is
  left out and counted. Addresses (in lists, `location`, `referer`) have the values of
  secret-looking parameters masked in the query and the fragment (`token`, `code`, `pass`, `pwd`,
  `pw`, `sig`, `key`, `ticket`, anything with auth…). A **response body** is shown only for a
  request to the page's own site, a site the call was approved for, or a local development page;
  others say where they went and leave it out. Shown bodies have the values of credential-looking
  JSON keys (`access_token`, `password`, `pin`…, any depth) and form fields masked, and a password
  codado typed taken out.
- **JavaScript** (`evaluate`): an expression in the page's main world, top-level `await` allowed,
  with a user gesture (so `play()` or a clipboard write works), 30 s at most. Objects come back as
  JSON through a serializer that handles circular references, functions, DOM nodes, `Map`, `Set`
  and errors, within a size budget; a throw comes back as an error with its stack. It runs **only
  on local development pages**: `localhost`, `127.0.0.1`, `[::1]` and the private hosts
  `[webfetch] allow_private_hosts` lets through. Never on a public site, in any mode, `Auto`
  included. The check is made on the origin of the page's own execution context at the moment the
  script runs (a navigation destroys that context, so the page cannot change under it). In the ask
  modes it asks per site like other actions (a local server per port), the prompt showing the
  script; `explore` agents do not have it.
- **Viewport** (`viewport`): a size (200–4000 px), a device scale (0.5–4), mobile layout, touch
  (`navigator.maxTouchPoints`, touch events) and `prefers-color-scheme`, for the tab until
  `reset`; presets `mobile` (390×844 at 3×, touch), `tablet` (820×1180 at 2×, touch) and
  `desktop` (1280×800). The result says the size the page now lays out at, and when a page without
  `<meta name="viewport" content="width=device-width">` lays out wider than a phone's screen, it
  says so. Screenshots follow the emulated size.

## 4. Permissions

The tool is opt-in (`[browser] enabled`, Settings › Browser) and `Mutating`:

- **read-only mode refuses it**, every action, reading included.
- **`explore` agents** get a read-only browser: `navigate`, `back`, `forward`, `reload`,
  `snapshot`, `text`, `screenshot`, `scroll`, tabs, waits, `console` and `network` (not
  `evaluate` or `viewport`); always in a private context (no
  logins); still asked per site in the ask modes. `general` agents get the full tool and are never
  looser than their parent (existing rule).
- **Ask modes: per site.** A site is the registrable domain (`github.com`, `example.co.uk`; the
  Public Suffix List decides), and the prompt names it: *"Use github.com in the browser"*, with the
  actions listed. "Allow always" remembers it for the session (`site:github.com`). The sites the
  prompt named are recorded for that very call (by its input), so a tab that moved between the
  prompt and the run is not read on the strength of an old approval. The tool checks the tab's
  live address (the private window's tab when the call is private) **before every page action**
  and **after every action, before anything of the page is reported**, `wait`, `switch_tab` and
  `new_tab` included; a page still loading (no address yet) is waited for up to 1.5 s and then
  counts as elsewhere. When a click lands on another site (a sign-in redirect), the batch stops
  there, the result names only the site (*"the page is now on accounts.example.com, which this
  call was not approved for"*: no title, address or snapshot of it) and the next call asks for that
  site. `tabs` lists every tab's site but shows the title and address only of tabs the call covers.
  A call with no site to name (a blank tab) is allowed only when it reads nothing of a page (tabs,
  waits, downloads, a blank new tab); otherwise it asks once.
- **Always asked, never remembered** (in the ask modes): a paid captcha solve (with its price),
  and an `upload`. A hand-off asks in every mode: it is a question for the user (§5).
- **Auto mode** runs without asking, like every other tool, paid solves included (decision 6),
  within the daily cap; a hand-off still asks, since it is a question for the user.

Enforced by the tool in every mode, `auto` included:

- **Never codado itself**: the daemon's own address and port, and the desktop app's pages.
- **Only `http`/`https`**: no `file:`, `chrome:`, `edge:`, `devtools:`, `javascript:` or `data:`
  navigations. Private and link-local addresses follow `[webfetch] allow_private_hosts` (cloud
  metadata never); `localhost` dev servers are allowed and asked per port, so the agent can test a
  local web app.
- **Passwords** (decision 4).
- **JavaScript only on local development pages** (§3, "Web development"), never on a public site.
- Nothing is injected into pages during ordinary calls (it would change what sites see); only a
  hand-off shows codado's bar with a Done button (§5). Stop in codado cancels a running call.
- Password fields: `type`, `fill` and keys that type are checked against the DOM
  (`input[type=password]`; the accessibility tree calls it a plain textbox) before anything is
  sent.
- **Passwords codado typed** (a saved login, a generated one) are kept for the session, shared by
  all its tabs, and taken out of everything the model is shown (snapshots, text, titles,
  addresses, console, network, dialogs, `wait_for`) in the forms pages and codado's own output turn
  them into: quotes swapped, white space collapsed, percent- or form-encoded, JSON- or
  HTML-escaped, or cut short with "…" after at least 8 characters. A snapshot `query` matches the
  masked text, so it cannot test what a password is. While a page shows one (a field that reveals
  it, or text that repeats it) no screenshot is taken and `ctrl+a`/`c`/`x` are refused; `evaluate`
  is refused on a page holding one until it navigates. A login is typed only when the page **and
  the frames of the fields** are on its site (a cross-site iframe on the right page is refused),
  and only into the field that has focus.
- **Every page the browser opens is held to the URL rules from its first request**: the browser
  attaches to each new page, a popup included, before it runs (`Target.setAutoAttach` at the
  browser level with `waitForDebuggerOnStart`), holds its requests (`Fetch`) and only then lets it
  start; nothing waits on codado beyond that. A popup of a page the user has taken over (§5) is
  theirs and is left alone.
- **Parts of pages too**: requests of every type (images, scripts, `fetch`) to an IP literal,
  `localhost`, a metadata name or an address with user info are held to the same rules, so a page
  cannot reach codado's port, cloud metadata or an unlisted private address through a script.
  Requests to ordinary names are not held (pages need them; the check below covers documents).
- **Where a name led**: when a document arrives, the address it came from
  (`Network.responseReceived`'s `remoteIPAddress`) is checked too. A public name that resolved to a
  link-local, metadata or unlisted private address, or to codado's own port (`nip.io`-style names,
  DNS rebinding), is stopped and its frame left blank; the result says where it resolved. The
  request itself has gone out by then (the address is known only once it is answered); what the
  page sent back is never shown. Behind a proxy on a private address the address is the proxy's:
  list it under `[webfetch] allow_private_hosts`. Parts of pages on ordinary names are not checked
  this way.

## 5. Captchas

Detection runs with every snapshot and settle: reCAPTCHA (v2 checkbox, invisible, v3, Enterprise),
hCaptcha, Cloudflare Turnstile and the Cloudflare "Just a moment" interstitial, from their iframes,
scripts and `data-sitekey` attributes. The result says *"Captcha on this page: Cloudflare
Turnstile (checkbox), site key 0x4AAA…"*, so the model calls `captcha`. Three methods, cheapest
first; the model moves down the list only when the one before did not pass:

**Free first** (`method: "auto"`, the default; never costs anything): a real, visible browser with
a lived-in profile usually gets through on its own. The Cloudflare "Just a moment" page runs its
check and moves on, and a Turnstile widget passes without a click or with one; reCAPTCHA v2 and
hCaptcha often pass on their checkbox alone. So the tool waits for the challenge to clear (up to
15 s), and if a checkbox is still waiting ("Verify you are human", "I'm not a robot"), clicks it
once with a real mouse event at its place in the widget's frame, then waits again. The result
says whether it passed, or what is left (an image grid, a puzzle). This needs no setting and no
key. It works because the browser is a real one, not because codado hides anything: no stealth
patches, but also no needless footprint (no `--enable-automation`, the Runtime domain stays
off, and codado's own scripts run in an isolated world the page cannot see or tamper with).

**Hand-off** (`method: "handoff"`, or the `handoff` action for a code or a password; always
available, free): first a prompt in codado, asked in every mode like `ask_user`, so the session
shows as waiting and the user gets the usual notification: *"Your turn in the browser: solve the
captcha on example.com"* with **Show me** / **Skip**. Show me brings the window to the front (in
headless mode: see decision 2) with a bar in the page, *"codado is waiting: solve the challenge,
then press Done"*, and the call waits until the challenge is solved (the token field fills in, the
widget goes away or the page moves on), the user presses Done, or 10 minutes pass. Stop cancels it.
The bar lives in a closed shadow root (`all: initial`) made from codado's isolated world, which
alone holds a reference to it; page scripts cannot reach its buttons, and an element of the page
with the same id changes nothing. A press counts only when it is a real one (`isTrusted`) that lands
on the bar as the user sees it: on top at that point (`elementFromPoint`), inside the button, and
the bar and the page around it neither hidden, see-through, filtered nor clipped (a page cannot
overlay or fade it to make a click meant for itself press Done).
With the desktop app open, the page is in its browser pane (§11), so the user solves it there,
headless too; **Pop out** shows the real window instead.

**Taking over.** The bar also offers **Take over**, and popping the window out of the pane during a
hand-off does the same: codado lets go of the page until the hand-off ends, so it runs as in any
browser in the user's hands. Its requests are no longer held to the URL rules (they are the
user's), its frames (a sign-in provider's, a security check's) are no longer attached to, and no
new frame is; codado keeps only its page events and its isolated world, to show the bar and to
know where the page is. In the pane, Take over also pops the window out, since clicks in the pane
are not the user's own mouse. Once taken over, only the user ends the hand-off (Done or Skip): a
check that clears meanwhile does not end it, so a hand-off nobody answers never gets the agent past
a check. When it ends, however it ends, codado takes the page back (watched, under the URL rules)
before the agent acts; an aborted call's page is taken back at the start of the next one. A page
the user left on an address the rules refuse is cleared, and the result says so.

**Solving service** (`method: "solve"`): off by default. It needs a key in Settings › Browser ›
Captcha solving, stored in codado's `.env` like the web search keys (owner-only file, never
logged, never sent back to clients, never seen by child processes; only "…" + the last four
characters are shown). In the ask modes every solve asks, allow-once only, with the price: *"Solve
the reCAPTCHA v2 on example.com with 2Captcha: at most $0.003. Sent to 2Captcha: the page address,
the site key and the browser's user agent."* Auto mode solves without asking (decision 6). The result says what it cost (the service's own
figure where it reports one) and the balance left. A daily spending cap (default $1) refuses
solves beyond it: before a task is sent, its top price is set aside in `spend.json` under a lock,
checked and counted at once, so sessions solving at the same time cannot pass the cap together;
the service's own cost replaces it after. A task the service got that failed or timed out stays
counted at its top price (it may be charged); one it never got is not. The file is written to a
temporary file and moved over the old one. The token is put into the page's response field and the
widget's callback is called. Proxyless tasks only: the user's cookies and IP never go to the
service, and the page address it gets has no query, fragment or user info.

What a service can and cannot do (§6): reCAPTCHA v2 (checkbox and invisible), v3 and Enterprise,
and Turnstile widgets on a site's own forms, yes. **The Cloudflare "Just a moment" page: hand-off
only, with no paid route** (the user's decision, 2026-12-14): it is detected and reported, `auto`
makes its one plain attempt, and then the user passes it (taking the hand-off over, §5). `solve`
there refuses whichever service is set up, names the hand-off, and sends and pays nothing.
(A first version sent it to CapMonster in token mode; it was taken out.)
**hCaptcha: no mainstream service offers it any more**: free first, then hand-off.

Solving a captcha on someone's sign-up or login page with a paid service usually breaks that
site's terms even where the service allows it; that is one more reason for free-first, the
hand-off and the per-solve question in the ask modes.

## 6. Which solving service

Researched 2026-12-13/14 from the vendors' own price and API pages (full notes, field names and
sources: [research/captcha-services.md](research/captcha-services.md)). USD per 1,000 solves, pay
as you go:

| Service | reCAPTCHA v2 | v3 | Enterprise | Turnstile | hCaptcha | Method | Cost in the result | Unsolvable |
|---|---|---|---|---|---|---|---|---|
| **2Captcha** | 1.00–2.99 | 1.45 / 2.99 by score | 1.00–2.99 | 1.45 | dropped (404) | AI, humans as fallback | yes (`cost`) | refunded |
| Anti-Captcha | 0.95–2.00 | 1.00–2.00 | 5.00 | 2.00 | dropped | humans only, ~5 s | yes | **charged** |
| CapSolver | 0.80 | 1.00 | 1.00 / 3.00 | 1.20 | dropped (404) | AI, < 3–10 s | no | not charged, no refunds |
| **CapMonster Cloud** | 0.60 | 0.90 | 1.00 / 1.50 | 1.30 | dropped | AI, 5–30 s | no | not stated |
| NopeCHA | subscription, $4.99+/month | | | needs a proxy | **yes** | AI | — | — |
| NextCaptcha, SolveCaptcha, DeathByCaptcha | 0.50–2.89 | | | | | | | niche |

All four big ones speak the same JSON API (`createTask`, `getTaskResult`, `getBalance`, with
`clientKey`, `websiteURL`, `websiteKey`), so one client covers them; what differs is a table per
service: task type names (2Captcha `RecaptchaV2TaskProxyless` and `TurnstileTaskProxyless`,
CapMonster `RecaptchaV2Task` and `TurnstileTask` with no proxy fields, CapSolver
`ReCaptchaV2TaskProxyLess` and `AntiTurnstileTaskProxyLess`), the Turnstile extras (`action` /
`data` / `pagedata`, `pageAction` / `data` / `pageData`, `metadata`), v3's `minScore` (2Captcha:
0.3, 0.7 or 0.9 and required; CapMonster 0.1–0.9 optional; CapSolver none), polling (2Captcha
every 5 s, CapMonster ≥ 2 s and at most 120 checks, CapSolver every 3 s), string or integer task
ids, and where the cost comes from (2Captcha's `cost`; a dated price table for the others).

**Recommendation: 2Captcha, plus CapMonster Cloud.** 2Captcha is the one most tools integrate
(puppeteer-extra's reCAPTCHA plugin, playwright-captcha), reports the real cost of each solve and
refunds the ones it cannot solve; before a solve its price is a range, so the prompt quotes the top
of it ($0.003 for reCAPTCHA v2). CapMonster Cloud is the cheapest of the big four and AI-only, on
the same API. CapSolver is the alternative to CapMonster (fast, popular with agent frameworks, but
no cost figure and no refunds). Anti-Captcha is the most expensive and charges for failures: no.
Nothing to sign up for in codado: the user pastes a key from the service's site.

## 7. Platforms

**Windows**: Edge or Chrome, visible or headless. **Linux**: Chrome, Chromium or Edge; headless
anywhere, visible on X11 or Wayland (the browser draws its own window, unlike the `desktop` tool).
Snap-packaged Chromium may refuse a profile outside the home folder; the error says so. **macOS**:
not planned (the protocol is the same; only finding the browser differs).

## 8. Where it plugs in

- `crates/codado-tools/src/browser/`: `mod.rs` (tool, schema, normalize, permission, run),
  `args.rs`, `cdp.rs` (pipe framing, sessions, events), `launch.rs` (finding the browser, flags,
  pipes per OS, job), `page.rs` (snapshot, refs, actions, settle), `site.rs` (URL rules, sites),
  `captcha/` (`detect.rs`, `inject.rs`, `solver.rs` with one `createTask` client for the services,
  `prices.rs`), plus a fake browser for the unit tests; `devtools.rs` (console, network,
  `evaluate`, viewport).
- `crates/codado-core/src/config.rs`: `[browser]` (`enabled`, `headless`, `path`, `idle_minutes`,
  `insecure`: bad certificates, plain `http` and `http` parts of `https` pages open without the
  browser's warning; off by default, set by the user only, never by the model)
  and `[captcha]` (`service`, `paid_solving`, `daily_cap_usd`); the protocol for the captcha key
  (`set_captcha_key`, `test_captcha_service`, like `set_search_key`).
- `crates/codado-daemon`: `permissions.rs` (site grants, allow-once solves, read-only refusal, the
  explore variant), `settings.rs` (keys, `.env`), `agents.rs` (opt-in tool sets), `prompt.rs` (one
  line; pinned hash updated).
- `apps/desktop`: `lib/tools.ts`, a `BrowserPreview` under `components/transcript/tools/` (actions,
  URL, screenshot thumbnail, "waiting for you" state), Settings › Browser, the permission card's
  price line.
- `crates/codado-view` / `codado-tui`: title and summary lines.
- The browser in the app (§11): `browser/view.rs` (live views, input, docking, placement),
  `browser/window.rs` (the browser's system windows: taskbar, monitor, front), the five commands in
  the daemon's `server.rs` (per connection), the desktop app's browser pane and its Settings ›
  Browser choice, and `codado-tui/src/screen.rs` (the terminal's monitor).
- `AGENTS.md`, `CLAUDE.md`, `README.md`: 25 tools. `CHANGELOG.md`. Notices for the one new crate,
  `psl` (the Public Suffix List, compiled in).

## 9. Decisions for the user

**Answered 2026-12-14**: 1 installed browser with the download fallback; 2 visible by default,
headless as a setting; 3 one shared codado profile; 4 saved logins bound to a site; 5 2Captcha
plus CapMonster Cloud; 6 **auto mode solves without asking**, within the daily cap (the ask modes
still ask per solve). The options as they were put:

1. **Which browser**: an installed Chromium-family browser (Chrome, Edge, Brave, Chromium), with a
   Chrome for Testing download from Settings when none is found. *Or* always codado's own
   downloaded Chrome for Testing (one known version, 210 MB), *or* installed only, never a download.
2. **Window**: visible by default (hand-offs work, fewer challenges), headless as a setting. *Or*
   headless by default, with a hand-off restarting the browser visible (the profile keeps the
   logins; the page itself reloads, so a half-filled form is lost).
3. **Profile**: one shared codado profile with persistent logins, plus throwaway private contexts.
   *Or* a profile per project folder, *or* a fresh profile per session.
4. **Passwords**: saved logins bound to a site (Settings › Browser, stored like the keys), filled
   by name (`login: "github"`) so the value never reaches the model or the transcript and is never
   typed into another site; for a sign-up the tool generates a password and saves it there. *Or*
   the user types them in the window (a hand-off), as with the `desktop` tool, *or* the agent types
   whatever it is given.
5. **Solving services**: 2Captcha plus CapMonster Cloud. *Or* 2Captcha plus CapSolver, *or* one
   of them only.
6. **Auto mode**: a paid solve still asks each time. *Or* auto mode solves without asking, within
   the daily cap.

**Answered later the same day**: 7 the live view, mainly in the app like Claude Code's browser
pane, with a pop-out window, and windows on the monitor codado is on (§11). As it was put:

7. **A browser inside the app.** A live view in the app of the browser codado runs: watch and
   take over in a pane, hand-offs even when headless, one engine and one profile. *Or* the app's
   own Chromium as the engine while the app is open, falling back to the installed or downloaded
   browser (two profiles; the app stands in for browser-level CDP calls). *Or* neither: keep the
   separate window.

## 10. Tests

- **Unit, no browser** (always run): argument parsing and aliases, URL and site rules, CDP framing
  and request/response matching over an in-memory pipe with a fake browser, snapshot formatting
  and refs from recorded accessibility trees, captcha detection from recorded page probes, the
  token injection script, the solver client against a stand-in HTTP server (task creation,
  polling, errors, timeouts, cost and balance), price and cap checks, permission prompts.
- **Daemon**: verdicts per mode (read-only refuses; ask modes ask per site and "allow always"
  remembers it; a paid solve asks every time, even on a granted site; auto mode; agents never
  looser; explore agents get only the read-only, private browser).
- **End-to-end, real browser, headless** (run when Edge, Chrome or Chromium is installed, skipped
  saying why otherwise; never a visible window): the test starts its own local HTTP server with a
  form page, a page that opens a tab, a dialog, a download, a slow page, a page that redirects to a
  second local "site", and a stand-in captcha widget whose script and verification come from the
  same server; the solving service is a local stand-in of the `createTask` API that the test points
  the tool at. It drives the tool through navigate, snapshot, click by ref, fill, select, check,
  keys, tabs, dialogs, downloads, the site check stopping a batch, a stand-in solve with its cost,
  and a hand-off finished by pressing Done through the page. No real site, no real solving service.
  The URL rules are checked where they used to leak: `public.test` (resolved to this machine) on
  codado's port is stopped and the tab left blank; a page's `fetch` to codado's port or the
  metadata address fails while its own goes through; a popup to codado's port never reaches it;
  a call whose approved site the tab has left stops without reading it. A page that echoes a saved
  password gets no screenshot, no `ctrl+a`, and no snapshot `query` that matches the password; the
  read-only variant downloads nothing.
- **Web development, end-to-end**: a local app page that logs, warns, throws on a click, fetches
  (with a bearer token, a missing route and a closed port) and lays itself out by width and color
  scheme. The test reads the console, sees the thrown error named after the click, lists and
  filters the requests, opens one (its credentials absent), evaluates values, a circular object,
  top-level `await`, a throw and a long value (saved whole), sets a phone viewport in dark mode
  (touch and pixel ratio checked) and resets it. The offline test browser resolves `public.test`
  to the same server, a site that is not a local development page: there `evaluate` is refused,
  errors are not reported until the console is read, and a read replays what came before. The
  read-only variant reads the console and the network and refuses `evaluate`.
- **The browser in the app, end-to-end** (headless): a view of a session's tab sends a first
  frame, then none until it is acknowledged; the page lays out at the pane's size; clicks, keys,
  pasted text, a `confirm` answered from the pane, the address bar and Back reach the page; a
  `file:` address and another session's tabs are refused; the agent's new tab is followed and the
  user's pick of another is kept. The daemon test drives the five commands over the real socket
  without a browser (the claim ends with the connection). **Opt-in, a real window**
  (`CODADO_BROWSER_WINDOW_E2E=1`, run on Windows with Brave): the window is parked at 30000,30000
  with its system window known, still draws a frame per click and fits the pane exactly; popped
  out it is on the chosen monitor at the standard size, docked back it is parked, and with no pane
  left it comes back on screen at that size.
- `cargo nextest run --workspace`, clippy, `npm --prefix apps/desktop run typecheck`,
  `npm --prefix apps/desktop test`, `node scripts/third-party-notices.mjs`, `scripts/audit.ps1`.

## 11. The browser in the app

Asked 2026-12-14 after the first test build: *mainly inside the app like in Claude Code, but also
possible to be detached like a window, and on the same monitor codado is open on.*

**What the user sees.** In the desktop app, a browser pane on the right of the focused session:
it opens when the agent starts browsing, shows the tab the agent works in (or one the user picks),
with back, forward, reload, an address bar and the tabs. The user can click, scroll and type in
it: a login step, a check box, a code. **Pop out** shows the real window instead (on the app's
monitor, in front); **Dock back** returns it to the pane. Settings › Browser › *Show the browser*:
*In the app* (default) or *In its own window* (the old behaviour, but on the app's monitor).
Banners say when the agent is browsing, when it has handed the page to the user, and when the
page asks something (alert, confirm, prompt: answered in the pane).

**One browser, one profile.** The pane is a live view of the browser codado already runs, not a
second engine: the TUI, `codado run` and agents keep working the same, sign-ins are shared, and a
closed app changes nothing but where the window is.

**How the pane gets its picture.**
- While a client that shows a pane is connected (`browser_client {dock: true}`), each session's
  windows are **parked**: moved to 30000,30000 (beyond every monitor) and, on Windows, taken out
  of the taskbar and Alt+Tab (`WS_EX_TOOLWINDOW`). They are never minimized and never headless:
  a minimized window stops drawing.
- A window nobody sees keeps drawing because the visible browser starts with
  `--disable-backgrounding-occluded-windows` and `--disable-features=CalculateNativeWinOcclusion`.
  Checked here with Brave: without them, a covered or off-screen window gets no frames at all;
  with them, about 60 frames a second off screen.
- The view runs `Page.startScreencast` (JPEG) on a DevTools session of its own, attached to the
  tab, with one frame in flight: the next frame is acknowledged to the browser only once the app
  says it drew the last (or after 3 s). The picture is the pane's size times its pixel ratio (at
  most 2560 each way), and the parked window is resized until the page is exactly the pane's size
  (measured and corrected, since the window's frame is not known up front), unless the agent set
  a viewport of its own. Headless, the same view works and the hand-off is possible with the app
  open.
- A window draws only its front tab, so showing a tab brings it to the front of its window
  (`Target.activateTarget`). When that would take the keyboard from the user's window, the
  keyboard is given back. At the start of each call, the agent's tab is brought back to the front,
  so the pane follows the agent while it works.
- Tab titles and addresses are read afresh twice a second while a pane watches (the browser
  reports a changed title only now and then).

**The user's input** goes to the shown tab through `Input.dispatchMouseEvent`,
`Input.dispatchKeyEvent` (a key that types sends its text; with Ctrl, Alt or Meta it does not, so
shortcuts run) and `Input.insertText` (paste, IME), plus `Page.navigate` (http and https only,
under the same address rules as the agent), history, reload, stop and
`Page.handleJavaScriptDialog`. It is the user's own action, as in a window: no permission prompt,
nothing in the transcript. Frames are never stored.

**Which monitor.** Each client says where it is: the app sends the centre of its window (physical
pixels on Windows, through `screen.dipToScreenPoint`) after every connect and when its window moves
to another display; the TUI on Windows sends the centre of its terminal's window (the console
window, or the terminal that owns a pseudo console such as Windows Terminal's, else the window in
front as it starts). The latest point wins.
- On Windows a new window, a popped-out one and one coming back from the pane is moved onto that
  monitor's work area, centred, with `SetWindowPos`. It keeps its own size if usable, else three
  quarters by nine tenths of the area; a window back from the pane always gets the latter, as its
  size was the pane's. Moving onto a monitor of another scale makes the browser rescale the window
  as it arrives, so it is moved first, its scale is let settle, then it is sized.
- The system window of a DevTools window is found by the browser's process id: the one top-level
  browser window that is new since the tab was created (one session at a time creates windows).
- On Linux the DevTools window bounds are used, centred on the point (X11; Wayland lets no program
  place windows); the TUI sends no point there or on macOS.
- When the last pane goes (the app closes), parked windows come back on screen on the last known
  monitor.

**Protocol** (per connection, not stored, not broadcast): commands `browser_client {dock, home}`,
`browser_view {session_id, tab, width, height, scale}` (one view per connection; `session_id:
null` stops it), `browser_view_ack {frame}`, `browser_input {session_id, tab, input}` (`mouse`,
`wheel`, `key`, `text`, `navigate`, `back`, `forward`, `reload`, `stop`, `dialog`) and
`browser_window {session_id, popped}`; events `browser_frame` (base64 JPEG and the page size it
covers, in CSS pixels) and `browser_view_state` (tabs, current, viewing, running, headless,
docked, popped, busy, hand-off, dialog).

**Limits.**
- The browser's own popups are not in the frames: `<select>` lists, file pickers, permission
  prompts, menus. Use the keyboard (arrow keys move a focused `<select>`) or **Pop out**.
- On Linux a parked window keeps its taskbar entry (off screen).
- Popped out is per session until docked back; an agent's new window follows that choice.

**Cloudflare and other bot checks** (asked the same day: *work on all levers to make it work for
free*, as FlareSolverr and "undetected" drivers do): not done. Those tools pass by hiding that the
browser is automated (patched DevTools traces, spoofed fingerprints, synthetic OS-level clicks on
the challenge). That is evasion of a site's bot detection, which codado does not build (§1, §5).
What changed instead is the honest path: when the free first pass (§5) does not clear a check, the
hand-off now happens in the pane, where the user clicks the check box themselves; or they pop the
window out and do it there. The paid path (§5, §6) is unchanged for reCAPTCHA and Turnstile
widgets; the check page itself has no paid route.

*A person could not pass a check either* (reported the next day: the user solved a Cloudflare check
by hand, in the pane and popped out, and it went round "Verifying you are human" each time, while
another browser passed). Two causes: clicks in the pane are input codado sends through DevTools,
not the user's own mouse; and codado was attached to the check's own frame, holding its requests
to the URL rules. Fixed by **taking over** (§5): the pane steers a hand-off to the popped-out
window, and codado lets go of the page while the user has it. That changes nothing for the agent:
the `auto` attempt runs on a watched page as before, one plain try, and codado lets go only during
a hand-off a person takes over and only they can end. The `desktop` tool never acts on codado's
browser windows, so the agent cannot be that person. Not yet tried on a real Cloudflare page: the
user is to try one (theirs and a public one), popped out.
