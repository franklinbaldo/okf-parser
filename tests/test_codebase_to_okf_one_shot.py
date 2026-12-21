"""End-to-end contract for the one-shot codebase-to-OKF recipe."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from okf_parser import validate_path

if TYPE_CHECKING:
    from types import ModuleType

    import pytest

SKILL_ROOT = Path(__file__).parents[1] / "skills" / "codebase-to-okf"
SKILL_PATH = SKILL_ROOT / "SKILL.md"
SCRIPT = SKILL_ROOT / "scripts" / "codebase_to_okf.py"
SPEC_TEMPLATE = "docs/types/{slug}.md"
EXPECTED_SPECS = {
    "codecall.md",
    "codeclass.md",
    "codefunction.md",
    "codeimport.md",
    "codemethod.md",
    "codemodule.md",
    "spec.md",
}


def _run(source: Path, output: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603
        [sys.executable, str(SCRIPT), str(source), str(output), *extra],
        check=False,
        capture_output=True,
        text=True,
    )


def _snapshot(root: Path) -> dict[str, bytes]:
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def _write_fixture(source: Path) -> None:
    source.mkdir()
    (source / "app.py").write_text(
        """import json

class Greeter:
    @staticmethod
    def hello(name: str) -> str:
        return name


def main() -> str:
    return Greeter().hello("world")
""",
        encoding="utf-8",
    )


def test_one_shot_recipe_is_bundled_pep723_code() -> None:
    skill = SKILL_PATH.read_text(encoding="utf-8")
    script = SCRIPT.read_text(encoding="utf-8")
    assert "scripts/codebase_to_okf.py" in skill
    assert script.startswith('# /// script\n# requires-python = ">=3.12"\n')
    assert '"okf-parser>=0.45.4,<0.46"' in script
    compile(script, str(SCRIPT), "exec")


def test_one_shot_recipe_returns_only_after_normative_fixed_point(tmp_path: Path) -> None:
    source = tmp_path / "source"
    output = tmp_path / "bundle"
    _write_fixture(source)

    first = _run(source, output)
    assert first.returncode == 0, first.stderr
    payload = json.loads(first.stdout)
    assert payload["conformant"] is True
    assert payload["normative_specs"] is True
    assert payload["concepts"] == 7
    assert payload["spec_count"] == 7
    assert payload["total_concepts"] == 14
    expected_paths = {f"docs/types/{name}" for name in EXPECTED_SPECS}
    assert set(payload["created_specs"]) == expected_paths

    report = validate_path(output, require_spec=SPEC_TEMPLATE, normative_spec=True)
    assert report.is_conformant
    assert report.concept_count == 14
    actual_specs = {path.name for path in (output / "docs" / "types").glob("*.md")}
    assert actual_specs == EXPECTED_SPECS

    before = _snapshot(output)
    repeated = _run(source, output, "--force")
    assert repeated.returncode == 0, repeated.stderr
    assert json.loads(repeated.stdout)["normative_specs"] is True
    assert _snapshot(output) == before


def _load_script(path: Path) -> ModuleType:
    script_dir = str(path.parent)
    if script_dir not in sys.path:
        sys.path.insert(0, script_dir)
    spec = importlib.util.spec_from_file_location(path.stem, path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[path.stem] = module
    spec.loader.exec_module(module)
    return module


def test_one_shot_is_transactional_on_step_two_and_step_three_failures(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = tmp_path / "source"
    output = tmp_path / "bundle"
    _write_fixture(source)

    initial = _run(source, output)
    assert initial.returncode == 0, initial.stderr
    before = _snapshot(output)

    # Step 2 failure (invalid PEP 508 requirement) with --force must not corrupt output.
    (source / "pyproject.toml").write_text(
        '[project]\nname = "broken"\ndependencies = ["not a valid == =="]\n',
        encoding="utf-8",
    )
    step2_fail = _run(source, output, "--force")
    assert step2_fail.returncode == 2
    assert _snapshot(output) == before
    assert not any(path.name.startswith(f".{output.name}.") for path in tmp_path.iterdir())

    # Step 3 failure (finalizer fails) with --force must also preserve output cleanly.
    (source / "pyproject.toml").unlink()
    failing_finalizer = tmp_path / "failing_finalizer.py"
    failing_finalizer.write_text(
        "import sys\n"
        "print('simulated finalization failure', file=sys.stderr)\n"
        "raise SystemExit(1)\n",
        encoding="utf-8",
    )
    codebase_to_okf = _load_script(SCRIPT)
    monkeypatch.setattr(codebase_to_okf, "FINALIZER", failing_finalizer)
    exit_code = codebase_to_okf.__dict__["main"]([str(source), str(output), "--force"])

    assert exit_code == 1
    assert _snapshot(output) == before
    assert not any(path.name.startswith(f".{output.name}.") for path in tmp_path.iterdir())


def test_same_line_redefs_non_file_py_dir_empty_output_and_nested_exclusion(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source"
    source.mkdir()
    (source / "sameline.py").write_text(
        "import os; import os\ndef f():\n    f(); f()\n",
        encoding="utf-8",
    )
    (source / "not_a_file.py").mkdir()
    output = source / "okf_out"
    output.mkdir()

    first = _run(source, output)
    assert first.returncode == 0, first.stderr
    assert json.loads(first.stdout)["conformant"] is True
    assert json.loads(first.stdout)["source_files"] == 1
    assert len(list((output / "imports").glob("*.md"))) == 2
    assert len(list((output / "calls").glob("*.md"))) == 2

    # Re-running with output inside source must exclude stale .py inside output.
    (output / "stale.py").write_text("def stale(): pass\n", encoding="utf-8")
    second = _run(source, output, "--force")
    assert second.returncode == 0, second.stderr
    assert json.loads(second.stdout)["source_files"] == 1
