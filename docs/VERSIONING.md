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
Settings › About shows the app's version and the daemon's version and commit.

## The protocol

`protocol_version` (now 1) changes only for a change that breaks existing clients. Additions are
optional commands, which clients probe, or entries in the daemon's `hello` `features` for behaviour a
command cannot probe (`client_msg_id`, `abort_keep_agents`). An app that meets a daemon with another
protocol version logs it and keeps working with what that daemon offers.

## Making a release

1. Write what changed under `## [Unreleased]` in `CHANGELOG.md`.
2. `node scripts/version.mjs X.Y.Z`: sets the version everywhere, refreshes `Cargo.lock` and turns
   "Unreleased" into `## [X.Y.Z] - <today>`.
3. Run the full test suite, which also builds the installer: `scripts/test.ps1 -Release`.
4. Commit as "Release X.Y.Z" and tag it `vX.Y.Z`.
