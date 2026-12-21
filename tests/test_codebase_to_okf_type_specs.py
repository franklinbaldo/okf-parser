"""Contract for canonical type-spec finalization of generated codebase bundles."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

from okf_parser import validate_path

SKILL_ROOT = Path(__file__).parents[1] / "skills" / "codebase-to-okf"
GENERATOR = SKILL_ROOT / "scripts" / "python_codebase_to_okf.py"
FINALIZER = SKILL_ROOT / "scripts" / "finalize_codebase_okf.py"
SPEC_TEMPLATE = "docs/types/{slug}.md"
EXPECTED_SPECS = {
    "docs/types/codecall.md",
    "docs/types/codeclass.md",
    "docs/types/codefunction.md",
    "docs/types/codeimport.md",
    "docs/types/codemethod.md",
    "docs/types/codemodule.md",
    "docs/types/spec.md",
}


def _run(script: Path, *args: Path | str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603
        [sys.executable, str(script), *(str(item) for item in args)],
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


def test_finalizer_uses_init_lifecycle_and_reaches_normative_fixed_point(tmp_path: Path) -> None:
    source = tmp_path / "source"
    output = tmp_path / "bundle"
    _write_fixture(source)

    generated = _run(GENERATOR, source, output)
    assert generated.returncode == 0, generated.stderr
    assert not (output / "docs" / "types").exists()

    finalized = _run(FINALIZER, output)
    assert finalized.returncode == 0, finalized.stderr
    payload = json.loads(finalized.stdout)
    assert set(payload["created_specs"]) == EXPECTED_SPECS
    assert payload["spec_count"] == len(EXPECTED_SPECS)

    report = validate_path(output, require_spec=SPEC_TEMPLATE, normative_spec=True)
    assert report.is_conformant
    assert report.concept_count == 14

    for relative in EXPECTED_SPECS:
        text = (output / relative).read_text(encoding="utf-8")
        assert text.startswith("---\ntype: Spec\n")
        assert "TODO:" not in text

    call_spec = (output / "docs" / "types" / "codecall.md").read_text(encoding="utf-8")
    assert "not a resolved runtime dispatch edge" in call_spec
    assert "candidate_targets" in call_spec

    before = _snapshot(output)
    repeated = _run(FINALIZER, output)
    assert repeated.returncode == 0, repeated.stderr
    assert json.loads(repeated.stdout)["created_specs"] == []
    assert _snapshot(output) == before


def test_finalizer_recovers_from_unauthored_stubs_and_handles_codeimportresolution(
    tmp_path: Path,
) -> None:
    from okf_parser.service import init_bundle  # noqa: PLC0415

    source = tmp_path / "source"
    output = tmp_path / "bundle"
    (source / "pkg").mkdir(parents=True)
    (source / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    (source / "pkg" / "mod.py").write_text("VALUE = 1\n", encoding="utf-8")
    (source / "app.py").write_text(
        "import pkg.mod\n\ndef main() -> int:\n    return pkg.mod.VALUE\n",
        encoding="utf-8",
    )

    generated = _run(GENERATOR, source, output)
    assert generated.returncode == 0, generated.stderr

    # Simulate an interrupted run that left canonical TODO stubs and a partial stub on disk.
    init_bundle(str(output), SPEC_TEMPLATE, write=True)
    partial_stub = output / "docs" / "types" / "codecall.md"
    partial_stub.write_text(
        "---\ntype: Spec\ntitle: CodeCall\n---\n\n# CodeCall\n",
        encoding="utf-8",
    )

    recovered = _run(FINALIZER, output)
    assert recovered.returncode == 0, recovered.stderr
    payload = json.loads(recovered.stdout)
    assert "docs/types/codecall.md" in payload["created_specs"]
    assert "docs/types/codemodule.md" in payload["created_specs"]
    assert validate_path(output, require_spec=SPEC_TEMPLATE, normative_spec=True).is_conformant
    for path in (output / "docs" / "types").glob("*.md"):
        assert "TODO:" not in path.read_text(encoding="utf-8")

    resolver = SKILL_ROOT / "scripts" / "resolve_codebase_okf.py"
    resolved = _run(resolver, output)
    assert resolved.returncode == 0, resolved.stderr

    # Re-running finalizer after resolve_codebase_okf must succeed even if its stub is reset.
    res_spec = output / "docs" / "types" / "codeimportresolution.md"
    res_spec.write_text(
        "---\ntype: Spec\n---\n\n# CodeImportResolution\n\nTODO: stub\n",
        encoding="utf-8",
    )
    after_resolve = _run(FINALIZER, output)
    assert after_resolve.returncode == 0, after_resolve.stderr
    assert "docs/types/codeimportresolution.md" in json.loads(after_resolve.stdout)["created_specs"]
    assert validate_path(output, require_spec=SPEC_TEMPLATE, normative_spec=True).is_conformant


def test_stub_detection_ignores_reserved_multiline_yaml_and_fenced_todo(tmp_path: Path) -> None:
    import importlib.util  # noqa: PLC0415

    contract_path = SKILL_ROOT / "scripts" / "codebase_okf_contract.py"
    if str(contract_path.parent) not in sys.path:
        sys.path.insert(0, str(contract_path.parent))
    spec = importlib.util.spec_from_file_location("codebase_okf_contract", contract_path)
    assert spec is not None
    assert spec.loader is not None
    contract = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = contract
    spec.loader.exec_module(contract)

    idx = tmp_path / "index.md"
    idx.write_text("# Type Index\n", encoding="utf-8")
    assert contract.is_unauthored_spec_stub(idx) is False

    authored = tmp_path / "custom.md"
    authored.write_text(
        "---\ntype: Spec\ntitle: Custom\ndescription: >\n  Multi-line description.\n---\n\n"
        "# Custom\n\n```text\nTODO: example inside fence\n```\n",
        encoding="utf-8",
    )
    assert contract.is_unauthored_spec_stub(authored) is False

    unknown_bundle = tmp_path / "unknown"
    unknown_bundle.mkdir()
    (unknown_bundle / "item.md").write_text(
        "---\ntype: UnknownKind\ntitle: X\n---\n\n# X\n", encoding="utf-8"
    )
    before = _snapshot(unknown_bundle)
    result = _run(FINALIZER, unknown_bundle)
    assert result.returncode == 2
    assert _snapshot(unknown_bundle) == before
