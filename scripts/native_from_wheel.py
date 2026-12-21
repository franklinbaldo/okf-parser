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
from pathlib import Path

_EXECUTABLE_SPECS: tuple[tuple[str, str, tuple[str, ...]], ...] = (
    (".data/scripts/okf-parser", "okf-core", ("libduckdb.so", "libduckdb.dylib")),
    (".data/scripts/okf-parser.exe", "okf-core.exe", ("duckdb.dll",)),
)
_EXECUTABLE_NAMES = frozenset({"okf-core", "okf-core.exe"})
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
            found_libs = [lib for lib in allowed_libs if f"{scripts_dir}/{lib}" in archive_names]
            if not found_libs:
                raise ArtifactError.missing_library(wheel, allowed_libs)
            if len(found_libs) != 1:
                msg = f"{wheel}: expected one DuckDB library beside okf-parser, found {found_libs}"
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
    for _suffix, exe_name, allowed_libs in _EXECUTABLE_SPECS:
        if f"{_NPM_BIN_PREFIX}{exe_name}" in member_names:
            found_libs = [lib for lib in allowed_libs if f"{_NPM_BIN_PREFIX}{lib}" in member_names]
            if len(found_libs) != 1:
                expected = " or ".join(allowed_libs)
                msg = f"{tarball}: expected {expected} in {_NPM_BIN_PREFIX}, found {found_libs}"
                raise ArtifactError(msg)
            return exe_name, found_libs[0]
    msg = f"{tarball}: missing package/bin/okf-core or package/bin/okf-core.exe"
    raise ArtifactError(msg)


def npm_payload(
    tarball: Path,
    *,
    executable_name: str | None = None,
    library_name: str | None = None,
) -> tuple[bytes, bytes]:
    """Return executable and DuckDB library bytes from one npm-native tarball."""
    try:
        with tarfile.open(tarball, mode="r:gz") as archive:
            if executable_name is None or library_name is None:
                detected_exe, detected_lib = _detect_npm_names(archive, tarball)
                exe_name = executable_name or detected_exe
                lib_name = library_name or detected_lib
            else:
                exe_name, lib_name = executable_name, library_name
            exe_member = f"{_NPM_BIN_PREFIX}{exe_name}"
            lib_member = f"{_NPM_BIN_PREFIX}{lib_name}"
            payloads = []
            for name in (exe_member, lib_member):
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


def _stage_targets(
    parent: Path,
    targets: tuple[tuple[Path, bytes], ...],
    mode: int,
    staged: list[tuple[Path, Path]],
) -> None:
    for path, payload in targets:
        fd, tmp_name = tempfile.mkstemp(dir=parent, prefix=f".{path.name}.tmp-")
        os.close(fd)
        temporary = Path(tmp_name)
        staged.append((temporary, path))
        temporary.write_bytes(payload)
        temporary.chmod(mode)


def _backup_targets(
    parent: Path,
    staged: list[tuple[Path, Path]],
    backups: list[tuple[Path, Path | None, bool]],
) -> None:
    for _temporary, path in staged:
        if path.exists():
            fd, bak_name = tempfile.mkstemp(dir=parent, prefix=f".{path.name}.bak-")
            os.close(fd)
            backup = Path(bak_name)
            backups.append((path, backup, False))
            backup.write_bytes(path.read_bytes())
            backup.chmod(stat.S_IMODE(path.stat().st_mode))
        else:
            backups.append((path, None, False))


def _rollback_targets(
    backups: list[tuple[Path, Path | None, bool]], rollback_failed: set[Path]
) -> None:
    for path, backup, replaced in reversed(backups):
        if not replaced:
            continue
        try:
            if backup is not None and backup.exists():
                backup.replace(path)
            else:
                path.unlink(missing_ok=True)
        except OSError:
            if backup is not None:
                rollback_failed.add(backup)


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
    staged: list[tuple[Path, Path]] = []
    backups: list[tuple[Path, Path | None, bool]] = []
    rollback_failed: set[Path] = set()
    try:
        destination.parent.mkdir(parents=True, exist_ok=True)
        targets = (
            (destination, payload.executable),
            (destination.parent / payload.library_name, payload.library),
        )
        _stage_targets(destination.parent, targets, mode, staged)
        _backup_targets(destination.parent, staged, backups)
        for index, (temporary, path) in enumerate(staged):
            temporary.replace(path)
            _p, backup, _replaced = backups[index]
            backups[index] = (path, backup, True)
    except OSError as exc:
        _rollback_targets(backups, rollback_failed)
        msg = f"cannot extract native artifacts into {destination.parent}: {exc}"
        raise ArtifactError(msg) from exc
    finally:
        for temporary, _path in staged:
            temporary.unlink(missing_ok=True)
        for _path, backup, _replaced in backups:
            if backup is not None and backup not in rollback_failed:
                backup.unlink(missing_ok=True)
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
