"""Workflows must name test files that exist.

A release-only job that lists a deleted test fails only when a tag is
pushed, long after the pull request that deleted it went green.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

import pytest

from scripts import cargo_timings

_ROOT = Path(__file__).parents[1]
_TEST_PATH = re.compile(r"\btests/[\w/]+\.py\b")


def test_every_test_file_a_workflow_names_exists() -> None:
    named = {
        (workflow.name, match)
        for workflow in (_ROOT / ".github" / "workflows").glob("*.yml")
        for match in _TEST_PATH.findall(workflow.read_text(encoding="utf-8"))
    }

    assert named, "expected the workflows to name at least one test file"
    missing = sorted(f"{name}: {path}" for name, path in named if not (_ROOT / path).is_file())
    assert missing == []


def test_cargo_timings_ignores_stale_html_for_non_cargo_or_failed_commands(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "target"
    timings_dir = target_dir / "cargo-timings"
    timings_dir.mkdir(parents=True)
    stale = timings_dir / "cargo-timing.html"
    stale.write_text(
        'DURATION = 42.5;\nconst UNIT_DATA = [{"name": "stale_crate", "duration": 42.5}\n];\n',
        encoding="utf-8",
    )
    output = tmp_path / "report.json"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_dir))

    rc = cargo_timings.main(
        ["--label", "noop", "--output", str(output), "--", sys.executable, "-c", "pass"]
    )
    assert rc == 0
    report = json.loads(output.read_text(encoding="utf-8"))
    assert report["cargo_timing_status"] == "not_produced"
    assert report["cargo_timing_files"] == []
    assert report["cargo_summary"] is None


def test_cargo_timings_captures_freshly_written_timing_html(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "target"
    timings_dir = target_dir / "cargo-timings"
    timings_dir.mkdir(parents=True)
    stale = timings_dir / "cargo-timing-old.html"
    stale.write_text("old", encoding="utf-8")
    writer = tmp_path / "write_timing.py"
    writer.write_text(
        "from pathlib import Path\n"
        f"p = Path({str(timings_dir / 'cargo-timing.html')!r})\n"
        "p.write_text('DURATION = 1.5;\\nconst UNIT_DATA = "
        '[{"name": "fresh_crate", "duration": 1.5}\\n];\\n\', encoding=\'utf-8\')\n',
        encoding="utf-8",
    )
    output = tmp_path / "report.json"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_dir))

    rc = cargo_timings.main(
        ["--label", "fresh", "--output", str(output), "--", sys.executable, str(writer)]
    )
    assert rc == 0
    report = json.loads(output.read_text(encoding="utf-8"))
    assert report["cargo_timing_status"] == "captured"
    assert report["cargo_timing_files"] == [str(timings_dir / "cargo-timing.html")]
    assert report["cargo_summary"]["top_crates"] == [
        {"crate": "fresh_crate", "compile_seconds": 1.5}
    ]


def test_release_dispatch_and_bootstrap_fail_closed_invariants() -> None:
    dispatch = (_ROOT / ".github/workflows/release-dispatch.yml").read_text(encoding="utf-8")
    assert dispatch.index("scripts/sync_versions.py --check") < dispatch.index("tag -a")
    assert dispatch.index("scripts/release_contract.py verify-source") < dispatch.index("tag -a")

    bootstrap = (_ROOT / ".github/workflows/bootstrap-npm-v0.45.7.yml").read_text(encoding="utf-8")
    assert "2>/dev/null || true" not in bootstrap
    assert "code E404" in bootstrap
    assert "workflow_dispatch:" in bootstrap
    assert "gh workflow run publish.yml" in bootstrap


def test_cargo_timings_archives_files_handles_parse_failure_and_empty_target_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "target"
    timings_dir = target_dir / "cargo-timings"
    timings_dir.mkdir(parents=True)
    writer = tmp_path / "write_bad.py"
    writer.write_text(
        "from pathlib import Path\n"
        f"p = Path({str(timings_dir / 'cargo-timing.html')!r})\n"
        "p.write_text('const UNIT_DATA = [broken\\n];\\n', encoding='utf-8')\n"
        "raise SystemExit(7)\n",
        encoding="utf-8",
    )
    archive_dir = tmp_path / "archived"
    output = tmp_path / "report.json"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_dir))

    rc = cargo_timings.main(
        [
            "--label",
            "bad",
            "--output",
            str(output),
            "--copy-timings-to",
            str(archive_dir),
            "--",
            sys.executable,
            str(writer),
        ]
    )
    assert rc == 7
    report = json.loads(output.read_text(encoding="utf-8"))
    assert report["cargo_timing_status"] == "parse_failed"
    assert report["cargo_timing_error"]
    assert report["cargo_timing_files"] == [str(archive_dir / "cargo-timing.html")]
    assert (archive_dir / "cargo-timing.html").is_file()

    monkeypatch.setenv("CARGO_TARGET_DIR", "")
    monkeypatch.chdir(tmp_path)
    empty_out = tmp_path / "empty.json"
    assert (
        cargo_timings.main(
            ["--label", "empty", "--output", str(empty_out), "--", sys.executable, "-c", "pass"]
        )
        == 0
    )
    assert json.loads(empty_out.read_text(encoding="utf-8"))["cargo_target_dir"] == "target"


def test_benchmark_native_profiles_replaces_stale_corpus_and_validates_args(
    tmp_path: Path,
) -> None:
    from scripts import benchmark_native_profiles  # noqa: PLC0415

    fixture = tmp_path / "corpus"
    benchmark_native_profiles.prepare(fixture, 5)
    assert len(list(fixture.glob("note-*.md"))) == 5
    benchmark_native_profiles.prepare(fixture, 2)
    assert sorted(p.name for p in fixture.glob("note-*.md")) == ["note-0000.md", "note-0001.md"]
    with pytest.raises(SystemExit):
        benchmark_native_profiles.main(["--fixture", str(fixture), "--repeats", "0"])
