"""Small immutable domain records used by the parser and validator."""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import Literal, Self

from pydantic import BaseModel, ConfigDict, TypeAdapter, model_validator

from okf_parser.digests import canonical_json

type YamlValue = str | None | list[YamlValue] | dict[str, YamlValue]
"""OKF frontmatter with mapping/list structure and scalar spelling preserved."""

FRONTMATTER_ADAPTER: TypeAdapter[dict[str, YamlValue]] = TypeAdapter(dict[str, YamlValue])
"""Validates a loaded YAML mapping before any other code touches it."""


_MAX_HEADING_LEVEL = 6


@dataclass(frozen=True, slots=True)
class MarkdownFacts:
    """CommonMark facts collected from one parser pass."""

    links: tuple[str, ...]
    headings: tuple[tuple[int, str], ...]

    def __post_init__(self) -> None:
        """Reject heading levels outside the CommonMark 1..6 range."""
        for level, _text in self.headings:
            if isinstance(level, bool) or not 1 <= level <= _MAX_HEADING_LEVEL:
                msg = f"Markdown heading level must be in 1..{_MAX_HEADING_LEVEL}, got {level!r}"
                raise ValueError(msg)


class Severity(StrEnum):
    """A diagnostic's effect on conformance."""

    ERROR = "error"
    WARNING = "warning"


class Violation(BaseModel):
    """One deterministic bundle diagnostic."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    code: str
    severity: Severity
    path: str
    message: str


class ConceptRecord(BaseModel):
    """One parsed OKF concept document."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    concept_id: str
    logical_key: str
    path: str
    concept_type: str
    title: str | None
    description: str | None
    source_digest: str
    parsed_digest: str
    frontmatter_json: str
    body: str

    @property
    def frontmatter(self) -> dict[str, YamlValue]:
        """Return the validated structured frontmatter represented by this record."""
        return FRONTMATTER_ADAPTER.validate_json(self.frontmatter_json, strict=True)


class ReservedRecord(BaseModel):
    """One reserved index.md or log.md document."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    path: str
    filename: Literal["index.md", "log.md"]
    body: str


class LinkRecord(BaseModel):
    """One local Markdown relationship originating in a concept."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    source_id: str
    raw_target: str
    target_id: str | None
    exists: bool
    origin: Literal["body"]
    """Producing mechanism, e.g. ``"body"``. Always category ``structural``
    (RFC 0022): a navigation link, never a semantic, epistemic, or
    provenance assertion. Consumers must not infer such meaning from it."""

    @model_validator(mode="after")
    def _validate_target_existence(self) -> Self:
        if not self.exists and self.target_id is not None:
            msg = "non-existent LinkRecord must have target_id=None"
            raise ValueError(msg)
        return self


class ParsedDocument(BaseModel):
    """Result of parsing one concept without applying semantic rules."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    path: Path
    frontmatter: dict[str, YamlValue]
    body: str
    source_digest: str
    parsed_digest: str

    @property
    def concept_type(self) -> str:
        """The normalized producer-defined type, empty when absent or not a string."""
        value = self.frontmatter.get("type")
        return value.strip() if isinstance(value, str) else ""

    @property
    def title(self) -> str | None:
        """The optional human-readable title."""
        return self._string_field("title")

    @property
    def description(self) -> str | None:
        """The optional human-readable description."""
        return self._string_field("description")

    @property
    def frontmatter_json(self) -> str:
        """The frontmatter's one public JSON spelling: compact, UTF-16 key order.

        The same JCS bytes the parsed digest is taken over, and what the binary
        emits for ``ConceptRecord.frontmatter_json``.
        """
        return canonical_json(self.frontmatter)

    def _string_field(self, field: str) -> str | None:
        value = self.frontmatter.get(field)
        return value if isinstance(value, str) else None


class ValidationReport(BaseModel):
    """Aggregate result for every Markdown file below one path."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    root: Path
    markdown_count: int
    concept_count: int
    reserved_count: int
    violations: tuple[Violation, ...]

    @model_validator(mode="after")
    def _validate_counts(self) -> Self:
        if self.markdown_count < 0 or self.concept_count < 0 or self.reserved_count < 0:
            msg = "ValidationReport counts must be non-negative"
            raise ValueError(msg)
        return self

    @property
    def is_conformant(self) -> bool:
        """Whether every Markdown file satisfies its OKF v0.2 rules."""
        return not any(item.severity is Severity.ERROR for item in self.violations)
