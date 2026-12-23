# codado's identity

**Chosen 2026-12-01: Feito, in the house colors.**

The mark is a white `c` with a stem standing next to it: apart they are a c and a bar, together
they read as a `d`. That is the first and the fourth letter of the name, and the product's promise
in one glyph: you bring the code, codado adds the stroke that makes it done ("feito" means "done").

It is drawn in the app's own colors rather than Feito's original cobalt and lime, so the mark and the
calm, warm theme read as one product:

| Part | Color | From |
|---|---|---|
| Tile | `#4F62CF` | the app's accent (dark theme) |
| `c` | `#FFFFFF` | |
| Stem | `#F2E3BF` | warm paper, the light theme's neutrals |
| Wordmark text | `#1F1D1A` on light, `#ECE7DE` on dark | the app's ink and text |

Geometry: [../art/mark.svg](../art/mark.svg) above 24 px,
[../art/mark-small.svg](../art/mark-small.svg) (heavier strokes) at 24 px and below.
Keep the gap between the c and the stem narrow: wider, it reads as "cl".

Where it lives:

- `apps/desktop/electron/icons.ts`: the app, installer, tray and taskbar icons, drawn in code
  (`node apps/desktop/scripts/make-icons.mjs` writes `build/icon.ico` and the PNGs).
- `apps/desktop/src/components/common/BrandMark.tsx`: the mark inside the app.
- `docs/art/`: `mark.svg` and `mark-small.svg`, the wordmark for light (`wordmark-light.svg`) and
  dark (`wordmark-dark.svg`) backgrounds, the README screenshots (`screenshots/`) and the
  repository's social preview (`social-preview.png`, the hero at 1280 x 640).
- The README pictures are drawn as HTML in `docs/art/src/` with the app's tokens and fonts:
  `node docs/art/src/render.mjs` renders them. The hero (`hero.png`) is the mark as a place: the c
  stands in a dark room, and the stem is a door left ajar with the light on, because the work goes on
  after you close the window. `search-*.png` and `daemon-*.png` have a dark and a light version.
- `node docs/art/src/screens.mjs` takes the screenshots and the demo (`demo.webp`) from the app in demo
  mode. `docs/art/icons/` holds the line icons of the README's "What you get" grid.

