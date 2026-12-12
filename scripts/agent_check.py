"""Offline validation for ModHub's project-scoped Codex files."""

import json
import re
import sys
import tomllib
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit


ROOT = Path(__file__).resolve().parents[1]
SKILL_NAMES = set("""
    architect context-manager context-optimizer task-planner rust-engineer tauri-engineer
    react-engineer ui-ux-designer visual-auditor minecraft-engineer provider-engineer
    matching-engineer dependency-engineer database-engineer download-engineer qa-engineer
    code-reviewer security-auditor performance-auditor debugger git-manager release-manager
""".split())
ROLE_NAMES = set("""
    architect researcher rust-developer frontend-developer ui-auditor qa-reviewer
    security-reviewer performance-reviewer
""".split())
DOCS = (
    "AGENT_INFRASTRUCTURE.md", "SKILLS_INDEX.md", "AGENT_WORKFLOW.md",
    "CONTEXT_STRATEGY.md", "MCP_SETUP.md",
)
SERVERS = {
    "openaiDeveloperDocs": "https://developers.openai.com/mcp",
    "context7": "https://mcp.context7.com/mcp",
}
SENSITIVE = re.compile(
    r"-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----"
    r"|\b(?:gh[pousr]_[A-Za-z0-9]{28,}|github_pat_[A-Za-z0-9_]{40,}|"
    r"(?:AKIA|ASIA)[A-Z0-9]{16}|ctx7sk[A-Za-z0-9_-]{20,}|sk-(?:proj-)?[A-Za-z0-9_-]{30,})\b"
    r"|https?://[^/\s:@]+:[^/\s@]+@|\bBearer\s+[A-Za-z0-9._~+/-]{25,}"
    r"|\b(?:password|client_secret|api_key|access_token|refresh_token|auth_token)\b"
    r"""\s*[:=]\s*["'][A-Za-z0-9+/_.=-]{16,}["']"""
    r"|(?:\b[A-Z]:[/\\]|\\\\[a-z0-9._-]+\\|(?<!\.)/(?:home|Users)/)[^\s`]+",
    re.IGNORECASE,
)


class Invalid(ValueError):
    """A validation error that is safe to print without showing file contents."""


def read(path):
    if not path.is_file() or path.is_symlink() or not path.resolve().is_relative_to(ROOT):
        raise Invalid(f"Missing or nonportable file: {path.relative_to(ROOT)}")
    try:
        contents = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        raise Invalid(f"Could not read UTF-8: {path.relative_to(ROOT)}") from None
    if SENSITIVE.search(contents):
        raise Invalid(f"Private-data pattern in {path.relative_to(ROOT)}")
    return contents


def skill_metadata(path):
    # Project front matter uses the YAML subset of two quoted or plain string scalars.
    contents = read(path)
    if not contents.startswith("---\n"):
        raise Invalid(f"Missing YAML front matter: {path.parent.name}")
    header, separator, body = contents[4:].partition("\n---\n")
    if not separator or not body.strip():
        raise Invalid(f"Incomplete skill: {path.parent.name}")
    metadata = {}
    for line in header.splitlines():
        field = re.fullmatch(r"(name|description): (.+)", line)
        if not field or field[1] in metadata:
            raise Invalid(f"Unsupported or duplicate metadata: {path.parent.name}")
        try:
            raw = field[2]
            value = json.loads(raw) if raw.startswith('"') else raw
        except ValueError:
            raise Invalid(f"Invalid quoted YAML value: {path.parent.name}") from None
        if not isinstance(value, str) or not value.strip() or (
            not raw.startswith('"') and not re.fullmatch(r"[a-z0-9-]+", value)
        ):
            raise Invalid(f"Expected a string scalar: {path.parent.name}")
        metadata[field[1]] = value
    if set(metadata) != {"name", "description"} or metadata["name"] != path.parent.name:
        raise Invalid(f"Missing metadata or mismatch with skill folder: {path.parent.name}")
    return metadata, body


def skills():
    base = ROOT / ".agents" / "skills"
    folders = {path.name for path in base.iterdir() if path.is_dir()} if base.is_dir() else set()
    if folders != SKILL_NAMES:
        raise Invalid("The skill directory names differ from the 22 planned names.")
    result = []
    for name in sorted(folders):
        path = base / name / "SKILL.md"
        metadata, body = skill_metadata(path)
        labels = ("Назначение", "Применение", "Контекст", "Процесс и ограничения",
                  "Проверка и готовность", "Типичные ошибки", "ТЗ")
        if any(label not in body for label in labels):
            raise Invalid(f"Required sections missing: {name}")
        result.append((path, metadata))
    if len({entry["description"].casefold() for _, entry in result}) != len(folders):
        raise Invalid("Skill descriptions must distinguish their responsibilities.")
    index = read(ROOT / "docs" / "SKILLS_INDEX.md")
    for name in folders:
        entry = f"[{name}](../.agents/skills/{name}/SKILL.md)"
        if index.count(entry) != 1:
            raise Invalid(f"Missing or repeated skill index entry: {name}")
    return result


def toml_data(path):
    try:
        return tomllib.loads(read(path))
    except tomllib.TOMLDecodeError:
        raise Invalid(f"Invalid TOML: {path.relative_to(ROOT)}") from None


def roles():
    paths = sorted((ROOT / ".codex" / "agents").glob("*.toml"))
    if {path.stem for path in paths} != ROLE_NAMES:
        raise Invalid("The role filenames differ from the eight planned names.")
    result = []
    for path in paths:
        role = toml_data(path)
        if set(role) != {"name", "description", "developer_instructions"}:
            raise Invalid(f"Unexpected role fields: {path.name}")
        if role["name"] != path.stem or any(
            not isinstance(value, str) or not value.strip() for value in role.values()
        ):
            raise Invalid(f"Missing role text or name mismatch: {path.name}")
        result.append((path, role))
    return result


def check_links(path, source_lines):
    for match in re.finditer(r"\]\(([^)\s]+)\)", read(path)):
        url = urlsplit(match[1])
        if url.scheme in {"http", "https"} or not url.path:
            continue
        target = (path.parent / unquote(url.path)).resolve()
        if not target.is_relative_to(ROOT) or not target.exists():
            raise Invalid(f"Invalid relative link in {path.relative_to(ROOT)}")
        if target == ROOT / "MODHUB_SPEC.md" and url.fragment.startswith("L"):
            line = re.fullmatch(r"L([1-9]\d*)", url.fragment)
            if (
                not line or int(line[1]) > len(source_lines)
                or not source_lines[int(line[1]) - 1].startswith("#")
                or parse_qs(url.query).get("plain") != ["1"]
            ):
                raise Invalid(f"Invalid specification heading link in {path.relative_to(ROOT)}")


def validate_plugins(plugins):
    if not isinstance(plugins, dict):
        raise Invalid("Expected a plugin table.")
    for name, options in plugins.items():
        if (name != "tokeneconomizer@modhub-local" or not isinstance(options, dict)
                or set(options) != {"enabled"} or type(options["enabled"]) is not bool):
            raise Invalid("Only the reviewed local plugin's boolean enabled flag is allowed.")


def verify_project():
    all_skills = skills()
    all_roles = roles()
    config = toml_data(ROOT / ".codex" / "config.toml")
    validate_plugins(config.get("plugins", {}))
    if set(config) - {"agents", "mcp_servers", "plugins"} or config.get("agents") != {
        "max_concurrent_threads_per_session": 1,
    } or type(config["agents"]["max_concurrent_threads_per_session"]) is not int:
        raise Invalid("Unexpected project config or child-agent limit.")
    servers = config.get("mcp_servers", {})
    if not isinstance(servers, dict) or any(
        name not in SERVERS or server != {"url": SERVERS[name]} for name, server in servers.items()
    ):
        raise Invalid("Project MCP must use verified documentation endpoints without local credentials.")
    docs = [ROOT / "docs" / name for name in DOCS]
    spec = (ROOT / "MODHUB_SPEC.md").read_text(encoding="utf-8").splitlines()
    for path in docs + [path for path, _ in all_skills]:
        check_links(path, spec)
    for relative in (
        "AGENTS.md", "CHANGELOG.md", "justfile", "scripts/modhub.ps1", "scripts/agent_check.py",
        "docs/PROJECT_STATE.md", "docs/TASKS.md", "docs/ROADMAP.md", "docs/DEVELOPMENT.md",
        "docs/SETUP_REPORT.md",
    ):
        read(ROOT / relative)
    print(f"VERIFIED {len(all_skills)} Skills, {len(all_roles)} role files, project TOML and internal links.")
    print(f"CONFIGURED {len(servers)} project MCP declarations. Live connection is checked separately.")


def main(command):
    if command == "agents":
        print("CONFIGURED project definitions. Runtime availability is checked separately.")
        for _, role in roles():
            print(f"{role['name']} | {role['description']}")
    elif command == "skills":
        for _, metadata in skills():
            print(f"VERIFIED {metadata['name']} | {metadata['description']}")
        print("Index: docs/SKILLS_INDEX.md")
    elif command == "agent-check":
        verify_project()
    else:
        raise Invalid("Expected agents, skills, or agent-check.")


if __name__ == "__main__":
    try:
        main(sys.argv[1] if len(sys.argv) == 2 else "")
    except (Invalid, OSError, UnicodeError) as error:
        print(f"FAIL {error if isinstance(error, Invalid) else 'could not read project files'}", file=sys.stderr)
        sys.exit(1)
