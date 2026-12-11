"""Capability-driven ordered ingestion for large Markdown corpora."""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from typing import TYPE_CHECKING

from pydantic import BaseModel, ConfigDict

from okf_parser.parser import (
    DocumentParseError,
    MarkdownFacts,
    ParsedText,
    is_reserved_document,
    markdown_facts_batch,
    parse_texts,
)
from okf_parser.rust_core import native_result

if TYPE_CHECKING:
    from collections.abc import Iterator, Sequence
    from pathlib import Path

    from okf_parser.models import YamlValue

_BATCH = 256
"""Documents parsed per native call: bounded memory, few subprocesses."""


class IngestionCapability(StrEnum):
    """Per-document work requested by an ingestion consumer."""

    IDENTITY = "identity"
    BODY = "body"
    FRONTMATTER = "frontmatter"
    MARKDOWN_FACTS = "markdown_facts"
    DIGESTS = "digests"


@dataclass(frozen=True, slots=True)
class DocumentEnvelope:
    """One deterministic ingestion result, projected to requested capabilities."""

    ordinal: int
    path: str
    size: int | None
    classification: str
    body: str | None = None
    frontmatter: dict[str, YamlValue] | None = None
    facts: MarkdownFacts | None = None
    source_digest: str | None = None
    parsed_digest: str | None = None
    error: str | None = None


def ingest_documents(
    root: Path,
    capabilities: Sequence[IngestionCapability] = (IngestionCapability.IDENTITY,),
    exclude: Sequence[str] = (),
) -> Iterator[DocumentEnvelope]:
    """Yield Markdown documents in deterministic path order with projection pushdown.

    An identity-only request performs discovery and stat calls but does not open or
    decode file contents. Other capabilities read each file once and reuse the same
    decoded text and frontmatter boundary result.
    """
    root = root.resolve()
    if not root.is_dir():
        msg = f"bundle root is not a directory: {root}"
        raise NotADirectoryError(msg)

    if isinstance(exclude, str):
        # A bare string is iterable, so it would otherwise become one
        # single-character pattern per letter and quietly exclude nothing.
        msg = f"exclude takes a sequence of patterns, not the single string {exclude!r}"
        raise TypeError(msg)

    requested = frozenset(capabilities) | {IngestionCapability.IDENTITY}
    paths = discover(root, exclude)

    for start in range(0, len(paths), _BATCH):
        yield from _ingest_batch(root, paths[start : start + _BATCH], start, requested)


class _DiscoverRequest(BaseModel):
    model_config = ConfigDict(frozen=True)

    path: str
    exclude: tuple[str, ...]


class _Discovered(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    paths: tuple[str, ...]


def discover(root: Path, exclude: Sequence[str] = ()) -> tuple[Path, ...]:
    """Every Markdown file a bundle load reads, in path order.

    The binary walks it: symlinks and tool directories (``.git``,
    ``.venv``, ``node_modules``...) are skipped, and ``.okfignore`` plus
    ``exclude`` apply with ``.gitignore`` syntax, where the rule nearest a
    path decides, so ``!vendor/knowledge`` re-includes below ``vendor``. An
    unreadable ``.okfignore`` is a ``ValueError`` naming it.
    """
    result = native_result("__discover", _DiscoverRequest(path=str(root), exclude=tuple(exclude)))
    return tuple(root / relative for relative in _Discovered.model_validate(result).paths)


def _ingest_batch(
    root: Path,
    paths: Sequence[Path],
    first_ordinal: int,
    requested: frozenset[IngestionCapability],
) -> Iterator[DocumentEnvelope]:
    """Stat, and when needed read and parse, one batch in path order."""
    needs_text = bool(requested - {IngestionCapability.IDENTITY})
    envelopes: list[DocumentEnvelope | None] = []
    texts: list[tuple[int, int, str]] = []
    for offset, path in enumerate(paths):
        relative = path.relative_to(root).as_posix()
        classification = "reserved" if is_reserved_document(path) else "candidate"
        size: int | None = None
        try:
            size = path.stat().st_size
            if needs_text:
                texts.append((offset, size, path.read_bytes().decode("utf-8")))
                envelopes.append(None)
            else:
                envelopes.append(
                    DocumentEnvelope(first_ordinal + offset, relative, size, classification)
                )
        except (OSError, UnicodeDecodeError) as exc:
            envelopes.append(_invalid(first_ordinal + offset, relative, exc, size=size))

    parsed = parse_texts([text for _, _, text in texts], optional=True)
    valid_offsets: list[int] = []
    bodies: list[str] = []
    valid_results: dict[int, tuple[int, ParsedText]] = {}
    for (offset, size, _), result in zip(texts, parsed, strict=True):
        if isinstance(result, DocumentParseError):
            path = paths[offset]
            relative = path.relative_to(root).as_posix()
            envelopes[offset] = _invalid(first_ordinal + offset, relative, result, size=size)
            continue
        valid_offsets.append(offset)
        bodies.append(result.body)
        valid_results[offset] = (size, result)

    facts_by_offset = (
        dict(zip(valid_offsets, markdown_facts_batch(bodies), strict=True))
        if IngestionCapability.MARKDOWN_FACTS in requested and valid_offsets
        else {}
    )
    for offset in valid_offsets:
        size, result = valid_results[offset]
        path = paths[offset]
        relative = path.relative_to(root).as_posix()
        envelopes[offset] = _envelope(
            first_ordinal + offset,
            path,
            relative,
            size,
            result,
            facts_by_offset.get(offset),
            requested,
        )

    resolved: list[DocumentEnvelope] = []
    for envelope in envelopes:
        if envelope is None:
            msg = "ingestion batch left an unpopulated document envelope"
            raise RuntimeError(msg)
        resolved.append(envelope)
    yield from resolved


def _invalid(
    ordinal: int,
    relative: str,
    error: Exception,
    *,
    size: int | None = None,
) -> DocumentEnvelope:
    return DocumentEnvelope(
        ordinal=ordinal, path=relative, size=size, classification="invalid", error=str(error)
    )


def _envelope(  # noqa: PLR0913 - one document's already-computed parts
    ordinal: int,
    path: Path,
    relative: str,
    size: int,
    parsed: ParsedText,
    facts: MarkdownFacts | None,
    requested: frozenset[IngestionCapability],
) -> DocumentEnvelope:
    frontmatter = parsed.frontmatter
    classification = "reserved"
    if not is_reserved_document(path):
        concept_type = None if frontmatter is None else frontmatter.get("type")
        classification = (
            f"typed:{concept_type}" if isinstance(concept_type, str) and concept_type else "untyped"
        )
    wants_digests = IngestionCapability.DIGESTS in requested
    return DocumentEnvelope(
        ordinal=ordinal,
        path=relative,
        size=size,
        classification=classification,
        body=parsed.body if IngestionCapability.BODY in requested else None,
        frontmatter=frontmatter if IngestionCapability.FRONTMATTER in requested else None,
        facts=facts,
        source_digest=parsed.source_digest if wants_digests else None,
        parsed_digest=parsed.parsed_digest if wants_digests else None,
    )
