<#
.SYNOPSIS
    Dependency audit for the codado workspace (hardening finding LP-12).

.DESCRIPTION
    Runs the two checks that together answer "does Cargo.lock pin anything with a known problem":

      1. cargo audit --deny warnings    RustSec advisories against the exact versions in Cargo.lock
                                        (vulnerabilities, yanked crates, unmaintained crates).
      2. cargo deny check advisories sources
                                        the policy in deny.toml: the same advisories, plus the rule
                                        that every dependency comes from crates.io.

    The advisories codado accepts on purpose are listed once, with a written reason each, in
    deny.toml. This script reads their ids from there and hands them to cargo audit, so the two
    tools cannot disagree about what is accepted.

    Run it whenever Cargo.lock changes and about once a week (Task Scheduler, or a CI job that
    calls this script). It needs network access to fetch the advisory database; use -NoFetch to
    reuse the copy already on disk.

    Exit code: 0 when both checks pass, 1 when one fails, 2 when a tool is missing.

.PARAMETER InstallTools
    Install cargo-audit and cargo-deny (cargo install --locked) when they are missing. The build
    uses its own temporary target directory, which is deleted afterwards, so nothing lands in the
    repository's target folders.

.PARAMETER NoFetch
    Do not update the advisory database; use the local copy.

.EXAMPLE
    scripts\audit.ps1
    scripts\audit.ps1 -InstallTools
#>
[CmdletBinding()]
param(
    [switch]$InstallTools,
    [switch]$NoFetch
)

# Failures are judged by exit codes below; Stop would turn a native tool's stderr into an error.
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Test-CargoTool([string]$Subcommand) {
    # `cargo <subcommand> --version` exits non-zero when the subcommand is not installed.
    & cargo $Subcommand --version *> $null
    return ($LASTEXITCODE -eq 0)
}

function Install-CargoTool([string]$Crate) {
    $target = Join-Path ([System.IO.Path]::GetTempPath()) ('codado-audit-' + [guid]::NewGuid().ToString('N'))
    $previous = $env:CARGO_TARGET_DIR
    $env:CARGO_TARGET_DIR = $target
    try {
        Write-Host "Installing $Crate (build directory $target)"
        & cargo install $Crate --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo install $Crate failed" }
    }
    finally {
        if ($null -eq $previous) { Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue }
        else { $env:CARGO_TARGET_DIR = $previous }
        if (Test-Path $target) { Remove-Item -Recurse -Force $target }
    }
}

$tools = @(
    @{ Sub = 'audit'; Crate = 'cargo-audit' },
    @{ Sub = 'deny';  Crate = 'cargo-deny' }
)
$missing = @($tools | Where-Object { -not (Test-CargoTool $_.Sub) })
if ($missing.Count -gt 0) {
    if (-not $InstallTools) {
        $names = ($missing | ForEach-Object { $_.Crate }) -join ', '
        Write-Error ("Missing: $names. Install with: " +
            (($missing | ForEach-Object { 'cargo install ' + $_.Crate + ' --locked' }) -join '; ') +
            ' (or run this script with -InstallTools).')
        exit 2
    }
    foreach ($tool in $missing) { Install-CargoTool $tool.Crate }
}

# The advisories accepted in deny.toml, one `{ id = "RUSTSEC-...", reason = "..." }` per line.
$ignored = @(
    Select-String -Path (Join-Path $repo 'deny.toml') -Pattern '^\s*\{\s*id\s*=\s*"(RUSTSEC-\d+-\d+)"' |
        ForEach-Object { $_.Matches[0].Groups[1].Value }
)

$failed = $false

Write-Host '== cargo audit --deny warnings'
$auditArgs = @('audit', '--deny', 'warnings')
if ($NoFetch) { $auditArgs += '--no-fetch' }
foreach ($id in $ignored) { $auditArgs += @('--ignore', $id) }
& cargo @auditArgs
if ($LASTEXITCODE -ne 0) { $failed = $true; Write-Warning 'cargo audit reported a problem' }

Write-Host '== cargo deny check advisories sources'
$denyArgs = @('deny', '--locked')
if ($NoFetch) { $denyArgs += '--offline' }
$denyArgs += @('check', 'advisories', 'sources')
& cargo @denyArgs
if ($LASTEXITCODE -ne 0) { $failed = $true; Write-Warning 'cargo deny reported a problem' }

if ($failed) {
    Write-Host 'Dependency audit: FAILED. Update the dependency, or accept the advisory in deny.toml with a written reason.'
    exit 1
}
Write-Host ('Dependency audit: ok (' + $ignored.Count + ' accepted advisories, see deny.toml).')
exit 0
