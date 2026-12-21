"""Capability-driven ingestion tests."""

from pathlib import Path

import pytest

from okf_parser import IngestionCapability, ingest_documents


def test_identity_projection_does_not_require_valid_content(tmp_path: Path) -> None:
    (tmp_path / "b.md").write_bytes(b"\xff")
    (tmp_path / "a.md").write_text("---\nunterminated", encoding="utf-8")
    envelopes = list(ingest_documents(tmp_path))

    assert [item.path for item in envelopes] == ["a.md", "b.md"]
    assert [item.ordinal for item in envelopes] == [0, 1]
    assert all(item.error is None for item in envelopes)
    assert all(item.body is None and item.frontmatter is None for item in envelopes)


def test_projected_ingestion_reads_once_and_reuses_document_facts(tmp_path: Path) -> None:
    (tmp_path / "one.md").write_text(
        "---\ntype: Note\ntitle: One\n---\n# Heading\n\n[Two](two.md)\n",
        encoding="utf-8",
    )

    [item] = list(
        ingest_documents(
            tmp_path,
            (
                IngestionCapability.FRONTMATTER,
                IngestionCapability.MARKDOWN_FACTS,
            ),
        )
    )

    assert item.classification == "typed:Note"
    assert item.frontmatter == {"type": "Note", "title": "One"}
    assert item.body is None
    assert item.facts is not None
    assert item.facts.links == ("two.md",)
    assert item.facts.headings == ((1, "Heading"),)


def test_digest_capability_reuses_one_content_read_and_exposes_exact_source(tmp_path: Path) -> None:
    source = b"\xef\xbb\xbf---\r\ntype: Note\r\n---\r\nBody\r\n"
    (tmp_path / "note.md").write_bytes(source)

    [item] = ingest_documents(tmp_path, (IngestionCapability.DIGESTS,))

    assert item.source_digest == "sha256:" + __import__("hashlib").sha256(source).hexdigest()
    assert item.parsed_digest is not None
    assert item.body is None
    assert item.frontmatter is None


def test_mixed_batch_aligns_markdown_facts_and_preserves_known_sizes(tmp_path: Path) -> None:
    first = tmp_path / "01-good.md"
    bad_yaml = tmp_path / "02-bad-yaml.md"
    bad_utf8 = tmp_path / "03-bad-utf8.md"
    last = tmp_path / "04-good.md"

    first.write_text("---\ntype: Note\n---\n# First\n\n[A](a.md)\n", encoding="utf-8")
    bad_yaml.write_text("---\nunterminated\n", encoding="utf-8")
    bad_utf8.write_bytes(b"\xff\xfe")
    last.write_text("---\ntype: Note\n---\n# Last\n\n[B](b.md)\n", encoding="utf-8")

    envelopes = list(
        ingest_documents(
            tmp_path,
            (IngestionCapability.FRONTMATTER, IngestionCapability.MARKDOWN_FACTS),
        )
    )

    assert [item.path for item in envelopes] == [
        "01-good.md",
        "02-bad-yaml.md",
        "03-bad-utf8.md",
        "04-good.md",
    ]
    assert envelopes[0].facts is not None
    assert envelopes[0].facts.links == ("a.md",)
    assert envelopes[0].facts.headings == ((1, "First"),)

    assert envelopes[1].classification == "invalid"
    assert envelopes[1].size == bad_yaml.stat().st_size
    assert envelopes[1].facts is None
    assert envelopes[1].error is not None

    assert envelopes[2].classification == "invalid"
    assert envelopes[2].size == bad_utf8.stat().st_size
    assert envelopes[2].facts is None
    assert envelopes[2].error is not None

    assert envelopes[3].facts is not None
    assert envelopes[3].facts.links == ("b.md",)
    assert envelopes[3].facts.headings == ((1, "Last"),)


def test_facts_cardinality_mismatch_raises_instead_of_misaligning(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from okf_parser.models import MarkdownFacts  # noqa: PLC0415

    (tmp_path / "a.md").write_text("---\ntype: Note\n---\n# A\n", encoding="utf-8")
    (tmp_path / "b.md").write_text("---\ntype: Note\n---\n# B\n", encoding="utf-8")

    monkeypatch.setattr(
        "okf_parser.ingestion.markdown_facts_batch",
        lambda _bodies: (MarkdownFacts(links=(), headings=()),),
    )

    with pytest.raises(ValueError, match="zip"):
        list(ingest_documents(tmp_path, (IngestionCapability.MARKDOWN_FACTS,)))


def test_ingestion_trims_types_rejects_bare_exclude_and_enforces_envelope_invariants(
    tmp_path: Path,
) -> None:
    from okf_parser.ingestion import DocumentEnvelope, discover  # noqa: PLC0415

    (tmp_path / "blank.md").write_text('---\ntype: "   "\n---\nBody\n', encoding="utf-8")
    (tmp_path / "padded.md").write_text('---\ntype: " Note "\n---\nBody\n', encoding="utf-8")

    envelopes = {
        item.path: item for item in ingest_documents(tmp_path, (IngestionCapability.FRONTMATTER,))
    }
    assert envelopes["blank.md"].classification == "untyped"
    assert envelopes["padded.md"].classification == "typed:Note"

    with pytest.raises(TypeError, match="exclude"):
        discover(tmp_path, exclude="vendor")

    with pytest.raises(ValueError, match="ordinal"):
        DocumentEnvelope(path="a.md", ordinal=-1, classification="untyped", size=0)
    with pytest.raises(ValueError, match="error"):
        DocumentEnvelope(path="a.md", ordinal=0, classification="invalid", size=0, error=None)
