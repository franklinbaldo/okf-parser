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
from okf_parser.rust_core import native_result, normalize_exclude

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

    def __post_init__(self) -> None:
        """Enforce envelope invariants across ordinal, size, classification, error, and digests."""
        if self.ordinal < 0:
            msg = "DocumentEnvelope.ordinal must be non-negative"
            raise ValueError(msg)
        if self.size is not None and self.size < 0:
            msg = "DocumentEnvelope.size must be non-negative"
            raise ValueError(msg)
        if self.classification == "invalid":
            if self.error is None:
                msg = "invalid DocumentEnvelope requires an error message"
                raise ValueError(msg)
            if any(
                value is not None
                for value in (
                    self.body,
                    self.frontmatter,
                    self.facts,
                    self.source_digest,
                    self.parsed_digest,
                )
            ):
                msg = "invalid DocumentEnvelope must not carry parsed payload fields"
                raise ValueError(msg)
        elif self.error is not None:
            msg = "non-invalid DocumentEnvelope must not carry an error message"
            raise ValueError(msg)
        if self.parsed_digest is not None and self.source_digest is None:
            msg = "DocumentEnvelope with parsed_digest requires source_digest"
            raise ValueError(msg)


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
    patterns = normalize_exclude(exclude)
    root = root.resolve()
    if not root.is_dir():
        msg = f"bundle root is not a directory: {root}"
        raise NotADirectoryError(msg)

    requested = frozenset(capabilities) | {IngestionCapability.IDENTITY}
    paths = discover(root, patterns)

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
    patterns = normalize_exclude(exclude)
    result = native_result("__discover", _DiscoverRequest(path=str(root), exclude=patterns))
    return tuple(root / relative for relative in _Discovered.model_validate(result).paths)


@dataclass(frozen=True, slots=True)
class _StagedRead:
    ordinal: int
    path: Path
    relative: str
    size: int
    text: str


@dataclass(frozen=True, slots=True)
class _StagedParsed:
    ordinal: int
    path: Path
    relative: str
    size: int
    parsed: ParsedText


def _ingest_batch(
    root: Path,
    paths: Sequence[Path],
    first_ordinal: int,
    requested: frozenset[IngestionCapability],
) -> Iterator[DocumentEnvelope]:
    """Stat, and when needed read and parse, one batch in path order."""
    needs_text = bool(requested - {IngestionCapability.IDENTITY})
    resolved: dict[int, DocumentEnvelope] = {}
    staged_reads: list[_StagedRead] = []
    for offset, path in enumerate(paths):
        ordinal = first_ordinal + offset
        relative = path.relative_to(root).as_posix()
        classification = "reserved" if is_reserved_document(path) else "candidate"
        size: int | None = None
        try:
            if needs_text:
                raw = path.read_bytes()
                size = len(raw)
                staged_reads.append(_StagedRead(ordinal, path, relative, size, raw.decode("utf-8")))
            else:
                size = path.stat().st_size
                resolved[ordinal] = DocumentEnvelope(ordinal, relative, size, classification)
        except (OSError, UnicodeDecodeError) as exc:
            resolved[ordinal] = _invalid(ordinal, relative, exc, size=size)

    parsed_items = parse_texts([item.text for item in staged_reads], optional=True)
    staged_parsed: list[_StagedParsed] = []
    for item, result in zip(staged_reads, parsed_items, strict=True):
        if isinstance(result, DocumentParseError):
            resolved[item.ordinal] = _invalid(item.ordinal, item.relative, result, size=item.size)
            continue
        staged_parsed.append(
            _StagedParsed(item.ordinal, item.path, item.relative, item.size, result)
        )

    facts_by_ordinal = (
        {
            item.ordinal: facts
            for item, facts in zip(
                staged_parsed,
                markdown_facts_batch([item.parsed.body for item in staged_parsed]),
                strict=True,
            )
        }
        if IngestionCapability.MARKDOWN_FACTS in requested and staged_parsed
        else {}
    )
    for item in staged_parsed:
        resolved[item.ordinal] = _envelope(
            item.ordinal,
            item.path,
            item.relative,
            item.size,
            item.parsed,
            facts_by_ordinal.get(item.ordinal),
            requested,
        )

    for offset in range(len(paths)):
        yield resolved[first_ordinal + offset]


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
        stripped = concept_type.strip() if isinstance(concept_type, str) else ""
        classification = f"typed:{stripped}" if stripped else "untyped"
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
