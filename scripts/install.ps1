<#
.SYNOPSIS
Install or update isoline from this repository, even while `isoline mcp`,
`isoline lsp` or the editor is running (#157).

.DESCRIPTION
Windows does not let a running .exe be overwritten, so a plain
`cargo install` fails with "Access is denied" (os error 5) while an MCP
client, VS Code or the editor runs isoline. It does let one be renamed: this
script moves isoline.exe and isoline-editor.exe in cargo's bin directory
aside to <name>.old-<unix seconds>, then runs `cargo install` for both
crates. Running copies keep working from the renamed file; isoline deletes
the leftovers the next time it starts after they exit. If cargo fails, the
old binaries are put back.

.PARAMETER Root
Install under this directory, like `cargo install --root` (sets
CARGO_INSTALL_ROOT). By default: $env:CARGO_INSTALL_ROOT, else
$env:CARGO_HOME, else ~\.cargo.

.PARAMETER NoEditor
Install only `isoline`, not `isoline-editor`.

.EXAMPLE
scripts\install.ps1
.EXAMPLE
scripts\install.ps1 -NoEditor --locked
#>
# Any other argument goes on to `cargo install` (--locked, --debug, ...).
# (A plain script, not an advanced one, so `--debug` is not taken for
# PowerShell's own -Debug.)
param(
    [string]$Root,
    [switch]$NoEditor
)
$CargoArgs = @($args)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
# The cargo to run: tests put a stand-in here.
$cargo = if ($env:ISOLINE_INSTALL_CARGO) { $env:ISOLINE_INSTALL_CARGO } else { 'cargo' }

if ($Root) { $env:CARGO_INSTALL_ROOT = $Root }
if ($env:CARGO_INSTALL_ROOT) { $installRoot = $env:CARGO_INSTALL_ROOT }
elseif ($env:CARGO_HOME) { $installRoot = $env:CARGO_HOME }
else { $installRoot = Join-Path $HOME '.cargo' }
$bin = Join-Path $installRoot 'bin'

$suffix = if ($env:OS -eq 'Windows_NT') { '.exe' } else { '' }
$crates = @('isoline-cli')
if (-not $NoEditor) { $crates += 'isoline-editor' }
# The binaries this run replaces.
$names = @("isoline$suffix")
if (-not $NoEditor) { $names += "isoline-editor$suffix" }

# Leftovers from an earlier update that nothing runs any more.
if (Test-Path -LiteralPath $bin) {
    foreach ($n in @("isoline$suffix", "isoline-editor$suffix")) {
        Get-ChildItem -LiteralPath $bin -Filter "$n.old-*" -File -ErrorAction SilentlyContinue |
            ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
    }
}

# Move the installed binaries aside: renaming works even while they run.
$ts = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$moved = @()
foreach ($n in $names) {
    $from = Join-Path $bin $n
    if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { continue }
    $to = "$from.old-$ts"
    $i = 1
    while (Test-Path -LiteralPath $to) { $to = "$from.old-$ts-$i"; $i++ }
    try {
        Move-Item -LiteralPath $from -Destination $to
    } catch {
        Write-Host "error: could not move $from aside: $_"
        foreach ($m in $moved) { Move-Item -LiteralPath $m[1] -Destination $m[0] }
        exit 1
    }
    Write-Host "  moved aside  $to"
    $moved += , @($from, $to)
}

function Restore-Moved {
    foreach ($m in $moved) {
        if (-not (Test-Path -LiteralPath $m[0])) { Move-Item -LiteralPath $m[1] -Destination $m[0] }
    }
}

foreach ($c in $crates) {
    $path = Join-Path (Join-Path $repo 'crates') $c
    & $cargo install --path $path @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Restore-Moved
        Write-Host "error: cargo install --path $path failed (exit code $code); the old binaries are back in place"
        exit 1
    }
}
# The copies nothing runs any more go now; the rest when isoline next starts.
$inUse = @()
foreach ($m in $moved) {
    if (-not (Test-Path -LiteralPath $m[1])) { continue }
    try { Remove-Item -LiteralPath $m[1] -Force } catch { $inUse += $m[1] }
}
Write-Host "    installed  $bin"
foreach ($u in $inUse) {
    Write-Host "       in use  $u (deleted the next time isoline starts after it exits)"
}
if ($inUse.Count -gt 0) {
    Write-Host "         next  reconnect MCP clients (Claude Code: /mcp, then reconnect isoline),"
    Write-Host "               restart the language server and reopen the editor to use the new version"
}
exit 0
