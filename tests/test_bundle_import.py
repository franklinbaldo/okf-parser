"""Tests for importing a DuckDB-readable source into an OKF bundle."""

from __future__ import annotations

from typing import TYPE_CHECKING

import pytest

from okf_parser.bundle_import import BundleImportError, import_bundle

if TYPE_CHECKING:
    from pathlib import Path


def _write_csv(path: Path) -> None:
    path.write_text("id,nome,idade\nr1,Ana,30\nr2,Beto,25\n", encoding="utf-8")


def test_dry_run_reports_would_create_and_writes_nothing(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"

    result = import_bundle(str(csv), str(bundle), "Pessoa", id_column="id")

    assert result["written"] is False
    assert result["created"] == []
    assert result["would_create"] == ["pessoa/r1.md", "pessoa/r2.md"]
    assert not bundle.exists()


def test_write_creates_one_document_per_row(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"

    result = import_bundle(str(csv), str(bundle), "Pessoa", id_column="id", write=True)

    assert result["written"] is True
    assert result["created"] == ["pessoa/r1.md", "pessoa/r2.md"]
    content = (bundle / "pessoa/r1.md").read_text(encoding="utf-8")
    assert content.startswith("---\n")
    assert "type: Pessoa" in content
    assert "nome: Ana" in content
    assert "idade: '30'" in content


def test_without_id_column_uses_a_zero_padded_row_index(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"

    result = import_bundle(str(csv), str(bundle), "Pessoa", write=True)

    assert result["created"] == ["pessoa/000000.md", "pessoa/000001.md"]


def test_existing_destination_is_skipped_without_overwrite(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    existing = bundle / "pessoa" / "r1.md"
    existing.parent.mkdir(parents=True)
    existing.write_text("---\ntype: Pessoa\nnome: Custom\n---\n", encoding="utf-8")

    result = import_bundle(str(csv), str(bundle), "Pessoa", id_column="id", write=True)

    assert result["skipped_existing"] == ["pessoa/r1.md"]
    assert result["created"] == ["pessoa/r2.md"]
    assert "Custom" in existing.read_text(encoding="utf-8")


def test_verify_identical_classifies_an_idempotent_reapplication(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    import_bundle(str(csv), str(bundle), "Pessoa", id_column="id", write=True)

    result = import_bundle(
        str(csv),
        str(bundle),
        "Pessoa",
        id_column="id",
        write=True,
        on_conflict="verify-identical",
    )

    assert result["written"] is True
    assert result["created"] == []
    assert result["matched_existing"] == ["pessoa/r1.md", "pessoa/r2.md"]
    assert result["conflicting_existing"] == []


def test_verify_identical_uses_parsed_value_not_yaml_spelling(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    existing = bundle / "pessoa" / "r1.md"
    existing.parent.mkdir(parents=True)
    existing.write_text(
        "---\nidade: 30\nnome: Ana\nid: r1\ntype: Pessoa\n---\n",
        encoding="utf-8",
    )

    result = import_bundle(
        str(csv),
        str(bundle),
        "Pessoa",
        id_column="id",
        on_conflict="verify-identical",
    )

    assert result["matched_existing"] == ["pessoa/r1.md"]
    assert result["conflicting_existing"] == []


def test_verify_identical_rejects_a_divergent_identity_atomically(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    existing = bundle / "pessoa" / "r1.md"
    existing.parent.mkdir(parents=True)
    existing.write_text(
        "---\ntype: Pessoa\nid: r1\nnome: Outra\nidade: '30'\n---\n",
        encoding="utf-8",
    )

    result = import_bundle(
        str(csv),
        str(bundle),
        "Pessoa",
        id_column="id",
        write=True,
        on_conflict="verify-identical",
    )

    assert result["written"] is False
    assert result["created"] == []
    assert result["would_create"] == ["pessoa/r2.md"]
    assert result["conflicting_existing"] == ["pessoa/r1.md"]
    assert not (bundle / "pessoa" / "r2.md").exists()


@pytest.mark.parametrize(
    "existing_text",
    [
        "---\ntype: Pessoa\nid: r1\nnome: Ana\nidade: '30'\n---\nBody inesperado\n",
        "---\ntype: Pessoa\nid: r1\nnome: Ana\nidade: '30'\nextra: null\n---\n",
        "não é um conceito OKF\n",
    ],
)
def test_verify_identical_fails_closed_for_unexpected_documents(
    tmp_path: Path, existing_text: str
) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    existing = bundle / "pessoa" / "r1.md"
    existing.parent.mkdir(parents=True)
    existing.write_text(existing_text, encoding="utf-8")

    result = import_bundle(
        str(csv),
        str(bundle),
        "Pessoa",
        id_column="id",
        on_conflict="verify-identical",
    )

    assert result["conflicting_existing"] == ["pessoa/r1.md"]


def test_verify_identical_cannot_be_combined_with_overwrite(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)

    with pytest.raises(BundleImportError, match="mutually exclusive"):
        import_bundle(
            str(csv),
            str(tmp_path / "bundle"),
            "Pessoa",
            id_column="id",
            overwrite=True,
            on_conflict="verify-identical",
        )


def test_overwrite_replaces_an_existing_destination(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"
    existing = bundle / "pessoa" / "r1.md"
    existing.parent.mkdir(parents=True)
    existing.write_text("---\ntype: Pessoa\nnome: Custom\n---\n", encoding="utf-8")

    result = import_bundle(
        str(csv), str(bundle), "Pessoa", id_column="id", write=True, overwrite=True
    )

    assert result["created"] == ["pessoa/r1.md", "pessoa/r2.md"]
    assert "Ana" in existing.read_text(encoding="utf-8")


def test_duplicate_id_slugs_block_the_whole_call(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    csv.write_text("id,nome\nr1,Ana\nr1,Beto\n", encoding="utf-8")
    bundle = tmp_path / "bundle"

    result = import_bundle(str(csv), str(bundle), "Pessoa", id_column="id", write=True)

    assert result["written"] is False
    assert result["created"] == []
    assert result["duplicate_ids"] == ["r1"]
    assert not bundle.exists()


def test_unknown_id_column_raises(tmp_path: Path) -> None:
    csv = tmp_path / "source.csv"
    _write_csv(csv)
    bundle = tmp_path / "bundle"

    with pytest.raises(BundleImportError, match="id column"):
        import_bundle(str(csv), str(bundle), "Pessoa", id_column="missing")


def test_unreadable_source_raises(tmp_path: Path) -> None:
    bundle = tmp_path / "bundle"

    with pytest.raises(BundleImportError, match="could not read"):
        import_bundle(str(tmp_path / "missing.csv"), str(bundle), "Pessoa")


def test_import_rejects_mutually_exclusive_conflict_policy_before_spawning_subprocess(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    def _forbid_subprocess(*_args: object, **_kwargs: object) -> object:
        msg = "subprocess.run must not be called on mutually exclusive import flags"
        raise AssertionError(msg)

    monkeypatch.setattr("okf_parser.rust_core.subprocess.run", _forbid_subprocess)

    with pytest.raises(
        BundleImportError,
        match="overwrite and on_conflict='verify-identical' are mutually exclusive",
    ):
        import_bundle(
            str(tmp_path / "missing.csv"),
            str(tmp_path / "bundle"),
            "Pessoa",
            overwrite=True,
            on_conflict="verify-identical",
        )


def test_import_rejects_preview_token_without_write(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    def _forbid_subprocess(*_args: object, **_kwargs: object) -> object:
        msg = "subprocess.run must not be called without write=True"
        raise AssertionError(msg)

    monkeypatch.setattr("okf_parser.rust_core.subprocess.run", _forbid_subprocess)

    with pytest.raises(BundleImportError, match="expected_preview_token requires write=true"):
        import_bundle(
            str(tmp_path / "missing.csv"),
            str(tmp_path / "bundle"),
            "Pessoa",
            id_column="id",
            write=False,
            expected_preview_token="ignored-on-dry-run",  # noqa: S106 - non-secret test token
        )
