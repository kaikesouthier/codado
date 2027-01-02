/**
 * Keys the terminal leaves to the app, so the user can always get out of it: F6 (focus zones),
 * Ctrl+` (this panel), Ctrl+Shift+B (the browser pane), Ctrl+, (settings), Ctrl+Tab (sessions) and
 * the interface size. Everything else is the shell's, Ctrl+K and Ctrl+W included.
 */
export function isShellKey(e: Pick<KeyboardEvent, 'key' | 'code' | 'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey'>): boolean {
  if (e.key === 'F6' && !e.ctrlKey && !e.metaKey && !e.altKey) return false;
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return true;
  if (e.code === 'Backquote' || e.key === '`' || e.key === ',' || e.key === 'Tab') return false;
  if (e.key.toLowerCase() === 'b' && e.shiftKey) return false;
  return !['=', '+', '-', '0'].includes(e.key);
}
