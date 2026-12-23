# Contributing to codado

Thanks for your interest in codado. Bug reports, ideas and pull requests are welcome.

codado is developed in a separate repository that also holds its test suite; this repository
carries the source, documentation and artwork of each release. A pull request here is reviewed,
then carried into the development repository, where the tests run, and comes back with the next
release.

## Before you start

- **Bugs:** open an issue with the version (`codado version`, or Settings › Daemon & about in the app), your
  OS, the provider and model, and the steps to see it.
- **Changes:** for anything larger than a small fix, open an issue first so we can agree on the
  approach. [AGENTS.md](AGENTS.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explain how the
  pieces fit together.
- **Security issues:** report them privately, as [SECURITY.md](SECURITY.md) explains, not in an issue.

## Build

You need a stable Rust toolchain and Node.js 24.

```powershell
cargo build -p codado                      # the CLI and daemon (debug)
cargo build --release -p codado            # release
npm --prefix apps/desktop ci               # desktop app dependencies
npm --prefix apps/desktop run dev          # desktop app on a mock daemon, no API key needed
npm --prefix apps/desktop run dev:live     # desktop app on the real daemon
npm --prefix apps/desktop run dist         # Windows installer
```

## Before you send a pull request

```powershell
cargo build --workspace --locked
cargo clippy --workspace --locked -- -D warnings
npm --prefix apps/desktop run typecheck
npm --prefix apps/desktop run build
```

- Keep a change to one concern, and match the style of the code around it.
- User-visible changes get a line under "Unreleased" in [CHANGELOG.md](CHANGELOG.md).
- A new dependency changes the notices: run `node scripts/third-party-notices.mjs`.
- `crates/codado-daemon/src/prompt.rs` pins a hash of the system prompt: changing `SYSTEM_PROMPT`
  means updating the expected value next to it.

By sending a contribution you agree that it is licensed under the [MIT license](LICENSE) of the project.
