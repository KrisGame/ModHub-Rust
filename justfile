set shell := ["pwsh", "-NoProfile", "-NonInteractive", "-Command"]
set windows-shell := ["pwsh", "-NoProfile", "-NonInteractive", "-Command"]

default: status

doctor: (_run "doctor")
status: (_run "status")
context: (_run "context")
verify: (_run "verify")
bootstrap: (_run "bootstrap")
check: (_run "check")
agents: (_run "agents")
skills: (_run "skills")
agent-check: (_run "agent-check")

dev: (_run "dev")
test: (_run "test")
test-rust: (_run "test-rust")
test-ui: (_run "test-ui")
lint: (_run "lint")
format: (_run "format")
build: (_run "build")
audit: (_run "audit")
e2e: (_run "e2e")
benchmark: (_run "benchmark")
quality: (_run "quality")
quality-quick: (_run "quality-quick")
quality-feature: (_run "quality-feature")
quality-critical: (_run "quality-critical")
secrets-check: (_run "secrets-check")
ci-check: (_run "ci-check")

_run command:
    pwsh -NoProfile -NonInteractive -File './scripts/modhub.ps1' -Command '{{command}}'; exit $LASTEXITCODE
