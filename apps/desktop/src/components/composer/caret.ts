/**
 * Caret coordinates inside a textarea (for anchoring the @ and / popovers to the caret), using a
 * hidden mirror element with the textarea's text metrics. Measured only while a popover is open.
 */
const PROPS = [
  'boxSizing',
  'width',
  'paddingTop',
  'paddingRight',
  'paddingBottom',
  'paddingLeft',
  'borderTopWidth',
  'borderRightWidth',
  'borderBottomWidth',
  'borderLeftWidth',
  'fontFamily',
  'fontSize',
  'fontWeight',
  'fontStyle',
  'fontFeatureSettings',
  'letterSpacing',
  'lineHeight',
  'textTransform',
  'wordSpacing',
  'tabSize',
] as const;

let mirror: HTMLDivElement | null = null;

/** Caret position relative to the textarea's border box (top = top of the caret line). */
export function caretCoords(el: HTMLTextAreaElement, position: number): { left: number; top: number; height: number } {
  if (typeof document === 'undefined') return { left: 0, top: 0, height: 20 };
  const cs = window.getComputedStyle(el);
  if (!mirror) {
    mirror = document.createElement('div');
    mirror.setAttribute('aria-hidden', 'true');
    document.body.appendChild(mirror);
  }
  const m = mirror;
  const s = m.style;
  for (const p of PROPS) (s as unknown as Record<string, string>)[p] = cs[p];
  s.position = 'absolute';
  s.visibility = 'hidden';
  s.top = '0';
  s.left = '-9999px';
  s.whiteSpace = 'pre-wrap';
  s.overflowWrap = 'break-word';
  s.overflow = 'hidden';
  s.height = 'auto';
  m.textContent = el.value.slice(0, position);
  const marker = document.createElement('span');
  marker.textContent = el.value.slice(position) || '.';
  m.appendChild(marker);
  const lh = parseFloat(cs.lineHeight) || parseFloat(cs.fontSize) * 1.6 || 20;
  const r = { left: marker.offsetLeft - el.scrollLeft, top: marker.offsetTop - el.scrollTop, height: lh };
  m.textContent = '';
  return r;
}
