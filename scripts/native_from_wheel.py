#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Reuse the exact platform executable from a Python wheel in npm-native.

Each executable links the libduckdb/duckdb.dll the wheel ships beside it
(RFC 0024 phase 4), so the library travels with it, byte for byte, into the
same `bin/` directory where the platform loader finds it.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import stat
import sys
import tarfile
import tempfile
import zipfile
from dataclasses import dataclass
from enum import Enum
from pathlib import Path

_EXECUTABLE_SPECS: tuple[tuple[str, str, tuple[str, ...]], ...] = (
    (".data/scripts/okf-parser", "okf-core", ("libduckdb.so", "libduckdb.dylib")),
    (".data/scripts/okf-parser.exe", "okf-core.exe", ("duckdb.dll",)),
)
_EXECUTABLE_NAMES = frozenset({"okf-core", "okf-core.exe"})
_LIBRARY_NAMES = frozenset(lib for _suffix, _exe, libs in _EXECUTABLE_SPECS for lib in libs)
_VALID_NPM_PAIRS = frozenset((exe, lib) for _suffix, exe, libs in _EXECUTABLE_SPECS for lib in libs)
_NPM_BIN_PREFIX = "package/bin/"


@dataclass(frozen=True)
class NativePayload:
    """Platform-matched executable and DuckDB shared library read from a wheel."""

    executable_name: str
    executable: bytes
    library_name: str
    library: bytes


class ArtifactError(ValueError):
    """Report a malformed wheel or native npm artifact."""

    @classmethod
    def wheel_entries(cls, wheel: Path, names: list[str]) -> ArtifactError:
        """Build an error for a wheel with an invalid executable count."""
        return cls(f"{wheel}: expected one okf-parser executable, found {names}")

    @classmethod
    def wheel_read(cls, wheel: Path, error: Exception) -> ArtifactError:
        """Build an error for an unreadable wheel."""
        return cls(f"cannot read wheel {wheel}: {error}")

    @classmethod
    def npm_member(cls, tarball: Path, member: str = "package/bin/okf-core") -> ArtifactError:
        """Build an error for a malformed npm-native binary member."""
        return cls(f"{tarball}: {member} is not a regular file")

    @classmethod
    def npm_read(cls, tarball: Path, error: Exception) -> ArtifactError:
        """Build an error for an unreadable npm-native tarball."""
        return cls(f"cannot read npm tarball {tarball}: {error}")

    @classmethod
    def missing_library(cls, wheel: Path, candidates: tuple[str, ...]) -> ArtifactError:
        """Build an error for a wheel that does not ship its DuckDB library."""
        expected = " or ".join(candidates)
        return cls(f"{wheel}: does not ship {expected} beside okf-parser")

    @classmethod
    def mismatch(cls, filename: str, wheel_sha256: str, npm_sha256: str) -> ArtifactError:
        """Build an error when wheel and npm artifacts are not identical."""
        kind = "executable" if filename in _EXECUTABLE_NAMES else "library"
        return cls(f"native {kind} mismatch ({filename}): wheel={wheel_sha256} npm={npm_sha256}")


def wheel_artifacts(wheel: Path) -> NativePayload:
    """Return the platform executable and paired DuckDB library from one wheel."""
    try:
        with zipfile.ZipFile(wheel) as archive:
            archive_names = archive.namelist()
            matches: list[tuple[str, str, tuple[str, ...]]] = [
                (name, npm_exe, libs)
                for suffix, npm_exe, libs in _EXECUTABLE_SPECS
                for name in archive_names
                if name.endswith(suffix)
            ]
            if len(matches) != 1:
                raise ArtifactError.wheel_entries(wheel, [name for name, _, _ in matches])
            exe_member, npm_exe, allowed_libs = matches[0]
            scripts_dir = exe_member.rsplit("/", 1)[0]
            found_libs = [
                name.rsplit("/", 1)[1]
                for name in archive_names
                if any(name == f"{scripts_dir}/{lib}" for lib in _LIBRARY_NAMES)
            ]
            if not found_libs:
                raise ArtifactError.missing_library(wheel, allowed_libs)
            if len(found_libs) != 1 or found_libs[0] not in allowed_libs:
                expected = " or ".join(allowed_libs)
                msg = (
                    f"{wheel}: expected one DuckDB library ({expected}) beside okf-parser, "
                    f"found {found_libs}"
                )
                raise ArtifactError(msg)
            library_name = found_libs[0]
            return NativePayload(
                executable_name=npm_exe,
                executable=archive.read(exe_member),
                library_name=library_name,
                library=archive.read(f"{scripts_dir}/{library_name}"),
            )
    except (OSError, KeyError, zipfile.BadZipFile) as exc:
        raise ArtifactError.wheel_read(wheel, exc) from exc


def wheel_payload(wheel: Path) -> tuple[bytes, bytes]:
    """Return executable and DuckDB library bytes from one platform wheel."""
    payload = wheel_artifacts(wheel)
    return payload.executable, payload.library


def _detect_npm_names(archive: tarfile.TarFile, tarball: Path) -> tuple[str, str]:
    member_names = {member.name for member in archive.getmembers()}
    matches: list[tuple[str, tuple[str, ...]]] = [
        (exe_name, allowed_libs)
        for _suffix, exe_name, allowed_libs in _EXECUTABLE_SPECS
        if f"{_NPM_BIN_PREFIX}{exe_name}" in member_names
    ]
    if not matches:
        msg = f"{tarball}: missing package/bin/okf-core or package/bin/okf-core.exe"
        raise ArtifactError(msg)
    if len(matches) != 1:
        found = [exe_name for exe_name, _libs in matches]
        msg = f"{tarball}: expected one executable in {_NPM_BIN_PREFIX}, found {found}"
        raise ArtifactError(msg)
    exe_name, allowed_libs = matches[0]
    found_libs = [lib for lib in allowed_libs if f"{_NPM_BIN_PREFIX}{lib}" in member_names]
    if len(found_libs) != 1:
        expected = " or ".join(allowed_libs)
        msg = f"{tarball}: expected {expected} in {_NPM_BIN_PREFIX}, found {found_libs}"
        raise ArtifactError(msg)
    return exe_name, found_libs[0]


def _resolve_npm_pair(
    archive: tarfile.TarFile,
    tarball: Path,
    executable_name: str | None,
    library_name: str | None,
) -> tuple[str, str]:
    if executable_name is None or library_name is None:
        return _detect_npm_names(archive, tarball)
    return executable_name, library_name


def _validate_explicit_npm_pair(executable_name: str | None, library_name: str | None) -> None:
    if (executable_name is None) != (library_name is None):
        msg = "executable_name and library_name must both be provided or both be omitted"
        raise ArtifactError(msg)
    if (
        executable_name is not None
        and library_name is not None
        and (executable_name, library_name) not in _VALID_NPM_PAIRS
    ):
        pair = (executable_name, library_name)
        msg = f"unsupported (executable_name, library_name) pair: {pair!r}"
        raise ArtifactError(msg)


def _reject_unexpected_bin_entries(
    tarball: Path,
    member_names: list[str],
    exe_name: str,
    lib_name: str,
) -> None:
    unexpected_executables = sorted(
        other
        for other in _EXECUTABLE_NAMES - {exe_name}
        if f"{_NPM_BIN_PREFIX}{other}" in member_names
    )
    if unexpected_executables:
        msg = (
            f"{tarball}: unexpected extra executable(s) in {_NPM_BIN_PREFIX}: "
            f"{unexpected_executables}"
        )
        raise ArtifactError(msg)
    unexpected_libraries = sorted(
        other
        for other in _LIBRARY_NAMES - {lib_name}
        if f"{_NPM_BIN_PREFIX}{other}" in member_names
    )
    if unexpected_libraries:
        msg = (
            f"{tarball}: unexpected extra librar(ies) in {_NPM_BIN_PREFIX}: {unexpected_libraries}"
        )
        raise ArtifactError(msg)


def npm_payload(
    tarball: Path,
    *,
    executable_name: str | None = None,
    library_name: str | None = None,
) -> tuple[bytes, bytes]:
    """Return executable and DuckDB library bytes from one npm-native tarball."""
    _validate_explicit_npm_pair(executable_name, library_name)
    try:
        with tarfile.open(tarball, mode="r:gz") as archive:
            members = archive.getmembers()
            exe_name, lib_name = _resolve_npm_pair(archive, tarball, executable_name, library_name)
            exe_member = f"{_NPM_BIN_PREFIX}{exe_name}"
            lib_member = f"{_NPM_BIN_PREFIX}{lib_name}"
            member_names = [member.name for member in members]
            _reject_unexpected_bin_entries(tarball, member_names, exe_name, lib_name)
            payloads = []
            for name in (exe_member, lib_member):
                count = member_names.count(name)
                if count == 0:
                    raise ArtifactError.npm_member(tarball, name)
                if count != 1:
                    msg = f"{tarball}: duplicate archive member {name} ({count} entries)"
                    raise ArtifactError(msg)
                member = archive.getmember(name)
                if not member.isfile():
                    raise ArtifactError.npm_member(tarball, name)
                if (
                    name == exe_member
                    and not exe_name.endswith(".exe")
                    and not (member.mode & 0o111)
                ):
                    msg = f"{tarball}: {name} is not executable"
                    raise ArtifactError(msg)
                file_object = archive.extractfile(member)
                if file_object is None:
                    raise ArtifactError.npm_member(tarball, name)
                payloads.append(file_object.read())
            return payloads[0], payloads[1]
    except (OSError, KeyError, tarfile.TarError) as exc:
        raise ArtifactError.npm_read(tarball, exc) from exc


def digest(data: bytes) -> str:
    """Return the SHA-256 identity used to prove byte reuse."""
    return hashlib.sha256(data).hexdigest()


@dataclass(frozen=True)
class _Absent:
    pass


@dataclass(frozen=True)
class _BackedUp:
    backup: Path


type _Original = _Absent | _BackedUp


class _SlotPhase(Enum):
    STAGED = "staged"
    REPLACED = "replaced"
    ROLLED_BACK = "rolled_back"
    ROLLBACK_FAILED = "rollback_failed"


@dataclass
class _TargetSlot:
    temporary: Path
    destination: Path
    original: _Original | None = None
    phase: _SlotPhase = _SlotPhase.STAGED


def _stage_targets(
    parent: Path,
    targets: tuple[tuple[Path, bytes], ...],
    mode: int,
    slots: list[_TargetSlot],
) -> None:
    for path, payload in targets:
        fd, tmp_name = tempfile.mkstemp(dir=parent, prefix=f".{path.name}.tmp-")
        os.close(fd)
        slot = _TargetSlot(temporary=Path(tmp_name), destination=path)
        slots.append(slot)
        slot.temporary.write_bytes(payload)
        slot.temporary.chmod(mode)


def _backup_targets(parent: Path, slots: list[_TargetSlot]) -> None:
    for slot in slots:
        path = slot.destination
        if path.exists():
            fd, bak_name = tempfile.mkstemp(dir=parent, prefix=f".{path.name}.bak-")
            os.close(fd)
            backup = Path(bak_name)
            slot.original = _BackedUp(backup=backup)
            backup.write_bytes(path.read_bytes())
            backup.chmod(stat.S_IMODE(path.stat().st_mode))
        else:
            slot.original = _Absent()


def _rollback_targets(slots: list[_TargetSlot]) -> None:
    for slot in reversed(slots):
        if slot.phase is not _SlotPhase.REPLACED:
            continue
        try:
            match slot.original:
                case _BackedUp(backup=backup):
                    if not backup.exists():
                        slot.phase = _SlotPhase.ROLLBACK_FAILED
                        continue
                    backup.replace(slot.destination)
                    slot.phase = _SlotPhase.ROLLED_BACK
                case _Absent():
                    slot.destination.unlink(missing_ok=True)
                    slot.phase = _SlotPhase.ROLLED_BACK
                case None:
                    slot.phase = _SlotPhase.ROLLBACK_FAILED
        except OSError:
            slot.phase = _SlotPhase.ROLLBACK_FAILED


def _format_rollback_failures(slots: list[_TargetSlot]) -> str:
    failed = [
        f"{slot.destination} (backup retained at {slot.original.backup})"
        if isinstance(slot.original, _BackedUp)
        else str(slot.destination)
        for slot in slots
        if slot.phase is _SlotPhase.ROLLBACK_FAILED
    ]
    if not failed:
        return ""
    return f"; rollback failed for: {', '.join(failed)}"


def extract(wheel: Path, destination: Path) -> str:
    """Write the wheel executable and its DuckDB library verbatim into the npm staging dir."""
    payload = wheel_artifacts(wheel)
    if destination.name != payload.executable_name:
        msg = (
            f"{wheel}: expected destination filename {payload.executable_name!r}, "
            f"got {destination.name!r}"
        )
        raise ArtifactError(msg)
    mode = stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH
    slots: list[_TargetSlot] = []
    try:
        destination.parent.mkdir(parents=True, exist_ok=True)
        targets = (
            (destination, payload.executable),
            (destination.parent / payload.library_name, payload.library),
        )
        _stage_targets(destination.parent, targets, mode, slots)
        _backup_targets(destination.parent, slots)
        for slot in slots:
            slot.temporary.replace(slot.destination)
            slot.phase = _SlotPhase.REPLACED
    except BaseException as exc:
        _rollback_targets(slots)
        detail = _format_rollback_failures(slots)
        if isinstance(exc, OSError):
            msg = f"cannot extract native artifacts into {destination.parent}: {exc}{detail}"
            raise ArtifactError(msg) from exc
        if detail:
            exc.add_note(detail.lstrip("; "))
        raise
    finally:
        for slot in slots:
            slot.temporary.unlink(missing_ok=True)
            if (
                isinstance(slot.original, _BackedUp)
                and slot.phase is not _SlotPhase.ROLLBACK_FAILED
            ):
                slot.original.backup.unlink(missing_ok=True)
    return digest(payload.executable)


def verify(wheel: Path, tarball: Path) -> str:
    """Prove the npm-native executable and library are byte-identical to the wheel's."""
    payload = wheel_artifacts(wheel)
    npm_files = npm_payload(
        tarball,
        executable_name=payload.executable_name,
        library_name=payload.library_name,
    )
    for filename, wheel_bytes, npm_bytes in zip(
        (payload.executable_name, payload.library_name),
        (payload.executable, payload.library),
        npm_files,
        strict=True,
    ):
        if wheel_bytes != npm_bytes:
            raise ArtifactError.mismatch(filename, digest(wheel_bytes), digest(npm_bytes))
    return digest(payload.executable)


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    extract_command = commands.add_parser("extract")
    extract_command.add_argument("wheel", type=Path)
    extract_command.add_argument("destination", type=Path)
    verify_command = commands.add_parser("verify")
    verify_command.add_argument("wheel", type=Path)
    verify_command.add_argument("tarball", type=Path)
    return parser


def main(argv: list[str] | None = None) -> int:
    """Run extract or byte-identity verification."""
    arguments = _parser().parse_args(argv)
    try:
        if arguments.command == "extract":
            sha256 = extract(arguments.wheel, arguments.destination)
        else:
            sha256 = verify(arguments.wheel, arguments.tarball)
    except (ArtifactError, OSError) as exc:
        sys.stderr.write(f"native artifact error: {exc}\n")
        return 1
    sys.stdout.write(f"native executable sha256={sha256}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
