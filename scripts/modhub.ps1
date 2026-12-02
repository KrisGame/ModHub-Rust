#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('doctor', 'status', 'context', 'verify', 'bootstrap', 'check', 'agents', 'skills', 'agent-check',
        'dev', 'test', 'lint', 'format', 'build', 'audit', 'e2e', 'benchmark')]
    [string]$Command
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repoRoot = Split-Path -Parent $PSScriptRoot
$pnpmName = if ($IsWindows) { 'pnpm.cmd' } else { 'pnpm' }
$requiredFiles = @(
    'MODHUB_SPEC.md', 'AGENTS.md', 'README.md', 'CONTRIBUTING.md', 'SECURITY.md',
    'CHANGELOG.md', '.editorconfig', '.gitignore', '.gitattributes', 'justfile',
    'pnpm-workspace.yaml', 'playwright.config.ts', 'scripts/modhub.ps1',
    'docs/SPEC_INDEX.md', 'docs/PROJECT_STATE.md', 'docs/ROADMAP.md', 'docs/TASKS.md',
    'docs/ARCHITECTURE.md', 'docs/DEVELOPMENT_RULES.md', 'docs/DEVELOPMENT.md',
    'docs/RESOURCE_PROFILE.md', 'docs/SETUP_REPORT.md', 'docs/adr/README.md',
    'docs/adr/0001-technology-stack.md', 'docs/adr/0002-greenfield.md',
    'docs/adr/0003-modular-monolith.md', 'docs/adr/0004-local-storage.md'
)

function Import-LocalProfile {
    $profilePath = Join-Path $repoRoot '.modhub/profile.psd1'
    if (!(Test-Path -LiteralPath $profilePath -PathType Leaf)) { return }
    $profileData = Import-PowerShellDataFile -LiteralPath $profilePath
    $bindings = [ordered]@{
        RustupHome = 'RUSTUP_HOME'
        CargoHome = 'CARGO_HOME'
        PnpmStoreDir = 'pnpm_config_store_dir'
        PlaywrightBrowsersPath = 'PLAYWRIGHT_BROWSERS_PATH'
        CargoBuildJobs = 'CARGO_BUILD_JOBS'
        RustTestThreads = 'RUST_TEST_THREADS'
        PlaywrightWorkers = 'MODHUB_PLAYWRIGHT_WORKERS'
    }
    foreach ($key in $bindings.Keys) {
        if (!$profileData.ContainsKey($key)) { continue }
        $profileValue = $profileData[$key]
        if ($key -in @('CargoBuildJobs', 'RustTestThreads', 'PlaywrightWorkers')) {
            if ($profileValue -isnot [int] -or $profileValue -lt 1) {
                throw "Local profile requires a positive integer for $key."
            }
        } elseif ($profileValue -isnot [string] -or ![IO.Path]::IsPathFullyQualified($profileValue)) {
            throw "Local profile requires an absolute path for $key."
        }
        $envName = $bindings[$key]
        if ($null -eq [Environment]::GetEnvironmentVariable($envName, 'Process')) {
            [Environment]::SetEnvironmentVariable($envName, [string]$profileValue, 'Process')
        }
    }
    if ($profileData.ContainsKey('ToolsBin') -and
        ($profileData.ToolsBin -isnot [string] -or ![IO.Path]::IsPathFullyQualified($profileData.ToolsBin))) {
        throw 'Local profile requires an absolute path for ToolsBin.'
    }
    $pathEntries = @($env:Path -split [IO.Path]::PathSeparator)
    if ($env:CARGO_HOME) {
        $cargoBin = Join-Path $env:CARGO_HOME 'bin'
        if ((Test-Path -LiteralPath $cargoBin -PathType Container) -and $cargoBin -notin $pathEntries) {
            $pathEntries += $cargoBin
        }
    }
    if ($profileData.ToolsBin -and (Test-Path -LiteralPath $profileData.ToolsBin -PathType Container) -and
        $profileData.ToolsBin -notin $pathEntries) {
        $pathEntries += $profileData.ToolsBin
    }
    $env:Path = $pathEntries -join [IO.Path]::PathSeparator
}

function Get-MissingFiles {
    $requiredFiles | Where-Object { !(Test-Path -LiteralPath $_ -PathType Leaf) }
}

function Get-StateSection {
    param([string]$Text, [string]$Heading)
    $pattern = '(?ms)^## ' + [regex]::Escape($Heading) + '\r?\n(.*?)(?=^## |\z)'
    $section = [regex]::Match($Text, $pattern)
    if (!$section.Success -or !$section.Groups[1].Value.Trim()) { throw "State section is missing: $Heading" }
    $section.Groups[1].Value.Trim()
}

function Show-Doctor {
    Write-Host "Workspace: $repoRoot"
    Write-Host "PowerShell: $($PSVersionTable.PSVersion)"
    $failed = $false
    foreach ($name in @('git', 'node', $pnpmName, 'rustup', 'rustc', 'cargo', 'just', 'rg')) {
        $exe = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (!$exe) {
            if ($name -in @('just', 'rg')) { Write-Host "OPTIONAL $name unavailable"; continue }
            Write-Host "BLOCKED $name unavailable"
            $failed = $true
            continue
        }
        $version = @(& $exe.Source --version 2>$null)
        if ($LASTEXITCODE -ne 0 -or $version.Count -eq 0) {
            Write-Host "FAIL $name version check"
            $failed = $true
        } else {
            Write-Host "VERIFIED $name | $($version[0])"
        }
    }
    $volumes = @([IO.Path]::GetPathRoot($repoRoot), [IO.Path]::GetPathRoot([Environment]::SystemDirectory)) |
        Where-Object { $_ } | Select-Object -Unique
    foreach ($volume in $volumes) {
        $drive = [IO.DriveInfo]::new($volume)
        if ($drive.IsReady) { Write-Host ("Free {0} {1:N2} GiB" -f $drive.Name, ($drive.AvailableFreeSpace / 1GB)) }
    }
    $missing = @(Get-MissingFiles)
    if ($missing.Count) {
        Write-Host "FAIL missing files: $($missing -join ', ')"
        return 1
    }
    Write-Host "VERIFIED $($requiredFiles.Count) required files"
    if ($failed) { return 1 }
    return 0
}

function Invoke-Verification {
    $missing = @(Get-MissingFiles)
    if ($missing.Count) { throw "Required files missing: $($missing -join ', ')" }
    $tokens = $null
    $parseErrors = $null
    $null = [Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count) { throw 'PowerShell syntax validation failed.' }

    $specPath = Join-Path $repoRoot 'MODHUB_SPEC.md'
    $report = Get-Content -LiteralPath 'docs/SETUP_REPORT.md' -Raw
    $originalHash = [regex]::Match($report, '(?m)^- SHA-256 исходный: ([0-9A-F]{64})\r?$').Groups[1].Value
    $currentHash = (Get-FileHash -LiteralPath $specPath -Algorithm SHA256).Hash
    if ($currentHash -cne $originalHash) { throw 'MODHUB_SPEC.md SHA-256 differs from the original in SETUP_REPORT.md.' }
    $headings = [IO.File]::ReadAllLines($specPath)
    $index = Get-Content -LiteralPath 'docs/SPEC_INDEX.md' -Raw
    $refs = [regex]::Matches($index, '\[([^\]\r\n]+)\]\(\.\./MODHUB_SPEC\.md\?plain=1#L(\d+)\)')
    if ($refs.Count -eq 0) { throw 'No source heading references found in SPEC_INDEX.md.' }
    foreach ($ref in $refs) {
        $line = [int]$ref.Groups[2].Value
        if ($line -lt 1 -or $line -gt $headings.Length -or
            ($headings[$line - 1] -replace '^#{2,3} ', '') -cne $ref.Groups[1].Value) {
            throw "SPEC_INDEX.md heading mismatch at source line $line."
        }
    }

    $state = Get-Content -LiteralPath 'docs/PROJECT_STATE.md' -Raw
    foreach ($heading in @('Current stage', 'Current task', 'Completed', 'In progress',
        'Next recommended task', 'Architecture decisions', 'Validation results',
        'Known issues', 'Blockers', 'Relevant files', 'Session handoff')) {
        $null = Get-StateSection -Text $state -Heading $heading
    }
    $task = Get-StateSection -Text $state -Heading 'Current task'
    $taskId = [regex]::Match($task, '\bMH-[A-Z0-9]+(?:-\d+)?\b').Value
    $taskRows = Get-Content -LiteralPath 'docs/TASKS.md' -Raw
    if (!$taskId -or $taskRows -notmatch ('(?m)^\| ' + [regex]::Escape($taskId) + ' \|')) {
        throw 'Current task is missing from TASKS.md.'
    }

    $editor = Get-Content -LiteralPath '.editorconfig' -Raw
    if ($editor -notmatch '(?m)^root = true\r?$' -or
        $editor -notmatch '(?m)^\[MODHUB_SPEC\.md\]\r?\nend_of_line = unset\r?$') {
        throw 'EditorConfig is missing its root or specification rules.'
    }
    $attributes = @(git check-attr text eol -- MODHUB_SPEC.md 2>$null)
    if ($LASTEXITCODE -ne 0) { throw 'Git could not read this repository. Check ownership or use a scoped trust setting for this directory.' }
    if ($attributes -notcontains 'MODHUB_SPEC.md: text: unset' -or
        $attributes -notcontains 'MODHUB_SPEC.md: eol: unspecified') {
        throw 'Git attributes must preserve the technical specification bytes.'
    }
    $rawBlob = git hash-object --no-filters -- MODHUB_SPEC.md 2>$null
    if ($LASTEXITCODE -ne 0) { throw 'Could not hash the original technical specification.' }
    $filteredBlob = git hash-object --path=MODHUB_SPEC.md -- MODHUB_SPEC.md 2>$null
    if ($LASTEXITCODE -ne 0 -or $filteredBlob -cne $rawBlob) {
        throw 'Git would store modified bytes for MODHUB_SPEC.md.'
    }
    foreach ($path in @('node_modules/example', 'target/example', '.env', '.modhub/profile.psd1', 'game-profiles/example')) {
        git check-ignore -q --no-index -- $path 2>$null
        if ($LASTEXITCODE -ne 0) { throw "Git ignore validation failed for $path." }
    }
    foreach ($path in @('Cargo.lock', 'pnpm-lock.yaml', 'migrations/001_init.sql', '.env.example')) {
        git check-ignore -q --no-index -- $path 2>$null
        if ($LASTEXITCODE -ne 1) { throw "Git ignore must allow tracking $path." }
    }
    $packages = @(& $pnpmName config get packages 2>$null)
    if ($LASTEXITCODE -ne 0 -or ($packages -join ' ') -notmatch 'apps/desktop') {
        throw 'pnpm did not read the desktop workspace declaration.'
    }
    if ($env:pnpm_config_store_dir) {
        $store = @(& $pnpmName store path 2>$null)
        if ($LASTEXITCODE -ne 0 -or $store.Count -ne 1) { throw 'Could not resolve the pnpm store.' }
        $relativeStore = [IO.Path]::GetRelativePath($env:pnpm_config_store_dir, $store[0])
        if ([IO.Path]::IsPathRooted($relativeStore) -or $relativeStore -match '^\.\.(?:[\\/]|$)') {
            throw 'The effective pnpm store is outside the configured local store.'
        }
    }
    $playwrightCheck = 'import("./playwright.config.ts").then(({default:c})=>{const n=process.env.MODHUB_PLAYWRIGHT_WORKERS;if(c.workers!==(n===undefined?undefined:Number(n)))process.exitCode=1;})'
    node -e $playwrightCheck 2>$null
    if ($LASTEXITCODE -ne 0) { throw 'Playwright config failed the configuration load check.' }
    Write-Host "VERIFIED $($requiredFiles.Count) files, $($refs.Count) specification references, PowerShell and development configurations."
    Write-Host "VERIFIED MODHUB_SPEC.md SHA-256 $currentHash"
}

function Invoke-Bootstrap {
    if (!$hasRust -and !$hasFrontend) {
        Write-Host 'DEFERRED bootstrap: product manifests Cargo.toml and apps/desktop/package.json are absent.'
        return 2
    }
    if ($hasFrontend) {
        $lockMode = if (Test-Path -LiteralPath 'pnpm-lock.yaml' -PathType Leaf) { '--frozen-lockfile' } else { '--no-frozen-lockfile' }
        & $pnpmName install $lockMode | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'pnpm install failed.' }
    }
    if ($hasRust) {
        $fetchArgs = @('fetch')
        if (Test-Path -LiteralPath 'Cargo.lock' -PathType Leaf) { $fetchArgs += '--locked' }
        & cargo @fetchArgs | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'cargo fetch failed.' }
    }
    return 0
}

$exitCode = 0
Push-Location -LiteralPath $repoRoot
try {
    Import-LocalProfile
    $hasRust = Test-Path -LiteralPath 'Cargo.toml' -PathType Leaf
    $hasFrontend = Test-Path -LiteralPath 'apps/desktop/package.json' -PathType Leaf
    switch ($Command) {
        'doctor' { $exitCode = Show-Doctor }
        { $_ -in @('status', 'context') } {
            $state = Get-Content -LiteralPath 'docs/PROJECT_STATE.md' -Raw
            foreach ($heading in @('Current stage', 'Current task', 'Blockers')) {
                Write-Host "$heading | $(Get-StateSection -Text $state -Heading $heading)"
            }
            if ($Command -eq 'status') {
                git --no-optional-locks status --short --branch --untracked-files=normal 2>$null | Out-Host
                if ($LASTEXITCODE -ne 0) { throw 'Git could not read this repository. Check ownership or use a scoped trust setting for this directory.' }
            } else {
                Write-Host "Next | $(Get-StateSection -Text $state -Heading 'Next recommended task')"
                Write-Host 'Read | AGENTS.md -> docs/PROJECT_STATE.md -> docs/TASKS.md -> docs/SPEC_INDEX.md'
                Write-Host 'Architecture | docs/ARCHITECTURE.md, docs/adr/README.md'
                Write-Host 'Agent workflows | docs/CONTEXT_STRATEGY.md, docs/SKILLS_INDEX.md'
                Write-Host 'Validation | docs/SETUP_REPORT.md'
            }
        }
        'verify' { Invoke-Verification }
        { $_ -in @('agents', 'skills', 'agent-check') } {
            $python = Get-Command python, python3 -CommandType Application -ErrorAction SilentlyContinue |
                Where-Object { !$IsWindows -or $_.Source -notmatch '[\\/]Microsoft[\\/]WindowsApps[\\/]' } |
                Select-Object -First 1
            if (!$python) { throw 'Python 3.11+ is required for the local agent checks.' }
            & $python.Source -B -c 'import sys; sys.exit(sys.version_info < (3, 11))'
            if ($LASTEXITCODE -ne 0) { throw 'Python 3.11+ is required for the local agent checks.' }
            & $python.Source -B (Join-Path $repoRoot 'scripts/agent_check.py') $Command | Out-Host
            $exitCode = $LASTEXITCODE
        }
        'bootstrap' { $exitCode = Invoke-Bootstrap }
        'check' {
            Invoke-Verification
            if ($hasRust -or $hasFrontend) {
                Write-Host 'DEFERRED product checks: connect the implemented product checks in the owning stage.'
                $exitCode = 2
            } else {
                Write-Host 'VERIFIED infrastructure only. Product manifests are absent.'
            }
        }
        default {
            Write-Host "DEFERRED $Command. Product recipe is pending the corresponding implementation stage."
            $exitCode = 2
        }
    }
} catch {
    [Console]::Error.WriteLine("FAIL $Command | $($_.Exception.Message)")
    $exitCode = 1
} finally {
    Pop-Location
}
exit $exitCode
