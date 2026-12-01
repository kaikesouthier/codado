/**
 * The codado mark (Feito in the house colors, docs/identity/README.md), rasterized in code (no image
 * assets to keep in sync with BrandMark.tsx): an indigo tile with a white "c" and a paper stem that
 * together read "d", a monochrome variant for the tray, and a count badge
 * (amber = needs you, accent = running) for the tray and the Windows taskbar overlay. Also PNG and
 * ICO encoders, used at runtime and by scripts/make-icons.mjs for the installer icons.
 * Pure Node (zlib only); erasable TypeScript so `node scripts/make-icons.mjs` can import it.
 * Lane "shell".
 */
import { deflateSync } from 'node:zlib';

export type Rgb = readonly [number, number, number];

export const ACCENT: Rgb = [0x4f, 0x62, 0xcf];
/** The mark's stem: warm paper, the app's light neutrals. Its tile is ACCENT. */
export const PAPER: Rgb = [0xf2, 0xe3, 0xbf];
export const WHITE: Rgb = [0xff, 0xff, 0xff];
export const INK: Rgb = [0x1f, 0x1d, 0x1a];
export const AMBER: Rgb = [0xe7, 0xa2, 0x3a];

export interface MarkStyle {
  /** `color`: indigo tile, white c, paper stem. `light`/`dark`: a single-color tile with the glyph cut out. */
  variant: 'color' | 'light' | 'dark';
  badge?: { text: string; fill: Rgb; ink: Rgb } | null;
}

// Geometry in the 24-unit viewBox of BrandMark.tsx, from docs/identity/directions/c/mark.svg and
// mark-small.svg (512 units, scaled by 24/512). The "c" is an arc with butt ends opening to the
// right; the stem is a plain bar. At 24 px and below the heavier small version keeps them apart.
const TILE_R = 5.25;
interface Glyph {
  cx: number;
  cy: number;
  r: number;
  halfW: number;
  /** The arc covers |angle| >= gap (radians, 0 = to the right). */
  gap: number;
  stem: readonly [number, number, number, number];
}
const glyphFrom = (cx: number, cy: number, r: number, w: number, endX: number, endY: number, stem: [number, number, number, number]): Glyph => {
  const k = 24 / 512;
  return { cx: cx * k, cy: cy * k, r: r * k, halfW: (w / 2) * k, gap: Math.atan2(Math.abs(endY - cy), endX - cx), stem: [stem[0] * k, stem[1] * k, stem[2] * k, stem[3] * k] };
};
/** mark.svg: c of radius 100 (center 233, 290), stroke 68; stem 345..413 × 88..424. */
export const GLYPH_LARGE = glyphFrom(233, 290, 100, 68, 309.6, 225.7, [345, 88, 413, 424]);
/** mark-small.svg: c of radius 96 (center 216, 296), stroke 84; stem 346..430 × 78..434. */
export const GLYPH_SMALL = glyphFrom(216, 296, 96, 84, 283.9, 228.1, [346, 78, 430, 434]);

function inRoundedRect(x: number, y: number, x0: number, y0: number, x1: number, y1: number, r: number): boolean {
  if (x < x0 || x > x1 || y < y0 || y > y1) return false;
  const cx = Math.min(Math.max(x, x0 + r), x1 - r);
  const cy = Math.min(Math.max(y, y0 + r), y1 - r);
  return (x - cx) ** 2 + (y - cy) ** 2 <= r * r;
}

/** Which part of the glyph (x, y) is in: the c, the stem, or neither. */
function glyphPart(gl: Glyph, x: number, y: number): 'c' | 'stem' | null {
  const [sx0, sy0, sx1, sy1] = gl.stem;
  if (x >= sx0 && x <= sx1 && y >= sy0 && y <= sy1) return 'stem';
  const dx = x - gl.cx;
  const dy = y - gl.cy;
  if (Math.abs(Math.atan2(dy, dx)) >= gl.gap && Math.abs(Math.hypot(dx, dy) - gl.r) <= gl.halfW) return 'c';
  return null;
}

// 3×5 pixel digits for the badge ("9+" for 10 and more).
const GLYPHS: Record<string, string[]> = {
  '0': ['111', '101', '101', '101', '111'],
  '1': ['010', '110', '010', '010', '111'],
  '2': ['111', '001', '111', '100', '111'],
  '3': ['111', '001', '111', '001', '111'],
  '4': ['101', '101', '111', '001', '001'],
  '5': ['111', '100', '111', '001', '111'],
  '6': ['111', '100', '111', '101', '111'],
  '7': ['111', '001', '010', '010', '010'],
  '8': ['111', '101', '111', '101', '111'],
  '9': ['111', '101', '111', '001', '111'],
  '+': ['000', '010', '111', '010', '000'],
};

export function badgeText(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return '';
  return count > 9 ? '9+' : String(Math.floor(count));
}

/**
 * RGBA pixels (straight alpha) of the mark at `size`×`size`, 4×4 supersampled. The badge sits at
 * the bottom-right with a transparent ring separating it from the tile.
 */
export function renderMark(size: number, style: MarkStyle): Uint8Array {
  const out = new Uint8Array(size * size * 4);
  const SS = 4;
  const unit = 24 / size;
  const badge = style.badge && style.badge.text ? style.badge : null;
  const text = badge ? badge.text : '';
  // Text box: 3×5 cells per glyph with a 1-cell gap; cells snap to whole pixels so digits stay crisp.
  const cols = text.length * 3 + Math.max(0, text.length - 1);
  const cell = Math.max(1, Math.round(1.5 / unit)) * unit;
  const tW = cols * cell;
  const tH = 5 * cell;
  // Badge: a capsule at the bottom-right (a circle for one digit), in viewBox units.
  const bR = Math.max(5.2, tH / 2 + 1.8 * unit);
  const bHalfW = Math.max(bR, tW / 2 + 1.6 * unit);
  const bCx = 24 - bHalfW;
  const bCy = 24 - bR;
  const ring = Math.max(1.2, 1.5 * unit);
  // Text origin on the pixel grid.
  const tX = Math.round((bCx - tW / 2) / unit) * unit;
  const tY = Math.round((bCy - tH / 2) / unit) * unit;
  const badgeDist = (x: number, y: number): number => Math.hypot(Math.max(Math.abs(x - bCx) - (bHalfW - bR), 0), y - bCy);
  const inText = (x: number, y: number): boolean => {
    if (x < tX || x >= tX + tW || y < tY || y >= tY + tH) return false;
    const col = Math.floor((x - tX) / cell);
    const row = Math.floor((y - tY) / cell);
    const gi = Math.floor(col / 4);
    const gc = col % 4;
    if (gc === 3) return false;
    const g = GLYPHS[text[gi]!];
    return !!g && g[row]![gc] === '1';
  };

  const tileColor: Rgb = style.variant === 'color' ? ACCENT : style.variant === 'light' ? WHITE : INK;
  const gl = size <= 24 ? GLYPH_SMALL : GLYPH_LARGE;
  for (let py = 0; py < size; py++) {
    for (let px = 0; px < size; px++) {
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let sy = 0; sy < SS; sy++) {
        for (let sx = 0; sx < SS; sx++) {
          const x = (px + (sx + 0.5) / SS) * unit;
          const y = (py + (sy + 0.5) / SS) * unit;
          let c: Rgb | null = null;
          const bd = badge ? badgeDist(x, y) : Infinity;
          if (badge && bd <= bR) {
            c = inText(x, y) ? badge.ink : badge.fill;
          } else if (badge && bd <= bR + ring) {
            c = null; // separation ring
          } else if (inRoundedRect(x, y, 0, 0, 24, 24, TILE_R)) {
            const part = glyphPart(gl, x, y);
            if (style.variant === 'color') c = part === 'stem' ? PAPER : part === 'c' ? WHITE : ACCENT;
            else c = part ? null : tileColor;
          }
          if (c) {
            r += c[0];
            g += c[1];
            b += c[2];
            a += 1;
          }
        }
      }
      const i = (py * size + px) * 4;
      if (a > 0) {
        out[i] = Math.round(r / a);
        out[i + 1] = Math.round(g / a);
        out[i + 2] = Math.round(b / a);
        out[i + 3] = Math.round((a / (SS * SS)) * 255);
      }
    }
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// PNG / ICO encoding

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]!) & 0xff]! ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type: string, data: Uint8Array): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type, 'ascii'), Buffer.from(data)]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(td));
  return Buffer.concat([len, td, crc]);
}

/** RGBA (straight alpha) → PNG bytes. */
export function encodePng(rgba: Uint8Array, width: number, height: number): Buffer {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) {
    raw[y * (width * 4 + 1)] = 0; // filter: none
    Buffer.from(rgba.buffer, rgba.byteOffset + y * width * 4, width * 4).copy(raw, y * (width * 4 + 1) + 1);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })),
    chunk('IEND', new Uint8Array(0)),
  ]);
}

/** PNG-compressed ICO (Windows Vista+) from square PNGs. */
export function encodeIco(images: Array<{ size: number; png: Buffer }>): Buffer {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(images.length, 4);
  const dir = Buffer.alloc(16 * images.length);
  let offset = 6 + dir.length;
  images.forEach((img, i) => {
    const o = i * 16;
    dir[o] = img.size >= 256 ? 0 : img.size;
    dir[o + 1] = img.size >= 256 ? 0 : img.size;
    dir[o + 2] = 0;
    dir[o + 3] = 0;
    dir.writeUInt16LE(1, o + 4);
    dir.writeUInt16LE(32, o + 6);
    dir.writeUInt32LE(img.png.length, o + 8);
    dir.writeUInt32LE(offset, o + 12);
    offset += img.png.length;
  });
  return Buffer.concat([header, dir, ...images.map((i) => i.png)]);
}

export function markPng(size: number, style: MarkStyle): Buffer {
  return encodePng(renderMark(size, style), size, size);
}

/**
 * A count badge filling the whole square (the Windows taskbar overlay icon): a disc (capsule for
 * "9+") in `fill` with pixel-snapped digits in `ink`.
 */
export function renderBadge(size: number, text: string, fill: Rgb, ink: Rgb): Uint8Array {
  const out = new Uint8Array(size * size * 4);
  const SS = 4;
  const cell = Math.max(1, Math.floor(size / (text.length > 1 ? 10 : 8)));
  const cols = text.length * 3 + Math.max(0, text.length - 1);
  const tW = cols * cell;
  const tH = 5 * cell;
  const tX = Math.round((size - tW) / 2);
  const tY = Math.round((size - tH) / 2);
  const r = size / 2;
  for (let py = 0; py < size; py++) {
    for (let px = 0; px < size; px++) {
      let cov = 0;
      for (let sy = 0; sy < SS; sy++) {
        for (let sx = 0; sx < SS; sx++) {
          const x = px + (sx + 0.5) / SS;
          const y = py + (sy + 0.5) / SS;
          if (Math.hypot(x - r, y - r) <= r) cov++;
        }
      }
      const i = (py * size + px) * 4;
      if (cov === 0) continue;
      let c = fill;
      if (px >= tX && px < tX + tW && py >= tY && py < tY + tH) {
        const col = Math.floor((px - tX) / cell);
        const row = Math.floor((py - tY) / cell);
        const g = GLYPHS[text[Math.floor(col / 4)]!];
        if (col % 4 !== 3 && g && g[row]![col % 4] === '1') c = ink;
      }
      out[i] = c[0];
      out[i + 1] = c[1];
      out[i + 2] = c[2];
      out[i + 3] = Math.round((cov / (SS * SS)) * 255);
    }
  }
  return out;
}

export function badgePng(size: number, text: string, fill: Rgb, ink: Rgb): Buffer {
  return encodePng(renderBadge(size, text, fill, ink), size, size);
}
