# The browser, action by action

Nothing was done by this call. `actions` run in order and stop at the first failure; up to 40 per call.

**The call itself**: `tab` picks the tab to work in (t1, t2…; default the current one). `private: true` is a throwaway window without saved sign-ins. `snapshot` ends the call with the page's elements (on by default, unless the last action reads the page). `screenshot: true` ends it with a picture.

**Pages**: `navigate` url, `back`, `forward`, `reload`. `snapshot` lists the elements with refs; `query` keeps those whose role, name or value contains it, `max` is the number of lines (400). `text` reads the page as text from `offset` (characters). `screenshot`: `full_page` for the whole length, `ref` for one element, `save` also keeps it as a new .png in the working directory.

**Input** (each waits for the page to settle and says if the page moved):
- `click`, `hover`: `ref`, or `at` [x, y] in pixels of the latest screenshot when there is no ref. click also takes `button`, `count` (2 = double-click) and `modifiers` (["ctrl"]).
- `fill` replaces a field's text with `value`; `type` types `text` where the focus is, or into `ref` (a newline presses Enter).
- `select`: `option` is the label or value. `check`: `on` true or false.
- `key`: `keys`, chords separated by spaces: "enter", "ctrl+a backspace", "shift+tab".
- `scroll`: `direction`, `amount` in notches of 100 px (5), `ref` to scroll inside an element.
- `upload`: `ref` of the file field and `paths`.

**Tabs, dialogs, downloads**: `tabs`, `new_tab` (url), `switch_tab` and `close_tab` (tab). Popups open as new tabs. `dialog`: `accept` true is OK, `text` answers a prompt. `downloads` lists what came in; the files are in a folder `read` can open.

**Waiting**: `wait_for` `text` on the page, `gone` from it, or `url` containing something (`timeout_ms`, 10000); `wait` `ms` (at most 10000) only when nothing can be named.

**Signing in**: never type a password.
- `login`: `login` is the saved login's name, `username` and `password` are the refs of the two fields. A wrong name is answered with the ones saved for the site.
- `new_login` makes a strong password for a new account, types it and saves it; you never see it. `username` is the account's name or email, `password` the field's ref, `username_ref` the name field's ref to fill it too, `confirm` the repeat field's ref, `name` what to call the login (the site).
- `handoff`: `message` says what the user should do in the window: a code from their phone, a payment, anything they must do themselves.

**Captchas**: `captcha` with `method` auto (free: waits, and clicks its box once) first, then handoff (the user), or solve (a paid service, only if the user set one up). "Just a moment" pages are for auto or handoff.

**Web development**:
- `console`: messages and uncaught errors since the last look; `level` debug, info, warning or error is the least shown, `all` shows everything kept. Errors an action causes are reported with it.
- `network`: requests since the last look (`all` for everything kept), filtered by `url`, `status` (404, 4xx, errors, failed, pending, ok) or `resource` (document, script, stylesheet, image, font, fetch, xhr, media, websocket, other). `id` (r12) gives one with its headers and response body.
- `evaluate`: `expression` is JavaScript run in the page, its value comes back as JSON, top-level await works. Only on localhost and private hosts the user allowed.
- `viewport`: `preset` mobile (390x844 at 3x, touch), tablet, desktop or reset; or `width`, `height`, `scale`, `touch`, `color_scheme` (light, dark, none = the system's). `reset: true` alone undoes all.
