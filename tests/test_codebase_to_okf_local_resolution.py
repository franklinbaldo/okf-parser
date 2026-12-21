"""Contract for conservative source-tree import resolution in the codebase skill."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

from okf_parser import validate_path

if TYPE_CHECKING:
    from types import ModuleType

SKILL_ROOT = Path(__file__).parents[1] / "skills" / "codebase-to-okf"
PROJECT = SKILL_ROOT / "scripts" / "codebase_to_okf.py"
RESOLVE = SKILL_ROOT / "scripts" / "resolve_codebase_okf.py"
QUERY = SKILL_ROOT / "scripts" / "query_codebase_okf.py"
SPEC_TEMPLATE = "docs/types/{slug}.md"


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
    (source / "pkg").mkdir(parents=True)
    (source / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    (source / "pkg" / "utils.py").write_text(
        "def helper() -> str:\n    return 'ok'\n",
        encoding="utf-8",
    )
    (source / "pkg" / "service.py").write_text(
        "from .utils import helper\nimport json\n\ndef run() -> str:\n    return helper()\n",
        encoding="utf-8",
    )
    (source / "app.py").write_text(
        "from pkg.utils import helper\nimport pkg.utils, external_lib\n",
        encoding="utf-8",
    )


def test_resolver_adds_separate_evidence_claims_without_rewriting_imports(tmp_path: Path) -> None:
    source = tmp_path / "source"
    bundle = tmp_path / "bundle"
    _write_fixture(source)

    projected = _run(PROJECT, source, bundle)
    assert projected.returncode == 0, projected.stderr
    imports_before = {
        path.name: path.read_bytes() for path in sorted((bundle / "imports").glob("*.md"))
    }

    resolved = _run(RESOLVE, bundle)
    assert resolved.returncode == 0, resolved.stderr
    payload = json.loads(resolved.stdout)
    assert payload["resolved"] == 2
    assert payload["partial"] == 1
    assert payload["unresolved"] == 1
    assert payload["resolution_concepts"] == 3
    assert payload["resolution_method"] == "projected-module-prefix-v1"

    imports_after = {
        path.name: path.read_bytes() for path in sorted((bundle / "imports").glob("*.md"))
    }
    assert imports_after == imports_before

    report = validate_path(bundle, require_spec=SPEC_TEMPLATE, normative_spec=True)
    assert report.is_conformant
    spec = bundle / "docs" / "types" / "codeimportresolution.md"
    assert spec.is_file()
    assert "not a claim about runtime import selection" in spec.read_text(encoding="utf-8")

    resolution_files = sorted((bundle / "resolutions").glob("import-resolution-*.md"))
    assert len(resolution_files) == 3
    texts = [path.read_text(encoding="utf-8") for path in resolution_files]
    assert any('"resolution": "source-tree-partial"' in text for text in texts)
    assert any('"unresolved_targets": [' in text and "external_lib" in text for text in texts)
    assert all("runtime import selection" in text for text in texts)

    query = _run(QUERY, bundle, "--dependency", "pkg.utils")
    assert query.returncode == 0, query.stderr
    matches = json.loads(query.stdout)
    assert len(matches) == 3
    assert {item["type"] for item in matches} == {"CodeImportResolution"}
    assert all("pkg.utils" in item["resolved_modules"] for item in matches)

    before = _snapshot(bundle)
    repeated = _run(RESOLVE, bundle)
    assert repeated.returncode == 0, repeated.stderr
    assert json.loads(repeated.stdout)["created_specs"] == []
    assert _snapshot(bundle) == before


def test_resolver_stops_on_ambiguous_prefix_instead_of_resolving_to_parent(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source"
    bundle = tmp_path / "bundle"
    (source / "pkg" / "sub").mkdir(parents=True)
    (source / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    (source / "pkg" / "sub.py").write_text("VALUE = 1\n", encoding="utf-8")
    (source / "pkg" / "sub" / "__init__.py").write_text("VALUE = 2\n", encoding="utf-8")
    (source / "pkg" / "other.py").write_text("VALUE = 3\n", encoding="utf-8")
    (source / "app.py").write_text(
        "import pkg.sub.foo\nimport pkg.sub.foo, pkg.other\n",
        encoding="utf-8",
    )

    projected = _run(PROJECT, source, bundle)
    assert projected.returncode == 0, projected.stderr

    before_resolve = _run(QUERY, bundle, "--dependency", "pkg.other")
    assert before_resolve.returncode == 0
    assert json.loads(before_resolve.stdout) == []
    assert "missing resolutions/ stage" in before_resolve.stderr

    resolved = _run(RESOLVE, bundle)
    assert resolved.returncode == 0, resolved.stderr
    payload = json.loads(resolved.stdout)
    assert payload["imports"] == 2
    assert payload["resolved"] == 0
    assert payload["partial"] == 1
    assert payload["unresolved"] == 1
    assert payload["resolution_concepts"] == 1

    resolution_files = sorted((bundle / "resolutions").glob("import-resolution-*.md"))
    assert len(resolution_files) == 1
    text = resolution_files[0].read_text(encoding="utf-8")
    assert '"resolved_modules": [\n    "pkg.other"\n  ]' in text
    assert '"unresolved_targets": [\n    "pkg.sub.foo"\n  ]' in text
    assert "`pkg.sub.foo` (ambiguous)" in text

    no_match = _run(QUERY, bundle, "--dependency", "nonexistent.mod")
    assert no_match.returncode == 0
    assert json.loads(no_match.stdout) == []
    assert "resolutions/ stage ran" in no_match.stderr


def test_resolver_cleans_up_empty_resolutions_and_hardens_frontmatter_parsing(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source"
    bundle = tmp_path / "bundle"
    (source / "pkg").mkdir(parents=True)
    (source / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    (source / "pkg" / "utils.py").write_text("VALUE = 1\n", encoding="utf-8")
    (source / "app.py").write_text("import pkg.utils\n", encoding="utf-8")

    projected = _run(PROJECT, source, bundle)
    assert projected.returncode == 0, projected.stderr
    resolved = _run(RESOLVE, bundle)
    assert resolved.returncode == 0, resolved.stderr
    assert (bundle / "resolutions").is_dir()

    # Replace CodeImport targets with an external module to trigger a zero-match re-run.
    for import_path in (bundle / "imports").glob("*.md"):
        updated = import_path.read_text(encoding="utf-8").replace("pkg.utils", "external_only")
        import_path.write_text(updated, encoding="utf-8")

    rerun = _run(RESOLVE, bundle)
    assert rerun.returncode == 0, rerun.stderr
    rerun_payload = json.loads(rerun.stdout)
    assert rerun_payload["resolution_concepts"] == 0
    assert not (bundle / "resolutions").exists()

    # Non-dict JSON or YAML frontmatter in resolutions/ must not raise AttributeError.
    resolve_module = _load_script(RESOLVE)
    is_own = resolve_module.__dict__["_is_own_resolution"]

    for content in (
        "---\n[]\n---\n\n# list\n",
        "---\nnull\n---\n\n# null\n",
        "---\ntype: CodeImportResolution\ngenerated_by: codebase-to-okf\n---\n\n# yaml\n",
    ):
        probe = tmp_path / "probe.md"
        probe.write_text(content, encoding="utf-8")
        assert is_own(probe) is False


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


def test_resolver_recovers_missing_spec_rejects_bad_targets_and_blocks_path_shadowing(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source"
    bundle = tmp_path / "bundle"
    (source / "pkg").mkdir(parents=True)
    (source / "pkg" / "__init__.py").write_text("", encoding="utf-8")
    (source / "pkg" / "utils.py").write_text("VALUE = 1\n", encoding="utf-8")
    (source / "app.py").write_text("import pkg.utils\n", encoding="utf-8")

    assert _run(PROJECT, source, bundle).returncode == 0
    assert _run(RESOLVE, bundle).returncode == 0

    # Delete codeimportresolution.md to simulate interruption before _author_spec().
    spec_path = bundle / "docs" / "types" / "codeimportresolution.md"
    spec_path.unlink()
    recovered = _run(RESOLVE, bundle)
    assert recovered.returncode == 0, recovered.stderr
    assert spec_path.is_file()

    # Case-insensitive --type lookup for zero matches.
    query_ci = _run(QUERY, bundle, "--type", "codeimportresolution", "--dependency", "nope")
    assert query_ci.returncode == 0
    assert "resolutions/ stage ran" in query_ci.stderr

    # Canonical path must win over frontmatter "path" key.
    contract = _load_script(SKILL_ROOT / "scripts" / "codebase_okf_contract.py")
    shadow_doc = next((bundle / "imports").glob("*.md"))
    raw = json.loads(shadow_doc.read_text(encoding="utf-8").split("---")[1])
    raw["path"] = "shadowed/fake.md"
    body = shadow_doc.read_text(encoding="utf-8").split("---", 2)[2]
    shadow_doc.write_text(f"---\n{json.dumps(raw)}\n---{body}", encoding="utf-8")
    rows = contract.load_concept_rows(bundle)
    matched = [r for r in rows if r["path"].startswith("imports/")]
    assert len(matched) == 1

    # Non-list targets must fail loudly instead of iterating characters.
    resolve_module = _load_script(RESOLVE)
    with pytest.raises(ValueError, match="targets must be a list of strings"):
        resolve_module.__dict__["_imports_and_modules"](
            [{"type": "CodeImport", "path": "imports/bad.md", "targets": "pkg.utils"}]
        )
