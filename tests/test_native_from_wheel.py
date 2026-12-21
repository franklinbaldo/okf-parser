"""Tests for byte-identical reuse of the wheel executable in npm-native."""

from __future__ import annotations

import io
import tarfile
import zipfile
from typing import TYPE_CHECKING

import pytest

from scripts.native_from_wheel import ArtifactError, extract, verify

if TYPE_CHECKING:
    from pathlib import Path


LIBRARY = b"\x7fELFlibduckdb"


def _wheel(path: Path, payload: bytes, library: bytes | None = LIBRARY) -> None:
    with zipfile.ZipFile(path, mode="w") as archive:
        archive.writestr("okf_parser-1.2.3.data/scripts/okf-parser", payload)
        if library is not None:
            archive.writestr("okf_parser-1.2.3.data/scripts/libduckdb.so", library)


def _npm(
    path: Path,
    payload: bytes,
    library: bytes = LIBRARY,
    *,
    executable_mode: int = 0o755,
) -> None:
    with tarfile.open(path, mode="w:gz") as archive:
        members = (
            ("package/bin/okf-core", payload, executable_mode),
            ("package/bin/libduckdb.so", library, 0o755),
        )
        for name, data, mode in members:
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = mode
            archive.addfile(member, io.BytesIO(data))


def test_extract_and_verify_reuse_exact_bytes(tmp_path: Path) -> None:
    wheel = tmp_path / "parser.whl"
    destination = tmp_path / "package" / "bin" / "okf-core"
    tarball = tmp_path / "native.tgz"
    payload = b"\x7fELFsame-native-engine"
    _wheel(wheel, payload)

    sha256 = extract(wheel, destination)
    assert destination.read_bytes() == payload
    assert (destination.parent / "libduckdb.so").read_bytes() == LIBRARY
    assert sha256

    _npm(tarball, destination.read_bytes())
    assert verify(wheel, tarball) == sha256


def test_verify_rejects_a_rebuilt_or_changed_native_binary(tmp_path: Path) -> None:
    wheel = tmp_path / "parser.whl"
    tarball = tmp_path / "native.tgz"
    _wheel(wheel, b"wheel-binary")
    _npm(tarball, b"different-build")

    with pytest.raises(ArtifactError, match=r"native executable mismatch \(okf-core\)"):
        verify(wheel, tarball)


def test_verify_rejects_a_different_library(tmp_path: Path) -> None:
    wheel = tmp_path / "parser.whl"
    tarball = tmp_path / "native.tgz"
    _wheel(wheel, b"same-binary")
    _npm(tarball, b"same-binary", library=b"another-duckdb")

    with pytest.raises(ArtifactError, match=r"native library mismatch \(libduckdb\.so\)"):
        verify(wheel, tarball)


def test_a_wheel_without_its_library_is_refused(tmp_path: Path) -> None:
    wheel = tmp_path / "parser.whl"
    _wheel(wheel, b"binary", library=None)

    with pytest.raises(ArtifactError, match=r"does not ship libduckdb\.so"):
        extract(wheel, tmp_path / "bin" / "okf-core")


def test_verify_rejects_non_executable_npm_binary(tmp_path: Path) -> None:
    wheel = tmp_path / "parser.whl"
    tarball = tmp_path / "native.tgz"
    _wheel(wheel, b"same-binary")
    _npm(tarball, b"same-binary", executable_mode=0o644)

    with pytest.raises(ArtifactError, match="is not executable"):
        verify(wheel, tarball)


def test_extract_rolls_back_first_file_if_second_replace_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from pathlib import Path as _Path  # noqa: PLC0415

    wheel = tmp_path / "parser.whl"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    exe = bin_dir / "okf-core"
    lib = bin_dir / "libduckdb.so"
    exe.write_bytes(b"old-exe")
    lib.write_bytes(b"old-lib")
    _wheel(wheel, b"new-exe", b"new-lib")

    real_replace = _Path.replace
    calls = 0

    def fail_second(self: _Path, target: _Path) -> _Path:
        nonlocal calls
        calls += 1
        if calls == 2:
            msg = "simulated replace failure"
            raise OSError(msg)
        return real_replace(self, target)

    monkeypatch.setattr(_Path, "replace", fail_second)
    with pytest.raises(ArtifactError, match="cannot extract native artifacts"):
        extract(wheel, exe)
    assert exe.read_bytes() == b"old-exe"
    assert lib.read_bytes() == b"old-lib"


def _platform_wheel(path: Path, exe_name: str, payload: bytes, lib_name: str, lib: bytes) -> None:
    with zipfile.ZipFile(path, mode="w") as archive:
        archive.writestr(f"okf_parser-1.2.3.data/scripts/{exe_name}", payload)
        archive.writestr(f"okf_parser-1.2.3.data/scripts/{lib_name}", lib)


def _platform_npm(
    path: Path,
    exe: tuple[str, bytes],
    lib: tuple[str, bytes],
    *,
    executable_mode: int = 0o755,
) -> None:
    exe_name, payload = exe
    lib_name, lib_bytes = lib
    with tarfile.open(path, mode="w:gz") as archive:
        for name, data, mode in (
            (f"package/bin/{exe_name}", payload, executable_mode),
            (f"package/bin/{lib_name}", lib_bytes, 0o755),
        ):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = mode
            archive.addfile(member, io.BytesIO(data))


def test_extract_and_verify_macos_dylib(tmp_path: Path) -> None:
    wheel = tmp_path / "macos.whl"
    destination = tmp_path / "package" / "bin" / "okf-core"
    tarball = tmp_path / "macos.tgz"
    _platform_wheel(wheel, "okf-parser", b"macho-core", "libduckdb.dylib", b"macho-duckdb")

    sha256 = extract(wheel, destination)
    assert destination.read_bytes() == b"macho-core"
    assert (destination.parent / "libduckdb.dylib").read_bytes() == b"macho-duckdb"

    _platform_npm(tarball, ("okf-core", b"macho-core"), ("libduckdb.dylib", b"macho-duckdb"))
    assert verify(wheel, tarball) == sha256


def test_extract_and_verify_windows_exe_without_exec_bit(tmp_path: Path) -> None:
    wheel = tmp_path / "win.whl"
    destination = tmp_path / "package" / "bin" / "okf-core.exe"
    tarball = tmp_path / "win.tgz"
    _platform_wheel(wheel, "okf-parser.exe", b"pe-core", "duckdb.dll", b"pe-duckdb")

    sha256 = extract(wheel, destination)
    assert destination.read_bytes() == b"pe-core"
    assert (destination.parent / "duckdb.dll").read_bytes() == b"pe-duckdb"

    _platform_npm(
        tarball,
        ("okf-core.exe", b"pe-core"),
        ("duckdb.dll", b"pe-duckdb"),
        executable_mode=0o644,
    )
    assert verify(wheel, tarball) == sha256


def test_extract_rejects_mismatched_destination_filename(tmp_path: Path) -> None:
    wheel = tmp_path / "win.whl"
    _platform_wheel(wheel, "okf-parser.exe", b"pe-core", "duckdb.dll", b"pe-duckdb")

    with pytest.raises(ArtifactError, match=r"expected destination filename 'okf-core\.exe'"):
        extract(wheel, tmp_path / "bin" / "okf-core")


def test_npm_payload_rejects_duplicate_executables(tmp_path: Path) -> None:
    from scripts.native_from_wheel import npm_payload  # noqa: PLC0415

    tarball = tmp_path / "dup.tgz"
    with tarfile.open(tarball, mode="w:gz") as archive:
        for name, data, mode in (
            ("package/bin/okf-core", b"elf-core", 0o755),
            ("package/bin/okf-core.exe", b"pe-core", 0o644),
            ("package/bin/libduckdb.so", LIBRARY, 0o755),
        ):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = mode
            archive.addfile(member, io.BytesIO(data))

    with pytest.raises(ArtifactError, match="expected one executable"):
        npm_payload(tarball)


def test_npm_payload_rejects_partial_explicit_names(tmp_path: Path) -> None:
    from scripts.native_from_wheel import npm_payload  # noqa: PLC0415

    tarball = tmp_path / "native.tgz"
    _npm(tarball, b"core")

    with pytest.raises(ArtifactError, match="both be provided or both be omitted"):
        npm_payload(tarball, executable_name="okf-core")


def test_wheel_artifacts_rejects_duplicate_library_entry(tmp_path: Path) -> None:
    from scripts.native_from_wheel import wheel_artifacts  # noqa: PLC0415

    wheel = tmp_path / "dup-lib.whl"
    with zipfile.ZipFile(wheel, mode="w") as archive:
        archive.writestr("okf_parser-1.2.3.data/scripts/okf-parser", b"exe")
        archive.writestr("okf_parser-1.2.3.data/scripts/libduckdb.so", b"lib1")
        archive.writestr("okf_parser-1.2.3.data/scripts/libduckdb.so", b"lib2")

    with pytest.raises(ArtifactError, match="expected one DuckDB library"):
        wheel_artifacts(wheel)


def test_npm_payload_rejects_unpaired_names_and_duplicate_tar_members(tmp_path: Path) -> None:
    from scripts.native_from_wheel import npm_payload  # noqa: PLC0415

    tarball = tmp_path / "native.tgz"
    _npm(tarball, b"core")
    with pytest.raises(ArtifactError, match="unsupported"):
        npm_payload(tarball, executable_name="okf-core.exe", library_name="libduckdb.so")

    dup = tmp_path / "dup.tgz"
    with tarfile.open(dup, mode="w:gz") as archive:
        for name, data in (
            ("package/bin/okf-core", b"one"),
            ("package/bin/okf-core", b"two"),
            ("package/bin/libduckdb.so", LIBRARY),
        ):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = 0o755
            archive.addfile(member, io.BytesIO(data))

    with pytest.raises(ArtifactError, match="duplicate archive member"):
        npm_payload(dup)


def test_rollback_preserves_destination_when_backup_vanishes(tmp_path: Path) -> None:
    from scripts.native_from_wheel import (  # noqa: PLC0415
        _BackedUp,
        _rollback_targets,
        _SlotPhase,
        _TargetSlot,
    )

    destination = tmp_path / "okf-core"
    destination.write_bytes(b"still-here")
    missing_backup = tmp_path / "gone.bak"
    slot = _TargetSlot(
        temporary=tmp_path / "tmp",
        destination=destination,
        original=_BackedUp(backup=missing_backup),
        phase=_SlotPhase.REPLACED,
    )

    _rollback_targets([slot])
    assert slot.phase is _SlotPhase.ROLLBACK_FAILED
    assert destination.read_bytes() == b"still-here"


def test_extract_reports_rollback_failure_and_rolls_back_on_keyboard_interrupt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from pathlib import Path as _Path  # noqa: PLC0415

    wheel = tmp_path / "parser.whl"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    exe = bin_dir / "okf-core"
    lib = bin_dir / "libduckdb.so"
    exe.write_bytes(b"old-exe")
    lib.write_bytes(b"old-lib")
    _wheel(wheel, b"new-exe", b"new-lib")

    real_replace = _Path.replace
    calls = 0

    def fail_second_and_rollback(self: _Path, target: _Path) -> _Path:
        nonlocal calls
        calls += 1
        if calls in {2, 3}:
            msg = "simulated io error"
            raise OSError(msg)
        return real_replace(self, target)

    monkeypatch.setattr(_Path, "replace", fail_second_and_rollback)
    with pytest.raises(ArtifactError, match="rollback failed for:"):
        extract(wheel, exe)

    exe.write_bytes(b"old-exe")
    lib.write_bytes(b"old-lib")
    calls = 0

    def interrupt_second(self: _Path, target: _Path) -> _Path:
        nonlocal calls
        calls += 1
        if calls == 2:
            raise KeyboardInterrupt
        return real_replace(self, target)

    monkeypatch.setattr(_Path, "replace", interrupt_second)
    with pytest.raises(KeyboardInterrupt):
        extract(wheel, exe)
    assert exe.read_bytes() == b"old-exe"
    assert lib.read_bytes() == b"old-lib"


def test_verify_rejects_extra_wrong_platform_binary(tmp_path: Path) -> None:
    wheel = tmp_path / "linux.whl"
    tarball = tmp_path / "mixed.tgz"
    _wheel(wheel, b"linux-exe", LIBRARY)
    with tarfile.open(tarball, mode="w:gz") as archive:
        for name, data, mode in (
            ("package/bin/okf-core", b"linux-exe", 0o755),
            ("package/bin/okf-core.exe", b"win-exe", 0o644),
            ("package/bin/libduckdb.so", LIBRARY, 0o755),
        ):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = mode
            archive.addfile(member, io.BytesIO(data))

    with pytest.raises(ArtifactError, match="unexpected extra executable"):
        verify(wheel, tarball)


def test_verify_rejects_extra_wrong_platform_library(tmp_path: Path) -> None:
    wheel = tmp_path / "linux.whl"
    tarball = tmp_path / "mixed-lib.tgz"
    _wheel(wheel, b"linux-exe", LIBRARY)
    with tarfile.open(tarball, mode="w:gz") as archive:
        for name, data, mode in (
            ("package/bin/okf-core", b"linux-exe", 0o755),
            ("package/bin/libduckdb.so", LIBRARY, 0o755),
            ("package/bin/duckdb.dll", b"win-duckdb", 0o755),
        ):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            member.mode = mode
            archive.addfile(member, io.BytesIO(data))

    with pytest.raises(ArtifactError, match="unexpected extra librar"):
        verify(wheel, tarball)


def test_wheel_artifacts_rejects_extra_wrong_platform_library(tmp_path: Path) -> None:
    from scripts.native_from_wheel import wheel_artifacts  # noqa: PLC0415

    wheel = tmp_path / "mixed-lib.whl"
    with zipfile.ZipFile(wheel, mode="w") as archive:
        archive.writestr("okf_parser-1.2.3.data/scripts/okf-parser", b"exe")
        archive.writestr("okf_parser-1.2.3.data/scripts/libduckdb.so", b"lib1")
        archive.writestr("okf_parser-1.2.3.data/scripts/duckdb.dll", b"win-lib")

    with pytest.raises(ArtifactError, match="expected one DuckDB library"):
        wheel_artifacts(wheel)
