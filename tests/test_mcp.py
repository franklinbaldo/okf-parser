"""RFC 0008 effect-aware MCP profile, served natively by ``okf-parser serve``.

The tests drive the real binary over stdio; every tool is answered natively,
and ``schema`` answers what the Python service returns for the same bundle.
"""

from __future__ import annotations

import http.client
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import TYPE_CHECKING, Any, Self

import pytest

from okf_parser.rust_core import packaged_rust_core
from okf_parser.service import schema_bundle

if TYPE_CHECKING:
    from types import TracebackType

_CONFIGURED = os.environ.get("OKF_CORE")
_BINARY = Path(_CONFIGURED) if _CONFIGURED else packaged_rust_core()
native = pytest.mark.skipif(_BINARY is None, reason="the native okf-parser binary is not built")

type JsonObject = dict[str, Any]
"""A decoded JSON-RPC object; its shape is what the tests assert."""

DEFAULT_TOOLS = {
    "check",
    "search",
    "sql",
    "inventory",
    "graph",
    "schema",
    "format_check",
    "apply_preview",
    "init_preview",
    "import_preview",
}
WRITE_TOOLS = {
    "format_write",
    "apply_write",
    "init_write",
    "import_write",
    "duckdb_export",
}


class McpSession:
    """A minimal newline-delimited JSON-RPC client for one ``serve`` process."""

    def __init__(self, *flags: str) -> None:
        """Start the server; the handshake happens on ``__enter__``."""
        assert _BINARY is not None
        self._process = subprocess.Popen(  # noqa: S603 - fixed argv to the binary under test
            [str(_BINARY), "serve", *flags],
            env={**os.environ, "OKF_PYTHON": sys.executable},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self._next_id = 0

    def __enter__(self) -> Self:
        """Complete the MCP initialize handshake."""
        self.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "okf-parser-tests", "version": "0"},
            },
        )
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        """Close stdin so the server exits, then reap it."""
        assert self._process.stdin is not None
        self._process.stdin.close()
        self._process.wait(timeout=10)

    def _send(self, message: JsonObject) -> None:
        assert self._process.stdin is not None
        self._process.stdin.write(json.dumps(message) + "\n")
        self._process.stdin.flush()

    def request(self, method: str, params: JsonObject) -> JsonObject:
        """Send one request and return its ``result``."""
        self._next_id += 1
        self._send({"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params})
        assert self._process.stdout is not None
        while True:
            response = json.loads(self._process.stdout.readline())
            if response.get("id") == self._next_id:
                assert "error" not in response, response
                return response["result"]

    def tools(self) -> dict[str, JsonObject]:
        """List the served tools by name."""
        return {tool["name"]: tool for tool in self.request("tools/list", {})["tools"]}

    def call(self, name: str, arguments: JsonObject) -> JsonObject:
        """Call one tool and return the raw ``CallToolResult``."""
        return self.request("tools/call", {"name": name, "arguments": arguments})


def _annotation_tuple(tool: JsonObject) -> tuple[object, object, object, object]:
    annotations = tool["annotations"]
    return (
        annotations.get("readOnlyHint"),
        annotations.get("destructiveHint"),
        annotations.get("idempotentHint"),
        annotations.get("openWorldHint"),
    )


def _properties(tool: JsonObject) -> JsonObject:
    return tool["inputSchema"]["properties"]


@native
def test_default_mcp_profile_exposes_previews_but_no_commit_tools() -> None:
    with McpSession() as session:
        assert set(session.tools()) == DEFAULT_TOOLS


@native
def test_allow_write_profile_adds_exactly_the_commit_tools() -> None:
    with McpSession("--allow-write") as session:
        assert set(session.tools()) == DEFAULT_TOOLS | WRITE_TOOLS


@native
def test_mcp_public_schemas_keep_aliases_and_preview_write_pairs_match() -> None:
    with McpSession("--allow-write") as session:
        tools = session.tools()

    apply_properties = _properties(tools["apply_preview"])
    assert {
        key: value
        for key, value in _properties(tools["apply_write"]).items()
        if key != "expected_preview_token"
    } == apply_properties
    assert {"from", "type", "spec_template"} <= set(apply_properties)
    assert "from_" not in apply_properties
    assert "write" not in apply_properties
    assert "expected_preview_token" not in apply_properties

    assert tools["init_preview"]["inputSchema"] == tools["init_write"]["inputSchema"]
    assert "write" not in _properties(tools["init_preview"])

    preview_properties = _properties(tools["import_preview"])
    write_properties = _properties(tools["import_write"])
    assert "expected_preview_token" not in preview_properties
    assert {
        key: value for key, value in write_properties.items() if key != "expected_preview_token"
    } == preview_properties
    assert preview_properties["on_conflict"]["enum"] == ["skip", "verify-identical"]

    assert "classify" in _properties(tools["check"])
    assert "digests" in _properties(tools["inventory"])
    assert _properties(tools["schema"])["format"]["enum"] == ["json", "zod", "pydantic", "graphql"]
    assert "spec_template" in _properties(tools["duckdb_export"])


@native
def test_search_answers_rows_as_text_and_full_results_as_structure(tmp_path: Path) -> None:
    (tmp_path / "a.md").write_text("---\ntype: Note\n---\nretry budget\n", encoding="utf-8")
    with McpSession() as session:
        rows = session.call("search", {"path": str(tmp_path), "query": "retry"})
        full = session.call(
            "search", {"path": str(tmp_path), "query": "retry", "detail": "full", "type": "Note"}
        )

    assert rows["isError"] is False
    assert rows["content"][0]["text"] == "location\tsnippet\na.md#B1\tretry budget"
    assert full["structuredContent"]["results"][0]["concept_type"] == "Note"


@native
def test_format_tools_check_and_write_natively(tmp_path: Path) -> None:
    document = tmp_path / "a.md"
    document.write_text("---\ntype: Note\n---\n\n*   item\n", encoding="utf-8")
    with McpSession("--allow-write") as session:
        checked = session.call("format_check", {"path": str(tmp_path)})
        written = session.call("format_write", {"path": str(tmp_path)})

    assert checked["structuredContent"]["changed_paths"] == ["a.md"]
    assert checked["structuredContent"]["succeeded"] is False
    assert written["structuredContent"]["succeeded"] is True
    assert document.read_text(encoding="utf-8") == "---\ntype: Note\n---\n\n- item\n"


@native
def test_import_preview_binds_the_write_with_its_token(tmp_path: Path) -> None:
    source = tmp_path / "source.csv"
    source.write_text("id,name\nr1,Ana\n", encoding="utf-8")
    arguments = {"source": str(source), "path": str(tmp_path / "b"), "type": "Pessoa"}
    with McpSession("--allow-write") as session:
        preview = session.call("import_preview", {**arguments, "id_column": "id"})
        token = preview["structuredContent"]["preview_token"]
        stale = session.call(
            "import_write", {**arguments, "id_column": "id", "expected_preview_token": "0"}
        )
        written = session.call(
            "import_write", {**arguments, "id_column": "id", "expected_preview_token": token}
        )

    assert preview["structuredContent"]["would_create"] == ["pessoa/r1.md"]
    assert stale["isError"] is True
    assert written["structuredContent"]["created"] == ["pessoa/r1.md"]


@native
def test_mcp_effect_annotations_describe_maximum_possible_effect() -> None:
    with McpSession("--allow-write") as session:
        tools = session.tools()
    expected = {
        "check": (True, False, True, False),
        "search": (True, False, True, False),
        "sql": (True, False, True, False),
        "inventory": (True, False, True, False),
        "graph": (True, False, True, False),
        "schema": (False, True, False, True),
        "format_check": (True, False, True, False),
        "apply_preview": (True, False, True, False),
        "init_preview": (True, False, True, False),
        "import_preview": (True, False, True, True),
        "format_write": (False, True, True, False),
        "apply_write": (False, True, False, False),
        "init_write": (False, False, True, False),
        "import_write": (False, True, False, True),
        "duckdb_export": (False, True, False, True),
    }

    assert {name: _annotation_tuple(tool) for name, tool in tools.items()} == expected


def _bundle(root: Path) -> Path:
    (root / "a.md").write_text("---\ntype: Node\n---\n[B](b.md)\n", encoding="utf-8")
    (root / "b.md").write_text("---\ntype: Node\n---\n", encoding="utf-8")
    return root


@native
def test_native_graph_tool_summarizes_the_bundle(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        result = session.call("graph", {"path": str(bundle)})

    assert result["isError"] is False
    assert result["structuredContent"] == {
        "root": str(bundle.resolve()),
        "nodes": 2,
        "edges": 1,
        "weakly_connected_components": 1,
        "strongly_connected_components": 2,
        "directed_acyclic": True,
    }


@native
def test_native_inventory_tool_counts_types(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        result = session.call("inventory", {"path": str(bundle)})

    assert result["isError"] is False
    assert result["structuredContent"] == {
        "root": str(bundle.resolve()),
        "types": [{"concept_type": "Node", "concept_count": 2}],
    }


@native
def test_duckdb_export_is_native_and_answers_a_collision_as_data(tmp_path: Path) -> None:
    (tmp_path / "bundle").mkdir()
    bundle = _bundle(tmp_path / "bundle")
    arguments = {"path": str(bundle), "database": str(tmp_path / "knowledge.duckdb")}

    with McpSession("--allow-write") as session:
        exported = session.call("duckdb_export", arguments)
        refused = session.call("duckdb_export", arguments)

    assert exported["isError"] is False
    assert exported["structuredContent"]["concept_count"] == 2
    assert refused["isError"] is False
    assert refused["structuredContent"]["existing_tables"] == [
        "concepts",
        "links",
        "reserved",
        "diagnostics",
    ]
    assert "--overwrite" in refused["structuredContent"]["error"]


@native
def test_sql_answers_rows_and_caps_them(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        tools = session.tools()
        answered = session.call(
            "sql", {"path": str(bundle), "query": "SELECT concept_id FROM concepts ORDER BY 1"}
        )
        capped = session.call("sql", {"path": str(bundle), "query": "FROM concepts", "limit": 1})
        refused = session.call("sql", {"path": str(bundle), "query": "DROP TABLE concepts"})

    assert _annotation_tuple(tools["sql"]) == (True, False, True, False)
    assert answered["structuredContent"]["rows"] == [["a"], ["b"]]
    assert capped["structuredContent"]["truncated"] is True
    assert refused["isError"] is True
    assert "one read-only query" in refused["content"][0]["text"]


@native
def test_check_validates_a_relational_schema_natively(tmp_path: Path) -> None:
    (tmp_path / "a.md").write_text("---\ntype: Node\nkey: k\n---\n", encoding="utf-8")
    (tmp_path / "b.md").write_text("---\ntype: Node\nkey: k\n---\n", encoding="utf-8")
    (tmp_path / "okf.schema.sql").write_text(
        "CREATE TABLE Node (key VARCHAR UNIQUE);", encoding="utf-8"
    )

    with McpSession() as session:
        result = session.call(
            "check", {"path": str(tmp_path), "relational_schema": "okf.schema.sql"}
        )

    assert result["isError"] is False
    assert result["structuredContent"]["conformant"] is False
    assert [item["code"] for item in result["structuredContent"]["diagnostics"]] == ["OKF021"]


@native
def test_schema_tool_answers_the_service_payload(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        result = session.call("schema", {"path": str(bundle)})

    assert result["isError"] is False
    assert result["structuredContent"] == schema_bundle(str(bundle))


@native
def test_tool_failure_is_a_tool_error_not_a_crash(tmp_path: Path) -> None:
    with McpSession() as session:
        failed = session.call("check", {"path": str(tmp_path / "missing")})
        recovered = session.call("check", {"path": str(_bundle(tmp_path))})

    assert failed["isError"] is True
    assert "not a directory" in failed["content"][0]["text"]
    assert recovered["isError"] is False


@native
@pytest.mark.parametrize("schema_format", ["zod", "pydantic", "graphql"])
def test_text_schema_result_stays_text(tmp_path: Path, schema_format: str) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        result = session.call("schema", {"path": str(bundle), "format": schema_format})

    assert result["isError"] is False
    assert "structuredContent" not in result
    assert result["content"][0]["text"] == schema_bundle(str(bundle), schema_format)


@native
def test_schema_error_is_a_tool_error(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)

    with McpSession() as session:
        result = session.call("schema", {"path": str(bundle), "cast": ["x=nonsense"]})

    assert result["isError"] is True
    assert "invalid cast" in result["content"][0]["text"]


@native
@pytest.mark.parametrize(
    ("tool", "arguments"),
    [
        ("apply_preview", {"path": ".", "write": True}),
        ("graph", {"path": ".", "bogus": 1}),
    ],
    ids=["preview", "read"],
)
def test_unknown_argument_is_rejected_at_the_native_boundary(
    tool: str, arguments: JsonObject
) -> None:
    with McpSession("--allow-write") as session:
        result = session.call(tool, arguments)

    assert result["isError"] is True
    assert "unknown field" in result["content"][0]["text"]


@native
def test_defaulted_scalars_keep_concrete_non_nullable_schemas() -> None:
    with McpSession("--allow-write") as session:
        tools = session.tools()

    assert _properties(tools["inventory"])["digests"] == {"type": "boolean", "default": False}
    export = _properties(tools["duckdb_export"])
    assert export["database"] == {"type": "string", "default": "knowledge.duckdb"}
    assert export["schema"] == {"type": "string", "default": "okf"}
    assert export["overwrite"] == {"type": "boolean", "default": False}
    for tool in tools.values():
        assert tool["inputSchema"]["additionalProperties"] is False, tool["name"]


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def _initialize_over_http(port: int, host_header: str) -> int:
    """POST an MCP initialize with a chosen ``Host`` header; return the HTTP status."""
    body = json.dumps(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "okf-parser-tests", "version": "0"},
            },
        }
    )
    deadline = time.monotonic() + 10
    while True:
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            connection.putrequest("POST", "/mcp", skip_host=True)
            connection.putheader("Host", host_header)
            connection.putheader("Content-Type", "application/json")
            connection.putheader("Accept", "application/json, text/event-stream")
            connection.putheader("Content-Length", str(len(body)))
            connection.endheaders(body.encode())
            return connection.getresponse().status
        except ConnectionRefusedError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.05)
        finally:
            connection.close()


@native
@pytest.mark.parametrize(
    ("flags", "expected"),
    [((), 403), (("--allowed-host", "svc.example.com"), 200)],
    ids=["rejected-by-default", "allowed-explicitly"],
)
def test_http_host_validation_is_separate_from_the_bind_address(
    flags: tuple[str, ...], expected: int
) -> None:
    assert _BINARY is not None
    port = _free_port()
    server = subprocess.Popen(  # noqa: S603 - fixed argv to the binary under test
        [str(_BINARY), "serve", "--transport", "http", "--port", str(port), *flags],
        env={**os.environ, "OKF_PYTHON": sys.executable},
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        assert _initialize_over_http(port, "svc.example.com") == expected
        assert _initialize_over_http(port, f"127.0.0.1:{port}") == 200
    finally:
        server.terminate()
        server.wait(timeout=10)


@native
def test_mcp_rejects_invalid_option_combinations(tmp_path: Path) -> None:
    bundle = _bundle(tmp_path)
    with McpSession("--allow-write") as session:
        both_apply_preview = session.call(
            "apply_preview",
            {
                "path": str(bundle),
                "sql": "UPDATE Node SET title = 'x'",
                "type": "Node",
                "field": "title",
                "from": "a",
                "to": "b",
            },
        )
        both_apply_write = session.call(
            "apply_write",
            {
                "path": str(bundle),
                "sql": "UPDATE Node SET title = 'x'",
                "type": "Node",
            },
        )
        normative_check = session.call("check", {"path": str(bundle), "normative_spec": True})
        import_conflict = session.call(
            "import_preview",
            {
                "source": "missing.csv",
                "path": str(bundle),
                "type": "Node",
                "overwrite": True,
                "on_conflict": "verify-identical",
            },
        )
        graphql_rel = session.call(
            "schema",
            {"path": str(bundle), "format": "graphql", "relational_schema": "okf.schema.sql"},
        )
        graphql_embed = session.call(
            "schema",
            {"path": str(bundle), "format": "graphql", "refs": "embed"},
        )
        graphql_key = session.call(
            "schema",
            {"path": str(bundle), "format": "graphql", "refs": "key"},
        )
        json_astro = session.call(
            "schema",
            {"path": str(bundle), "format": "json", "zod_import": "astro"},
        )
        json_zod = session.call(
            "schema",
            {"path": str(bundle), "format": "json", "zod_import": "zod"},
        )
        import_preview_skip = session.call(
            "import_preview",
            {
                "source": "missing.csv",
                "path": str(bundle),
                "type": "Node",
                "overwrite": True,
                "on_conflict": "skip",
            },
        )
        import_write_skip = session.call(
            "import_write",
            {
                "source": "missing.csv",
                "path": str(bundle),
                "type": "Node",
                "overwrite": True,
                "on_conflict": "skip",
            },
        )
        search_zero = session.call("search", {"path": str(bundle), "query": "a", "limit": 0})
        sql_zero = session.call("sql", {"path": str(bundle), "query": "SELECT 1", "limit": 0})

    for res in (
        both_apply_preview,
        both_apply_write,
        normative_check,
        import_conflict,
        import_preview_skip,
        import_write_skip,
        graphql_rel,
        graphql_embed,
        graphql_key,
        json_astro,
        json_zod,
        search_zero,
        sql_zero,
    ):
        assert res["isError"] is True, res
    assert "GraphQL" in graphql_embed["content"][0]["text"]
    assert "mutually exclusive" in import_preview_skip["content"][0]["text"]
    assert "mutually exclusive" in import_write_skip["content"][0]["text"]
