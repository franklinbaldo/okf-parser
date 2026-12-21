"""Contract tests for a pinned native binary (``OKF_CORE``), e.g. a release build."""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import cast

import pytest
from pydantic import BaseModel, TypeAdapter, ValidationError

from okf_parser.bundle import load_bundle
from okf_parser.rust_core import (
    NativeFailure,
    NativeResponse,
    NativeSuccess,
    RustCoreError,
    native_result,
)

_EXECUTABLE = os.environ.get("OKF_CORE")


class _DummyRequest(BaseModel):
    value: str


@pytest.mark.skipif(_EXECUTABLE is None, reason="OKF_CORE is not set")
def test_pinned_binary_matches_the_installed_one_and_digest_vectors(tmp_path: Path) -> None:
    vectors = json.loads(Path("conformance/content-digests.json").read_text())["cases"]
    for index, case in enumerate(vectors):
        (tmp_path / f"case-{index}.md").write_text(case["source"], newline="")
    (tmp_path / "target.md").write_text("---\ntype: Note\n---\n# Target\n")
    (tmp_path / "links.md").write_text(
        "---\ntype: Note\ntitle: Links\n---\n# Links\n\n[target](target.md)\n"
    )
    (tmp_path / "index.md").write_text("# Bundle\n")

    installed = load_bundle(tmp_path)
    pinned = load_bundle(tmp_path, rust_core=Path(_EXECUTABLE or ""))

    assert pinned.concepts == installed.concepts
    assert pinned.reserved == installed.reserved
    assert pinned.links == installed.links
    assert pinned.validate() == installed.validate()
    by_path = {concept.path: concept for concept in pinned.concepts}
    for index, case in enumerate(vectors):
        assert by_path[f"case-{index}.md"].source_digest == case["source_digest"]
        assert by_path[f"case-{index}.md"].parsed_digest == case["parsed_digest"]


def test_native_response_union_enforces_strict_success_or_failure() -> None:
    adapter: TypeAdapter[NativeResponse] = TypeAdapter(NativeResponse)

    success = adapter.validate_json('{"protocol": 1, "result": {"ok": true}}')
    failure = adapter.validate_json(
        '{"protocol": 1, "error": {"kind": "request", "message": "bad"}}'
    )

    assert isinstance(success, NativeSuccess)
    assert success.result == {"ok": True}
    assert isinstance(failure, NativeFailure)
    assert failure.error.kind == "request"

    for invalid_json in (
        '{"protocol": 1}',
        '{"protocol": 1, "result": null}',
        '{"protocol": 1, "result": {}, "error": null}',
        '{"protocol": 1, "result": {}, "error": {"kind": "request", "message": "both"}}',
        '{"protocol": 1, "result": {}, "extra": 1}',
    ):
        with pytest.raises(ValidationError):
            adapter.validate_json(invalid_json)


def test_native_result_maps_failure_kinds(monkeypatch: pytest.MonkeyPatch) -> None:
    class _CustomError(RuntimeError):
        pass

    state = {"payload": '{"protocol": 1, "error": {"kind": "request", "message": "bad"}}'}

    def _fake_subprocess_run(*_args: object, **_kwargs: object) -> object:
        class _Completed:
            returncode = 0
            stderr = ""

            def __init__(self, stdout: str) -> None:
                self.stdout = stdout

        return _Completed(state["payload"])

    monkeypatch.setattr("okf_parser.rust_core.subprocess.run", _fake_subprocess_run)

    with pytest.raises(ValueError, match="bad"):
        native_result("__cmd", _DummyRequest(value="x"))

    state["payload"] = '{"protocol": 1, "error": {"kind": "io", "message": "disk"}}'
    with pytest.raises(RustCoreError, match="disk"):
        native_result("__cmd", _DummyRequest(value="x"))

    state["payload"] = '{"protocol": 1, "error": {"kind": "spec_template", "message": "tmpl"}}'
    with pytest.raises(_CustomError, match="tmpl"):
        native_result(
            "__cmd",
            _DummyRequest(value="x"),
            {"spec_template": _CustomError},
        )

    state["payload"] = '{"protocol": 1}'
    with pytest.raises(RustCoreError, match="invalid okf-parser __cmd response"):
        native_result("__cmd", _DummyRequest(value="x"))

    state["payload"] = '{"protocol": 1, "result": {"done": true}}'
    assert cast("dict[str, object]", native_result("__cmd", _DummyRequest(value="x"))) == {
        "done": True
    }


def test_blank_okf_core_is_ignored_and_malformed_facts_rejected(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from okf_parser.rust_core import native_binary, rust_markdown_facts_batch  # noqa: PLC0415

    monkeypatch.setenv("OKF_CORE", "   ")
    assert native_binary().exists()

    (tmp_path / "a.md").write_text("---\ntype: Note\n---\n# A\n", encoding="utf-8")
    pinned = Path(native_binary())
    bundle = load_bundle(tmp_path, rust_core=pinned)
    assert bundle._rust_core == pinned  # noqa: SLF001

    class _Completed:
        returncode = 0
        stderr = ""
        stdout = '[{"links": [], "headings": []}]'

    monkeypatch.setattr("okf_parser.rust_core.subprocess.run", lambda *_a, **_kw: _Completed())
    with pytest.raises(RustCoreError, match="cardinality"):
        rust_markdown_facts_batch(("# A", "# B"), pinned)

    class _BadCompleted:
        returncode = 0
        stderr = ""
        stdout = '[{"links": [123], "headings": []}]'

    monkeypatch.setattr("okf_parser.rust_core.subprocess.run", lambda *_a, **_kw: _BadCompleted())
    with pytest.raises(RustCoreError, match="invalid okf-core response"):
        rust_markdown_facts_batch(("# A",), pinned)
