"""Tests for subject-first Git commit envelopes."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from okf_parser.git_commit import (
    GitCommitMessageError,
    format_git_commit_message,
    parse_git_commit_message,
    validate_git_commit_message,
)


def _vectors() -> dict[str, list[dict[str, object]]]:
    path = Path(__file__).parents[1] / "conformance" / "git-commit-messages.json"
    return json.loads(path.read_text(encoding="utf-8"))


def test_shared_valid_vectors() -> None:
    for item in _vectors()["valid"]:
        parsed = parse_git_commit_message(str(item["source"]))
        assert parsed.subject == item["subject"]
        assert dict(parsed.authored_metadata) == item["authored_metadata"]
        assert dict(parsed.effective_frontmatter) == item["effective_frontmatter"]
        assert parsed.body == item["body"]
        assert parsed.has_envelope is item["has_envelope"]
        assert parsed.source_digest == item["source_digest"]
        assert parsed.parsed_digest == item["parsed_digest"]

        formatted = format_git_commit_message(parsed)
        assert formatted == item["formatted"]
        reparsed = parse_git_commit_message(formatted)
        assert format_git_commit_message(reparsed) == formatted
        assert dict(reparsed.effective_frontmatter) == dict(parsed.effective_frontmatter)
        assert reparsed.body == parsed.body


def test_shared_invalid_vectors() -> None:
    for item in _vectors()["invalid"]:
        with pytest.raises(GitCommitMessageError) as caught:
            parse_git_commit_message(str(item["source"]))
        assert caught.value.code == item["code"]


def test_policy_can_require_envelope_without_changing_legacy_parsing() -> None:
    source = "Legacy commit\n\nStill readable."
    assert parse_git_commit_message(source).has_envelope is False
    with pytest.raises(GitCommitMessageError, match="requires an OKF commit envelope") as caught:
        validate_git_commit_message(source, require_envelope=True)
    assert caught.value.code == "GIT_MESSAGE_ENVELOPE_REQUIRED"


def test_effective_title_and_default_type_participate_in_parsed_digest() -> None:
    first = parse_git_commit_message("First subject\n\nSame body")
    second = parse_git_commit_message("Second subject\n\nSame body")
    typed = parse_git_commit_message("First subject\n\n--- okf\ntype: Change\n---\n\nSame body")

    assert first.parsed_digest != second.parsed_digest
    assert first.parsed_digest != typed.parsed_digest


def test_format_guards_non_empty_metadata_without_envelope(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from types import MappingProxyType  # noqa: PLC0415

    from okf_parser.git_commit import GitCommitMessage  # noqa: PLC0415

    def _forbid_native(*_args: object, **_kwargs: object) -> object:
        msg = "native_result must not be called when has_envelope=False has metadata"
        raise AssertionError(msg)

    monkeypatch.setattr("okf_parser.git_commit.native_result", _forbid_native)

    with pytest.raises(GitCommitMessageError, match="has_envelope is False") as caught:
        GitCommitMessage(
            subject="Subject",
            authored_metadata=MappingProxyType({"type": "Change"}),
            effective_frontmatter=MappingProxyType({"type": "Change"}),
            body="",
            has_envelope=False,
            source_digest="src",
            parsed_digest="parsed",
        )
    assert caught.value.code == "GIT_MESSAGE_ENVELOPE_REQUIRED"


def test_format_surfaces_invalid_and_rejects_protocol_mismatch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    parsed = parse_git_commit_message("Subject\n\nBody")

    monkeypatch.setattr(
        "okf_parser.git_commit.native_result",
        lambda *_args, **_kwargs: {
            "invalid": {"code": "GIT_MESSAGE_SUBJECT_EMPTY", "message": "empty subject", "line": 1}
        },
    )
    with pytest.raises(GitCommitMessageError, match="empty subject") as caught:
        format_git_commit_message(parsed)
    assert caught.value.code == "GIT_MESSAGE_SUBJECT_EMPTY"
    assert caught.value.line == 1

    monkeypatch.setattr(
        "okf_parser.git_commit.native_result",
        lambda *_args, **_kwargs: {"text": "unexpected text on parse"},
    )
    with pytest.raises(GitCommitMessageError) as protocol_err:
        validate_git_commit_message("Subject")
    assert protocol_err.value.code == "GIT_MESSAGE_PROTOCOL"


def test_format_rejects_invalid_messages_via_native_protocol() -> None:
    from types import MappingProxyType  # noqa: PLC0415

    from okf_parser.git_commit import GitCommitMessage  # noqa: PLC0415

    multiline = GitCommitMessage(
        subject="First\nSecond",
        authored_metadata=MappingProxyType({}),
        effective_frontmatter=MappingProxyType({"type": "Commit", "title": "First\nSecond"}),
        body="",
        has_envelope=False,
        source_digest="src",
        parsed_digest="parsed",
    )
    with pytest.raises(GitCommitMessageError) as multiline_err:
        format_git_commit_message(multiline)
    assert multiline_err.value.code == "GIT_MESSAGE_SUBJECT_MULTILINE"

    reserved = GitCommitMessage(
        subject="Subject",
        authored_metadata=MappingProxyType({"title": "Shadow"}),
        effective_frontmatter=MappingProxyType({"type": "Commit", "title": "Subject"}),
        body="",
        has_envelope=True,
        source_digest="src",
        parsed_digest="parsed",
    )
    with pytest.raises(GitCommitMessageError) as reserved_err:
        format_git_commit_message(reserved)
    assert reserved_err.value.code == "GIT_MESSAGE_RESERVED_KEY"

    duplicate = GitCommitMessage(
        subject="Subject",
        authored_metadata=MappingProxyType({"type": "Change"}),
        effective_frontmatter=MappingProxyType({"type": "Change", "title": "Subject"}),
        body="--- okf\ntype: Other\n---",
        has_envelope=True,
        source_digest="src",
        parsed_digest="parsed",
    )
    with pytest.raises(GitCommitMessageError) as duplicate_err:
        format_git_commit_message(duplicate)
    assert duplicate_err.value.code == "GIT_MESSAGE_DUPLICATE_ENVELOPE"
