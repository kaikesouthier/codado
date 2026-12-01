#!/usr/bin/env bash
# Dependency audit for the codado workspace (hardening finding LP-12). Same checks as
# scripts/audit.ps1, for Linux and macOS:
#
#   1. cargo audit --deny warnings          RustSec advisories against the exact versions in
#                                           Cargo.lock (vulnerabilities, yanked, unmaintained)
#   2. cargo deny check advisories sources  the policy in deny.toml: the same advisories, plus the
#                                           rule that every dependency comes from crates.io
#
# The advisories codado accepts on purpose are listed once, with a written reason each, in
# deny.toml. This script reads their ids from there and hands them to cargo audit, so the two
# tools cannot disagree about what is accepted.
#
# Run it whenever Cargo.lock changes and about once a week (cron, or a CI job that calls this
# script). It needs network access to fetch the advisory database.
#
# Usage: scripts/audit.sh [--install-tools] [--no-fetch]
#   --install-tools  install cargo-audit and cargo-deny when missing (cargo install --locked);
#                    the build uses its own temporary target directory, deleted afterwards
#   --no-fetch       do not update the advisory database; use the local copy
#
# Exit code: 0 when both checks pass, 1 when one fails, 2 when a tool is missing.
set -u

install_tools=0
no_fetch=0
for arg in "$@"; do
    case "$arg" in
        --install-tools) install_tools=1 ;;
        --no-fetch) no_fetch=1 ;;
        -h | --help)
            sed -n '2,22p' "$0"
            exit 0
            ;;
        *)
            echo "unknown argument: $arg" >&2
            exit 2
            ;;
    esac
done

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo" || exit 2

have_tool() { cargo "$1" --version >/dev/null 2>&1; }

install_tool() {
    local crate="$1" target
    target="$(mktemp -d "${TMPDIR:-/tmp}/codado-audit.XXXXXX")" || return 1
    echo "Installing $crate (build directory $target)"
    CARGO_TARGET_DIR="$target" cargo install "$crate" --locked
    local status=$?
    rm -rf "$target"
    return $status
}

missing=()
have_tool audit || missing+=("cargo-audit")
have_tool deny || missing+=("cargo-deny")
if [ "${#missing[@]}" -gt 0 ]; then
    if [ "$install_tools" -ne 1 ]; then
        echo "Missing: ${missing[*]}. Install with: cargo install ${missing[*]} --locked (or run with --install-tools)." >&2
        exit 2
    fi
    for crate in "${missing[@]}"; do
        install_tool "$crate" || { echo "cargo install $crate failed" >&2; exit 2; }
    done
fi

# The advisories accepted in deny.toml, one `{ id = "RUSTSEC-...", reason = "..." }` per line.
ignored=()
while IFS= read -r id; do
    ignored+=("$id")
done < <(sed -n 's/^[[:space:]]*{[[:space:]]*id[[:space:]]*=[[:space:]]*"\(RUSTSEC-[0-9]*-[0-9]*\)".*/\1/p' deny.toml)

failed=0

echo "== cargo audit --deny warnings"
audit_args=(audit --deny warnings)
[ "$no_fetch" -eq 1 ] && audit_args+=(--no-fetch)
# (The ${arr[@]+...} form keeps an empty list working under `set -u` in old bash.)
for id in ${ignored[@]+"${ignored[@]}"}; do audit_args+=(--ignore "$id"); done
cargo "${audit_args[@]}" || { failed=1; echo "cargo audit reported a problem" >&2; }

echo "== cargo deny check advisories sources"
deny_args=(deny --locked)
[ "$no_fetch" -eq 1 ] && deny_args+=(--offline)
deny_args+=(check advisories sources)
cargo "${deny_args[@]}" || { failed=1; echo "cargo deny reported a problem" >&2; }

if [ "$failed" -ne 0 ]; then
    echo "Dependency audit: FAILED. Update the dependency, or accept the advisory in deny.toml with a written reason."
    exit 1
fi
echo "Dependency audit: ok (${#ignored[@]} accepted advisories, see deny.toml)."
