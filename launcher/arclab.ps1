<#
.SYNOPSIS
    The ArcLab launcher.

.DESCRIPTION
    'inspect' reads the title's executable (headers, sections, the system modules and
    functions it imports). 'run' loads the title and runs it under ArcLab's control, then
    reports its first calls and how the run ended (milestone 1). Later milestones add one
    profile for the Intel Arc B580.

.PARAMETER Command
    'inspect' or 'run'.

.PARAMETER Game
    The title's executable (game_scarlett_master.exe). Defaults to the ARCLAB_GAME
    environment variable.

.PARAMETER Functions
    With 'inspect': also list every imported function.

.PARAMETER Seconds
    With 'run': how long the title may run (default 20).

.PARAMETER Build
    Build ArcLab (release) first, also when it is already built.

.EXAMPLE
    .\launcher\arclab.ps1 inspect -Game 'D:\Games\Title\game_scarlett_master.exe'

.EXAMPLE
    .\launcher\arclab.ps1 run -Game 'D:\Games\Title\game_scarlett_master.exe' -Seconds 30
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)][ValidateSet('inspect', 'run')][string]$Command = 'inspect',
    [string]$Game = $env:ARCLAB_GAME,
    [switch]$Functions,
    [ValidateRange(1, 86400)][int]$Seconds = 20,
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\arclab.exe'

if ($Build -or -not (Test-Path -LiteralPath $exe)) {
    Write-Host 'Building ArcLab (release)...'
    Push-Location -LiteralPath $root
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}

if (-not $Game) {
    throw 'No title given: pass -Game <path to game_scarlett_master.exe> or set ARCLAB_GAME.'
}
if (-not (Test-Path -LiteralPath $Game -PathType Leaf)) {
    throw "The title's executable was not found: $Game"
}

$arguments = @($Command, (Resolve-Path -LiteralPath $Game).ProviderPath)
if ($Command -eq 'inspect' -and $Functions) { $arguments += '--functions' }
if ($Command -eq 'run') { $arguments += @('--seconds', $Seconds) }
& $exe @arguments
exit $LASTEXITCODE
