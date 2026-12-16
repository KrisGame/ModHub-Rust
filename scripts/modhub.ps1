#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('doctor', 'status', 'context', 'verify', 'bootstrap', 'check', 'agents', 'skills', 'agent-check',
        'dev', 'test', 'test-rust', 'test-ui', 'lint', 'format', 'build', 'audit', 'e2e', 'benchmark',
        'quality', 'quality-quick', 'quality-feature', 'quality-critical', 'secrets-check', 'ci-check',
        'infra-lint', 'infra-format')]
    [string]$Command,
    [switch]$Brief
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repoRoot = Split-Path -Parent $PSScriptRoot

if ($Brief) {
    $checks = @('verify', 'check', 'agent-check', 'test', 'test-rust', 'test-ui', 'lint', 'format',
        'build', 'audit', 'e2e', 'benchmark', 'quality', 'quality-quick', 'quality-feature',
        'quality-critical', 'secrets-check', 'ci-check', 'infra-lint', 'infra-format')
    if ($Command -notin $checks) { throw "Brief mode is only available for finite checks." }

    $logDirectory = Join-Path $repoRoot '.modhub/check-logs'
    $null = New-Item -ItemType Directory -Force -Path $logDirectory
    $runId = [IO.Path]::GetRandomFileName()
    $logPath = Join-Path $logDirectory "$Command-$runId.log"
    $pwshName = if ($IsWindows) { 'pwsh.exe' } else { 'pwsh' }
    $pwsh = Join-Path $PSHOME $pwshName
    Write-Host "RUN $Command | $logPath"
    & $pwsh -NoProfile -NonInteractive -File $PSCommandPath -Command $Command *> $logPath
    $code = $LASTEXITCODE

    $summaryPattern = '^\s*(VERIFIED (?:\d+ shared Skills|Gitleaks|completed checks|product compilation)|DEFERRED\b|BLOCKED\b|FAILED\b|warning:|\(!\)|test result:|Test Files\s|Tests\s|Finished .*\brelease\b|No known vulnerabilities found)'
    $summary = @(Select-String -LiteralPath $logPath -Pattern $summaryPattern |
        ForEach-Object { $_.Line.Trim() } | Select-Object -Unique -First 32)
    if ($code -notin @(0, 2, 3)) {
        $diagnosticPattern = '^\s*(?:error(?:\[[^\]]+\])?:|FAILED\b|BLOCKED\b|thread .+ panicked at|.*\bFAILED\s*$|FAIL\s+)'
        $diagnostics = @(Select-String -LiteralPath $logPath -Pattern $diagnosticPattern -Context 1, 2 |
            Select-Object -First 4)
        if ($diagnostics.Count -gt 0) {
            $summary += @($diagnostics | ForEach-Object {
                $_.Context.PreContext
                $_.Line
                $_.Context.PostContext
            })
        } else {
            $summary += @(Get-Content -LiteralPath $logPath -Tail 10)
        }
    }
    $summary | ForEach-Object { $_.Trim() } | Select-Object -Unique | ForEach-Object {
        if ($_.Length -gt 300) { Write-Host "$($_.Substring(0, 300))…" } else { Write-Host $_ }
    }
    Write-Host "EXIT $code | $logPath"
    exit $code
}

$pnpmName = if ($IsWindows) { 'pnpm.cmd' } else { 'pnpm' }
$requiredFiles = @(
    'MODHUB_SPEC.md', 'AGENTS.md', 'README.md', 'CONTRIBUTING.md', 'SECURITY.md',
    'CHANGELOG.md', '.editorconfig', '.gitignore', '.gitattributes', 'justfile',
    'pnpm-workspace.yaml', 'playwright.config.ts', 'scripts/modhub.ps1',
    'docs/SPEC_INDEX.md', 'docs/PROJECT_STATE.md', 'docs/ROADMAP.md', 'docs/TASKS.md',
    'docs/ARCHITECTURE.md', 'docs/DEVELOPMENT_RULES.md', 'docs/DEVELOPMENT.md',
    'docs/RESOURCE_PROFILE.md', 'docs/SETUP_REPORT.md', 'docs/adr/README.md',
    'docs/adr/0001-technology-stack.md', 'docs/adr/0002-greenfield.md',
    'docs/adr/0003-modular-monolith.md', 'docs/adr/0004-local-storage.md',
    'docs/QUALITY_GATES.md', 'docs/TESTING.md', 'docs/UI_TESTING.md', 'docs/SECURITY_ENGINEERING.md',
    'docs/PERFORMANCE.md', 'docs/CI.md', '.github/workflows/infrastructure.yml', '.github/dependabot.yml',
    'scripts/quality_check.py', 'scripts/install-quality-tools.ps1', 'scripts/quality-tools.json',
    'scripts/quality-requirements.txt', 'scripts/gitleaks.toml'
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
        Invoke-CheckedCommand $pnpmName @('install', '--frozen-lockfile', '--strict-peer-dependencies')
    }
    if ($hasRust) {
        Invoke-CheckedCommand 'cargo' @('fetch', '--locked')
    }
    return 0
}

function Invoke-CheckedCommand {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') exited with code $LASTEXITCODE."
    }
}

function Get-ProjectPython {
    $python = Get-Command python, python3 -CommandType Application -ErrorAction SilentlyContinue |
        Where-Object { !$IsWindows -or $_.Source -notmatch '[\\/]Microsoft[\\/]WindowsApps[\\/]' } |
        Select-Object -First 1
    if (!$python) { throw 'BLOCKED Python 3.11+ is required for infrastructure checks.' }
    & $python.Source -B -c 'import sys; sys.exit(sys.version_info < (3, 11))'
    if ($LASTEXITCODE -ne 0) { throw 'BLOCKED Python 3.11+ is required for infrastructure checks.' }
    return $python.Source
}

function Invoke-ProjectPython {
    param([string]$Script, [string]$Argument)
    & (Get-ProjectPython) -B (Join-Path $PSScriptRoot $Script) $Argument | Out-Host
    return $LASTEXITCODE
}

function Invoke-QualityLint {
    Invoke-Verification
    $scripts = @(git -c core.quotePath=false ls-files --deduplicate --cached --others --exclude-standard -- '*.ps1' '*.psd1')
    if ($LASTEXITCODE -ne 0) { throw 'Git could not enumerate PowerShell files.' }
    foreach ($path in $scripts) {
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { continue }
        $tokens = $null
        $parseErrors = $null
        $null = [Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $repoRoot $path), [ref]$tokens, [ref]$parseErrors
        )
        if ($parseErrors.Count) { throw "Invalid PowerShell: ${path}:$($parseErrors[0].Extent.StartLineNumber)" }
    }
    Write-Host 'VERIFIED PowerShell repository syntax'
    if ((Invoke-ProjectPython 'agent_check.py' 'agent-check') -ne 0) { return 1 }
    if ((Invoke-ProjectPython 'quality_check.py' 'static') -ne 0) { return 1 }
    if (!(Get-Command actionlint -CommandType Application -ErrorAction SilentlyContinue)) {
        Write-Host 'BLOCKED actionlint unavailable. See docs/DEVELOPMENT.md.'
        return 1
    }
    $diagnosticFormat = '{{range .}}{{.Filepath}}:{{.Line}}:{{.Column}} [{{.Kind}}]{{println}}{{end}}'
    $diagnostics = @(actionlint -no-color -format $diagnosticFormat 2>$null)
    if ($LASTEXITCODE -ne 0) {
        $diagnostics | Out-Host
        throw 'actionlint rejected the active workflow or could not run.'
    }
    $templateDir = 'docs/ci-templates'
    $templates = @(
        if (Test-Path -LiteralPath $templateDir -PathType Container) {
            Get-ChildItem -LiteralPath $templateDir -File -Filter '*.yml' |
                ForEach-Object { $_.FullName }
        }
    )
    if ($templates.Count -gt 0) {
        $diagnostics = @(actionlint -no-color -format $diagnosticFormat @templates 2>$null)
        if ($LASTEXITCODE -ne 0) {
            $diagnostics | Out-Host
            throw 'actionlint rejected a workflow template or could not run.'
        }
    }
    Write-Host "VERIFIED active workflows and $($templates.Count) inactive templates (actionlint)"
    return 0
}

function Invoke-QualityChecks {
    param([string[]]$Checks)
    $ran = $false
    $deferred = $false
    $failed = $false
    foreach ($check in $Checks) {
        & $PSCommandPath -Command $check | Out-Host
        switch ($LASTEXITCODE) {
            0 { $ran = $true }
            2 { $deferred = $true }
            3 { $ran = $true; $deferred = $true }
            default { $failed = $true }
        }
    }
    if ($failed) { return 1 }
    if (!$deferred) { return 0 }
    if (!$ran) { return 2 }
    Write-Host 'VERIFIED completed checks. DEFERRED pending checks.'
    return 3
}

$exitCode = 0
Push-Location -LiteralPath $repoRoot
try {
    Import-LocalProfile
    $qualityBin = Join-Path $repoRoot '.modhub/quality/bin'
    if ((Test-Path -LiteralPath $qualityBin -PathType Container) -and
        $qualityBin -notin ($env:Path -split [IO.Path]::PathSeparator)) {
        $env:Path = $qualityBin + [IO.Path]::PathSeparator + $env:Path
    }
    $hasRust = Test-Path -LiteralPath 'Cargo.toml' -PathType Leaf
    $hasFrontend = Test-Path -LiteralPath 'apps/desktop/package.json' -PathType Leaf
    switch ($Command) {
        'doctor' { $exitCode = Show-Doctor }
        { $_ -in @('status', 'context') } {
            $state = Get-Content -LiteralPath 'docs/PROJECT_STATE.md' -Raw
            $headings = if ($Command -eq 'status') { @('Current stage', 'Current task', 'Blockers') } else { @('Current task', 'Blockers') }
            foreach ($heading in $headings) {
                Write-Host "$heading | $(Get-StateSection -Text $state -Heading $heading)"
            }
            if ($Command -eq 'status') {
                git --no-optional-locks status --short --branch --untracked-files=normal 2>$null | Out-Host
                if ($LASTEXITCODE -ne 0) { throw 'Git could not read this repository. Check ownership or use a scoped trust setting for this directory.' }
            } else {
                Write-Host "Next | $(Get-StateSection -Text $state -Heading 'Next recommended task')"
                Write-Host 'Read | AGENTS.md, docs/PROJECT_STATE.md, docs/TASKS.md, docs/SPEC_INDEX.md'
            }
        }
        'verify' { Invoke-Verification }
        { $_ -in @('agents', 'skills', 'agent-check') } {
            $exitCode = Invoke-ProjectPython 'agent_check.py' $Command
        }
        'bootstrap' { $exitCode = Invoke-Bootstrap }
        'check' {
            Invoke-Verification
            if ($hasRust) { Invoke-CheckedCommand 'cargo' @('check', '--workspace', '--locked') }
            if ($hasFrontend) { Invoke-CheckedCommand $pnpmName @('run', 'typecheck') }
            if ($hasRust -or $hasFrontend) { Write-Host 'VERIFIED product compilation and typecheck for present manifests.' }
        }
        'infra-lint' { $exitCode = Invoke-QualityLint }
        'infra-format' {
            $null = @(git diff --check HEAD -- 2>&1)
            if ($LASTEXITCODE -ne 0) { throw 'Git whitespace validation failed in the working tree.' }
            $null = @(git diff --cached --check -- 2>&1)
            if ($LASTEXITCODE -ne 0) { throw 'Git whitespace validation failed in the index.' }
            $exitCode = Invoke-ProjectPython 'quality_check.py' 'format'
        }
        'lint' {
            $exitCode = Invoke-QualityChecks @('infra-lint')
            if ($hasRust) {
                Invoke-CheckedCommand 'cargo' @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings')
            }
            if ($hasFrontend) { Invoke-CheckedCommand $pnpmName @('run', 'lint') }
        }
        'format' {
            $exitCode = Invoke-QualityChecks @('infra-format')
            if ($hasRust) { Invoke-CheckedCommand 'cargo' @('fmt', '--all', '--', '--check') }
            if ($hasFrontend) { Invoke-CheckedCommand $pnpmName @('run', 'format:check') }
        }
        'test-rust' {
            if ($hasRust) {
                Invoke-CheckedCommand 'cargo' @('test', '--workspace', '--locked')
            } else {
                Write-Host 'DEFERRED test-rust: Cargo workspace is absent.'
                $exitCode = 2
            }
        }
        'test-ui' {
            if ($hasFrontend) {
                Invoke-CheckedCommand $pnpmName @('run', 'test')
            } else {
                Write-Host 'DEFERRED test-ui: desktop package is absent.'
                $exitCode = 2
            }
        }
        { $_ -in @('dev', 'build') } {
            if ($hasRust -and $hasFrontend) {
                $script = if ($Command -eq 'dev') { 'dev' } else { 'build:desktop' }
                Invoke-CheckedCommand $pnpmName @('run', $script)
            } else {
                Write-Host "DEFERRED ${Command}: desktop manifests are absent."
                $exitCode = 2
            }
        }
        'secrets-check' { $exitCode = Invoke-ProjectPython 'quality_check.py' 'secrets' }
        'test' { $exitCode = Invoke-QualityChecks @('verify', 'agent-check', 'test-rust', 'test-ui') }
        'audit' {
            $exitCode = Invoke-QualityChecks @('secrets-check')
            if ($hasRust) { Invoke-CheckedCommand 'cargo' @('audit', '--file', 'Cargo.lock') }
            if ($hasFrontend) { Invoke-CheckedCommand $pnpmName @('audit', '--audit-level', 'high') }
            Write-Host 'DEFERRED cargo deny: dependency license and source policy is pending.'
            if ($exitCode -eq 0) { $exitCode = 3 }
        }
        { $_ -in @('quality', 'quality-quick') } {
            $exitCode = Invoke-QualityChecks @('lint', 'format')
        }
        'quality-feature' {
            $exitCode = Invoke-QualityChecks @('quality-quick', 'check', 'test-rust', 'test-ui', 'build', 'e2e')
        }
        'quality-critical' {
            $exitCode = Invoke-QualityChecks @('quality-feature', 'audit', 'benchmark')
        }
        'ci-check' { $exitCode = Invoke-QualityChecks @('infra-lint', 'infra-format', 'secrets-check') }
        default {
            Write-Host "DEFERRED $Command. Activate the product recipe at its documented stage."
            $exitCode = 2
        }
    }
} catch {
    $message = $_.Exception.Message
    if ($message.StartsWith('BLOCKED ')) {
        [Console]::Error.WriteLine($message)
    } else {
        [Console]::Error.WriteLine("FAILED $Command | $message")
    }
    $exitCode = 1
} finally {
    Pop-Location
}
exit $exitCode
