#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('gitleaks', 'actionlint', 'cargo-nextest', 'cargo-audit', 'cargo-deny')]
    [string[]]$Tool = @('gitleaks', 'actionlint')
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'The pinned tool archives are for Windows x64.'
}

$root = Join-Path (Split-Path -Parent $PSScriptRoot) '.modhub/quality'
$bin = Join-Path $root 'bin'
$tools = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'quality-tools.json') -Raw | ConvertFrom-Json -AsHashtable
$null = New-Item -ItemType Directory -Path $bin -Force

foreach ($name in $Tool) {
    $source = $tools[$name]
    $archive = Join-Path $root ([IO.Path]::GetFileName($source.url))
    Invoke-WebRequest -Uri $source.url -OutFile $archive -TimeoutSec 120
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ine $source.sha256) {
        throw "$name archive SHA-256 mismatch."
    }

    $extract = Join-Path $root ([guid]::NewGuid().ToString())
    $null = New-Item -ItemType Directory -Path $extract
    if ($archive.EndsWith('.zip')) {
        Expand-Archive -LiteralPath $archive -DestinationPath $extract
    } else {
        tar -xzf $archive -C $extract
        if ($LASTEXITCODE -ne 0) { throw "$name extraction failed." }
    }

    $matches = @(Get-ChildItem -LiteralPath $extract -Recurse -File -Filter "$name.exe")
    if ($matches.Count -ne 1) { throw "Expected one $name executable in its archive." }
    $exe = Join-Path $bin "$name.exe"
    Copy-Item -LiteralPath $matches[0].FullName -Destination $exe -Force
    & $exe --version
    if ($LASTEXITCODE -ne 0) { throw "$name version check failed." }
    Write-Host "VERIFIED $name official archive SHA-256 $($source.sha256)"

    # Clean up only the explicit archive and the newly created extraction directory.
    $resolvedExtract = (Resolve-Path -LiteralPath $extract).Path
    if ((Split-Path -Parent $resolvedExtract) -cne (Resolve-Path -LiteralPath $root).Path) {
        throw 'Extraction directory escaped the tool directory.'
    }
    Remove-Item -LiteralPath $resolvedExtract -Recurse -Force
    Remove-Item -LiteralPath $archive
}
