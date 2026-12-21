"""Find the native ``okf-parser`` binary and speak its JSON protocol.

The protocol is UTF-8 on every platform: each call pins ``encoding="utf-8"``
so the process locale (a cp1252 Windows console, say) never decides how
Markdown crosses the pipe.

The binary is the product (RFC 0024): every OKF rule lives there, and this
package is a shell over it. Each response carries a ``protocol`` version that
the models here pin, so a mismatched binary fails loudly instead of being
misread.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sysconfig
from pathlib import Path
from typing import TYPE_CHECKING, Literal

from pydantic import BaseModel, ConfigDict, JsonValue, TypeAdapter, ValidationError

from okf_parser.graph import GraphSummary
from okf_parser.models import (
    ConceptRecord,
    LinkRecord,
    MarkdownFacts,
    ReservedRecord,
    Violation,
)

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

PROTOCOL_VERSION = 1
"""The shell/binary protocol this package speaks; see ``rust-core/src/protocol.rs``."""


def _binary_name() -> str:
    return "okf-parser.exe" if os.name == "nt" else "okf-parser"


def packaged_rust_core() -> Path | None:
    """Return a native engine installed with this Python environment, when present."""
    package_local = Path(__file__).resolve().parent / "_native" / _binary_name()
    if package_local.is_file():
        return package_local

    scripts = sysconfig.get_path("scripts")
    if scripts:
        companion = Path(scripts) / _binary_name()
        if companion.is_file():
            return companion
    return None


def normalize_exclude(exclude: Sequence[str]) -> tuple[str, ...]:
    """Return exclusion patterns as a tuple, rejecting a bare string."""
    if isinstance(exclude, str):
        # A bare string is iterable and would otherwise become single-character globs.
        msg = f"exclude takes a sequence of patterns, not the single string {exclude!r}"
        raise TypeError(msg)
    return tuple(exclude)


def resolve_rust_core(
    *,
    explicit: Path | None = None,
    environ: dict[str, str] | None = None,
    path_lookup: Callable[[str], str | None] = shutil.which,
) -> Path | None:
    """Locate the native binary: explicit, packaged, ``OKF_CORE``, then ``PATH``."""
    if explicit is not None:
        return explicit

    packaged = packaged_rust_core()
    if packaged is not None:
        return packaged

    environment = os.environ if environ is None else environ
    configured = environment.get("OKF_CORE", "").strip()
    if configured:
        return Path(configured)

    resolved = path_lookup(_binary_name())
    return Path(resolved) if resolved else None


class NativeBinaryMissingError(RuntimeError):
    """No ``okf-parser`` binary could be found; the shell cannot work without it."""

    def __init__(self) -> None:
        """Say where the binary is looked for."""
        super().__init__(
            "the native okf-parser binary was not found: reinstall okf-parser, "
            "or point OKF_CORE at a built binary"
        )


def native_binary(explicit: Path | None = None) -> Path:
    """Return the binary to call, or fail: there is no Python fallback."""
    executable = resolve_rust_core(explicit=explicit)
    if executable is None:
        raise NativeBinaryMissingError
    return executable


def _run_native(
    argv: Sequence[str | Path],
    *,
    label: str,
    input_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
    try:
        completed = subprocess.run(  # noqa: S603 - fixed argv to the packaged binary
            argv,
            input=input_text,
            capture_output=True,
            check=False,
            encoding="utf-8",
            errors="strict",
        )
    except (OSError, UnicodeDecodeError) as exc:
        message = f"failed to run okf-parser {label}: {exc}"
        raise RustCoreError(message) from exc
    if completed.returncode != 0:
        message = completed.stderr.strip() or f"okf-parser {label} exited {completed.returncode}"
        raise RustCoreError(message)
    return completed


class BundleRecords(BaseModel):
    """One bundle's records, diagnostics and graph summary, as the binary loaded them."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    root: str
    concepts: tuple[ConceptRecord, ...]
    reserved: tuple[ReservedRecord, ...]
    links: tuple[LinkRecord, ...]
    diagnostics: tuple[Violation, ...]
    markdown_count: int
    graph: GraphSummary


class EngineLoad(BundleRecords):
    """``__engine-load``: a bundle's records under protocol 1."""

    protocol: Literal[1]


def rust_load_bundle(
    root: Path, executable: Path, exclude: Sequence[str] = (), *, read_concurrency: int = 32
) -> EngineLoad:
    """Run the native engine and validate its answer against the protocol."""
    if isinstance(read_concurrency, bool) or not 1 <= read_concurrency <= 256:  # noqa: PLR2004
        msg = "read_concurrency must be an integer from 1 through 256"
        raise ValueError(msg)
    command = [
        str(executable),
        "__engine-load",
        str(root),
        "--read-concurrency",
        str(read_concurrency),
    ]
    for pattern in normalize_exclude(exclude):
        command.extend(("--exclude", pattern))
    completed = _run_native(command, label="__engine-load")
    try:
        return EngineLoad.model_validate_json(completed.stdout)
    except ValidationError as exc:
        message = f"invalid okf load response (protocol {PROTOCOL_VERSION} expected): {exc}"
        raise RustCoreError(message) from exc


type ErrorKind = Literal[
    "request",
    "spec_template",
    "declared_schema",
    "relational_schema",
    "query",
    "io",
    "schema_cast",
    "schema_name_collision",
    "graphql_name_collision",
    "schema_reference",
    "projection",
    "schema_export",
]


class NativeError(BaseModel):
    """Why the binary could not answer a command.

    ``request`` means the request is invalid for this bundle (the caller's
    fault); ``spec_template`` is the request error of a specification
    template without ``{slug}``; ``declared_schema`` and
    ``relational_schema`` are a trusted SQL file that failed or declares
    nothing usable; ``query`` is a ``Bundle.sql()`` query that is not one
    valid read-only query; ``io`` means the filesystem or DuckDB failed underneath
    the command.
    """

    model_config = ConfigDict(frozen=True, extra="forbid")

    kind: ErrorKind
    message: str


class NativeSuccess(BaseModel):
    """A command's successful answer under protocol 1."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    protocol: Literal[1]
    result: dict[str, JsonValue]


class NativeFailure(BaseModel):
    """A command's error answer under protocol 1."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    protocol: Literal[1]
    error: NativeError


type NativeResponse = NativeSuccess | NativeFailure
_NATIVE_RESPONSE_ADAPTER: TypeAdapter[NativeResponse] = TypeAdapter(NativeResponse)


def call_native(command: str, request: BaseModel, executable: Path | None = None) -> NativeResponse:
    """Send one JSON request to a hidden binary command and validate the answer."""
    completed = _run_native(
        [str(native_binary(executable)), command],
        label=command,
        input_text=request.model_dump_json(),
    )
    try:
        return _NATIVE_RESPONSE_ADAPTER.validate_json(completed.stdout)
    except ValidationError as exc:
        message = (
            f"invalid okf-parser {command} response (protocol {PROTOCOL_VERSION} expected): {exc}"
        )
        raise RustCoreError(message) from exc


class RustCoreError(RuntimeError):
    """The optional Rust core failed or returned an invalid response."""


def native_result(
    command: str,
    request: BaseModel,
    errors: Mapping[ErrorKind, Callable[[str], Exception]] | None = None,
    *,
    executable: Path | None = None,
) -> dict[str, JsonValue]:
    """Answer one request, or raise its error.

    The error becomes the exception ``errors`` maps its kind to; unmapped, a
    ``request`` error is a ``ValueError`` and any other a ``RustCoreError``.
    """
    response = (
        call_native(command, request)
        if executable is None
        else call_native(command, request, executable=executable)
    )
    match response:
        case NativeFailure(error=error):
            raise_as = (errors or {}).get(error.kind)
            if raise_as is not None:
                raise raise_as(error.message)
            if error.kind == "request":
                raise ValueError(error.message)
            raise RustCoreError(error.message)
        case NativeSuccess(result=result):
            return result


class _FactsItem(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid", strict=True)

    links: tuple[str, ...]
    headings: tuple[tuple[int, str], ...]


_FACTS_ADAPTER: TypeAdapter[tuple[_FactsItem, ...]] = TypeAdapter(tuple[_FactsItem, ...])


def rust_markdown_facts_batch(bodies: Sequence[str], executable: Path) -> tuple[MarkdownFacts, ...]:
    """Extract Markdown facts in one coarse Rust subprocess invocation."""
    completed = _run_native(
        [executable, "__engine-facts"],
        label="__engine-facts",
        input_text=json.dumps({"documents": bodies}, ensure_ascii=False),
    )
    try:
        items = _FACTS_ADAPTER.validate_json(completed.stdout)
        if len(items) != len(bodies):
            msg = "response cardinality does not match request"
            raise RustCoreError(msg)
        return tuple(MarkdownFacts(links=item.links, headings=item.headings) for item in items)
    except (ValidationError, ValueError) as exc:
        msg = f"invalid okf-core response: {exc}"
        raise RustCoreError(msg) from exc
