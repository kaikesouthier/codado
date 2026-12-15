/**
 * `map[key]` from the map's own keys only. Use it for every lookup keyed by a string the model, a
 * file or the daemon controls (a fence language, an extension, a tool name): through a plain object,
 * `constructor`, `__proto__` or `toString` would reach Object.prototype and hand back a function.
 */
export function own<T>(map: Readonly<Record<string, T>>, key: string): T | undefined {
  return Object.hasOwn(map, key) ? map[key] : undefined;
}
