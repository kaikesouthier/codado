# Versioning and releases

## One version

codado has one version, `MAJOR.MINOR.PATCH` ([Semantic Versioning](https://semver.org/)). It lives in
`Cargo.toml` (`[workspace.package].version`, which every crate inherits) and is mirrored in the desktop
app's `package.json` and `package-lock.json`; the installer's name comes from it
(`codado-0.2.0-win-x64.exe`). `scripts/version.mjs` prints, checks and sets it, and a desktop unit test
(`src/lib/version.test.ts`) fails when the copies disagree.

While the version is `0.x`:

- **MINOR** for new features, protocol additions and changed behaviour.
- **PATCH** for fixes that change nothing else.

`1.0.0` is for the first release that promises a stable protocol and configuration.

## The build stamp

Every `codado` binary also carries the commit it was built from, the commit's time, and whether the
tree had uncommitted changes (`codado version`, `codado version --json`, and the daemon's `hello`
answer as `build`). Two builds of the same version are told apart by it, and the desktop app upgrades
a running daemon whose commit is older than the one of the CLI it ships, whatever the version says.
Settings › About shows the app's version and the daemon's version and commit. Release files are
built from the tagged `main` commit with `CODADO_BUILD_COMMIT` / `CODADO_BUILD_COMMIT_TIME` set to
it, the same stamp a local build of that commit gets.

## The protocol

`protocol_version` (now 1) changes only for a change that breaks existing clients. Additions are
optional commands, which clients probe, or entries in the daemon's `hello` `features` for behaviour a
command cannot probe (`client_msg_id`, `abort_keep_agents`). An app that meets a daemon with another
protocol version logs it and keeps working with what that daemon offers.

## Making a release

Once, before the first signed release: `node scripts/release-key.mjs keygen` makes the release
key on this computer (the private half encrypted with a passphrase you choose, in
`~/.codado-release/`; keep a copy offline) and adds its public half to
`apps/desktop/electron/release-keys.json`. Commit that file. Apps install only updates signed with a
key they carry, and the release workflow refuses to build without one.

1. Write what changed under `## [Unreleased]` in `CHANGELOG.md`.
2. `node scripts/version.mjs X.Y.Z`: sets the version everywhere, refreshes `Cargo.lock` and turns
   "Unreleased" into `## [X.Y.Z] - <today>`.
3. Run the full test suite, which also builds and smoke-tests an installer: `scripts/test.ps1 -Release`.
4. Commit as "Release X.Y.Z".
5. `node scripts/publish.mjs --verify --commit`: writes the public tree to `main`.
6. Tag the `main` commit and push both: `git tag vX.Y.Z main`, `git push origin main vX.Y.Z`.
7. The tag starts the `release` workflow (`.github/workflows/release.yml` in the public tree, from
   `publish/overlay/`). From the tagged commit it builds the Windows installer, the Linux AppImage and
   the `.deb`, each around a `codado` CLI stamped with that commit, writes `SHA256SUMS.txt` over all
   three (`node scripts/release-files.mjs sums`), and opens a **draft** release with the version's
   CHANGELOG section as notes (`node scripts/release-files.mjs notes`). Re-running it (or starting it
   by hand with the tag) replaces a draft's files; a published release is never touched.
8. Sign the draft on this computer: `node scripts/release-key.mjs sign vX.Y.Z`. It checks that the
   draft was built from the commit your tag names, downloads every file and checks it against the
   draft's `SHA256SUMS.txt`, shows the sums, and on your "y" and passphrase uploads
   `SHA256SUMS.txt.sig`. Installed apps refuse an update without it.
9. Publish it: `gh release edit vX.Y.Z --draft=false --latest`.

Installed apps see a release once it is published (they read `releases/latest`, which skips drafts
and pre-releases). The installer `scripts/test.ps1 -Release` builds stays the local gate; the one
attached to the release is CI's. To attach one built elsewhere, replace it with
`gh release upload vX.Y.Z <file> --clobber`, upload a new `SHA256SUMS.txt` from
`node scripts/release-files.mjs sums <folder with all three files>`, and sign after that. A re-run of
the workflow is refused once the draft is signed (delete `SHA256SUMS.txt.sig` first).

## Release files and updates

A release carries exactly these files, and their names are a contract with the desktop app's
updater (`apps/desktop/electron/updates.ts`) and `codado update`: renaming one breaks updates of
every installed app.

| File | For |
|---|---|
| `codado-X.Y.Z-win-x64.exe` | Windows, the per-user NSIS installer |
| `codado-X.Y.Z-linux-x86_64.AppImage` | Linux, any distribution |
| `codado-X.Y.Z-linux-amd64.deb` | Debian and Ubuntu |
| `SHA256SUMS.txt` | the SHA-256 of each, `sha256sum -c` format |
| `SHA256SUMS.txt.sig` | the maintainer's signature of `SHA256SUMS.txt` (`scripts/release-key.mjs`) |

The desktop app checks `https://api.github.com/repos/kaikesouthier/codado/releases/latest` at
start-up and every 6 hours (Settings › Daemon & about › Updates turns that off), and installs only on
a click: it checks the signature of the release's `SHA256SUMS.txt`, downloads the file for its
platform, checks it against the sums, installs it (Windows, per-user installs: the installer
silently; AppImage: replaced in place; `.deb`: the user runs the command it shows, which checks the
file again as root; all-users Windows installs: the release page), and the new app hands the running
daemon over with `codado upgrade`. `codado
update --check` asks the same address from a terminal. `CODADO_UPDATE_URL` points both elsewhere
(tests use a local fake server); it changes where releases are read, never which keys are trusted.
The design (signing in "Signed releases") is in [UPDATES_PLAN.md](UPDATES_PLAN.md).
