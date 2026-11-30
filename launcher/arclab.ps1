<#
.SYNOPSIS
    The ArcLab launcher.

.DESCRIPTION
    Milestone 0: inspects the title's executable (headers, sections, the system modules and
    functions it imports). Later milestones add running the title, with one profile for the
    Intel Arc B580.

.PARAMETER Command
    What to do. 'inspect': read the title's executable and print what a loader needs.

.PARAMETER Game
    The title's executable (game_scarlett_master.exe). Defaults to the ARCLAB_GAME
    environment variable.

.PARAMETER Functions
    With 'inspect': also list every imported function.

.PARAMETER Build
    Build ArcLab (release) first, also when it is already built.

.EXAMPLE
    .\launcher\arclab.ps1 inspect -Game 'D:\Games\Title\game_scarlett_master.exe'
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)][ValidateSet('inspect')][string]$Command = 'inspect',
    [string]$Game = $env:ARCLAB_GAME,
    [switch]$Functions,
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
if ($Functions) { $arguments += '--functions' }
& $exe @arguments
exit $LASTEXITCODE
