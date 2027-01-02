# The desktop, action by action

Nothing was done by this call. `actions` run in order and stop at the first failure.

**The call itself**: `app` is the executable without .exe (notepad, chrome, CalculatorApp, WINWORD); `window` is part of a title when the app has several. Without `app` the call is on the whole screen (`monitor`, 0 = primary), which the user may have turned off. `screenshot: false` skips the picture at the end. `coords: "norm1000"` if you give coordinates on a 0 to 1000 scale instead of pixels.

**Seeing**: pictures show only that app's windows, scaled, with other apps greyed out. Coordinates are pixels of the latest full image. After actions the picture may be only the part that changed (its place in the full image is given), or none if nothing changed; end with a `screenshot` action for the whole app. `zoom` with `region` [x0, y0, x1, y1] reads small text. `elements` lists the controls with refs, `query` keeps those whose name, role or value contains it, `max` is how many (150). `windows` lists the app's windows, `apps` the open apps (call it without `app`), `activate` brings the app to the front.

**Input** (each waits for the screen to settle; `settle: false` on an action skips that):
- `click`, `move`: `ref`, or `at` [x, y]. click also takes `button`, `count` (2 = double, 3 = triple) and `modifiers` (["ctrl"]).
- `drag`: `from` and `to`, each [x, y] or a ref.
- `scroll`: `ref` or `at`, `direction`, `amount` in notches (3).
- `type`: `text`, newlines press Enter. `key`: `keys`, chords separated by spaces ("ctrl+s", "f5", "ctrl+a delete"), `repeat` times.
- `set_value` puts `value` straight into the field `ref`; `invoke` presses, toggles or selects `ref` without the mouse. Both are surer than clicking and typing.

**Waiting**: `wait_for` an `element` with this name, until one is `gone`, a window `title` containing this, or `settle: true` (the screen stops changing); `timeout_ms` 5000. `wait` `ms` (at most 10000) only when nothing can be named.

Password fields are refused: ask the user to type passwords. If the user takes the mouse or presses the stop hotkey, control stops: do not take it back.
