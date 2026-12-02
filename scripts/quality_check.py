"""Check repository infrastructure and scan Git-visible files locally."""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from agent_check import Invalid, ROOT, check_links, toml_data


def git_paths():
    names = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        cwd=ROOT,
    ).decode("utf-8").split("\0")
    paths = []
    for name in sorted(set(names) - {""}):
        path = ROOT / name
        if path.is_symlink() or not path.resolve().is_relative_to(ROOT):
            raise Invalid("A Git-visible file resolves outside the snapshot or is a symlink.")
        if path.is_file():
            paths.append(path)
    return paths


def static_check():
    sys.path.insert(0, str(ROOT / ".modhub" / "quality" / "python"))
    try:
        import yaml
    except ImportError:
        print("BLOCKED YAML parser unavailable. See docs/DEVELOPMENT.md.", file=sys.stderr)
        return 1

    class UniqueKeyLoader(yaml.BaseLoader):
        # BaseLoader keeps workflow keys such as "on" as strings.
        def construct_mapping(self, node, deep=False):
            mapping = super().construct_mapping(node, deep=deep)
            if len(mapping) != len(node.value):
                raise yaml.constructor.ConstructorError(
                    None, None, "duplicate YAML mapping key", node.start_mark,
                )
            return mapping

    paths = git_paths()
    spec = ROOT / "MODHUB_SPEC.md"
    source_lines = spec.read_text(encoding="utf-8").splitlines()
    counts = dict(markdown=0, yaml=0, toml=0)
    for path in paths:
        if path.suffix == ".md" and path != spec:
            check_links(path, source_lines)
            counts["markdown"] += 1
        elif path.suffix in {".yml", ".yaml"}:
            try:
                list(yaml.load_all(path.read_text(encoding="utf-8"), Loader=UniqueKeyLoader))
            except yaml.YAMLError as error:
                mark = getattr(error, "problem_mark", None)
                location = f":{mark.line + 1}" if mark else ""
                raise Invalid(f"Invalid YAML: {path.relative_to(ROOT)}{location}") from None
            counts["yaml"] += 1
        elif path.suffix == ".toml":
            toml_data(path)
            counts["toml"] += 1
    print("VERIFIED " + ", ".join(f"{count} {kind}" for kind, count in counts.items()))
    return 0


def format_check():
    extensions = {".json", ".md", ".ps1", ".psd1", ".py", ".toml", ".ts", ".yaml", ".yml"}
    checked = 0
    for path in git_paths():
        if path.name != "justfile" and path.suffix not in extensions:
            continue
        if path == ROOT / "MODHUB_SPEC.md":
            continue
        content = path.read_bytes()
        if not content.endswith(b"\n"):
            raise Invalid(f"Final newline missing: {path.relative_to(ROOT)}")
        if path.suffix != ".md":
            for number, line in enumerate(content.splitlines(), start=1):
                if line.endswith((b" ", b"\t")):
                    raise Invalid(f"Trailing whitespace: {path.relative_to(ROOT)}:{number}")
        checked += 1
    print(f"VERIFIED Git whitespace and formatting of {checked} infrastructure files.")
    return 0


def secrets_check():
    executable = shutil.which("gitleaks")
    if executable is None:
        print("BLOCKED Gitleaks unavailable. See docs/DEVELOPMENT.md.", file=sys.stderr)
        return 1

    shallow = subprocess.check_output(
        ["git", "rev-parse", "--is-shallow-repository"], cwd=ROOT, text=True,
    ).strip()
    if shallow != "false":
        print("BLOCKED Gitleaks history requires a full clone.", file=sys.stderr)
        return 1

    failed = False
    # Keep ignored local files outside the scan and prevent repository-local ignore overrides.
    with tempfile.TemporaryDirectory(prefix="modhub-secrets-") as directory:
        temp = Path(directory)
        snapshot = temp / "files"
        snapshot.mkdir()
        for path in git_paths():
            target = snapshot / path.relative_to(ROOT)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, target)
        flags = [
            "--config", str(ROOT / "scripts" / "gitleaks.toml"),
            "--gitleaks-ignore-path", str(temp),
            "--ignore-gitleaks-allow", "--no-banner", "--redact=100",
            "--exit-code=10", "--timeout=120", "--log-level=warn",
        ]
        for label, args in (
            ("working files", ["dir", str(snapshot)]),
            ("Git index", ["git", "--staged", str(ROOT)]),
            ("Git history", ["git", "--log-opts=--all --diff-merges=first-parent HEAD", str(ROOT)]),
        ):
            result = subprocess.run(
                [executable, *args, *flags], cwd=temp,
                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            )
            if result.returncode == 0 and not result.stderr.strip():
                print(f"VERIFIED Gitleaks {label}")
            elif result.returncode == 10:
                print(f"FAILED Gitleaks {label}: potential secret detected.", file=sys.stderr)
                failed = True
            else:
                print(
                    f"BLOCKED Gitleaks {label}: exit {result.returncode}, "
                    f"{len(result.stderr.splitlines())} diagnostic lines withheld.",
                    file=sys.stderr,
                )
                failed = True
    return int(failed)


if __name__ == "__main__":
    try:
        checks = {"static": static_check, "format": format_check, "secrets": secrets_check}
        sys.exit(checks[sys.argv[1]]())
    except Invalid as error:
        print(f"FAILED {error}", file=sys.stderr)
        sys.exit(1)
    except (OSError, UnicodeError, subprocess.SubprocessError, KeyError, IndexError):
        print("FAILED repository validation could not read inputs or run a command.", file=sys.stderr)
        sys.exit(1)
