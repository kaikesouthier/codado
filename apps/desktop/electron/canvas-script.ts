/**
 * Runs inside the canvas's live page, after the design's own code: keeps the scroll position over a
 * reload and lets the user point at something ("Point"). It talks to the pane with `postMessage`
 * only; the pane believes none of it beyond text for the composer, which the user reads and sends.
 */
export const CANVAS_SCRIPT = `(() => {
  const me = document.currentScript; if (me) me.remove();
  const up = (m) => parent.postMessage(Object.assign({ codado: 'canvas' }, m), '*');
  const box = document.createElement('div');
  box.style.cssText = 'all:initial;position:fixed;z-index:2147483647;pointer-events:none;border:2px solid #3b82f6;background:rgba(59,130,246,.14);border-radius:3px;display:none;box-sizing:border-box';
  let on = false, at = null, t = 0;
  const clean = (s, n) => String(s || '').replace(/\\s+/g, ' ').trim().slice(0, n);
  const label = (e) => e.localName + (e.id ? '#' + CSS.escape(e.id) : typeof e.className === 'string' && e.className.trim() ? '.' + e.className.trim().split(/\\s+/).slice(0, 2).map((c) => CSS.escape(c)).join('.') : '');
  const selector = (e) => {
    const out = [];
    for (let n = e; n && n !== document.body && n !== document.documentElement && out.length < 4; n = n.parentElement) {
      let s = label(n);
      if (n.id) { out.unshift(s); break; }
      const same = n.parentElement ? [...n.parentElement.children].filter((c) => c.localName === n.localName) : [];
      if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(n) + 1) + ')';
      out.unshift(s);
    }
    return out.join(' > ') || e.localName;
  };
  const show = (e) => {
    at = e;
    if (!e) { box.style.display = 'none'; return; }
    const r = e.getBoundingClientRect();
    box.style.display = 'block'; box.style.left = r.left + 'px'; box.style.top = r.top + 'px'; box.style.width = r.width + 'px'; box.style.height = r.height + 'px';
  };
  const set = (v) => {
    on = v; show(null);
    if (v) document.documentElement.append(box); else box.remove();
    document.documentElement.style.cursor = v ? 'crosshair' : '';
  };
  addEventListener('message', (ev) => {
    if (ev.source !== parent || !ev.data || ev.data.codado !== 'canvas') return;
    if (ev.data.type === 'point') set(!!ev.data.on);
    if (ev.data.type === 'scroll') scrollTo({ left: +ev.data.x || 0, top: +ev.data.y || 0, behavior: 'instant' });
  });
  const stop = (ev) => { if (on) { ev.preventDefault(); ev.stopImmediatePropagation(); } };
  addEventListener('mousemove', (ev) => { if (on) show(ev.target instanceof Element && ev.target !== document.documentElement ? ev.target : null); }, true);
  for (const k of ['mousedown', 'mouseup', 'pointerdown', 'pointerup', 'dblclick', 'submit']) addEventListener(k, stop, true);
  addEventListener('click', (ev) => {
    if (on) {
      stop(ev);
      const e = ev.target instanceof Element ? ev.target : at;
      if (e) up({ type: 'picked', selector: selector(e), text: clean(e.textContent || e.getAttribute('alt') || e.getAttribute('aria-label'), 80), more: ev.shiftKey });
      if (!ev.shiftKey) set(false);
      return;
    }
    const a = ev.target instanceof Element && ev.target.closest('a[href]');
    if (a && a.protocol !== location.protocol) ev.preventDefault();
  }, true);
  addEventListener('keydown', (ev) => { if (on && ev.key === 'Escape') { stop(ev); set(false); up({ type: 'cancel' }); } }, true);
  addEventListener('keydown', (ev) => { if (ev.key === 'Escape' && !ev.defaultPrevented && ev.isTrusted) up({ type: 'escape' }); });
  addEventListener('scroll', () => { clearTimeout(t); t = setTimeout(() => up({ type: 'scroll', x: scrollX, y: scrollY }), 80); }, { passive: true });
  const ready = () => up({ type: 'ready' });
  if (document.readyState === 'complete') ready(); else addEventListener('load', ready);
})();`;
