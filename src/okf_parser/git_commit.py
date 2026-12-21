"""Subject-first OKF commit messages, parsed and formatted by the native engine.

``okf_engine::git_commit`` owns the grammar; ``okf-parser commit-msg PATH``
is the hook. This module is the Python API over the same code.
"""

from __future__ import annotations

from dataclasses import dataclass
from types import MappingProxyType
from typing import TYPE_CHECKING, Self, cast

from pydantic import BaseModel, ConfigDict, TypeAdapter, ValidationError, model_validator

from okf_parser.models import YamlValue
from okf_parser.rust_core import native_result

if TYPE_CHECKING:
    from collections.abc import Mapping


class GitCommitMessageError(ValueError):
    """Report a structural error in a subject-first OKF commit message."""

    def __init__(self, code: str, message: str, *, line: int | None = None) -> None:
        """Store a stable error code and optional source line."""
        super().__init__(message)
        self.code = code
        self.line = line


@dataclass(frozen=True, slots=True)
class GitCommitMessage:
    """Canonical projection of one valid UTF-8 Git commit message."""

    subject: str
    authored_metadata: Mapping[str, YamlValue]
    effective_frontmatter: Mapping[str, YamlValue]
    body: str
    has_envelope: bool
    source_digest: str
    parsed_digest: str

    def __post_init__(self) -> None:
        """Enforce envelope/type invariants and expose read-only mapping views."""
        if not self.has_envelope and self.authored_metadata:
            code = "GIT_MESSAGE_ENVELOPE_REQUIRED"
            msg = "authored_metadata cannot be non-empty when has_envelope is False"
            raise GitCommitMessageError(code, msg)
        concept_type = self.effective_frontmatter.get("type")
        if not isinstance(concept_type, str) or not concept_type.strip():
            code = "GIT_MESSAGE_TYPE_REQUIRED"
            msg = "effective_frontmatter must contain a non-empty string 'type'"
            raise GitCommitMessageError(code, msg)
        if not isinstance(self.authored_metadata, MappingProxyType):
            object.__setattr__(
                self, "authored_metadata", MappingProxyType(dict(self.authored_metadata))
            )
        if not isinstance(self.effective_frontmatter, MappingProxyType):
            object.__setattr__(
                self,
                "effective_frontmatter",
                MappingProxyType(dict(self.effective_frontmatter)),
            )

    @property
    def concept_type(self) -> str:
        """Return the effective semantic OKF type."""
        return cast("str", self.effective_frontmatter["type"])


class _Parse(BaseModel):
    model_config = ConfigDict(frozen=True)

    source: str
    require_envelope: bool


class _Authored(BaseModel):
    model_config = ConfigDict(frozen=True)

    subject: str
    authored_metadata: dict[str, YamlValue]
    body: str
    has_envelope: bool


class _ParseRequest(BaseModel):
    model_config = ConfigDict(frozen=True)

    parse: _Parse


class _FormatRequest(BaseModel):
    model_config = ConfigDict(frozen=True)

    format: _Authored


class _Message(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    subject: str
    authored_metadata: dict[str, YamlValue]
    effective_frontmatter: dict[str, YamlValue]
    body: str
    has_envelope: bool
    source_digest: str
    parsed_digest: str

    @model_validator(mode="after")
    def _validate_invariants(self) -> Self:
        if not self.has_envelope and self.authored_metadata:
            msg = "authored_metadata cannot be non-empty when has_envelope is False"
            raise ValueError(msg)
        concept_type = self.effective_frontmatter.get("type")
        if not isinstance(concept_type, str) or not concept_type.strip():
            msg = "effective_frontmatter must contain a non-empty string 'type'"
            raise ValueError(msg)
        return self


class _Invalid(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    code: str
    message: str
    line: int | None


class _MessageAnswer(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    message: _Message


class _TextAnswer(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    text: str


class _InvalidAnswer(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    invalid: _Invalid


_PARSE_ANSWER_ADAPTER: TypeAdapter[_MessageAnswer | _InvalidAnswer] = TypeAdapter(
    _MessageAnswer | _InvalidAnswer
)
_FORMAT_ANSWER_ADAPTER: TypeAdapter[_TextAnswer | _InvalidAnswer] = TypeAdapter(
    _TextAnswer | _InvalidAnswer
)


def validate_git_commit_message(
    source: str,
    *,
    require_envelope: bool = False,
) -> GitCommitMessage:
    """Validate one prospective commit message and return its canonical projection."""
    raw = native_result(
        "__git-commit",
        _ParseRequest(parse=_Parse(source=source, require_envelope=require_envelope)),
    )
    try:
        answer = _PARSE_ANSWER_ADAPTER.validate_python(raw)
    except ValidationError as exc:
        code = "GIT_MESSAGE_PROTOCOL"
        msg = f"okf-parser __git-commit returned an invalid parse response: {exc}"
        raise GitCommitMessageError(code, msg) from exc
    match answer:
        case _InvalidAnswer(invalid=invalid):
            raise GitCommitMessageError(invalid.code, invalid.message, line=invalid.line)
        case _MessageAnswer(message=message):
            return GitCommitMessage(
                subject=message.subject,
                authored_metadata=MappingProxyType(message.authored_metadata),
                effective_frontmatter=MappingProxyType(message.effective_frontmatter),
                body=message.body,
                has_envelope=message.has_envelope,
                source_digest=message.source_digest,
                parsed_digest=message.parsed_digest,
            )


def parse_git_commit_message(source: str) -> GitCommitMessage:
    """Parse a valid UTF-8 commit message into its effective OKF projection."""
    return validate_git_commit_message(source)


def format_git_commit_message(message: GitCommitMessage) -> str:
    """Format one parsed commit message idempotently without rewriting Git history."""
    if not message.has_envelope and message.authored_metadata:
        code = "GIT_MESSAGE_ENVELOPE_REQUIRED"
        msg = "authored_metadata cannot be non-empty when has_envelope is False"
        raise GitCommitMessageError(code, msg)
    raw = native_result(
        "__git-commit",
        _FormatRequest(
            format=_Authored(
                subject=message.subject,
                authored_metadata=dict(message.authored_metadata),
                body=message.body,
                has_envelope=message.has_envelope,
            )
        ),
    )
    try:
        answer = _FORMAT_ANSWER_ADAPTER.validate_python(raw)
    except ValidationError as exc:
        code = "GIT_MESSAGE_PROTOCOL"
        msg = f"okf-parser __git-commit returned an invalid format response: {exc}"
        raise GitCommitMessageError(code, msg) from exc
    match answer:
        case _InvalidAnswer(invalid=invalid):
            raise GitCommitMessageError(invalid.code, invalid.message, line=invalid.line)
        case _TextAnswer(text=text):
            return text
