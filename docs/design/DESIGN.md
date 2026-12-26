# codado desktop: design spec (FINAL)

This is the spec implementers follow for the desktop app (Tauri 2 + React 19 + TS + Vite + Tailwind v4,
WebView2 on Windows, WebKitGTK on Linux). It supersedes the three competing mockups in
`docs/design/mockups/`.

| File | What it is |
|---|---|
| `docs/design/DESIGN.md` | This spec. If this file and the reference pages disagree, this file wins. |
| `docs/design/tokens.css` | Every design token, dark (default) and light, ready to import. Components read only these variables. |
| `docs/design/reference/*.html` | Static reference pages built only from `tokens.css` + `reference/app.css`: `main`, `empty`, `models`, `settings`, `narrow`, plus `palette` (command palette) and `states` (every component state). |
| `docs/design/reference/shots/` | 37 screenshots: every page in dark and light (Chromium ≈ WebView2), main and narrow in WebKit (≈ WebKitGTK), six breakpoints, compact density, focus captures, 2x details. |
| `docs/design/reference/_tools/refserver.mjs` | The static server + Playwright screenshot/audit tool used to validate the reference (section 13). |

Reference pages take `?theme=dark|light`, `?density=compact`, `?reading=sans` and `?motion=reduce`.
`main.html#top` shows the transcript scrolled up with the "Jump to latest" pill.

---

## 1. Decision

**Base: A-calm's visual system, B-dense's information architecture, C-modern's component craft.**
Combined judge scores (aesthetics / power-usability / system): A 8 / 6 / 7, B 6 / 8 / 6.5, C 7.5 / 6.5 / 6.
A and B tie on the two weighted lenses (7.0 each); A wins on system quality and is the only one that
reads like the Claude desktop app, so it is the visual base. B supplies the structure a person running
many overnight sessions needs. C supplies the finish of individual components.

| From | Kept |
|---|---|
| A-calm | Warm paper / warm ink palette with one ink-blue accent; three type voices (serif prose, sans UI, mono code); quiet outline tool cards; the permission card as the only raised element in the transcript; muted 4-line thinking tail; serif greeting; context breakdown; per-image token cost; token discipline (alpha hovers, "text-3 is AA everywhere"); lowest-cost rendering. |
| B-dense | Status bar (daemon, counters, today's spend, provider health, SSH host); sidebar activity line; All / Active / Unread filters; header state pill with elapsed time and branch; inline effort segment; labelled Queue / Stop; queue tab with count, edit, remove, Steer now; per-turn footer; tabular numerals everywhere; diffstat blocks; shell footer "auto-allowed by rule"; inspector tabs; cross-session approvals; project cards with branch + dirty state; global focus ring; reduced-motion kill switch; one glyph per SessionStatus. |
| C-modern | Viewport-based column centering (`--col-x`) so a classic scrollbar never shifts the transcript off the composer; state-as-ARIA styling (`aria-pressed`, `aria-expanded`, `aria-current`, `role=switch`); permission action band; model picker with scrim, footer detail and cold-cache switch cost; settings layout (provider rows, theme preview cards, radio cards with "Risky", quiet hours, daemon card); word-level diff highlights + Unified/Split; context-ring tooltip; global ligature kill. |
| New | Docked approval tray for other sessions; permission focus rule + 400 ms guard; Ctrl+J (next session that needs you), Ctrl+1..9, Ctrl+Tab; stall detection; "since you left" digest; turn fold summary for 200-step turns; text-only model warning in the composer; double-Esc for long runs; Compact density; forced-colors support. |

Every weakness the judges raised and how it is resolved is listed in **Appendix A**.

---

## 2. Principles

1. **Reading first, state always.** The transcript reads like a well-set page (serif prose, one
   centered column). Live state of every session is visible from every screen (sidebar line 2,
   header state pill, status bar, needs-you pill) without competing with the page.
2. **Quiet success, loud problems.** Completed tools are a gray icon. Anything not done replaces
   the icon with a state glyph. Amber = needs you, red = error, green = additions/success, ink
   blue = the single accent (primary action, running, unread, focus). Nothing else is colored.
3. **One raised thing at a time.** Inside the transcript only a permission request is raised
   (surface + amber border + ring + shadow). Popovers and toasts are raised above the app.
4. **Shape before color.** Every state has its own glyph shape; color is redundant.
5. **Numbers are tabular, commands are literal.** All counts, costs, durations, percentages use
   tabular figures. Code, paths and commands use the mono face with ligatures off.
6. **Keyboard everywhere, but nothing destructive by accident.** Every action has a key; approval
   keys never fire from text the user is typing; a long run never stops on a single stray Esc.
7. **Same pixels on Windows and Linux.** Bundled fonts, explicit line-heights, no engine-specific
   effects. What cannot be identical is listed in section 10.
8. **Cheap to render.** No blur, no animated shadows, no per-card shadows; the 10k-message session
   budget from DESKTOP.md drives every effect choice.

---

## 3. Layout

### 3.1 Frame

```
┌ sidebar 264 ─┬ header 56 (custom title bar: title·state / path·branch │ ctx · model · mode · split · inspector │ ─ □ ×) ┐
│ brand  ⌧     ├──────────────────────────────────────────────────────────────────────────────┬ inspector 304 ┤
│ New session  │                transcript (column 760, centered from --stage-w)               │ Overview│Files│Jobs
│ Search       │                                                                              │ Context        │
│ All Act Unr  │                                                                              │ Plan           │
│ groups/rows  │      approval tray (other sessions) · queued tab · composer · hint row        │ Files · Jobs   │
│ Settings  ☾  │                                                                              │ Allow rules    │
└ status bar 24: daemon · running · needs you · error ···· today $ · provider health · SSH host ─────────────────┘
```

- The **header is the title bar** (`decorations: false`; `data-tauri-drag-region` on its empty space
  and on the sidebar top). It spans the main area and the inspector; the inspector starts below it.
  The sidebar top row is the same height so the borders line up.
- The **status bar** spans the full width.
- **Stage** = the area between sidebar and inspector. Transcript and composer dock share one column.

### 3.2 Breakpoints

| Window width | Sidebar | Inspector | Gutter |
|---|---|---|---|
| ≥ 1360 | 264 | docked 304 when toggled on | 32 |
| 1100 – 1359 | 264 | overlay sheet from the right (closed by default; `--z-sheet`, no scrim, closes on Esc / outside click) | 32 |
| < 1100 | 56 px rail (6.4) | overlay sheet | 24 |

Minimum window size is 900 × 600 (Tauri `minWidth` / `minHeight`). The user can collapse the sidebar
to the rail at any width (Ctrl+B); the choice persists.

### 3.3 Column centering (identical on WebView2 and WebKitGTK)

```
--stage-w : stage width in px, set by a ResizeObserver on the stage (reference: 100vw − sidebar − inspector)
--col     : min(var(--col-w), --stage-w − 2·--gutter)          (--col-w 760; 860 in compact density)
--col-x   : (--stage-w − --col) / 2
.column, .dock-inner { width: var(--col); margin-left: var(--col-x) }
```

Do not center with `margin: auto` inside the scroller and do not use `scrollbar-gutter`: WebKitGTK's
classic scrollbar would shift the transcript off the composer (B's 5 px bug). Measured result: column
and dock edges are identical to the pixel in both engines at 1024, 1152, 1280, 1366, 1440 and 1920.

### 3.4 Header compression (title and branch never go)

The header measures itself (ResizeObserver) and hides items **in this order** until the title block
gets its natural width, with a hard floor of 240 px for the title block:

1. message count (row 2)
2. context window ("/ 1.05M"; the ring and "412k" stay)
3. (nothing since the model and mode left the header; the step number stays reserved)
4. elapsed time in the state pill, split button (moves into the "⋯" menu)

The path in row 2 truncates from the left ("…/codado") before anything else in that row; the
branch never truncates. A long title truncates with an ellipsis only after step 4 and shows the full
title in a tooltip. The reference approximates this with viewport media queries (`.c-hide-1..4`).

### 3.5 Z-layers

| Token | Value | Use |
|---|---|---|
| `--z-base` | 0 | content |
| `--z-sticky` | 10 | transcript fades, sticky table heads |
| `--z-dock` | 20 | composer dock, jump-to-latest |
| `--z-sheet` | 30 | inspector overlay sheet |
| `--z-menu` | 40 | dropdowns, context menus, @ and / popovers |
| `--z-scrim` | 50 | modal scrim |
| `--z-modal` | 60 | palette, model picker, lightbox, confirm dialogs |
| `--z-toast` | 70 | toasts |
| `--z-tooltip` | 80 | tooltips, hover peeks |
| `--z-dropzone` | 90 | drag-and-drop overlay |
| `--z-winctl` | 100 | caption buttons (always clickable) |

---

## 4. Tokens

All values live in `tokens.css`. Dark ("Ink") is the `:root` default; light ("Paper") is
`:root[data-theme=light]`, repeated under `@media (prefers-color-scheme: light) :root:not([data-theme])`
for "follow system". **The app always sets `data-theme` explicitly** (it resolves "Match system" itself
via `matchMedia` and listens for changes); the media block only covers first paint and the static
reference. A unit test must assert the two light blocks are identical (checked for this delivery:
identical apart from two theme-independent tokens).

Tailwind v4 wiring (one-to-one names, so a utility always reads the live token):

```css
@import "tailwindcss";
@import "./tokens.css";                       /* copy of docs/design/tokens.css, kept in sync by a test */
@theme inline {
  --color-app: var(--bg-app);  --color-canvas: var(--bg-canvas);  --color-raised: var(--bg-raised);
  --color-sunken: var(--bg-sunken);  --color-fg: var(--text);  --color-fg-2: var(--text-2);  --color-fg-3: var(--text-3);
  --color-accent: var(--accent);  --color-accent-text: var(--accent-text);  /* … every color token … */
  --font-ui: var(--font-ui);  --font-prose: var(--prose-font);  --font-mono: var(--font-mono);
  --radius-sm: var(--r-sm);  --radius-md: var(--r-md);  --radius-lg: var(--r-lg);  --radius-xl: var(--r-xl);
  --spacing: 4px;
}
@custom-variant light (&:where([data-theme="light"], [data-theme="light"] *));
```

State styling uses Tailwind's `aria-*` and `data-[state=…]` variants on Radix primitives, so the
visual state can never disagree with what assistive technology reads.

### 4.1 Color

Contrast ratios are WCAG 2.x, computed from the hex values with alpha compositing, and re-measured on
the rendered reference pages (section 13).

**Surfaces**

| Token | Dark (Ink) | Light (Paper) | Use |
|---|---|---|---|
| `--bg-app` | `#191816` | `#F3F0EA` | window base: sidebar, inspector, status bar |
| `--bg-canvas` | `#201F1C` | `#FAF8F4` | reading surface, header, tool cards |
| `--bg-raised` | `#2A2925` | `#FFFFFF` | composer, popovers, selected row, permission card |
| `--bg-raised-hover` | `#393834` | `#F3F1ED` | secondary button hover |
| `--bg-sunken` | `#161513` | `#F2EFE8` | code, command wells, inputs |
| `--bg-sunken-2` | `#2E2C28` | `#EAE6DD` | kbd, table heads, segment track, queued tab |
| `--bg-user` | `#312F2A` | `#ECE7DE` | user bubble |
| `--bg-hover` / `--bg-active` / `--bg-selected` | paper 5% / 8.5% / 7% | ink 5.5% / 9% / 7% | overlays that compose on any surface |
| `--scrim` / `--scrim-strong` | black 44% / 82% | warm ink 24% / 86% | modal scrim / lightbox |
| `--border-subtle` / `--border` / `--border-strong` | `#2D2B27` / `#3A3833` / `#4D4A43` | `#E8E3D9` / `#DCD6CA` / `#C7BFB0` | hairlines → controls → emphasis |

**Text**

| Token | Dark | Light | Contrast (dark · light) |
|---|---|---|---|
| `--text` | `#ECE8E1` | `#1F1D1A` | 13.5 · 16.0 on canvas |
| `--text-2` | `#BDB7AD` | `#57524A` | 8.3 · 7.3 on canvas |
| `--text-3` | `#A29C91` | `#6B655B` | **floor for information.** Dark: 6.0 canvas, 6.5 app, 5.3 raised, 5.1 sunken-2, 4.9 user bubble, 5.0 accent-soft, 4.7 selected row. Light: 5.5 canvas, 5.1 app, 5.8 raised, 4.6 sunken-2, 4.7 user bubble, 4.9 accent-soft. |
| `--text-faint` | `#6E695F` | `#9A9387` | decoration only (separators, chevrons). Never information; separator dots carry `aria-hidden`. |

**Accent (ink blue) and semantic**

| Token | Dark | Light | Notes |
|---|---|---|---|
| `--accent` | `#4F62CF` | `#3B50B5` | fill only; white text 5.3 · 7.0 |
| `--accent-hover` | `#5567D3` | `#31449E` | white text 4.9 · 8.6 |
| `--accent-text` | `#A3B0F7` | `#2E419C` | accent as text/icon; 7.9 · 8.4 on canvas |
| `--accent-soft` / `--accent-border` | `#272C48` / `#3E4980` | `#E9ECF8` / `#C4CBEE` | selected chips, picker row, hunk header, effort tag |
| `--focus` | `#A3B0F7` | `#3B50B5` | focus ring, 7.9 · 6.6 against canvas (≥ 3:1 required) |
| `--ok` / `--ok-soft` / `--ok-border` | `#74C08E` / `#1E2C22` / `#2F4A37` | `#2B7345` / `#E4F0E6` / `#BFDCC6` | ok on ok-soft 6.7 · 4.9 |
| `--warn` / `--warn-soft` / `--warn-border` | `#E7AA45` / `#2D2416` / `#6A4F22` | `#9C5806` / `#FBF1DF` / `#E3BF80` | warn on warn-soft 7.4 · 4.9 |
| `--warn-dot` / `--warn-ring` | `#E7A23A` / amber 16% | `#B87100` / amber 14% | needs-you glyph; light dot is 3.4:1 on app (A's `#D68B12` was 2.4) |
| `--danger` / `--danger-soft` / `--danger-border` | `#F0897C` / `#331D1A` / `#5E2F29` | `#B4382F` / `#FBE9E6` / `#EFC4BD` | danger on danger-soft 6.4 · 5.1 |
| `--danger-solid` | `#C93A2E` | `#B4382F` | destructive fill in confirm dialogs (white text) |
| `--perm-band` | `#2B2821` | `#FEFBF6` | permission card action band (precomputed: no `color-mix()` in production CSS) |
| `--bubble-code` | paper 8% | ink 7% | inline code inside the user bubble |

**Status glyphs** (non-text, all ≥ 3:1 on `--bg-app`): `--st-running` `#A3B0F7`/`#3B50B5`,
`--st-attn` `#E7A23A`/`#B87100`, `--st-unread` `#8394EE`/`#3B50B5`, `--st-error` `#F0897C`/`#B4382F`,
`--st-idle` `#6E695F`/`#8C8476`, `--st-done` `#74C08E`/`#2B7345`.

**Provider and project tiles** (white letter ≥ 4.5:1): `--prov-deepseek` `#3E5BD6`/`#3550C8`,
`--prov-openrouter` `#5A616C`/`#535A64`, `--prov-zai` `#0C7463`/`#0B6B5B`, `--prov-custom` `#6A5F4F`;
`--tile-1..5` for project tiles in the rail (assigned by stable hash of the project path).
Tiles are single letters on a flat color; no vendor logos.

**Diff** (dark / light): `--diff-bg` `#161513`/`#F7F5F0`; add row `#1A291E`/`#EAF3E8`, add gutter
`#203425`/`#DCEBD9`, add word `#2A4A33`/`#D9ECD5`, add fg `#A3DDB0`/`#1E5C31`; del row
`#2E1F1C`/`#FAECE9`, del gutter `#3C2521`/`#F3DCD7`, del word `#5A2E28`/`#F3D3CC`, del fg
`#F4ADA3`/`#8E2A22`; hunk `#23263A`/`#EEF0F8` with `#A9B4EE`/`#3D4A8C`; diffstat blocks add/del/none.
Light rows are ~8% tints (A's saturated mint/pink fixed). Inside a word highlight, comment color
switches to `--text-2` so every syntax color stays ≥ 4.5:1 on the stronger tint.

**Syntax** (Shiki theme source; every color ≥ 4.5:1 on `--bg-sunken`, diff rows and word highlights):

| Token | Dark | Light |
|---|---|---|
| `--syn-fg` | `#E4DFD6` | `#1F1D1A` |
| `--syn-kw` | `#D4A0E8` | `#8A3FA0` |
| `--syn-fn` | `#A3B0F7` | `#3B50B5` |
| `--syn-type` | `#E5BE79` | `#965800` |
| `--syn-str` | `#9FD3A6` | `#2B7345` |
| `--syn-num` | `#F2A97E` | `#A1460F` |
| `--syn-macro` | `#7FCFD6` | `#0F6E78` |
| `--syn-comment` (italic) | `#9A9488` | `#6B655B` |
| `--syn-punct` | `#BDB7AD` | `#57524A` |
| `--syn-attr` | `#D9B07A` | `#8B5A1F` |

Generate two Shiki themes (`codado-ink`, `codado-paper`) from these tokens at build time; never
hard-code colors in grammar scopes.

**Terminal** (ANSI mapping; bright variants map to the same token, bold = weight 700):
`--term-bg` `#141311`/`#F2EFE8`, `--term-fg` `#DCD7CE`/`#2E2B26`, `--term-dim` `#8E887D`/`#6B655B`,
green `#84CF98`/`#2B7444`, red `#F0897C`/`#B4382F`, yellow `#E8C06E`/`#8A5600`, blue `#A3B0F7`/`#3B50B5`,
magenta `#D4A0E8`/`#8A3FA0`, cyan `#7FCFD6`/`#0F6E78`. ANSI black/white map to `--term-fg`/`--term-dim`
so nothing becomes invisible on either theme. 256-color and truecolor sequences are clamped to the
nearest token.

**Context breakdown**: `--ctx-system`, `--ctx-conversation` (accent family), `--ctx-reasoning`,
`--ctx-free`.

### 4.2 Typography

| Voice | Token | Stack | Bundled via |
|---|---|---|---|
| UI | `--font-ui` | "Inter Variable", Inter, "Segoe UI Variable Text", "Segoe UI", system-ui, -apple-system, "Noto Sans", Cantarell, Ubuntu, sans-serif | `@fontsource-variable/inter` |
| Reading (assistant prose, greeting) | `--font-prose` | "Source Serif 4 Variable", "Source Serif 4", "Sitka Text", Charter, "Iowan Old Style", "Noto Serif", Georgia, serif | `@fontsource-variable/source-serif-4` (optical sizing on) |
| Code | `--font-mono` | "JetBrains Mono Variable", "JetBrains Mono", "Cascadia Mono", "Cascadia Code", ui-monospace, "SF Mono", Consolas, "DejaVu Sans Mono", monospace | `@fontsource-variable/jetbrains-mono` |

- Ship latin + latin-ext subsets; preload the three woff2 in `index.html`; `font-display: block`
  (files are local, so this avoids a flash). Append "Segoe UI Emoji", "Noto Color Emoji" to every stack.
- Inter features: `"cv05" 1, "cv08" 1` (l with tail, I with serifs) on the root, so `l`, `I`, `1` in
  paths and titles are distinct. Tabular figures (`tabular-nums`) on every counter, cost, duration,
  percentage and table number. Prose uses `lining-nums`.
- Mono never uses ligatures: `font-variant-ligatures: none; font-feature-settings: "liga" 0, "calt" 0`
  on every mono element, declared **after** any `font` shorthand (the shorthand resets it).
- Line-heights are always explicit numbers or px (never `normal`): engines disagree on `normal`.
  Mono targets in tool headers use `12.5px/18px` (C's `line-height: 1` clipped descenders in WebKit).
- The reference screenshots were rendered with the fallbacks (Segoe UI Variable, Sitka Text, Cascadia
  Mono) because the bundles are not installed on the validation machine. Re-shoot goldens once the app
  bundles the fonts; metrics are close enough that no layout depends on the difference.

| Token | px | Use |
|---|---|---|
| `--fs-2xs` | 11 | kbd, status bar, micro labels, badges |
| `--fs-xs` | 12 | meta, timestamps, hints, sidebar line 2, turn footer |
| `--fs-sm` | 13 | **UI base**: sidebar titles, tool headers, buttons, menus |
| `--fs-md` | 14 | composer, user bubble, tables, thinking body, header title |
| `--fs-prose` | 16 | assistant prose (serif); 15 when reading font is sans |
| `--fs-lg` | 18 | prose h2, large card titles |
| `--fs-xl` | 22 | page titles, context figure |
| `--fs-2xl` | 30 | empty-state greeting (serif) |
| `--fs-code` / `--fs-code-sm` | 12.5 / 11.5 | code, diff, terminal, wells / gutters, paths in meta |

Line heights: `--lh-tight` 1.25, `--lh-ui` 1.45, `--lh-prose` 1.65 (1.6 compact), `--lh-code` 1.6.
Weights: 400 body, 500 labels/pills, 600 titles/verbs/buttons/unread rows, 700 prose `<strong>` only.
Inter tracking: 11 px +0.01em, 13–14 px 0, 18 px −0.011em, 22 px −0.017em, 30 px −0.021em.

**User-adjustable sizes** (Settings › Appearance): Interface size = webview zoom (90–125 %, Tauri
`setZoom`), Reading size 14–20 px (`--prose-size`), Code size 11–15 px (`--code-size`). Reading font
Serif / Sans. Density Comfortable / Compact (`data-density`): compact sets the column to 860, header
48, tool header 32, row 28, prose to the UI sans at 15 px unless reading font is explicitly Serif.

### 4.3 Spacing, radii, elevation, motion

**Spacing**: 4 px grid (`--spacing: 4px`; Tailwind `p-3` = 12 px). Tokens `--sp-1` 4 … `--sp-16` 64,
half steps `--sp-0-5` 2, `--sp-1-5` 6, `--sp-2-5` 10 exist for icon optics only. Lint rule: no literal
px for padding/margin/gap/radius/font-size in component code (B and C both had unused spacing scales).

**Radii** (7 values only): `--r-xs` 4 (kbd, badges, inline code), `--r-sm` 6 (chips, small buttons,
segment items), `--r-md` 8 (buttons, rows, inputs), `--r-lg` 10 (tool cards, code, tables, attachment
chips), `--r-xl` 14 (permission card, settings cards, popovers, palette), `--r-2xl` 18 (composer, user
bubble), `--r-full`.

**Elevation**: `--shadow-1` (selected row, chips, new-session button), `--shadow-2` (permission card,
jump pill), `--shadow-composer`, `--shadow-pop` (popovers, palette, toasts, peeks). Dark relies on
borders and a 1 px top highlight (`--hl-top`), not heavier shadows. Tool cards have **no** shadow.
Budget: at most ~12 shadowed elements on screen.

**Motion**

| Token | Value | Use |
|---|---|---|
| `--dur-instant` | 80 ms | press |
| `--dur-fast` | 140 ms | hover, color |
| `--dur-base` | 200 ms | chevron rotation, toggles |
| `--dur-slow` | 320 ms | sheet in/out |
| `--dur-spin` | 900 ms | spinners (transform) |
| `--dur-shimmer` | 2000 ms | "Thinking" label |
| `--dur-pulse` | 2000 ms | needs-you halo (opacity + scale of a pseudo-element) |
| `--dur-caret` | 1100 ms | stream caret (opacity, `steps(1)`) |
| `--ease-out` / `--ease-in-out` | `cubic-bezier(.2,.8,.2,1)` / `cubic-bezier(.65,0,.35,1)` | |

Rules: animate only `transform` and `opacity`, except the shimmer's `background-position` on the
label (painted area < 2,000 px², allowed). Never animate `box-shadow`, `filter`, `backdrop-filter`,
`height`, or anything on a large area. Expand/collapse is **instant** (content fades in over 120 ms,
the chevron rotates): animating height fights the virtualizer's measurement.

Reduced motion (`prefers-reduced-motion` **or** Settings › Reduce motion → `data-motion=reduce`):
spinners become a static three-quarter ring (shape kept), shimmer becomes static `--text-2`, caret and
halo stop, sheets appear without sliding.

---

## 5. Shared primitives

- **Buttons (one vocabulary everywhere)**: Primary = `--accent` fill + white text (one per surface:
  Send/Queue, Allow once, Save). Secondary = raised fill + `--border`. Ghost = text-2, hover overlay.
  Destructive = `--danger` text on ghost (Deny, Delete); a destructive confirm uses `--danger-solid`.
  Heights 32 (`--control-h`) and 26 (`-sm`). No black/white "stop discs" (A), no lime (B).
- **Icon buttons**: 32 / 28 / 24 px (24 is the minimum target). Icons are lucide at 16 px, stroke 1.75
  (14 px in dense rows, 12 px only as decoration inside text).
- **Segmented control**: track `--bg-sunken-2`, item 24 px, pressed item raised + `--shadow-1`. Visual
  state comes from `aria-pressed` (or `aria-selected` for tabs).
- **Keycaps** (`.kbd`): hint only, never a click target. Combined chords render in one chip
  ("Alt ⏎"). Shown only in: the composer hint row, the permission card/tray, menus, the palette, the
  picker footer, tooltips, and the two sidebar actions. Not on every button (B's noise).
- **Tags**: 20 px, `--r-xs`, 11 px semibold; neutral / accent / ok / warn / danger / outline.
- **Tooltips**: 500 ms delay, `--bg-raised`, `--shadow-pop`, 12 px; include the shortcut.
- **Inputs**: 32 px, `--bg-sunken`, `--border`, leading icon in text-3, placeholder text-3; focus =
  2 px `--focus` ring.
- **Switch**: 40 × 24 (`role=switch`, `aria-checked`), knob 16. **Radio card**: `role=radio`,
  `aria-checked`, accent-soft when checked.

---

## 6. Components

### 6.1 Window chrome

- **Windows**: `decorations: false`; caption buttons 46 px wide × header height, 10 px 1 px-stroke
  glyphs, hover `--bg-hover`, close hover `#C42B1C` + white. Keep Windows 11 Snap Layouts on the
  maximize button (e.g. `tauri-plugin-decorum` or the `WM_NCHITTEST` HTMAXBUTTON approach).
- **Linux**: same custom header. Read the desktop's button layout (`gsettings get
  org.gnome.desktop.wm.preferences button-layout` / KDE equivalent) on the Rust side and render
  GNOME-style 24 px round buttons on the side it says. On tiling WMs (Sway, i3, Hyprland) hide caption
  buttons. Settings › Appearance › "Use system title bar" turns `decorations` back on as an escape hatch;
  the header then drops its caption area.
- Double-click on the drag region maximizes. The drag region never covers interactive elements.

### 6.2 Sidebar

Anatomy (top → bottom): brand row (mark + "codado", collapse button) · **New session** (raised
button, Ctrl N; uses the current project, Ctrl Shift N picks a folder) · **Search** (opens the palette,
Ctrl K) · **filter segment** All N / Active N / Unread N + group toggle (by project / by recency) ·
session list · footer (Settings, theme toggle).

**Groups**: by project (cwd), most recent activity first; header row = chevron, project name
(semibold), path (mono, ellipsis) or `SSH host` chip for remote workspaces, count; hover reveals
"+" (new session here) and "⋯". In "by recency" mode groups are Today / Yesterday / Previous 7 days /
Older. Sessions older than 7 days collapse into "N older sessions".

**Session row** (`<a href>` with `aria-current="page"` when open; roving tabindex):

| Line | Content |
|---|---|
| 1 | status glyph (16 px column) · title (13 px; semibold when unread, needs you, or open) · relative time (11 px, tabular) |
| 2 | only for non-idle or unread rows (idle + read rows stay one line, A's calm rule) |

Line 2 says **what the session is doing now** (data: section 11):

| State | Line 2 (12 px, text-3 unless noted) |
|---|---|
| Running, thinking | `Thinking · 84 tok/s · step 37` |
| Running, tool | `Shell · cargo bench -p codado-store · 6m 12s` (command in mono 11 px) |
| Running, long | `Running · step 214 · 7h 41m` |
| Needs you (warn) | `Wants to run cargo run -p codado-bench` / `Wants to edit src/ws.rs` |
| Stalled (warn) | `Stalled · no tokens for 6m · z.ai slow` (running, no token for ≥ 5 min) |
| Error (danger) | `Provider 429 · retries exhausted` |
| Interrupted | `Interrupted · daemon restarted · resumes on start` |
| Unread (finished) | `Done · 6 files · +214 −31 · $1.12` |

Open row: raised surface + `--shadow-1`. Hover: overlay. Hover actions: rename (F2), more (⋯ →
Rename, Open in split, Copy session id, Delete…). Hovering a truncated title shows the peek card.
Delete asks for confirmation (destructive button) and never stops a running turn silently: it says
"This session is running; deleting stops it".

### 6.3 Status glyphs

| SessionStatus / derived | Glyph (16 px box) |
|---|---|
| Running | 12 px ring, two quarters `--st-running`, rotating |
| AwaitingPermission (needs you) | 8 px `--st-attn` dot + 3 px static halo + breathing outer ring |
| Unread (finished while unseen) | 8 px solid `--st-unread` dot |
| Error | 14 px circle-alert icon, `--st-error` |
| Stalled (Running + no tokens ≥ 5 min) | 12 px dashed ring, `--st-attn`, static |
| Interrupted | 14 px circle-pause icon, text-3 |
| Idle | nothing in the sidebar; 7 px hollow ring in the rail and recent lists |
| Done (digest, hosts) | 14 px check, `--st-done` |

Every glyph has `role="img"` and an `aria-label`. Priority when several apply: needs you > error >
stalled > running > interrupted > unread > idle.

### 6.4 Narrow rail (< 1100, or collapsed)

56 px column: mark · New session · Search · separator · per project a **project tile** (22 × 18,
`--tile-n`, first letter, "SSH" corner tag for remote) followed by its **session tiles** (36 × 32)
that show the session's status glyph at 115 %. The open session gets a raised tile, accent inset
border and a 3 px accent bar on the left edge. Every tile has an `aria-label` (title) and a **hover
peek** card (280 px): project + SSH chip, status glyph + title, line 2, model · context % · cost.
No two-letter initials (A and B). Footer: expand sidebar, Settings.

### 6.5 Header

Row 1: **title** (14 px semibold; click or F2 to rename inline; Enter saves, Esc cancels) + **state
pill** (Running · 4m 12s in accent-soft with spinner; Needs you · 38s in warn-soft; Error in
danger-soft; Interrupted neutral; nothing when idle). Row 2 (12 px text-3): folder icon + path (mono
11.5, truncates from the left), branch icon + branch (mono, never truncates), message count,
`SSH host` chip for remote sessions.

Right cluster (pills are 30 px, `--border-subtle` outline, hover overlay):

| Item | Content | Click |
|---|---|---|
| Needs-you pill | amber pill "N needs you", only when **other** sessions wait and no approval bar shows them (Home, Settings), and always below 1100 | jumps to the next one (Ctrl J) |
| Context pill | ring (39 %, amber ≥ 75 %, red ≥ 90 %) · "412k / 1.05M" · divider · session cost "$0.17" | opens the context tooltip/inspector Overview |
| Split | columns icon | toggle split view (Ctrl \) |
| Inspector | panel-right icon, `aria-pressed` | toggle inspector (Ctrl I) |

The model, its effort and the permission mode are chosen in the composer (6.14) and shown only there;
the session's cost is shown only here (its breakdown in the tooltip).

**Context tooltip** (hover 300 ms or focus): tokens 412,318 / 1,048,576, cache hit last request,
session output tokens, requests, session cost, auto-compact threshold (when configured).

### 6.6 Transcript

- TanStack Virtual with dynamic row measurement; one virtual row per message part group (a user
  message; a thinking block; a tool group; a prose block; a footer). Stick-to-bottom while streaming
  unless the user scrolled up more than 48 px.
- Column 760 (860 compact); vertical rhythm: 32 px between turns (24 compact), 16 px between blocks
  in an assistant turn (12 compact), 12 px between prose paragraphs.
- A 36 px fade sits above the dock. **Jump to latest** appears when scrolled up during streaming or
  when new content arrived: the fade grows to 72 px and the pill (live dot · "Jump to latest · 3 new" ·
  arrow) floats inside it, centered on the column, never over a crisp text line (A's bug). End or
  Ctrl+End also jumps.
- Session switch restores the previous scroll anchor (message id + offset), not an index.
- **Find in session** (Ctrl F): a compact search field slides into the top-right of the stage;
  matches highlight in prose, tool targets and outputs; Enter / Shift+Enter cycle.

### 6.7 User turn

Right-aligned **sans** bubble (14 px / 1.6, `--bg-user`, radius 18, max 86 % of the column):
the user's voice is sans, the assistant's is serif, so the two never blur (A's serif bubble fixed).
Attachments sit above the bubble: image thumbnails 184 × 115 with a filename caption (solid
`rgba(20,18,14,.78)` chip, no blur) that open the lightbox; file chips (type tile, name, "JSON · 1.8 MB").
Messages from other origins (`MessageOrigin` ≠ user) show an origin label above ("Watchguard",
"Orchestrator", "From session · <title>") and a transparent bubble with a dashed `--border-strong`
outline. Hover shows the time and actions (copy, edit-and-resend for the last user message).

### 6.8 Assistant prose

Serif `--prose-size`/`--lh-prose` in `--text`; markdown via `marked` → memoized block components;
only the unfinished tail block re-parses per frame.

- Headings: h1–h3 in the UI sans (18/16/14 semibold) so structure reads as chrome; lists with text-3
  markers in the UI font (tabular); blockquote: 2 px `--border-strong` rule, text-2.
- Inline code: mono 0.82 em, `--bg-sunken`, `--border-subtle`, radius 4, `white-space: nowrap`.
- Code blocks: `--bg-sunken`, radius 10, 34 px head (language · file path when known · Copy), body
  12.5/1.6 mono, horizontal scroll (never wrap code), Shiki highlighting in a worker once the block is
  closed; plain mono while streaming.
- Tables: hairline grid, 7 × 14 px cells, header row `--bg-sunken` 12 px semibold text-3, numeric
  columns right-aligned tabular; optional inline bar (6 px, `--ctx-conversation`).
- Links: `--accent-text`, 1 px underline offset 2 px; open in the default browser via Tauri shell
  after a confirm for non-https.
- Images from tools (e.g. `read` on a PNG): thumbnail 320 px wide max, click → lightbox.

### 6.9 Thinking

| State | Rendering |
|---|---|
| Live | 16 px left padding with a 2 px rule (`--border` → `--accent-border`). Head: sparkle icon in `--accent-text`, **"Thinking"** with the shimmer, elapsed seconds, token count (tabular). Body: 14 px / 1.6 UI sans in **text-3**, clamped to 4 lines that follow the tail (`justify-content: flex-end`), the top 1.5 em faded with a mask, a 2 px accent caret at the end. It recedes; it never competes with the answer (C's full-contrast card rejected). |
| Done | One quiet line: sparkle · "Thought for 8s · 2.5k tokens" · chevron (13 px text-3). |
| Expanded | Full reasoning in text-2 under the same left rule, max 360 px tall then scrolls. |

Ctrl T toggles the latest thinking block (Ctrl Shift T: all). Token count: chars/4 estimate while
streaming, replaced by `Usage.reasoning_tokens` when the message finishes and has one reasoning part.

### 6.10 Tool calls

**Two weights.** Read-only tools render as **borderless one-line rows** (32 px): read, grep (Search),
glob (Find), list, webfetch (Fetched), todo (Plan), job_output. Mutating and long-running tools render
as **outlined cards** (36 px header, `--border-subtle`, radius 10, no shadow): edit, write, shell,
job_kill. This keeps the column a page, not a stack of boxes (C).

**Header anatomy**: state slot (16 px) · verb (semibold) · target (mono 12.5/18, ellipsis; from
`ToolCallPart.title`, else parsed from input) · meta (right, 12 px text-3, tabular) · chevron.

**State slot** (quiet success: a completed tool shows its tool icon in text-3; any other state
replaces the icon with a glyph, so scanning the left edge finds everything that is not done):

| ToolState | Slot | Verb / meta |
|---|---|---|
| Streaming | spinner | "Edit" + shimmer "Writing input…" |
| Pending | spinner (dim) | queued behind other mutating tools |
| AwaitingPermission | amber shield-alert | "Waiting · needs approval"; the permission card renders right below |
| Running | spinner | present-tense verb ("Running"), live elapsed, Stop (ghost, sm) |
| Completed | tool icon, text-3 | past-tense verb ("Ran", "Read", "Edited") + meta |
| Error | red circle-alert | exit badge red; body expanded |
| Denied | ban icon, text-3 | "Denied by you · “note”" |
| Aborted | circle-stop, text-3 | "Stopped · aborted after 6m 12s" |

**Meta per tool**: read "186 lines" (or "1280×720 image"); grep "14 matches"; glob "212 files";
webfetch "18.2k chars"; edit/write `+13 −4` + 5-block diffstat (blocks proportional, gray when fewer
than 5 lines changed; omit "−0") + duration if > 1 s; shell duration + `exit 0` (ok-soft) / `exit 101`
(danger-soft) badge.

**Grouping**: consecutive completed read-only calls fold into one row "Explored 2 files, 1 search"
(expanded by default only while the turn runs); expanded rows hang off a 1 px guide line. When a
finished turn has more than 12 tool calls, everything between the first and last prose block folds
into a **turn summary row**: "23 tools · 5 edits · 2 shell · +120 −40 · 6m 10s" (click to expand).

**Bodies**:

- **Diff (edit, write)**: unified by default; Unified/Split segment in the header when the card is
  ≥ 720 px wide. Gutters 44 + 44 + 20 (old, new, sign), line numbers 11.5 px. Added lines keep syntax
  colors on the add tint; removed lines are plain `--diff-del-fg` (no syntax) so the new code reads
  first; word-level highlights on paired lines. Diffs longer than 12 lines show the first 12 and a
  full-width "Show N more lines" row. Hunk header row in the hunk colors. Write of a new file shows
  all lines as additions with a "new file" tag; > 400 lines shows the first 40 and "Open full diff".
- **Terminal (shell, job_output)**: `--term-bg`, mono 12.5/19, `pre-wrap` with `overflow-wrap:
  anywhere`; ANSI per 4.1. While running: expanded live tail (last 12 lines) with caret. Completed exit
  0: collapsed, **except** the most recent shell of a running turn, which stays open until the next tool
  starts. Non-zero exit: expanded, showing the tail. First line "··· N earlier lines" (click expands
  to the head + tail kept by the daemon). Footer (32 px): "Auto-allowed by rule `cargo test *`" (when
  applicable) · "1,204 chars · 16 lines" · "Full output" (when `ToolOutput.truncated`, opens the blob)
  · Copy.
- **Read**: expands to a 20-line preview with line numbers; image results show the image.
- **Plan (todo)**: the row says "updated · 2 of 6 done"; the list lives in the inspector.

### 6.11 Permission card (in-session) and approval tray (other sessions)

The card replaces the tool call's body while `ToolState = AwaitingPermission`; it is the only raised
element in the transcript: `--bg-raised`, 1 px `--warn-border`, 3 px static `--warn-ring`,
`--shadow-2`, radius 14.

Anatomy: shield badge (28 px, warn-soft) · title ("Run a shell command?", "Edit crates/…/files.rs?",
"Write outside the workspace?") · "Waiting 38s" tag (right) / detail line (`PermissionRequest.detail`,
text-2) / **command well** (mono 12.5, `$` prompt in text-3, wraps without breaking flags) or, for
edit/write, the diff preview (12 lines + "Show more") / chips: cwd · timeout · branch / **action band**
(`--perm-band`, top hairline): **Allow once** (primary) · **Always allow `<pattern>`** (secondary; the
pattern sits inside the button as a mono chip, middle-ellipsized past 240 px so the trailing `*`
stays visible; full pattern in the tooltip) · **Deny** (destructive ghost) · note icon (Deny with a
note: opens a one-line field, Enter sends `decision: deny, note`).

**Approval bar**: when a session other than the open one requests permission, one 40 px line docks above
the composer (above the queued tab): "**<session title>** wants to run a shell command" · its detail
(mono, ellipsis) · "+2 more" · Review. Clicking it opens the same card as in the session, with "Open
session ↗" and a fold button; several requests stack (the oldest shows; a 6 px "deck edge" and "+2
more" indicate the rest). The approval keys act on the open card only, never on the line. When nothing
waits any more it folds again. It never appears inside another session's transcript (B).

**Focus rule (prevents accidental approvals)**:

- `Enter` / `A` / `D` / `N` act on a card only when the card has focus **or** the composer is focused
  and empty. The hint chips on the card show the live keys ("⏎", "A", "D").
- `Alt+Enter` / `Alt+A` / `Alt+D` / `Alt+N` always work and target the in-session card first, else the
  open approval bar's card. When the composer has a draft, the chips switch to "Alt ⏎", "Alt A", "Alt D".
- Key presses within 400 ms of a card appearing are ignored for approval.
- Text typed in a non-empty composer never approves anything.

### 6.12 Notices and end-of-turn footers

- **Inline notice** (12 px, text-3, glyph): "Retrying in 4s · provider 429 (attempt 2 of 5)";
  "No tokens for 6m · z.ai is slow; the request is still open" + "Retry now". Background-session
  notices go to toasts instead.
- **End footers** (radius 10, 36 px min): Error (`finish = error`): danger-soft + border, "Stopped:
  provider 429, retries exhausted." + detail + Retry (secondary) + Copy error. Interrupted (daemon
  restart): sunken, "Interrupted at 03:12 when the daemon restarted…" + Resume. Aborted by the user:
  "Stopped by you · 2 tools aborted" + Continue. `finish = length`: "Hit the output limit (393k
  tokens)…" + Continue. `content_filter`: "Blocked by the provider's content filter" (no retry).

### 6.13 Per-turn footer

Under every finished assistant turn, always visible and muted (12 px text-3, tabular): copy · retry
icon buttons (text-3, text on hover; icons that are the only label of a control need ≥ 3:1, which
rules out text-faint) · `DeepSeek V4.1 Flash · 394k in · 97% cached · 2.9k out ·
$0.005 · 41s`. Multiple requests in the turn show "3 requests" first. While streaming, the footer
slot shows `streaming · 84 tok/s`.

### 6.14 Composer dock

Order top → bottom: approval bar (6.11) · queued tab · composer · hint row. Width = the column.

**Composer** (radius 18, `--bg-raised`, `--border`, `--shadow-composer`, 10 px padding):

1. **Attachment chips** (40 px): image (32 px thumbnail, name, "1280×720 · ≈970 tok"), file (type
   tile, name, "TypeScript · 3.1 KB · ≈800 tok"), remove (24 px). Upload progress shows as a 2 px bar
   along the chip's bottom; failure turns the chip danger-soft with Retry.
2. **Text-only warning** (when an image chip exists and the selected model has
   `supports_images = false`): warn-soft row "DeepSeek V4 Pro can't see images. The screenshot will be
   sent as a text placeholder." + "Switch to <nearest vision model>" (secondary sm).
3. **Input**: auto-growing textarea, 14 px / 1.6, min 44 px, max 40 % of window height. IME
   composition never sends on Enter.
4. **Toolbar**: attach (Ctrl U, native dialog) · @ (file mention, daemon `list_files`) · / (commands)
   · spacer · **model button** (provider tile + name + chevron → picker) · **effort segment** (only the
   levels in `ModelInfo.effort_levels`; hidden when empty; Ctrl E cycles; one button with a menu when the composer is under 600 px) · **token estimate**
   ("≈1.2k", includes images) · **permission mode** (shield + "Ask writes" + chevron → the four modes with
   one-line meanings, Auto tagged "Risky"; the icon alone under 600 px; Ctrl Shift M) · actions.
5. **Actions**: idle → **Send** (32 px primary icon button, disabled until there is text or an
   attachment). Running → **Stop** (secondary, square icon) and, when there is a draft, **Queue ⏎**
   (primary). The label always says what Enter will do.

**Queued tab** (attached to the composer top, `--bg-sunken-2`): clock · "Queued" · count badge ·
first queued text (ellipsis) · "after this turn" · **Steer now** (ghost, Ctrl ⏎; re-sends with
`delivery: steer`) · edit · remove. With several queued messages the tab expands into a list.

**Hint row** (11 px text-3): "⏎ queue · Ctrl ⏎ steer now · Shift ⏎ new line · Esc stop" while running;
"⏎ send · Shift ⏎ new line · @ mention a file · / commands" when idle; "⏎ allow · A always · D deny ·
Ctrl J next that needs you" when a permission card is live and the composer is empty. Right side:
allow-rule count.

**Popovers** (`--z-menu`, anchored to the caret, 360 px wide, max 8 rows): `@` lists files (fuzzy,
path dimmed, basename bold, ⏎ inserts a mention chip and attaches); `/` lists commands (`/new`,
`/model`, `/effort`, `/mode`, `/rename`, `/compact`, `/clear-queue`, `/export`).

**Drag and drop**: anywhere in the window shows the drop zone (`--z-dropzone`): canvas at 85 %
opacity (no blur), 2 px dashed `--accent` inset 12 px, "Drop to attach to <session>". Paste of an
image from the clipboard adds a chip.

**Stop safety**: Esc stops the turn; when the turn has run longer than 60 s, the first Esc shows
"Press Esc again to stop" for 2 s and only the second stops it.

### 6.15 Model picker

Opened from the composer model button, the header model pill, or Settings (default model). Modal:
`--scrim` behind (no blur), `--r-xl`, `--shadow-pop`. Built for ten providers and hundreds of models.

**Placement**: in the composer's column (at least 720), beside the message box and never over it. A
session's opens upward from the dock; a new chat's opens **below** the message box; each takes the
other side when its own has under 340 px. Only a window with no room on either side puts it under the
header. One height (580, or the room there is) for every view, so it does not jump between providers.

1. **Search** (56 px): "Search every provider", refresh (re-runs `refresh_models`), Esc chip. Results
   mix providers: name matches first, then favourites and recent; at most 80 rows, then "N more".
2. **Left list** (208 px, sunken): "Your models" (favourites, then what the latest sessions ran on),
   then **Ready** (tile · name · model count) and **Needs attention** (tile · name · reason: "Rate
   limited", "Key rejected", "No key", "Unreachable"). While searching the first entry is "All
   providers", counts are matches, and an entry narrows the results. Opens on "Your models" when it
   holds at least two, else on the current model's provider.
3. **Pane head**: entry name · host · one filter at a time (Vision · Reasoning · 1M context · Under
   $0.50).
4. **Notices**: what is wrong with a provider and its fix (**Add key** / **Fix key** open Settings ›
   Providers; models of a provider without a working key are hidden, except the current one); with an
   image attached, "1 image attached. Text-only models can't see it, so they are dimmed…".
5. **Rows** (54 px): star (favourite) · name (semibold), "Current" tag, over provider or model id and
   capabilities · context · "In / out per 1M". Highlighted: accent-soft + accent border. Dimmed rows
   keep ≥ 4.5:1 and give their reason on the second line; they stay selectable.
6. **Footer**: highlighted model · provider · max output · cached price · "thinking always on" when Off
   is not offered · "next turn ≈ $0.062 (cold cache)" (= `last_context_tokens × input_per_mtok`), with
   its **Effort** segment on the right.
7. **Keys row** (dropped under 460 px of height): ↑↓ model · ←→ provider (search box empty) · ⏎ use ·
   Shift ⏎ set as default · Ctrl E effort.

### 6.16 Inspector (right panel)

304 px, `--bg-app`, tabs **Overview · Files N · Jobs N** (segment). Toggle Ctrl I; docked ≥ 1360,
overlay sheet below.

- **Context**: figure "412,318 / 1,048,576 · 39%" (22 px semibold tabular), segmented bar (system +
  tools / conversation / kept reasoning / free), legend with values, then cache hit (last request),
  auto-compact threshold (when configured), requests.
- **Plan**: `Session.todos` with done (green filled check), in progress (accent dot ring, medium
  weight), pending (hollow); "2 of 6" count.
- **Changed files**: path (dir in text-3, basename text-2, mono 11.5) + `+N −N`; click opens a review
  sheet with all diffs of the session.
- **Background jobs**: spinner · command (mono) · "Running 1h 12m · localhost:5173" · stop button.
- **Allow rules**: tool · pattern chip · remove.
- Files and Jobs tabs show the full lists with sorting.

### 6.17 Status bar

24 px, full width, 11 px text-3, tabular, items are 20 px hoverable buttons: ● daemon 0.4.2 · up 3d
4h (click → Settings › Daemon) · ● update 0.6.0 (accent: a newer release; click → Settings › Daemon &
about › Updates) · ● 4 running · ● 1 needs you (warn, click = Ctrl J) · ● 1 error
(danger, filters the sidebar) · spacer · today $11.86 · provider health ("8 providers ready", then only
those with a problem: "z.ai rate limited", "openrouter key rejected") · SSH host. Dots are 6 px. Low contrast by design; it
informs without competing.

### 6.18 Command palette (Ctrl K)

Modal at 12 vh from the top, 640 px, scrim. Search field + scope segment (All / Sessions / Actions /
Files; Tab cycles; prefixes `>` actions, `@` files). Sections: **Sessions** (status glyph, title with
match highlighted in `--accent-text`, line-2 text or a full-text snippet from `search_sessions`,
project on the right), **Actions** (icon, label, shortcut), **Files in <project>** (mono paths, "attach").
Keys: ↑↓, ⏎ open, Ctrl ⏎ open in split, Esc. Selected row = accent-soft + accent border.

### 6.19 Settings

Full page in the main area; the sidebar becomes the settings nav: Back to sessions · Esc, then two
groups named for who a setting applies to. **Every client** (saved by the daemon in config.toml; the
desktop app, the TUI and the CLI all use it): Providers, Web search, Session defaults, Daemon & about.
**This app** (saved on this computer): Appearance, Notifications, Keyboard. A nav item carries one
trailing hint at most: Providers "1 issue" (danger); Daemon & about "Not connected" (danger),
"Update ready" (accent, a newer codado is installed) or "Update available" (accent, a newer release). No nav footer. Up / Down move between items.

**One page per nav item, single column.** The nav label, the page title and the section id are one
thing; there is no scroll spy. Header bar: "Settings", the save status ("Saving…" / "All changes
saved" / "Some changes weren't saved"; settings apply at once, there is no Save button), "Search
settings" (Ctrl F). Page: column `--col-w`, centered (§3.3); h1 = the page title (22 px) with a scope
tag on its line ("Every client" / "This app only", outline tag, its tooltip says where the setting is
saved), one purpose line, then cards (radius 14, `--border-subtle`) 16 px apart. A card has a header
(title, optional one-line description and action, no icon tile) only when its page has more than one
card. Rows: label + one-line help on the left, control on the right, 56 px minimum, hairline between
rows; each row has an id (`#settings-row-<id>`). `openSettings()` returns to the page open last
(Providers the first time); `openSettings(id, row)` opens a page and flashes one row (accent-soft,
fading; only the scroll under Reduce motion). Old ids still land: models and permissions → Session
defaults, about → Daemon & about, general → the page open last.

**Search** matches rows on every page (label, help, keywords, page title; providers, engines and
shortcuts by name) and replaces the page with "Results for …": one card per page with matches (page
icon, title, scope tag), each match a link (label, help, chevron) that opens its page and flashes the
row. Pages without a match dim in the nav. Esc clears; Down moves into the results.

- **Providers**: one card, one line per provider (52 px): tile, name + tag (Default, Coding plan),
  status on the right (connected · models · latency / rate limited · reset / key rejected / no key
  yet), chevron. Lines are grouped **Needs attention**, **Ready**, **Not set up** (headings only when
  there is more than one group). A line opens on click: host (mono), the key masked with its real last
  four characters ("sk-••••3f9a"), Replace, ⋯. A rejected key's line starts open with an explanation
  box (danger-soft): what the provider said, when, which key (last four), what is paused and what is
  not, then a "Paste a new key" field + "Save and test" + "Get a key ↗". Keys are written via
  `set_api_key` and never read back. Last row: Add a provider (dialog with presets and any
  OpenAI-compatible server).
- **Web search**: one card. "Search with" (All at once / One at a time, the cost in the help line),
  then one row per engine: switch, key field as for providers, order arrows for the API engines.
- **Session defaults**: card Model: Model (button with provider tile; opens the model picker, Enter
  sets the default), Reasoning effort (segment; only the model's levels). Card Permissions: Permission
  mode as four radio cards (Auto "Risky", Accept edits, Ask before writes, Read-only) with one-line
  meanings; a footnote says "Always allow" rules belong to one session and live in the inspector.
  Changing a default never touches a running session.
- **Daemon & about**: card Daemon: Status (connected · pid · uptime · address), Restart daemon
  (below), Resume interrupted turns (switch: after a restart or a crash, running turns continue on
  their own; off, they wait), Config file (path + Open config file). Card Updates (below). Card About:
  app version, platform, daemon version (with its commit) and protocol.
  **Restart daemon** is a live hand-off, the same as `codado upgrade`: a new daemon asks the running
  one to hand off; running turns pause and continue on it (or stop and wait when Resume interrupted
  turns is off); background jobs that sessions started are stopped. The row says before the click
  what will happen and on which version, worked out by the shell when the page opens (`<installed
  codado> version --json` against the daemon's `hello`): a newer codado installed (the copy the app
  ships in `resources/bin`, `CODADO_BIN`, PATH, or the repository build in development) → tag "Update
  ready", a sunken version strip (Running version · commit · date / Installed version · commit · date ·
  where it comes from, and its path), primary "Restart to 0.3.1"; otherwise the daemon restarts on its
  own build (`hello.exe`, its private copy) → help names the version, secondary "Restart". It never goes
  back to an older installed copy. Checking: spinner, disabled. Restarting: busy "Restarting…". Done:
  toast "Daemon restarted · 0.3.0 → 0.3.1". Failed: inline danger-soft box ("The daemon didn't
  restart." whether the old one still runs, what the CLI said, Copy details) and "Try again". Disabled
  with the reason when not connected, in the browser preview, or with no codado to restart with.
  Asks first (neutral ConfirmDialog) only while sessions or background jobs run: "Restart the daemon
  with 3 sessions running?" with what happens to them and the version it comes back on.
  **Updates** (docs/UPDATES_PLAN.md; saved on this computer): row Updates, its help the state in one
  line ("You're on the latest version, 0.5.1 · checked 5m ago", "codado 0.6.0 is available · released
  Dec 14. You have 0.5.1.", "Downloading codado 0.6.0 · 42 % · 44 MB", "Checking the release's
  signature and the download…"), tag "Update available". With a release: a sunken box (its name,
  date, the file for this computer and its size, ghost "Release notes"), a progress bar while it
  downloads, the primary button for this kind of install ("Install 0.6.0 and restart" on Windows and
  for an AppImage, "Download 0.6.0" for a `.deb`, "Open the release page" for a copy that can't update
  itself) and one sentence on what the click does; secondary "Check now". A `.deb` ends in a sunken box
  with the `apt` command, Copy command, Show in folder and "Restart codado". Failures in a danger-soft
  box (role alert) with the reason. Row Check for updates automatically (switch, default on: at
  start-up and every 6 hours). Nothing installs without the click. After an update the new version
  shows a toast "Updated to codado 0.6.0" with what happened to the daemon, once; an install that did
  not happen is an error toast.
- **Appearance**: card Theme: preview cards (Ink, Paper, Match system; the card for what is on screen
  is checked). Card Text: Reading font (Serif / Sans), Reading size, Code size, Interface size (sliders
  with px or % readouts), Density (Comfortable / Compact). Card Window and motion: Reduce motion, Use
  system title bar (from the next launch). No accent picker (it multiplies the contrast matrix; C).
- **Notifications**: card Notify me when: Needs permission (also when focused, if that session is not
  on screen), Session finished (cost + files changed), Errors, rate limits and stalls. Card Quiet hours:
  the switch in its header, the time fields below; permission requests still notify.
- **Keyboard**: one card, the table in section 7 (read-only in v1).

Remote hosts (SSH) get their own page in the Every client group when they ship; there is no
placeholder until then.

### 6.20 Empty state / Home

Shown for "New session" and on launch when no session was open.

1. **Since you left** (only after ≥ 60 min without interaction, dismissible): history icon · "Since
   23:40" · ✓ 3 finished · ● 1 needs you · ⓘ 1 error (each a link) · "$8.42 spent". Below it, up to four sessions, those that need the person first:
   glyph · title · what it answered · files changed.
2. **Greeting** (serif 30 px): mark · "Good evening, Alice." + "What are we building?" in text-3.
   The name comes from the OS account; time-of-day aware. While no provider can answer (the first
   start), a card follows: "First, connect a model" with Add an API key (primary) and Use a local
   model or another service.
3. **Start in**: project cards (3 columns; name, branch + dirty state "· 3 changed" in warn or
   "· clean" in ok, SSH chip for remote; the path is the tooltip) + "Open folder…" ghost button. The
   selected card is accent-soft with a check.
4. **Composer (large)**: min input height 72 px. The model picker opens below it (6.15).
5. **Suggestions** (one row of chips, 32 px): concrete, from git status ("Finish perf/mention-index")
   first, then generic ones; the tooltip has the description and the source.
6. **Recent in <project>** (3 rows): status glyph · title · model · age.

### 6.21 Split view

Ctrl \ splits the stage into two panes (min 560 px each; disabled below 1240 px with a tooltip).
Each pane has its own compact header (title, state pill, context pill),
transcript and composer. The active pane gets a 2 px `--accent-text` line on its header's bottom
edge; the inspector follows the active pane. Ctrl ⏎ in the palette or "Open in split" in a row menu
opens a session in the other pane; Ctrl W closes the active pane (never stops a session); F6 moves
focus between panes.

### 6.22 Toasts, native notifications, tray

- **Toasts** (bottom-right above the status bar, 360 px, max 3 stacked, newest on top): only for
  background sessions (the open session reports inline). Needs you (amber border, Review / Open
  session; stays until handled), Finished (check, files · diff · cost · duration; 6 s), Error (alert,
  Retry; stays). Hover pauses dismissal.
- **Native notifications** (Tauri) when the window is unfocused, or the session is not on screen, per
  Settings; clicking focuses the window and opens the session. Quiet hours suppress all but permission
  requests.
- **Tray icon**: monochrome mark with a badge for "needs you" count (amber) or running count; menu:
  Show codado, sessions that need you, New session, Quit. Quit asks: "Sessions keep running in the
  daemon. Quit the app only / Stop the daemon too". Closing the window only hides it (Settings ›
  Notifications › Stay in the tray), said once in a notification.

### 6.23 Daemon connection banner

Below the header, full stage width, 36 px: warn-soft "Reconnecting to the daemon… attempt 3.
Sessions keep running." with spinner (after 2 s of disconnection; silent before that); danger-soft
"Can't reach the daemon for 40s." + "Force restart" after 30 s (ends a daemon that does not answer
and starts a fresh one; Settings' Restart daemon is the polite hand-off). Composer stays usable; sends queue locally and
flush on reconnect. Live daemon upgrade shows "Updating the daemon…" (neutral) and never closes the
window.

### 6.24 Lightbox, menus, dialogs

Lightbox: `--scrim-strong`, image centered (max 90 % × 85 %), name · dimensions · Copy · Save · Open,
←/→ between images of the message, Esc. Context menus and confirm dialogs: Radix primitives, radius
14, `--shadow-pop`; destructive confirms put the destructive button last with `--danger-solid`.

---

## 7. Keyboard

| Scope | Keys | Action |
|---|---|---|
| Global | Ctrl K | command palette |
| | Ctrl N / Ctrl Shift N | new session in current project / pick folder |
| | Ctrl 1…9 | open the Nth session in sidebar order |
| | Ctrl Tab / Ctrl Shift Tab | next / previous session (most recently used) |
| | **Ctrl J** / Ctrl Shift J | next session that needs you / next unread |
| | Ctrl B | sidebar ↔ rail |
| | Ctrl I | inspector |
| | Ctrl \ | split view |
| | Ctrl W | close active split pane (never stops a session) |
| | F6 / Shift F6 | cycle focus: sidebar → transcript → composer → inspector |
| | Ctrl , | settings |
| | Ctrl F / Ctrl Shift F | find in session / search all sessions |
| | Ctrl = / Ctrl − / Ctrl 0 | interface size |
| | Esc | close the topmost popover, sheet or dialog |
| Session | F2 | rename |
| | Ctrl T / Ctrl Shift T | toggle latest / all thinking blocks |
| | End, Ctrl End | jump to latest |
| | Ctrl Shift C | copy last assistant message |
| Composer | Enter | send (idle) / queue (running) |
| | Ctrl Enter | steer now (running) / send (idle) |
| | Ctrl Shift Enter | interrupt and send (`delivery: interrupt`) |
| | Shift Enter | new line |
| | ↑ (empty composer) | edit the last queued message |
| | Esc | stop (double Esc after 60 s of running) |
| | Ctrl M / Ctrl E / Ctrl Shift M | model picker / cycle effort / permission mode |
| | Ctrl U, Ctrl V | attach files, paste image |
| | @ , / | file mention, commands |
| Permission | Enter / A / D / N | allow once / always / deny / deny with note (card focused or composer empty) |
| | Alt Enter / Alt A / Alt D / Alt N | the same, always (in-session card first, then the tray) |
| Lists (sidebar, picker, palette) | ↑ ↓, Home/End, Enter | roving focus; Shift Enter = set default (picker), Ctrl Enter = open in split (palette) |

Tauri webviews reserve some browser keys: `Ctrl R`, `Ctrl P`, `F5`, `Ctrl Shift I` must be swallowed
in production builds so they never reload or print.

---

## 8. Accessibility

- **Contrast**: text ≥ 4.5:1 everywhere (`--text-3` is the floor on every surface token, including
  selected and hovered rows); large text ≥ 3:1; non-text (status glyphs, focus ring, switch states,
  diffstat blocks, icons of icon-only buttons) ≥ 3:1, so icon-only controls use `--text-3` or
  stronger. `--text-faint` is decoration only (chevrons next to a text label, separators).
- **Focus**: one ring for every interactive element: `:focus-visible { outline: 2px solid var(--focus);
  outline-offset: 2px }` (inset −2 px inside dense rows). Never rely on engine default rings (they
  differ between WebView2 and WebKitGTK). Focus never jumps to a permission card on its own.
- **Targets**: ≥ 24 × 24 for everything clickable (WCAG 2.5.8); 32 is the default control size.
- **Semantics**: session rows are links with `aria-current`; lists use roving tabindex; tool cards and
  thinking blocks expose `aria-expanded`; segments use `aria-pressed`/tabs `aria-selected`; switches
  `role=switch` + `aria-checked`; the permission card and tray are `role=alertdialog` with a label;
  status glyphs `role=img` + label; separators `aria-hidden`.
- **Live regions**: the transcript is `aria-live=off` (no token-by-token announcements). One polite
  region announces "Turn finished", "Permission needed: <title>", "Error: <message>", and other
  sessions' needs-you events (throttled to one per 5 s).
- **State never by color alone**: glyph shapes + line-2 text + labels.
- **Reduced motion** (4.3) and **forced colors**: under `forced-colors: active` cards get 1 px
  `CanvasText` borders, the focus ring uses `Highlight`, glyph shapes stay, diff rows use `Mark`/
  borders instead of tints. WebView2 supports this; check it in the Windows smoke test.
- **Zoom**: usable at 200 % interface size (layout reflows to the rail and overlay inspector).
- **Screen-reader names**: session row = "title, status, activity"; tool card = "verb target, state";
  context pill = "Context 412,318 of 1,048,576 tokens, 39 percent. Session cost 17 cents".

---

## 9. Performance budget (design-side)

- Only tail blocks re-render while streaming; thinking clamp is pure CSS; tool output tails render
  the last N lines only.
- No `backdrop-filter`, no animated `box-shadow`/`filter`, no shadows on tool cards; ~12 shadowed
  elements max on screen; animations limited to the list in 4.3.
- Expand/collapse is instant, so TanStack Virtual measures once.
- Shiki runs in a worker on closed code blocks; diffs highlight per visible hunk.
- Images: thumbnails are decoded at display size (`decoding=async`, `loading=lazy`); the lightbox loads
  the full blob on demand.

---

## 10. WebView2 vs WebKitGTK

**Must look identical** (golden screenshots compare both engines): fonts (bundled), font features,
line-heights, column/dock alignment, scrollbar style, focus ring, colors, radii, all component
dimensions, breakpoints.

**How**:

- Bundle Inter, Source Serif 4, JetBrains Mono; never depend on system fonts.
- Style scrollbars **only** with `::-webkit-scrollbar` (8 px, thumb `--border`, hover
  `--border-strong`, transparent track) and do **not** set `scrollbar-width` / `scrollbar-color`
  (Chromium ignores the pseudo-elements once the standard properties are set, which would make the
  engines differ).
- Center with `--col-x` (3.3); explicit line-heights; mono targets `18px` line-height.
- Precompute colors as tokens; no `color-mix()` in production CSS (the reference uses none).
- Build CSS through Tailwind v4 / Lightning CSS so nesting and modern syntax are flattened.
- Minimum WebKitGTK 2.42 (webkit2gtk-4.1); test on Ubuntu 22.04 and 24.04 CI images.

**Avoid** (cost or inconsistency on WebKitGTK, especially with compositing disabled, a common
NVIDIA/Wayland workaround via `WEBKIT_DISABLE_COMPOSITING_MODE=1` / `WEBKIT_DISABLE_DMABUF_RENDERER=1`):

| Avoid | Use instead |
|---|---|
| `backdrop-filter` on headers, popovers, captions (C) | solid surfaces; scrim without blur |
| animated `box-shadow` / `filter` (C's halo) | opacity/transform on a pseudo-element |
| `scrollbar-gutter` | `--col-x` centering |
| `line-height: 1` + `overflow: hidden` on text | explicit px line-height |
| `:has()` / container queries for core layout | ResizeObserver → data attributes |
| View Transitions, `@property` animations, `field-sizing`, `text-wrap: pretty` as a requirement | progressive enhancement only |
| `position: sticky` inside transformed ancestors | sticky only in plain scroll containers |
| CSS `column-reverse` scrolling for bottom anchoring (reference only) | TanStack Virtual stick-to-bottom |
| large animated gradients or masks | static masks; animate only small labels |

**Allowed to differ** (documented, not bugs): glyph rasterization (FreeType vs DirectWrite), native
context menus for text inputs, caption button style (Windows vs GTK layout), file dialogs, and
notification styling.

---

## 11. Data mapping and protocol gaps

| UI | codado-core source |
|---|---|
| Session row glyph, title, time | `Session.status`, `title`, `updated_at`; unread = client-side (finished while not on screen) |
| Line 2 (open/subscribed session) | latest part: `Part::Reasoning` (thinking) / `ToolCallPart{name,title,state,started_at}`; tok/s from delta rate; step = requests in the current turn |
| Header state pill elapsed | turn start = `message_started` of the first assistant message after the last user message |
| Context pill, tooltip, inspector totals | `UsageTotals.last_context_tokens` / `ModelInfo.context_window`, `cache_hit_ratio()`, `cost_usd`, `requests`, `output_tokens` |
| Per-turn footer | `Message.usage` (+ `cost_usd`), `Message.model`, created/finished times |
| Thinking | `Part::Reasoning{text,duration_ms}`, live `Delta::Reasoning`, `Usage.reasoning_tokens` |
| Tool cards | `ToolCallPart{name,input,state,title,output,started_at,ended_at}`, `ToolOutput{content,is_error,truncated,metadata(diff, exit_code, line/match counts),attachments,full_output_blob}` |
| Permission card / tray | `PermissionRequest{id,session_id,call_id,tool,title,detail,pattern,created_at}` + `respond_permission{decision,note}`; cwd/timeout from the tool call's input JSON |
| Queued tab | `Session.queued: Vec<QueuedMessage>`; Steer now = `send_message{delivery: steer}` |
| Plan | `Session.todos` |
| Model picker | `ModelInfo{context_window,max_output_tokens,supports_images,supports_reasoning,effort_levels,pricing}`; cold-cache cost = `last_context_tokens × pricing.input_per_mtok` |
| Attachments | `Part::Attachment{AttachmentMeta{name,mime,size,kind}}`; token estimate client-side |
| Origins | `Message.origin` |
| Effort / mode | `Session.effort`, `Session.permission_mode`; `set_model`, `set_permission_mode` |

**Protocol additions this design needs** (all additive):

1. `session_activity {session_id, kind: thinking|text|tool, tool?, title?, tokens_per_sec?, step,
   last_token_at}`, session-level, throttled to 1 Hz. Without it, line 2 and stall detection only work
   for subscribed sessions (part deltas are not sent for others).
2. `usage_summary {since}` → spend totals per provider/day (status bar "today", "Since you left"
   digest).
3. `list_providers` + `provider_status` event → `{id, connected, latency_ms, rate_limited_until,
   last_error{code,message,at}, credits?}` (picker health, settings, status bar).
4. `get_workspace_info {cwd}` → `{branch, dirty_count, ahead, behind, remote_host?}` (header row 2,
   project cards).
5. `list_allow_rules {session_id}` / `remove_allow_rule`.
6. `list_jobs {session_id}` + `job_started` / `job_exited` events.
7. `update_queued {session_id, message_id, text}` / `remove_queued` / promote-to-steer.
8. `context_breakdown {system, tools, conversation, reasoning}` on `usage_updated` (estimated is
   fine). Until it exists, the inspector shows the total and cache hit only.
9. Already planned in DESKTOP.md: `list_files`, `get_config`/`update_config`, `set_api_key`,
   `search_sessions`.

---

## 12. Copy rules

Sentence case everywhere; verbs on buttons ("Allow once", "Steer now", "Save and test"); errors say
what happened, what is affected and what to do ("Sessions on OpenRouter models are paused and will
resume when a working key is saved"). Numbers: `412k`, `1.05M`, `$0.17` (two decimals ≥ $0.01, three
below), durations `4m 12s`, `7h 41m`, relative times `now / 2m / 1h / Yesterday / Mon`. No emoji in UI.

---

## 13. Validation of this delivery

Tooling: `reference/_tools/refserver.mjs` serves `docs/design` and exposes `/__shot` (Playwright
screenshot: page, theme, engine, size, dpr, clip, Tab-focus steps) and `/__audit` (composites every
visible text node over its real background for WCAG contrast; checks page overflow, unintended
clipping, header overlap, title/branch truncation, column/dock alignment, column vs inspector, and
interactive targets under 24 px).

One command regenerates every shot and runs the whole audit matrix:
`node docs/design/reference/_tools/refserver.mjs 4174 --all --exit` (exit code 1 on any failure).
Playwright must be resolvable from that file (`npm i -D playwright` at the repo root plus
`npx playwright install chromium webkit`) or be named by `PLAYWRIGHT_MODULE`. `.claude/launch.json`
has the same two entry points (`design-reference`, `design-validate`).

| Check | Result |
|---|---|
| Audit matrix | **48 / 48 passed**: {main at 1024, 1152, 1280, 1366, 1440, 1920; narrow; empty; models; settings (tall); palette; states} × {dark, light} × {Chromium, WebKit} |
| Contrast (all visible text, alpha-composited) | **0 failures** in all 48 runs |
| Layout audit (overflow, clipping, header overlap, title/branch truncation) | **0 issues** in all 48 runs |
| Column ↔ composer alignment | identical edges in both engines at every width (e.g. 320–1080 at 1440, 160–920 at 1024) |
| Targets < 24 px | **0** (after enlarging the "Fix key" link and switches) |
| Console / page errors | 0 |
| Focus | Tab-order captures in both themes (`focus-*.png`): ring visible, 6.6:1 (light) / 7.9:1 (dark) |
| Visual review | every PNG in `shots/` was looked at and iterated: search label wrap, tray action wrap, combined key chips, kbd contrast in primary buttons, "Show more" width, jump pill over text, title truncation at 1152/1366, picker selected-row contrast, dimmed-row contrast, settings placeholder wrap, theme-card state |

Shots: `main-{dark,light}`, `main-webkit-{dark,light}`, `main-top-*` (scrolled up, jump pill),
`main-tall-*` (whole transcript), `empty-*`, `models-*`, `settings-*`, `settings-tall-*`,
`narrow-*`, `narrow-webkit-dark`, `palette-*`, `states-*`, `compact-*`, `focus-*`,
`bp-{1024,1152,1366,1920}-dark`, `bp-1280-light-webkit`, `detail-{diff,dock}-*`, `detail-perm-dark`.

**Gates for the real app** (Playwright, Chromium + WebKit, dark + light, 1024/1152/1280/1366/1440/1920):
the same audit with zero tolerance; Tab-focus captures; golden screenshots of ~25 states with a small
pixel threshold; reduced-motion run; forced-colors smoke test on Windows. B's and C's mockups passed
their own audits and still shipped misalignment, overflow and clipping; the gates exist to catch
exactly that.

---

## Appendix A. Judge findings → resolution

| Design | Finding | Resolution |
|---|---|---|
| A | Picker without scrim, transcript bleeding past it; floats loosely | Scrim; picker edges = column edges; opens from the model button (6.15) |
| A | Text-only dimming invisible | Name text-2, prices text-3, dashed badges, reason line, composer warning (6.14, 6.15) |
| A | Jump pill sits on a text line | 72 px fade zone; pill inside it (6.6) |
| A | Rail uses meaningless initials; running and unread both blue dots | Glyph-shape tiles + project tiles + peek + labels (6.4) |
| A | Serif user bubble blurs the voices | Sans bubble (6.7) |
| A | Two primary languages (black stop disc vs blue) | One button vocabulary; Stop is secondary (5, 6.14) |
| A | Saturated light diff rows | ~8% tints, word highlights (4.1, 6.10) |
| A | Plain settings, generic monograms, cards barely separate | C-style settings, colored provider tiles, bordered cards (6.19) |
| A | Not responsive at 1024; title lost at 1280 | Real breakpoints; measured header compression; verified 1024–1920 (3.2, 3.4) |
| A | Weak cross-session awareness, no filters | Status bar, needs-you pill, filters, tray, Ctrl J (6.2, 6.11, 6.17) |
| A | Effort dropdown; round send doesn't say Queue; queue tab bare | Inline segment; labelled Queue/Stop; count/edit/remove/Steer now (6.14) |
| A | No diffstat bar, no grouping, 16+ row diffs, status on the right | Blocks, grouping, turn summary, 12-line collapse, left state slot (6.10) |
| A | Serif column fits least content | Compact density + sans reading font (4.2) |
| A | No focus styling, no reduced motion, rows without href, page-local CSS, thin states | Global ring, OS + in-app reduced motion, link rows, single app.css, `states.html` (8, 4.3) |
| A | warn dot 2.4:1, faint text 2.9:1 | warn dot `#B87100` 3.4:1; faint decoration-only, separators `aria-hidden` (4.1) |
| B | Noise: ~20 kbd chips, two-row header, mono everywhere | Keycaps only where listed (5); one-row-plus-meta header; mono only for code/paths |
| B | Lime fails in light; olive text muddy | Ink-blue accent passing in both themes (4.1) |
| B | Settings theme tile overflows; mixed primaries | Fixed layout + overflow audit; one vocabulary |
| B | Log-style user cards, byline per turn, toy die mark | Bubble; no byline (footer instead); "c" cursor mark |
| B | Breaks at 1280; meta strip truncates path and branch | Overlay inspector < 1360; branch never truncates (3.2, 3.4) |
| B | Cross-session card inside another transcript; Enter = Queue and Allow | Approval tray + focus rule + 400 ms guard (6.11) |
| B | Counters unlabeled at narrow; icon-only capability badges | "N needs you" pill; text badges (6.5, 6.15) |
| B | Light focus ring 2.1:1; WebKit 5 px offset; unused spacing; 20 px targets; div rows | 6.6:1 ring; `--col-x`; lint rule; 24 px minimum; link rows |
| C | Generic purple gradients, glow hero, bold SaaS headline | No gradients; single ink accent; serif greeting |
| C | Thinking too loud | Muted text-3 tail, thin rule (6.9) |
| C | Transcript is a column of boxes | Borderless rows for read-only tools (6.10) |
| C | No right panel; tiny unlabeled counters; no token estimate; unlabeled send | Inspector; status bar; ≈ tokens; Queue label |
| C | Header overlap at 1280/1366 | Measured compression; audited at 6 widths |
| C | Permission card above live thinking (impossible order) | Card replaces the tool call in place; cross-session goes to the tray |
| C | WebKit descender clipping; no focus; blur header; box-shadow pulse | 18 px line-height; global ring; no blur; opacity-only halo |
| C | 16 radius values; text-3 on emphasis 4.47; accent picker | 7 radii; text-3 ≥ 4.5 on every surface token; no accent picker |
