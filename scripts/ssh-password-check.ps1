<#
Checks codado's shared SSH connections with a password, against a server of yours
(docs/SHARED_SSH_PLAN.md). Run it yourself: it asks for the password and never shows, saves or logs
it. `plink -pw` has the password on its command line while it runs, as it always has.

    powershell -ExecutionPolicy Bypass -File scripts\ssh-password-check.ps1 -Server tester@203.0.113.9 -KnownHosts $HOME\.ssh\known_hosts

It works in a temporary folder with a CODADO_HOME of its own, does not touch your codado or your
PuTTY settings. It stops at the first check that fails, so a mistyped password is sent once. On the server it makes one file in the home folder
and removes it. Needs PuTTY (plink, pscp), ssh-keygen, Git Bash for the sshpass part, and a build of
codado in `target` (cargo build -p codado; the helper is built when it is missing).
#>
param(
    [Parameter(Mandatory)][string]$Server,
    [int]$Port = 22,
    [string]$KnownHosts = "$HOME\.ssh\known_hosts",
    [string]$Codado = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Codado) {
    $Codado = 'debug', 'release' | ForEach-Object { "$root\target\$_\codado.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Codado) { throw 'No codado.exe in target: run cargo build -p codado, or pass -Codado.' }
$user, $name = $Server -split '@', 2
if (-not $name) { throw 'Give -Server as user@host.' }

# The key the server is known by. PuTTY is told it outright, so nothing is looked up or saved.
$look = if ($Port -eq 22) { $name } else { "[$name]:$Port" }
$print = ssh-keygen -F $look -l -f $KnownHosts | Where-Object { $_ -match 'SHA256:\S+' } | ForEach-Object { $Matches[0] }
if (-not $print) { throw "$look is not in $KnownHosts." }

Write-Host 'Building the helper (the first time takes a minute or two)...'
& cargo build --quiet --manifest-path "$root\Cargo.toml" -p codado-ssh --example front
if ($LASTEXITCODE) { throw 'The helper does not build.' }

$work = Join-Path ([IO.Path]::GetTempPath()) "codado-ssh-check-$PID"
$null = New-Item -ItemType Directory $work
$oldPath = $env:PATH; $oldHome = $env:CODADO_HOME
$front = $null; $failed = 0; $plain = $null; $copied = $false
$far = "codado-check-$PID.bin"

function Quote([string]$s) { '"' + ($s -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' }

function Start-Hidden([string]$exe, [string[]]$list, [hashtable]$vars = @{}) {
    $i = New-Object Diagnostics.ProcessStartInfo $exe, (($list | ForEach-Object { Quote $_ }) -join ' ')
    $i.UseShellExecute = $false; $i.CreateNoWindow = $true; $i.WorkingDirectory = $work
    $i.RedirectStandardInput = $true; $i.RedirectStandardOutput = $true; $i.RedirectStandardError = $true
    foreach ($k in $vars.Keys) { $i.EnvironmentVariables[$k] = $vars[$k] }
    [Diagnostics.Process]::Start($i)
}

function Run([string]$exe, [string[]]$list, [hashtable]$vars = @{}) {
    $p = Start-Hidden $exe $list $vars
    $p.StandardInput.Close()
    $err = $p.StandardError.ReadToEndAsync()
    $out = $p.StandardOutput.ReadToEnd()
    $p.WaitForExit()
    [pscustomobject]@{ Out = $out.Trim(); Err = $err.Result.Trim(); Code = $p.ExitCode }
}

# What failed, with the password taken out of anything a program said. Nothing runs after that: the
# server would count each try with a wrong password.
function Check([string]$what, [scriptblock]$do) {
    if ($script:failed) { return }
    $t = [Diagnostics.Stopwatch]::StartNew()
    try { $bad = & $do } catch { $bad = "$_" }
    $ms = $t.ElapsedMilliseconds
    if ($bad) {
        $script:failed++
        Write-Host ('FAIL  {0,-46} {1,6} ms  {2}' -f $what, $ms, ("$bad".Replace($plain, '***')))
    } else {
        Write-Host ('ok    {0,-46} {1,6} ms' -f $what, $ms)
    }
}

try {
    $secure = Read-Host "Password of $Server (not shown)" -AsSecureString
    $plain = (New-Object Net.NetworkCredential '', $secure).Password
    if (-not $plain) { throw 'No password given.' }

    $env:CODADO_HOME = "$work\home"
    $front = Start-Hidden "$root\target\debug\examples\front.exe" @("$work\ssh", $Codado)
    $line = $front.StandardOutput.ReadLine()
    if ($line -notmatch '^export CODADO_SSH=(\S+)$') { throw 'The helper did not start.' }
    $ask = $Matches[1]
    # A sshpass that only says it was asked: here everything should go over the shared connection.
    $null = New-Item -ItemType Directory "$work\stub"
    [IO.File]::WriteAllText("$work\stub\sshpass", "#!/bin/sh`necho 'the real sshpass was asked' >&2`nexit 99`n")

    $real = @{}
    foreach ($p in 'plink', 'pscp') {
        $real[$p] = (Get-Command "$p.exe" -ErrorAction SilentlyContinue).Source
        if (-not $real[$p]) { throw "PuTTY's $p is not on PATH." }
    }
    $ours = @{ CODADO_SSH = $ask; PATH = "$work\ssh\win;$oldPath" }
    $base = @('-batch', '-P', "$Port", '-pw', $plain) + @($print | ForEach-Object { '-hostkey'; $_ })
    $where = 'echo $SSH_CONNECTION'

    Check 'plink, the real one' {
        $r = Run $real.plink ($base + $Server, $where)
        if ($r.Code -or -not $r.Out) { "exit $($r.Code): $($r.Err)" }
    }
    $script:first = $null
    Check 'plink, signs in' {
        $r = Run "$work\ssh\win\plink.exe" ($base + $Server, $where) $ours
        $script:first = $r.Out
        if ($r.Code -or -not $r.Out) { "exit $($r.Code): $($r.Err)" }
    }
    Check 'plink, 10 in a row on that connection' {
        foreach ($i in 1..10) {
            $r = Run "$work\ssh\win\plink.exe" ($base + $Server, $where) $ours
            if ($r.Code) { "exit $($r.Code): $($r.Err)"; break }
            if ($r.Out -ne $script:first) { 'another connection was used'; break }
        }
    }
    Check 'plink, the real one 10 in a row' {
        foreach ($i in 1..10) {
            $r = Run $real.plink ($base + $Server, 'true')
            if ($r.Code) { "exit $($r.Code): $($r.Err)"; break }
        }
    }
    Check 'plink, exit code and errors' {
        $r = Run "$work\ssh\win\plink.exe" ($base + $Server, 'echo oops >&2; exit 7') $ours
        if ($r.Code -ne 7 -or $r.Err -ne 'oops') { "exit $($r.Code): $($r.Err)" }
    }
    $bytes = New-Object byte[] 3000000
    (New-Object Random 7).NextBytes($bytes)
    [IO.File]::WriteAllBytes("$work\up.bin", $bytes)
    Check 'pscp, 3 MB there and back' {
        $script:copied = $true
        $r = Run "$work\ssh\win\pscp.exe" ($base + "$work\up.bin", "${Server}:$far") $ours
        if ($r.Code) { "exit $($r.Code): $($r.Err)"; return }
        $r = Run "$work\ssh\win\pscp.exe" ($base + "${Server}:$far", "$work\down.bin") $ours
        if ($r.Code) { "exit $($r.Code): $($r.Err)"; return }
        if ((Get-FileHash "$work\up.bin").Hash -ne (Get-FileHash "$work\down.bin").Hash) { 'the file changed on the way' }
    }

    $git = (Get-Command git -ErrorAction SilentlyContinue).Source
    $bash = @($(if ($git) { Split-Path (Split-Path $git) }), "$env:ProgramFiles\Git") | Where-Object { $_ } |
        ForEach-Object { "$_\bin\bash.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($bash) {
        $unix = { param($p) '/' + $p.Substring(0, 1).ToLower() + $p.Substring(2).Replace('\', '/') }
        $dir = & $unix "$work\ssh"; $stub = & $unix "$work\stub"; $known = $KnownHosts.Replace('\', '/')
        $line = "PATH=$dir/pass:${dir}:${stub}:`$PATH; for i in 1 2 3 4 5; do sshpass -e ssh -F /dev/null -o PubkeyAuthentication=no -o UserKnownHostsFile='$known' -p $Port '$Server' 'echo `$SSH_CONNECTION' || exit; done"
        Check 'sshpass in Git Bash, 5 on one connection' {
            $r = Run $bash @('-c', $line) @{ CODADO_SSH = $ask; SSHPASS = $plain }
            if ($r.Code) { "exit $($r.Code): $($r.Err)"; return }
            if (@($r.Out -split '\s*\n' | Select-Object -Unique).Count -ne 1) { 'more than one connection was used' }
        }
    } else {
        Write-Host 'skip  sshpass: no Git Bash'
    }
} finally {
    # Over the connection that is open: this file is there only after sign-ins that worked.
    if ($copied) {
        $null = Run "$work\ssh\win\plink.exe" ($base + $Server, "rm -f $far") $ours
    }
    $plain = $null; $base = $null
    if ($front -and -not $front.HasExited) { $front.Kill(); $front.WaitForExit() }
    $env:CODADO_HOME = $oldHome
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($failed) { Write-Host 'Stopped at the check that failed.'; exit 1 }
Write-Host 'All passed.'
