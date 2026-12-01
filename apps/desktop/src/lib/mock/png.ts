/**
 * Minimal indexed-color PNG encoder (stored deflate blocks, no compression library) used to make
 * screenshot-like fixture images for the mock bridge. Owner: data lane.
 */

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) c = CRC_TABLE[(c ^ bytes[i]!) & 0xff]! ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function adler32(bytes: Uint8Array): number {
  let a = 1;
  let b = 0;
  for (let i = 0; i < bytes.length; i++) {
    a = (a + bytes[i]!) % 65521;
    b = (b + a) % 65521;
  }
  return ((b << 16) | a) >>> 0;
}

function u32(n: number): number[] {
  return [(n >>> 24) & 255, (n >>> 16) & 255, (n >>> 8) & 255, n & 255];
}

function chunk(type: string, data: Uint8Array): Uint8Array {
  const typeBytes = new TextEncoder().encode(type);
  const body = new Uint8Array(typeBytes.length + data.length);
  body.set(typeBytes, 0);
  body.set(data, typeBytes.length);
  const out = new Uint8Array(8 + data.length + 4);
  out.set(u32(data.length), 0);
  out.set(body, 4);
  out.set(u32(crc32(body)), 8 + data.length);
  return out;
}

function zlibStored(raw: Uint8Array): Uint8Array {
  const blocks = Math.ceil(raw.length / 65535) || 1;
  const out = new Uint8Array(2 + raw.length + blocks * 5 + 4);
  out[0] = 0x78;
  out[1] = 0x01;
  let o = 2;
  for (let i = 0; i < blocks; i++) {
    const start = i * 65535;
    const len = Math.min(65535, raw.length - start);
    out[o++] = i === blocks - 1 ? 1 : 0;
    out[o++] = len & 255;
    out[o++] = len >>> 8;
    out[o++] = ~len & 255;
    out[o++] = (~len >>> 8) & 255;
    out.set(raw.subarray(start, start + len), o);
    o += len;
  }
  out.set(u32(adler32(raw)), o);
  return out;
}

export interface Canvas8 {
  width: number;
  height: number;
  /** Palette as [r, g, b] triples (≤ 256). */
  palette: Array<[number, number, number]>;
  pixels: Uint8Array;
  fill(x: number, y: number, w: number, h: number, color: number): void;
}

export function canvas(width: number, height: number, palette: Array<[number, number, number]>): Canvas8 {
  const pixels = new Uint8Array(width * height);
  return {
    width,
    height,
    palette,
    pixels,
    fill(x, y, w, h, color) {
      const x0 = Math.max(0, Math.floor(x));
      const y0 = Math.max(0, Math.floor(y));
      const x1 = Math.min(width, Math.floor(x + w));
      const y1 = Math.min(height, Math.floor(y + h));
      for (let yy = y0; yy < y1; yy++) pixels.fill(color, yy * width + x0, yy * width + x1);
    },
  };
}

export function encodePng(c: Canvas8): Uint8Array {
  const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
  const ihdr = new Uint8Array([...u32(c.width), ...u32(c.height), 8, 3, 0, 0, 0]);
  const plte = new Uint8Array(c.palette.flat());
  const raw = new Uint8Array((c.width + 1) * c.height);
  for (let y = 0; y < c.height; y++) {
    raw[y * (c.width + 1)] = 0;
    raw.set(c.pixels.subarray(y * c.width, (y + 1) * c.width), y * (c.width + 1) + 1);
  }
  const parts = [sig, chunk('IHDR', ihdr), chunk('PLTE', plte), chunk('IDAT', zlibStored(raw)), chunk('IEND', new Uint8Array())];
  const total = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(total);
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.length;
  }
  return out;
}

/** A dark "app screenshot" with a sidebar, text lines and a popover (fixture image). */
export function fakeScreenshot(width: number, height: number, seed = 1): Uint8Array {
  const pal: Array<[number, number, number]> = [
    [32, 31, 28], // 0 canvas
    [25, 24, 22], // 1 sidebar
    [58, 56, 51], // 2 line
    [79, 98, 207], // 3 accent
    [42, 41, 37], // 4 raised
    [236, 232, 225], // 5 text
    [116, 192, 142], // 6 green
    [231, 170, 69], // 7 amber
  ];
  const c = canvas(width, height, pal);
  const u = width / 100;
  c.fill(0, 0, width, height, 0);
  c.fill(0, 0, 18 * u, height, 1);
  let r = seed;
  const rnd = () => ((r = (r * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff);
  for (let i = 0; i < 9; i++) c.fill(2.5 * u, (6 + i * 7) * u * 0.56, (8 + rnd() * 6) * u, 1.2 * u * 0.56, i === 1 ? 3 : 2);
  for (let i = 0; i < 6; i++) c.fill(24 * u, (10 + i * 8) * u * 0.56, (30 + rnd() * 40) * u, 1.4 * u * 0.56, 2);
  c.fill(28 * u, 52 * u * 0.56, 44 * u, 34 * u * 0.56, 4);
  c.fill(28 * u, 52 * u * 0.56, 44 * u, 7 * u * 0.56, 3);
  for (let i = 0; i < 3; i++) c.fill(31 * u, (63 + i * 8) * u * 0.56, (20 + rnd() * 18) * u, 1.6 * u * 0.56, 5);
  c.fill(80 * u, 8 * u * 0.56, 12 * u, 6 * u * 0.56, 7);
  c.fill(24 * u, 92 * u * 0.56, 52 * u, 2 * u * 0.56, 6);
  return encodePng(c);
}
