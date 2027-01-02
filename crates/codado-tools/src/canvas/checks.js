(async (opts) => {
  const clean = (s, n = 48) => { s = (s || '').replace(/\s+/g, ' ').trim(); return s.length > n ? s.slice(0, n - 1) + '…' : s; };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const raf = () => Promise.race([new Promise((r) => requestAnimationFrame(() => r())), sleep(100)]);
  const doc = document.documentElement;
  const out = { title: document.title || '', width: innerWidth, height: innerHeight, page: 0, problems: [], texts: [], outline: [], styles: {} };
  // The window's own width: on a phone `innerWidth` grows with a page that is too wide.
  const W = opts.width || innerWidth;
  const problem = (kind, text, where) => { if (out.problems.filter((p) => p.kind === kind).length < 8) out.problems.push({ kind, text, where }); else out.more = (out.more || 0) + 1; };

  // `view`: what the window shows now, after a step: nothing is scrolled or hurried.
  const view = opts.view === true;
  // Everything that appears on scroll or fades in gets to its final state.
  const settle = () => { try { for (const a of document.getAnimations()) { const t = a.effect && a.effect.getComputedTiming(); if (t && isFinite(t.endTime)) a.finish(); } } catch {} };
  const pageHeight = () => Math.max(doc.scrollHeight, document.body ? document.body.scrollHeight : 0, innerHeight);
  const jump = (y) => window.scrollTo({ top: y, left: 0, behavior: 'instant' });
  const pinned = (el) => { for (let e = el; e && e !== doc; e = e.parentElement) if (/^(fixed|sticky)$/.test(getComputedStyle(e).position)) return e; return null; };
  if (!view) {
    try { await Promise.race([document.fonts.ready, sleep(4000)]); } catch {}
    const end = Math.min(pageHeight(), 20000);
    for (let y = 0; y < end; y += innerHeight) { jump(y); await raf(); settle(); }
    jump(0); await raf(); await sleep(60); settle(); await raf();
    // One picture of the whole length shows a fixed or sticky scene only once.
    if (pageHeight() > innerHeight * 1.8)
      for (const e of document.querySelectorAll('canvas,video,section,div,figure,svg,img')) {
        const p = getComputedStyle(e).position;
        if ((p === 'fixed' || p === 'sticky') && e.offsetWidth * e.offsetHeight > innerWidth * innerHeight * 0.5) { out.scrolls = true; break; }
      }
  }
  out.page = Math.round(pageHeight());

  const name = (el) => {
    let s = el.tagName.toLowerCase();
    if (el.id) return s + '#' + el.id;
    const c = (typeof el.className === 'string' ? el.className : (el.className && el.className.baseVal) || '').trim().split(/\s+/).filter(Boolean).slice(0, 2);
    return s + c.map((x) => '.' + x).join('');
  };
  const visible = (el) => !el.checkVisibility || el.checkVisibility({ opacityProperty: true, visibilityProperty: true, contentVisibilityAuto: true });

  // ---- colours
  // Read from the style, never from a canvas: Brave falsifies what a page reads back from one.
  const cx = document.createElement('canvas').getContext('2d');
  const probe = document.createElement('i');
  const seen = new Map();
  const rgba = (c) => {
    if (seen.has(c)) return seen.get(c);
    const read = (t) => {
      const n = (t.match(/-?[\d.]+(?:e-?\d+)?%?/g) || []).map((x) => (x.endsWith('%') ? parseFloat(x) / 100 : +x));
      if (/^rgba?\(/.test(t)) return [n[0], n[1], n[2], n[3] === undefined ? 1 : n[3]];
      if (/^color\(srgb /.test(t)) return [n[0], n[1], n[2]].map((x) => Math.min(255, Math.max(0, x * 255))).concat(n[3] === undefined ? 1 : n[3]);
      return null;
    };
    let v = c ? read(c) : null;
    if (!v && c && document.body) {
      probe.style.cssText = `display:none;color:color-mix(in srgb, ${c}, ${c})`;
      document.body.append(probe); v = read(getComputedStyle(probe).color); probe.remove();
    }
    seen.set(c, v);
    return v;
  };
  const over = (a, b) => [0, 1, 2].map((i) => a[i] * a[3] + b[i] * (1 - a[3])).concat(1);
  const lum = (c) => { const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; }; return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]); };
  const ratio = (a, b) => { const x = lum(a), y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
  const hex = (c) => '#' + c.slice(0, 3).map((v) => Math.round(v).toString(16).padStart(2, '0')).join('');

  const faded = (el) => { let o = 1; for (let e = el; e && e !== doc; e = e.parentElement) o *= +getComputedStyle(e).opacity; return o; };
  const SHAPE = /^(path|rect|circle|ellipse|polygon|use|image)$/i;
  // What is painted under a point, from `el` down: a colour, or null where it is a picture or gradient.
  const under = (el, x, y) => {
    const stack = document.elementsFromPoint(x, y);
    // A child of `el` on this point of its own text lies over it.
    const at = stack.findIndex((e) => e === el || e.contains(el));
    if (at < 0) return { bg: null, cover: null, gone: true };
    let cover = null;
    for (const e of stack.slice(0, at)) {
      const s = getComputedStyle(e);
      let solid;
      if (e.ownerSVGElement) { const f = rgba(s.fill); solid = SHAPE.test(e.tagName) && f && f[3] * s.fillOpacity > 0.6; }
      // A see-through scene laid over the whole window is no cover.
      else if (/^(IMG|VIDEO|CANVAS)$/.test(e.tagName)) solid = e.tagName !== 'CANVAS' || e.offsetWidth * e.offsetHeight < innerWidth * innerHeight * 0.6;
      else { const b = rgba(s.backgroundColor); solid = b && b[3] > 0.6; }
      if (solid && faded(e) > 0.6) { cover = e; break; }
    }
    const layers = [];
    for (const e of stack.slice(at)) {
      if (/^(IMG|VIDEO|CANVAS|IFRAME)$/.test(e.tagName) || e.ownerSVGElement || e.tagName.toLowerCase() === 'svg') { if (e.tagName !== 'IMG' || e !== el) return { bg: null, cover }; continue; }
      const s = getComputedStyle(e);
      if (s.backgroundImage !== 'none') return { bg: null, cover };
      const b = rgba(s.backgroundColor);
      if (b && b[3] > 0) { layers.push(b); if (b[3] >= 0.99) break; }
    }
    let bg = [255, 255, 255, 1];
    if (opts.dark && !layers.some((l) => l[3] >= 0.99)) { const scheme = getComputedStyle(doc).colorScheme; if (/dark/.test(scheme)) bg = [18, 18, 18, 1]; }
    for (const l of layers.reverse()) bg = over(l, bg);
    return { bg, cover };
  };

  // ---- texts
  const nodes = [];
  if (document.body || doc.tagName.toLowerCase() === 'svg') {
    const walk = document.createTreeWalker(document.body || doc, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(); n && nodes.length < 1500; n = walk.nextNode()) {
      const el = n.parentElement;
      if (n.nodeValue.trim() && el && !/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|TITLE|DESC)$/i.test(el.tagName)) nodes.push(n);
    }
  }
  const scrolls = (el) => { for (let e = el; e && e !== document.body; e = e.parentElement) { const s = getComputedStyle(e); if (/(auto|scroll)/.test(s.overflowX) && e.scrollWidth > e.clientWidth + 1) return true; } return false; };
  const rectsOf = (n) => { const r = document.createRange(); r.selectNodeContents(n); return [...r.getClientRects()].filter((b) => b.width > 1 && b.height > 1); };
  const small = new Map(), items = [], known = new Map(), unseen = new Map(), weak = new Map(), pairs = new Set();
  const families = new Map(), sizes = new Map(), colours = new Map(), heaviest = new Map();
  const add = (m, k, v) => m.set(k, (m.get(k) || 0) + v);
  const least = opts.phone ? 12 : 11;
  out.samples = [];

  // The first time a text shows: its own size and place.
  const meet = (n, el, rects) => {
    const t = n.nodeValue.trim(), s = getComputedStyle(el), svg = !!el.ownerSVGElement;
    if (el.closest('[aria-hidden="true"]') && t.length < 3) return null;
    const b = { w: Math.max(...rects.map((r) => r.right)) - Math.min(...rects.map((r) => r.left)) };
    // Clipped away on purpose (text for screen readers only).
    if (b.w < 3 || (s.clip !== 'auto' && s.position === 'absolute') || /inset\(50%|inset\(100%/.test(s.clipPath)) return null;
    let size = parseFloat(s.fontSize);
    if (svg && el.getScreenCTM) { const m = el.getScreenCTM(); if (m) size *= Math.sqrt(Math.abs(m.a * m.d - m.b * m.c)); }
    const i = { n, el, t, s, svg, size, weight: +s.fontWeight || 400, rects: rects.map((q) => ({ x: q.left + scrollX, y: q.top + scrollY, w: q.width, h: q.height })), hidden: !!el.closest('[aria-hidden="true"]') };
    const fam = s.fontFamily.split(',')[0].trim().replace(/^["']|["']$/g, '');
    add(families, fam, t.length); add(sizes, Math.round(size * 10) / 10, t.length); add(colours, svg ? s.fill : s.color, t.length);
    if (i.weight > (heaviest.get(fam) || 0)) heaviest.set(fam, i.weight);
    if (size < least && !i.hidden) { const k = Math.round(size * 10) / 10; small.set(k, [...(small.get(k) || []), i]); }
    const right = Math.max(...i.rects.map((r) => r.x + r.w)), left = Math.min(...i.rects.map((r) => r.x)), low = Math.max(...i.rects.map((r) => r.y + r.h * 0.8)), high = Math.min(...i.rects.map((r) => r.y + r.h * 0.2));
    // Passing by without end (a ticker): in and out of sight is what it does.
    for (let e = el; e && e !== doc; e = e.parentElement) if (e.getAnimations && e.getAnimations().some((a) => a.effect && a.effect.getTiming().iterations === Infinity && a.effect.getKeyframes().some((k) => k.transform || k.translate || k.left || k.marginLeft))) return i;
    if (i.hidden) return i;
    if ((right > W + 2 || left < -2) && !scrolls(el)) problem('cut', `"${clean(t)}" runs off the ${right > W + 2 ? 'right' : 'left'} edge by ${Math.round(right > W + 2 ? right - W : -left)}px`, name(el));
    else {
      let flows = !svg, boxed = false;
      const around = [];
      for (let e = el; e && e !== document.body && e !== doc; e = e.parentElement) {
        const q = getComputedStyle(e), b = e.getBoundingClientRect(), x = b.left + scrollX, y = b.top + scrollY;
        const dx = Math.max(right - (x + b.width), x - left), dy = Math.max(low - (y + b.height), y - high);
        if (/(hidden|clip)/.test(q.overflowX + q.overflowY)) {
          // Shortened on purpose, with … at its end; the next slide of a row, waiting beside the window.
          if (/^\d/.test(q.webkitLineClamp) && dx <= 2) break;
          if (around.some((a) => a.width <= b.width + 2 && (a.left >= b.right - a.width / 2 || a.right <= b.left + a.width / 2))) break;
          if (dx > 2 && /(hidden|clip)/.test(q.overflowX)) { problem('cut', `"${clean(t)}" is cut off ${q.textOverflow === 'ellipsis' ? 'with … ' : ''}(${Math.round(dx)}px do not fit)`, name(e)); break; }
          // The tails of g, j, p and the like, cut by a mask as tall as the line.
          if (dy <= 2 && cx && size >= 24 && /(hidden|clip)/.test(q.overflowY)) {
            cx.font = `${s.fontStyle} ${s.fontWeight} ${s.fontSize} ${s.fontFamily}`;
            const m = cx.measureText(t), r = i.rects.at(-1), ink = r.y + m.fontBoundingBoxAscent + m.actualBoundingBoxDescent - (y + b.height);
            if (i.rects.length === 1 && ink > Math.max(2, size * 0.04)) { problem('cut', `the bottoms of the letters of "${clean(t)}" are cut off (${Math.round(ink)}px): the box that hides its overflow needs room below`, name(e)); break; }
          }
          if (dy > 2 && /(hidden|clip)/.test(q.overflowY)) { problem('cut', `"${clean(t)}" is cut off at the ${low > y + b.height ? 'bottom' : 'top'} of its box`, name(e)); break; }
        } else if (/(auto|scroll)/.test(q.overflowX + q.overflowY)) break;
        // Past the edge of the box it visibly belongs to.
        if (flows && !boxed && q.display !== 'inline' && q.transform === 'none') {
          const c = rgba(q.backgroundColor), sides = ['Top', 'Right', 'Bottom', 'Left'].every((d) => parseFloat(q[`border${d}Width`]) > 0 && (rgba(q[`border${d}Color`]) || [0, 0, 0, 0])[3] > 0.1);
          if ((c && c[3] > 0.1) || sides) { boxed = true; if (Math.max(dx, dy) > 4) { problem('box', `"${clean(t)}" sticks ${Math.round(Math.max(dx, dy))}px out of its box`, name(e)); break; } }
        }
        if (q.position === 'absolute' || q.position === 'fixed' || q.transform !== 'none') flows = false;
        if (q.display !== 'inline') around.push(b);
      }
    }
    return i;
  };

  // Everything in the window now: covered, too faint, on top of each other.
  const measure = () => {
    const here = [];
    for (const n of nodes) {
      const el = n.parentElement;
      if (!el) continue;
      const rects = rectsOf(n).filter((r) => r.bottom > 0 && r.top < innerHeight && r.right > 0 && r.left < innerWidth);
      if (!rects.length) continue;
      if (!visible(el) || faded(el) < 0.05) { if (!known.has(n) && !unseen.has(n)) unseen.set(n, el); continue; }
      unseen.delete(n);
      let i = known.get(n);
      if (i === undefined) { i = meet(n, el, rectsOf(n)); known.set(n, i); if (i) items.push(i); }
      if (!i) continue;
      let asked = 0, hit = 0, cover = null, bg, clear = null;
      for (const r of rects.slice(0, 2)) for (const f of [0.06, 0.28, 0.5, 0.72, 0.94]) {
        const px = r.left + r.width * f, py = r.top + r.height / 2;
        if (px < 0 || py < 0 || px >= innerWidth || py >= innerHeight) continue;
        const u = under(el, px, py);
        if (u.gone) continue;
        asked++;
        if (u.cover) { hit++; cover = u.cover; } else if (!clear) { clear = r; bg = u.bg; }
      }
      if (!asked) continue;
      const whole = rects[0].top >= 0 && rects[0].bottom <= innerHeight;
      if (hit >= 2 || hit === asked) { if (!i.clear) i.cover = { by: cover, pin: pinned(cover), own: pinned(el) }; if (hit >= asked - 1) continue; }
      else { i.clear = true; i.cover = null; }
      const fix = pinned(el);
      for (const r of rects) here.push({ i, fix, x: r.left, w: r.width, y: r.top + r.height * 0.18, h: r.height * 0.64 });
      // Marks such as · and ✦ are no text to read.
      if (!clear || !whole || i.hidden || !/[\p{L}\p{N}]/u.test(i.t) || el.closest(':disabled,[aria-disabled="true"]') || i.s.webkitTextFillColor === 'rgba(0, 0, 0, 0)' || i.s.backgroundClip === 'text') continue;
      const c = rgba(i.svg ? i.s.fill : i.s.color), seenAt = faded(el); if (!c || c[3] === 0) continue;
      // What fades in or out with the scroll counts where it is most visible.
      if (i.best >= seenAt - 0.02 || (view && seenAt < 0.9)) continue;
      i.best = seenAt;
      const a = c[3] * seenAt * (i.svg ? +i.s.fillOpacity : 1);
      i.judge = { at: Math.round(scrollY), x: clear.left, y: clear.top, w: clear.width, h: clear.height, c, a, bg: i.svg ? null : bg };
      if (bg && !i.svg) { i.fg = hex(over([c[0], c[1], c[2], a], bg)); i.bg = hex(bg); }
    }
    if (opts.moving) return;
    here.sort((a, b) => a.y - b.y);
    for (let a = 0; a < here.length; a++) for (let b = a + 1; b < here.length && here[b].y < here[a].y + here[a].h; b++) {
      const p = here[a], q = here[b];
      // What scrolls past something that stays is looked at where the page is stopped.
      if (p.i === q.i || p.i.hidden || q.i.hidden || (!view && p.fix !== q.fix)) continue;
      const w = Math.min(p.x + p.w, q.x + q.w) - Math.max(p.x, q.x), h = Math.min(p.y + p.h, q.y + q.h) - Math.max(p.y, q.y);
      if (w < 4 || h < 3 || w * h < 0.15 * Math.min(p.w * p.h, q.w * q.h)) continue;
      const k = items.indexOf(p.i) + ':' + items.indexOf(q.i);
      if (pairs.has(k)) continue;
      pairs.add(k);
      problem('overlap', `"${clean(p.i.t, 30)}" and "${clean(q.i.t, 30)}" are on top of each other`, name(p.i.el));
    }
  };

  // Every layer counts while it is asked what lies where.
  const all = document.createElement('style');
  all.textContent = '*{pointer-events:auto!important}';
  (document.head || doc).append(all);
  if (view) measure();
  else {
    const last = Math.max(0, Math.min(out.page, 20000) - innerHeight);
    for (let y = 0; ; y = Math.min(last, y + Math.round(innerHeight * 0.8))) { jump(y); await raf(); await raf(); settle(); await raf(); measure(); if (y >= last) break; }
    // What had not come in yet, or lay under a bar at each stop, gets a stop of its own.
    for (let n = 0; n < 10; n++) {
      const t = [...unseen.keys()].find((q) => !q.again) || (items.find((i) => i.cover && i.cover.pin && i.cover.pin !== i.cover.own && !i.n.again) || {}).n;
      if (!t) break;
      const r = rectsOf(t)[0];
      t.again = true;
      if (!r) continue;
      jump(r.top + scrollY - innerHeight * 0.45); await raf(); await sleep(150); settle(); await raf();
      for (const q of nodes) if (!q.again && (unseen.has(q) || (known.get(q) || {}).cover)) { const b = rectsOf(q)[0]; if (b && b.top > innerHeight * 0.2 && b.bottom < innerHeight * 0.8) q.again = true; }
      measure();
    }
  }
  all.remove();
  if (!view) { jump(0); await raf(); }
  const more = (n) => (n > 1 ? ` and ${n - 1} more` : '');
  if (small.size) {
    const by = [...small].sort((a, b) => a[0] - b[0]);
    problem('small', `text too small (${least}px is the least): ${by.slice(0, 5).map(([k, l]) => `${l.length > 1 ? `${l.length} at ` : ''}${k}px ("${clean(l[0].t, 26)}")`).join(', ')}${by.length > 5 ? ` and ${by.length - 5} more sizes` : ''}`, name(by[0][1][0].el));
  }
  const under_ = new Map();
  for (const i of items) {
    if (!i.cover || i.clear || i.hidden) continue;
    const passing = i.cover.pin && i.cover.pin !== i.cover.own;
    // Under a bar that stays, somewhere on the way, is how pages scroll.
    if (passing && view) continue;
    const k = passing ? i.cover.pin : i.cover.by;
    under_.set(k, [...(under_.get(k) || []), Object.assign(i, { passing })]);
  }
  for (const [by, list] of under_) problem('covered', `"${clean(list[0].t)}"${more(list.length)} ${list[0].passing ? `stays under ${name(by)} wherever the page is scrolled: leave room for it` : `is covered by ${name(by)}`}`, name(list[0].el));
  for (const i of items) {
    if (!i.judge) continue;
    const j = i.judge, big = i.size >= 24 || (i.size >= 18.6 && i.weight >= 700), need = big ? 3 : 4.5;
    if (!j.bg) {
      // Over a picture or a gradient: told from the pixels behind it.
      if (i.s.textShadow === 'none' && !(i.svg && i.s.stroke !== 'none') && out.samples.length < 120) out.samples.push({ at: j.at, x: j.x, y: j.y, w: j.w, h: j.h, c: j.c.slice(0, 3).map(Math.round), a: j.a, need, text: clean(i.t, 36), where: name(i.el) });
      continue;
    }
    const got = ratio(over([j.c[0], j.c[1], j.c[2], j.a], j.bg), j.bg);
    if (got >= need - 0.05) continue;
    const k = i.fg + i.bg + big;
    if (weak.has(k)) weak.get(k).n++; else weak.set(k, { n: 1, got, need, text: clean(i.t, 36), fg: i.fg, bg: i.bg, where: name(i.el) });
  }
  for (const w of [...weak.values()].sort((a, b) => a.got / a.need - b.got / b.need)) problem('contrast', `"${w.text}"${more(w.n)}: ${w.fg} on ${w.bg} is ${w.got.toFixed(1)}:1, needs ${w.need}:1`, w.where);
  if (!view) {
    let n = 0;
    for (const [t, el] of unseen) {
      if (t.nodeValue.trim().length < 3 || el.closest('[aria-hidden="true"],dialog,[role=dialog],[role=menu],[role=tooltip],[inert]')) continue;
      let e = el;
      while (e && +getComputedStyle(e).opacity >= 0.05) e = e.parentElement;
      // Shown on demand: laid over something, or not to be clicked.
      if (!e || /^(absolute|fixed)$/.test(getComputedStyle(e).position) || getComputedStyle(e).pointerEvents === 'none' || !visible(e.parentElement || doc)) continue;
      if (++n > 3) break;
      problem('unseen', `"${clean(t.nodeValue)}" never becomes visible while scrolling (opacity 0)`, name(e));
    }
  }

  // ---- layout, pictures, fonts
  if (!view) {
  const clipped = /(hidden|clip)/.test(getComputedStyle(doc).overflowX + (document.body ? getComputedStyle(document.body).overflowX : ''));
  if (opts.phone && innerWidth > W + 1 && !document.querySelector('meta[name=viewport]')) problem('sideways', 'phones show this page tiny: add <meta name="viewport" content="width=device-width, initial-scale=1">', 'head');
  else if (innerWidth > W + 1 || (doc.scrollWidth > W + 1 && !clipped)) {
    // An element, or text that runs out of it.
    const edge = (e) => { const r = e.getBoundingClientRect(); return r.left + Math.max(r.width, getComputedStyle(e).overflowX === 'visible' ? e.scrollWidth : 0); };
    const wide = [...document.querySelectorAll('body *')].filter((e) => visible(e) && getComputedStyle(e).position !== 'fixed' && edge(e) > W + 1 && !scrolls(e.parentElement)).sort((a, b) => edge(b) - edge(a) || (a.contains(b) ? 1 : -1))[0];
    problem('sideways', `the page scrolls sideways: it is ${Math.max(innerWidth, doc.scrollWidth)}px wide in a ${W}px window`, wide ? name(wide) : 'html');
  }
  for (const im of document.images) {
    if (!visible(im)) continue;
    const src = clean(im.getAttribute('src') || '', 60);
    if (im.complete && !im.naturalWidth) { problem('image', `a picture did not load: ${src || '(no src)'}`, name(im)); continue; }
    const b = im.getBoundingClientRect(), s = getComputedStyle(im);
    if (b.width > 20 && b.height > 20 && im.naturalHeight && s.objectFit === 'fill') { const d = (b.width / b.height) / (im.naturalWidth / im.naturalHeight); if (d > 1.05 || d < 0.95) problem('image', `the picture ${src} is stretched (${im.naturalWidth}x${im.naturalHeight} shown as ${Math.round(b.width)}x${Math.round(b.height)})`, name(im)); }
  }
  const generic = /^(serif|sans-serif|monospace|cursive|fantasy|system-ui|ui-.*|-apple-system|BlinkMacSystemFont|inherit|initial|math|emoji)$/i;
  if (cx) for (const f of families.keys()) {
    if (generic.test(f) || /["\\]/.test(f)) continue;
    const width = (fam) => { cx.font = `72px ${fam}`; return cx.measureText('mmmmmlli10OQ&@').width; };
    if (['monospace', 'serif'].every((g) => width(`"${f}", ${g}`) === width(g))) problem('font', `the font "${f}" is not loaded: another one shows in its place`, '');
  }
  // A bold that was never loaded is smeared by the browser.
  for (const [f, used] of heaviest) {
    const faces = [...document.fonts].filter((x) => x.family.replace(/["']/g, '') === f);
    const most = Math.max(0, ...faces.map((x) => Math.max(...String(x.weight).split(' ').map((w) => (w === 'bold' ? 700 : +w || 400)))));
    if (faces.length && used >= 600 && most < 600) problem('font', `"${f}" is used at weight ${used} but loaded only up to ${most}, so the browser fakes the bold: load the weight you use`, '');
  }
  if (opts.phone) for (const e of document.querySelectorAll('main *, body > *')) {
    const b = e.getBoundingClientRect(), s = getComputedStyle(e), c = rgba(s.backgroundColor), l = b.left, r = W - b.right;
    if (b.width < W * 0.6 || b.height < 24 || l < 0 || r < 0 || Math.max(l, r) > 64 || Math.abs(l - r) <= 8 || !((c && c[3] > 0.1) || parseFloat(s.borderLeftWidth) > 0) || scrolls(e) || !visible(e)) continue;
    problem('margin', `uneven margins: ${Math.round(l)}px left, ${Math.round(r)}px right`, name(e));
    break;
  }
  if (opts.phone) for (const e of document.querySelectorAll('button, a[href], input:not([type=hidden]), select, [role=button]')) {
    if (!visible(e)) continue;
    const b = e.getBoundingClientRect(), s = getComputedStyle(e);
    if (b.width && b.height && s.display !== 'inline' && Math.min(b.height, b.width) < 32) problem('tap', `"${clean(e.innerText || e.getAttribute('aria-label') || e.tagName, 30)}" is ${Math.round(b.width)}x${Math.round(b.height)}px: hard to tap`, name(e));
  }
  const drawn = items.length || [...document.querySelectorAll('img, svg, canvas, video')].some((e) => { const b = e.getBoundingClientRect(); return b.width > 4 && b.height > 4; }) || doc.tagName.toLowerCase() === 'svg';
  if (!drawn) problem('empty', 'nothing is on the page: no text and no picture', 'body');

  }
  const top = (m, n) => [...m.entries()].sort((a, b) => b[1] - a[1]).slice(0, n).map((e) => e[0]);
  out.styles = { fonts: top(families, 6), sizes: [...sizes.keys()].sort((a, b) => a - b), colours: top(colours, 12).map((c) => { const v = rgba(c); return v ? hex(v) : c; }) };

  // What is where, for a model that cannot see the picture.
  if (opts.outline) {
    const want = 'header, nav, main, section, article, aside, footer, dialog, [role=dialog], [role=menu], h1, h2, h3, p, output, img, svg, svg g[id], svg text, canvas, video, button, a[class], input, select, textarea, table, form, figure, [class*=card]';
    const list = [];
    for (const e of (document.body || doc).querySelectorAll(want)) {
      if (!visible(e) || (view && faded(e) < 0.05)) continue;
      const b = e.getBoundingClientRect(); if (b.width < 8 || b.height < 8) continue;
      if (view && (b.height > innerHeight * 1.2 || b.bottom <= 0 || b.top >= innerHeight || b.right <= 0 || b.left >= innerWidth)) continue;
      const i = items.find((q) => q.el === e || e.contains(q.el)), tag = e.tagName.toLowerCase(), head = /^(h1|h2|h3|button|a|input|select|textarea|text|p|output)$/.test(tag);
      const t = 'value' in e && tag !== 'button' ? String(e.value) : head && i ? (tag === 'p' || tag === 'output' ? e.textContent : i.t) : '';
      list.push({ n: name(e), x: Math.round(b.left), y: Math.round(b.top + (view ? 0 : scrollY)), w: Math.round(b.width), h: Math.round(b.height), t: clean(t, 40), f: i && t && tag !== 'p' ? ` ${Math.round(i.size)}px/${i.weight} ${i.s.fontFamily.split(',')[0]}${i.fg ? ` ${i.fg} on ${i.bg}` : ''}` : '' });
    }
    // Many of a kind in one line.
    const kinds = new Map();
    for (const l of list) { const k = `${l.n} ${l.w} ${l.h}`; kinds.set(k, [...(kinds.get(k) || []), l]); }
    const said = new Set();
    for (const l of list) {
      if (out.outline.length >= (view ? 40 : 60)) break;
      const k = `${l.n} ${l.w} ${l.h}`, same = kinds.get(k);
      if (same.length >= 4) {
        if (said.has(k)) continue;
        said.add(k);
        out.outline.push(`${same.length}x ${l.n} ${l.w}x${l.h} at ${same.slice(0, 4).map((q) => `${q.x},${q.y}`).join(' ')}${same.length > 4 ? ' …' : ''}${l.t ? ` "${same.slice(0, 3).map((q) => q.t).join('", "')}"` : ''}`);
      } else out.outline.push(`${l.n} at ${l.x},${l.y} ${l.w}x${l.h}${l.t ? ` "${l.t}"${l.f}` : ''}`);
    }
  }
  return JSON.stringify(out);
})
