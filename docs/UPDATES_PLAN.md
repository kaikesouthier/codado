# In-app updates and Linux release builds

Status: built (desktop app, `codado update --check`, the release workflow). Open decisions for the
maintainer are at the end.

## Goals

- A release carries the Windows installer, the Linux AppImage and the `.deb`, all built from the same
  `main` commit and stamped with it, and one `SHA256SUMS.txt` that lists every file.
- The desktop app notices a newer release by itself (at start-up, then every few hours, and on "Check
  now"), says so quietly, and installs it only when the user clicks. The daemon is handed over with
  `codado upgrade`, so sessions keep running, and the app comes back on the new version.
- `codado update --check` tells a terminal user the same thing.
- An app installs only releases the maintainer signed on their own computer (SHA256SUMS.txt.sig,
  checked against a key built into the app): a stolen GitHub login, token or workflow step cannot
  ship an update that installed apps accept. See "Signed releases".

## Releases

Today `main` is the public tree that `scripts/publish.mjs` writes from `master`, and the `vX.Y.Z` tags
point at `main` commits. GitHub only ever sees `main`, so the release workflow is part of the public
tree: `publish/overlay/.github/workflows/release.yml` (the overlay holds the public-only files, like
`ci.yml`).

**Trigger**: pushing a `vX.Y.Z` tag (or `workflow_dispatch` with a tag, to rebuild one).

**Jobs**

1. `build` (matrix): `ubuntu-22.04` builds the AppImage and the `.deb` (the oldest glibc the app
   supports), `windows-latest` builds the NSIS installer. Each first builds the `codado` CLI with
   `CODADO_BUILD_COMMIT` / `CODADO_BUILD_COMMIT_TIME` set from the tagged commit (the same values a
   local build of `main` gets from git, written out so the stamp never depends on the checkout), then
   packages the app around it. The toolchain is pinned like `ci.yml`.
2. `release`: collects the three files, writes `SHA256SUMS.txt` with `scripts/release-files.mjs sums`
   (GNU `sha256sum` format: `sha256sum -c SHA256SUMS.txt` checks a download), takes the notes from the
   version's section of `CHANGELOG.md` (`scripts/release-files.mjs notes`), and creates the release as
   a **draft** with every file attached. A re-run replaces the files of a draft (`--clobber`) and
   never touches a published release.

The maintainer signs the draft on their own computer (`node scripts/release-key.mjs sign vX.Y.Z`,
"Signed releases") and publishes it (`gh release edit vX.Y.Z --draft=false --latest`). Apps see a
release only once it is published: they ask for `releases/latest`, which skips drafts and
pre-releases (a tag with a suffix, `1.2.0-rc.1`, is drafted as a pre-release). A re-run is refused
once the draft carries a signature: delete `SHA256SUMS.txt.sig` first, then sign again.

Every action in the workflows is pinned to a commit (its tag in a comment), checkouts keep no
credentials (`persist-credentials: false`) and check out `refs/tags/<tag>` (never a branch of the
same name), and the token that can write releases is given only to the step that drafts the
release.

Why CI builds Windows too: one place makes every file of a release from the tagged commit, so the
stamps cannot drift and `SHA256SUMS.txt` is written once, after all files exist. The local
`scripts/test.ps1 -Release` still builds and smoke-tests an installer as the release gate; it is just
not the one uploaded. A maintainer who replaces the draft's installer with one built elsewhere
(`gh release upload --clobber`) writes the sums again with `node scripts/release-files.mjs sums
<dir>`, uploads them, and signs after that.

## Signed releases

The release files' SHA-256 sums prove only that a download is the file GitHub serves for that
release: whoever controls the release (a stolen login or token, a compromised workflow step or
action) controls both. So the app also wants a signature from the maintainer:

- **The key** is an Ed25519 key pair made once on the maintainer's computer with
  `node scripts/release-key.mjs keygen`. The private key is stored encrypted with a passphrase
  (scrypt N=2^17 + AES-256-GCM, `~/.codado-release/release-key.json` by default) and never leaves that
  computer; keep a copy offline. The public key goes into `apps/desktop/electron/release-keys.json`,
  which is built into the app. The release workflow refuses to build an app with no key in it
  (`release-key.mjs check`): such an app could never update itself.
- **Signing** (`node scripts/release-key.mjs sign vX.Y.Z`, per release, before publishing): checks the
  draft's tag is the commit the local tag names, downloads every file of the draft and checks the
  draft's `SHA256SUMS.txt` lists exactly those files with those sums, shows the sums and any key
  added to `release-keys.json` since the last release, and on the maintainer's "y" and passphrase
  writes `SHA256SUMS.txt.sig` and uploads it to the draft. The signature covers
  `codado release signature 1\nversion X.Y.Z\n` followed by the exact bytes of `SHA256SUMS.txt`, so
  it names its version.
- **Checking** (`electron/update-signature.ts`, before anything large is downloaded): the release
  must have `SHA256SUMS.txt.sig`; it must be for that version, by a key built into this app, and
  valid over the sums as downloaded (once: the bytes checked are the bytes then parsed). Anything
  else refuses the update with the reason. Nothing at run time (no setting, environment variable or
  option main.ts sets) changes the keys or skips the check.
- **Losing the key**: installed apps then accept no update; users download the next version by hand
  (it carries a new key). **Rotating**: add the new key with `keygen` (both are trusted), release,
  sign with the old key; remove the old one a release later.

What signing does not cover: a build compromised inside CI before the files were made (the
maintainer signs what CI built; the checks above catch files changed after the build, not a
poisoned toolchain), and Authenticode: Windows still shows "Unknown publisher" for the installer.

## Desktop updater

### electron-updater or a small checker

A small checker of our own (`electron/updates.ts`, `electron/updater.ts`, about 700 lines with the
install steps), because:

- the release already says everything it needs: `releases/latest` (version, notes, files) and
  `SHA256SUMS.txt`. electron-updater wants its own `latest.yml` / `latest-linux.yml` with SHA-512
  sums and an `app-update.yml` baked into the package, i.e. a second sums file per release and a
  `publish` configuration in `electron-builder.yml`;
- the step after installing is ours anyway: hand the daemon over with `codado upgrade` (the app
  already does this when it meets an older daemon), which electron-updater knows nothing about;
- the `.deb` cannot be installed without root; electron-updater's answer is `pkexec`/`sudo` from the
  app, ours is to download, verify and show the command;
- no new runtime dependency in the main bundle (electron-updater brings `builder-util-runtime`,
  `js-yaml`, `semver`, `lazy-val`, `fs-extra`, `lodash.*`), and tests run against a local fake
  release server with no Electron in the loop;
- unsigned builds work the same; signing becomes one check in one file (below).

What we give up: differential (blockmap) downloads, and electron-updater's years of field fixes. The
installer is ~100 MB; a full download every release is acceptable.

### Checks

- At start-up (after 15 s, so it never competes with connecting), then every 6 hours while the app
  runs, and on Settings › Daemon & about › "Check now".
- One `GET https://api.github.com/repos/kaikesouthier/codado/releases/latest` per check, with the
  header `User-Agent: codado-desktop/<version>` and nothing else about the user. Unauthenticated, so
  GitHub allows 60 an hour per address; 4 a day is far below.
- `CODADO_UPDATE_URL` replaces that address (tests, a mirror). `http://` is accepted only for
  loopback hosts; everything else must be `https://`. Downloads follow GitHub's redirects but must
  stay on `https://`.
- Only packaged builds check by themselves (a development build would always look older or newer).
- Settings › Daemon & about › Updates › "Check for updates automatically" (on by default, saved on
  this computer as `AppSettings.checkForUpdates`) turns the automatic checks off; "Check now" still
  works.
- A release is newer when its tag (`v0.6.0`) is a later semantic version than the app's. Never a
  downgrade.

### What the user sees

- Status bar: after the daemon item, `● update 0.6.0` (accent) once a newer release is known. A
  click opens Settings › Daemon & about at the Updates card. Nothing pops up.
- Settings nav: Daemon & about carries "Update available" when nothing more urgent is shown.
- Settings › Daemon & about › card **Updates**: the state in one line ("You're on the latest
  version, 0.5.1 · checked 5 min ago", "codado 0.6.0 is available · released Dec 14", "Downloading…
  42 %", "Verifying…", the error), the release notes link, the primary button for this kind of
  install, "Check now", and the automatic-checks switch.
- After an update the new app shows a toast once: "Updated to 0.6.0" and what happened to the daemon
  ("Sessions kept running on the new daemon", or why it was left alone).

### Installing (only on the click)

1. Pick the file for this install: Windows (a per-user install) `codado-<v>-win-x64.exe`; an AppImage
   (`$APPIMAGE` is set, and the app runs from inside it: `$APPDIR` holds `execPath`; a copy started
   from another AppImage app's terminal inherits that app's `$APPIMAGE` and must never replace it)
   `codado-<v>-linux-x86_64.AppImage`; a `.deb` install (`/opt/codado`) `codado-<v>-linux-amd64.deb`
   (arm64 names when the app is arm64). Anything else (a development build, macOS, an unpacked copy,
   and an all-users Windows install, see below): the button opens the release page instead. The
   release page is built from the version, never taken from the feed.
2. Download `SHA256SUMS.txt` and `SHA256SUMS.txt.sig` of the same release and check the signature
   ("Signed releases"); refuse when either is missing, the signature does not hold, or the sums have
   no line for the file. Nothing large is downloaded before this.
3. Download the file (progress shown) into a new file of the app's own (never one already there),
   hashing as it arrives; refuse on a size or SHA-256 mismatch (and never more than 2 GB) and delete
   the partial file. Then hash it again from disk, and on Windows once more right before the
   installer starts: the file waited in a folder any program of this user can write to.
4. Install:
   - **Windows**: write `update-pending.json` (from, to) in the app's profile, start the installer
     detached with `/S /currentuser --updated --force-run`, and quit. The NSIS installer closes what
     is left of the app, installs over it, and `--force-run` starts the new version. An all-users
     install (Program Files) is not updated in the app: that would elevate an installer which waited
     in a user-writable folder, where a program of this user could swap it at the last moment. Until
     installers carry an Authenticode signature, those installs get the release page.
   - **AppImage**: only a regular file owned by this user is replaced. Download next to the running
     AppImage (same folder, so the swap is a rename), `chmod 755`, rename over `$APPIMAGE`, write
     `update-pending.json`, `app.relaunch` on it, quit. A folder the app cannot write to: an error
     that names it, and the release page.
   - **.deb**: download into Downloads, verify, and show the command that installs it with Copy and
     Show in folder. The app cannot install it itself (root), and the file may wait there for days,
     so the command checks it again as root on a copy only root can change, then installs that copy:
     `sudo sh -c 'd=$(mktemp -d) && cp -- "$1" "$d/codado.deb" && echo "<sha256>  $d/codado.deb" |
     sha256sum -c --quiet - && apt install "$d/codado.deb"; …' sh <file>`.
6. The new app connects to the running daemon, sees an older build than the CLI it ships, and hands
   it over with `<resources>/bin/codado upgrade` (the existing start-up check), so sessions keep
   running. It then reads `update-pending.json`, deletes it and tells the renderer what happened.
   A pending file whose target version is not the running one means the install did not take: the
   Updates card says so.

Nothing above runs without the click: checks only read the release list.

## `codado update`

`codado update [--check] [--json]` (bare `codado update` checks too): asks the same address (and
`CODADO_UPDATE_URL`), compares with the CLI's own version, prints one line and the release page, or a
JSON object (`current`, `latest`, `update_available`, `url`, `published_at`, `assets`). Exit code 0
when the check worked, whatever it found; 1 when it could not check. It installs nothing: the
desktop app installs, and the line says so.

## Tests (no network)

- `electron/test/updates.test.ts`: versions, release parsing, file choice per platform and install
  kind, `SHA256SUMS.txt` parsing (GNU, BSD and CRLF), URL rules.
- `electron/test/updater.test.ts`: the `Updater` against a local fake release server
  (`node:http` on 127.0.0.1), every release signed with a throwaway test key: no update, update
  available, download + verify + install (the install step is a fake), every way a signature fails
  (missing, another key, sums changed after signing, another version, not a signature, no key built
  in; nothing large downloaded in any), a file swapped on disk after the download, wrong hash,
  missing sums, size limit, redirects, http refused off loopback, all-users installs, the setting,
  timers, the post-update report.
- `electron/test/release-key.test.ts`: `scripts/release-key.mjs` (key file, passphrase, signing) against
  the updater's own check: what the script signs, the app accepts, for that version, sums and key
  only; `check` fails while no key is built in.
- `electron/test/release-files.test.ts`: `scripts/release-files.mjs sums` writes what the updater's
  parser reads, and `notes` cuts the right CHANGELOG section.
- Renderer (`src/components/settings/updates.test.tsx`): the Updates card for each kind of install,
  failures, the switch, the status bar item, the nav hint and the post-update toast, against the
  mock bridge's updater (`?update=`, `src/lib/mock/updates.ts`).
- Rust: `codado update --check` against a fake server (`crates/codado/tests/it/update.rs`), and the
  version comparison.

## Decisions for the maintainer

1. **Signing (decided, 2026-12-14): a key on the maintainer's computer.** Releases are signed with
   `scripts/release-key.mjs` before they are published, and apps install only signed releases
   ("Signed releases"). Authenticode for the Windows installer is still open (a certificate or Azure
   Trusted Signing); until then all-users Windows installs update from the release page.
2. **Who builds (decided): GitHub Actions, as a draft**, with every action pinned to a commit; the
   maintainer checks, signs and publishes. GitHub's "immutable releases" setting (published assets
   cannot be replaced) is worth turning on in the repository settings.
3. **Draft first (decided).**
4. **Check cadence (decided: keep)**: 15 s after start, then every 6 h, on by default, with the off
   switch.
5. **Pre-releases**: not offered. A "beta" channel would read `releases` instead of `releases/latest`.
6. **The request itself**: the check tells GitHub the app version (User-Agent) and the user's IP
   address, nothing else. Off switch in Settings.
7. **Linux follow-up**: the daemon started from an AppImage runs from the AppImage's mount. Check on
   Linux that it survives the app quitting (the mount goes away with the app); if not, run it from a
   private copy as on Windows (`codado-client::spawn::spawn_daemon`).
