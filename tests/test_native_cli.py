"""The commands the native binary answers itself (RFC 0024).

Every command runs in the binary; these tests drive it and pin its output
contract: indented JSON with sorted keys, and the exit status each command
has always had.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from okf_parser.bundle import load_bundle
from okf_parser.parser import parse_document
from okf_parser.rust_core import packaged_rust_core
from okf_parser.service import schema_bundle

_CONFIGURED = os.environ.get("OKF_CORE")
_BINARY = Path(_CONFIGURED) if _CONFIGURED else packaged_rust_core()
pytestmark = pytest.mark.skipif(_BINARY is None, reason="the native okf-parser binary is not built")


def _env() -> dict[str, str]:
    return {**os.environ, "OKF_PYTHON": os.environ.get("OKF_PYTHON", sys.executable)}


def _run(*args: str) -> tuple[int, Any]:
    assert _BINARY is not None
    completed = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), *args],
        env=_env(),
        capture_output=True,
        check=False,
        encoding="utf-8",
    )
    payload = json.loads(completed.stdout)
    assert (
        completed.stdout == json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    )
    return completed.returncode, payload


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def test_check_exits_nonzero_for_a_non_conformant_bundle(tmp_path: Path) -> None:
    _write(tmp_path / "good.md", "---\ntype: Note\n---\n")
    _write(tmp_path / "bad.md", "# no frontmatter\n")

    code, payload = _run("check", str(tmp_path), "--classify")

    assert code == 1
    assert payload["conformant"] is False
    assert [item["code"] for item in payload["diagnostics"]] == ["OKF001"]
    assert payload["classification"]["invalid_or_untyped"] == ["bad.md"]


def test_check_applies_the_spec_rules_natively(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Revisão Ciência\n---\n")

    advisory, warned = _run("check", str(tmp_path), "--require-spec", "docs/{slug}.md")
    normative, failed = _run(
        "check", str(tmp_path), "--require-spec", "docs/{slug}.md", "--normative-spec"
    )

    assert (advisory, warned["diagnostics"][0]["severity"]) == (0, "warning")
    assert (normative, failed["diagnostics"][0]["severity"]) == (1, "error")
    assert failed["diagnostics"][0]["path"] == "docs/revisao-ciencia.md"


def test_inventory_and_graph(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Node\n---\n[b](b.md)\n")
    _write(tmp_path / "b.md", "---\ntype: Node\n---\n")

    inventory_code, inventory = _run("inventory", str(tmp_path), "--digests")
    graph_code, graph = _run("graph", str(tmp_path))

    assert inventory_code == graph_code == 0
    assert inventory["types"] == [{"concept_count": 2, "concept_type": "Node"}]
    assert [row["concept_id"] for row in inventory["digests"]] == ["a", "b"]
    assert (graph["nodes"], graph["edges"]) == (2, 1)


def test_init_plans_and_exits_nonzero_on_a_collision(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Revisao Ciencia\n---\n")
    _write(tmp_path / "b.md", "---\ntype: Revisão Ciência\n---\n")

    code, payload = _run("init", str(tmp_path), "--spec-template", "docs/{slug}.md")

    assert code == 1
    assert payload["specs"]["collisions"] == [
        {"path": "docs/revisao-ciencia.md", "types": ["Revisao Ciencia", "Revisão Ciência"]}
    ]


def test_a_template_without_the_placeholder_is_a_clean_failure(tmp_path: Path) -> None:
    assert _BINARY is not None
    completed = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "check", str(tmp_path), "--require-spec", "docs/types.md"],
        capture_output=True,
        check=False,
        encoding="utf-8",
    )

    assert completed.returncode == 1
    assert "must contain {slug}" in completed.stderr


def test_frontmatter_json_has_one_spelling_in_the_binary_and_every_python_record(
    tmp_path: Path,
) -> None:
    # UTF-16 order puts U+10000 (a 0xD800 surrogate pair) before U+FF21;
    # code-point order, which Python's sort_keys used, puts it after. The
    # public spelling is the compact UTF-16 one the parsed digest is taken
    # over, in every surface.
    _write(tmp_path / "a.md", "---\ntype: Note\n\uff21: bmp\n\U00010000: astral\n---\n")

    expected = '{"type":"Note","\U00010000":"astral","\uff21":"bmp"}'

    assert load_bundle(tmp_path).concepts[0].frontmatter_json == expected
    assert parse_document(tmp_path / "a.md").frontmatter_json == expected


def test_top_level_help_lists_every_command() -> None:
    assert _BINARY is not None
    completed = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "--help"], capture_output=True, check=True, encoding="utf-8"
    )

    listed = {line.split()[0] for line in completed.stdout.splitlines() if line.startswith("  ")}
    native = {
        "check",
        "search",
        "sql",
        "apply",
        "format",
        "inventory",
        "graph",
        "init",
        "duckdb",
        "schema",
        "import",
        "packs",
        "add-pack",
        "commit-msg",
        "serve",
    }
    assert native <= listed
    assert not any(name.startswith("__") for name in listed)


def test_search_prints_rows_and_full_json(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Note\n---\nintro\nthe retry budget\n")
    assert _BINARY is not None

    rows = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "search", str(tmp_path), "RETRY", "--context", "1"],
        capture_output=True,
        check=True,
        encoding="utf-8",
    )
    code, payload = _run("search", str(tmp_path), "retry", "--detail", "full")

    assert rows.stdout == "location\tsnippet\na.md#B1-B2\tintro the retry budget\n"
    assert code == 0
    assert payload["results"][0]["location"] == "a.md#B2"


def test_format_checks_then_writes_the_canonical_form(tmp_path: Path) -> None:
    document = tmp_path / "a.md"
    _write(document, "---\ntitle: T\ntype: Note\n---\n1. a\n1. b\n")

    checked, report = _run("format", str(tmp_path))
    written, _ = _run("format", str(tmp_path), "--write")

    assert (checked, report["changed_paths"], report["clean"]) == (1, ["a.md"], False)
    assert written == 0
    assert document.read_text(encoding="utf-8") == "---\ntype: Note\ntitle: T\n---\n\n1. a\n2. b\n"


def test_format_write_exits_nonzero_when_a_file_was_skipped(tmp_path: Path) -> None:
    (tmp_path / "unreadable.md").write_bytes(b"# Caf\xe9\n")

    code, payload = _run("format", str(tmp_path), "--write")

    assert code == 1
    assert payload["skipped"] == [{"path": "unreadable.md", "reason": "not UTF-8"}]


def test_import_exits_nonzero_for_a_divergent_existing_identity(tmp_path: Path) -> None:
    source = tmp_path / "source.csv"
    source.write_text("id,name\nr1,Expected\n", encoding="utf-8")
    bundle = tmp_path / "bundle"
    _write(bundle / "example" / "r1.md", "---\ntype: Example\nid: r1\nname: Different\n---\n")

    code, payload = _run(
        "import",
        str(source),
        str(bundle),
        "--type",
        "Example",
        "--id-column",
        "id",
        "--on-conflict",
        "verify-identical",
    )

    assert code == 1
    assert payload["conflicting_existing"] == ["example/r1.md"]


@pytest.mark.parametrize("schema_format", ["zod", "pydantic", "graphql"])
def test_text_schema_prints_the_service_text_with_one_trailing_newline(
    tmp_path: Path, schema_format: str
) -> None:
    _write(tmp_path / "concept.md", "---\ntype: Example\nname: value\n---\nBody\n")
    assert _BINARY is not None

    completed = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "schema", str(tmp_path), "--format", schema_format],
        env=_env(),
        capture_output=True,
        check=True,
        encoding="utf-8",
    )

    expected = schema_bundle(str(tmp_path), schema_format)
    assert isinstance(expected, str)
    assert completed.stdout == expected.rstrip("\n") + "\n"


def test_json_schema_is_the_service_payload(tmp_path: Path) -> None:
    _write(tmp_path / "concept.md", "---\ntype: Example\ncount: 3\n---\n")

    code, payload = _run("schema", str(tmp_path), "--infer-types")

    assert code == 0
    assert payload == schema_bundle(str(tmp_path), infer_types=True)
    assert payload["schemas"]["Example"]["properties"]["count"]["type"] == "integer"


def test_a_schema_error_exits_nonzero_with_its_message(tmp_path: Path) -> None:
    _write(tmp_path / "concept.md", "---\ntype: Example\ncount: many\n---\n")
    assert _BINARY is not None

    completed = subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "schema", str(tmp_path), "--cast", "count=integer"],
        env=_env(),
        capture_output=True,
        check=False,
        encoding="utf-8",
    )

    assert completed.returncode != 0
    assert "cannot cast 'count' to integer" in completed.stderr


def _commit_msg(path: Path, *flags: str) -> subprocess.CompletedProcess[str]:
    assert _BINARY is not None
    return subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "commit-msg", str(path), *flags],
        env=_env(),
        capture_output=True,
        check=False,
        encoding="utf-8",
    )


def test_commit_msg_accepts_a_plain_message_by_default(tmp_path: Path) -> None:
    message = tmp_path / "COMMIT_EDITMSG"
    message.write_text("Plain subject\n\nBody", encoding="utf-8")

    completed = _commit_msg(message)

    assert completed.returncode == 0
    assert completed.stdout == completed.stderr == ""


def test_commit_msg_can_require_an_envelope(tmp_path: Path) -> None:
    message = tmp_path / "COMMIT_EDITMSG"
    message.write_text("Plain subject\n\nBody", encoding="utf-8")

    completed = _commit_msg(message, "--require-envelope")

    assert completed.returncode == 1
    assert completed.stderr == (
        f"{message}:3: GIT_MESSAGE_ENVELOPE_REQUIRED: "
        "repository policy requires an OKF commit envelope\n"
    )


def test_commit_msg_reports_a_structural_error_and_an_unreadable_file(tmp_path: Path) -> None:
    message = tmp_path / "COMMIT_EDITMSG"
    message.write_text("Subject\n\n--- okf\ntype: Change\n", encoding="utf-8")

    unterminated = _commit_msg(message)
    missing = _commit_msg(tmp_path / "missing")

    assert unterminated.returncode == 1
    assert "GIT_MESSAGE_UNTERMINATED_ENVELOPE" in unterminated.stderr
    assert missing.returncode == 1
    assert "cannot read" in missing.stderr


def _run_raw(*args: str) -> subprocess.CompletedProcess[str]:
    assert _BINARY is not None
    return subprocess.run(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), *args],
        env=_env(),
        capture_output=True,
        check=False,
        encoding="utf-8",
    )


def test_serve_stdio_rejects_http_flags() -> None:
    completed = _run_raw("serve", "--transport", "stdio", "--port", "9000")
    assert completed.returncode != 0
    assert "--transport http" in completed.stderr


def test_apply_rejects_simultaneous_sql_and_shorthand(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Note\nstatus: draft\n---\n")
    completed = _run_raw(
        "apply",
        str(tmp_path),
        "--sql",
        "UPDATE Note SET status = 'final'",
        "--type",
        "Note",
        "--field",
        "status",
        "--from",
        "draft",
        "--to",
        "final",
    )
    assert completed.returncode != 0
    assert completed.stderr


def test_init_write_infer_schema_collision_writes_nothing(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", '---\ntype: Revisao Ciencia\ncount: "1"\n---\n')
    _write(tmp_path / "b.md", '---\ntype: Revisão Ciência\ncount: "2"\n---\n')
    _write(tmp_path / "c.md", '---\ntype: Note\ncount: "3"\n---\n')

    code, payload = _run(
        "init",
        str(tmp_path),
        "--spec-template",
        "docs/{slug}.md",
        "--write",
        "--infer-schema",
    )

    assert code == 1
    assert payload["specs"]["collisions"]
    assert payload["schemas"]["collisions"]
    assert not (tmp_path / "docs").exists()


def test_check_rejects_normative_spec_without_require_spec(tmp_path: Path) -> None:
    _write(tmp_path / "a.md", "---\ntype: Note\n---\n")
    completed = _run_raw("check", str(tmp_path), "--normative-spec")
    assert completed.returncode != 0
    assert "--require-spec" in completed.stderr


@pytest.mark.parametrize(
    "flags",
    [
        ("--format", "graphql", "--relational-schema", "okf.schema.sql"),
        ("--format", "graphql", "--refs", "embed"),
        ("--format", "graphql", "--refs", "key"),
        ("--format", "json", "--zod-import", "astro"),
        ("--format", "json", "--zod-import", "zod"),
        ("--format", "json", "--refs", "embed"),
    ],
)
def test_schema_rejects_invalid_option_combinations(tmp_path: Path, flags: tuple[str, ...]) -> None:
    _write(tmp_path / "a.md", "---\ntype: Note\n---\n")
    completed = _run_raw("schema", str(tmp_path), *flags)
    assert completed.returncode != 0
    assert completed.stderr
    if flags == ("--format", "graphql", "--refs", "embed"):
        assert "GraphQL" in completed.stderr
