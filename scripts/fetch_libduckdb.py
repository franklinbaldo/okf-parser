#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Fetch the official prebuilt libduckdb the binary links in CI and releases.

Compiling DuckDB into the binary (the `bundled` feature, still the default
for source builds) costs about half an hour of C++ per build. Releases and CI
link the library DuckDB itself publishes instead: this script downloads it for
one Rust target, checks it against a pinned SHA-256, and extracts it under
`target/libduckdb/<target>/`, where `DUCKDB_LIB_DIR` points the build at it.
A macOS universal library is cut down to the target's own slice.

The pins follow the `duckdb` crate in Cargo.lock: crate `1.MMmmpp.x` wraps
DuckDB `MM.mm.pp`, and a crate bump without new pins fails here, loudly.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import os
import platform
import re
import shutil
import struct
import sys
import tempfile
import urllib.request
import zipfile
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

DUCKDB_VERSION = "1.5.4"
_URL = "https://github.com/duckdb/duckdb/releases/download/v{version}/{archive}"


@dataclass(frozen=True, slots=True)
class Archive:
    """One official libduckdb release archive and the library inside it."""

    name: str
    sha256: str
    library: str
    #: The Mach-O CPU type to keep from a universal library, if any.
    macho_cpu: int | None = None


_ARM64 = 0x0100000C
_X86_64 = 0x01000007
_FAT_MAGIC = b"\xca\xfe\xba\xbe"
_FAT_MAGIC_64 = b"\xca\xfe\xba\xbf"
_MACHO_MAGIC_BYTES = 4
_FAT_HEADER_BYTES = 8
_THIN_MACHO_MAGICS = frozenset(
    {
        b"\xcf\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xce",
    }
)
ARCHIVES: dict[str, Archive] = {
    "x86_64-unknown-linux-gnu": Archive(
        "libduckdb-linux-amd64.zip",
        "838d98a85e697bab9935010c88a8c67d3312ccedcab4cb4a0ba01da65113bb70",
        "libduckdb.so",
    ),
    "aarch64-unknown-linux-gnu": Archive(
        "libduckdb-linux-arm64.zip",
        "7e154fd14d5b7afd7c9f36071000bf4badd3fa57a125cf7dc596f2c5ad82c1b2",
        "libduckdb.so",
    ),
    "x86_64-apple-darwin": Archive(
        "libduckdb-osx-universal.zip",
        "3f3c52970ad1407ec5037062e1a5e575b24bd5b993c889f89fe5876eff47782c",
        "libduckdb.dylib",
        _X86_64,
    ),
    "aarch64-apple-darwin": Archive(
        "libduckdb-osx-universal.zip",
        "3f3c52970ad1407ec5037062e1a5e575b24bd5b993c889f89fe5876eff47782c",
        "libduckdb.dylib",
        _ARM64,
    ),
    "x86_64-pc-windows-msvc": Archive(
        "libduckdb-windows-amd64.zip",
        "74e73afd3b010c6f310e14a961fff679f876952bc196f82584b0e2e76d11a91f",
        "duckdb.dll",
    ),
}
_HEADERS = ("duckdb.h",)
#: What the linker needs besides the library itself (the MSVC import library).
_LINK_ONLY = ("duckdb.lib",)


class FetchError(RuntimeError):
    """The pinned library could not be fetched or does not match its pin."""


def host_target() -> str:
    """The Rust target triple of this machine, among the ones pinned."""
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}
    system = {"Linux": "unknown-linux-gnu", "Darwin": "apple-darwin", "Windows": "pc-windows-msvc"}
    return f"{arch.get(machine, machine)}-{system.get(platform.system(), platform.system())}"


def crate_duckdb_version(lockfile: Path) -> str:
    """The DuckDB version the locked `duckdb` crate wraps."""
    text = lockfile.read_text(encoding="utf-8")
    match = re.search(r'name = "duckdb"\nversion = "1\.(\d+)\.\d+"', text)
    if match is None:
        msg = f"{lockfile} does not lock the duckdb crate"
        raise FetchError(msg)
    encoded = int(match.group(1))
    return f"{encoded // 10000}.{encoded // 100 % 100}.{encoded % 100}"


def _verify_thin_macho(library: bytes, magic: bytes, cpu: int) -> bytes:
    if len(library) < _FAT_HEADER_BYTES:
        msg = "thin Mach-O header is truncated"
        raise FetchError(msg)
    endian = "<I" if magic in {b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"} else ">I"
    (thin_cpu,) = struct.unpack(endian, library[_MACHO_MAGIC_BYTES:_FAT_HEADER_BYTES])
    if thin_cpu != cpu:
        msg = f"thin Mach-O CPU type {thin_cpu:#x} does not match expected {cpu:#x}"
        raise FetchError(msg)
    return library


def thin(library: bytes, cpu: int) -> bytes:
    """The `cpu` slice of a universal (fat) Mach-O library, or a thin Mach-O as is."""
    if len(library) < _MACHO_MAGIC_BYTES:
        msg = "Mach-O library is truncated"
        raise FetchError(msg)
    magic = library[:_MACHO_MAGIC_BYTES]
    if magic in _THIN_MACHO_MAGICS:
        return _verify_thin_macho(library, magic, cpu)
    if magic not in (_FAT_MAGIC, _FAT_MAGIC_64):
        msg = f"unexpected Mach-O magic {magic!r}"
        raise FetchError(msg)
    if len(library) < _FAT_HEADER_BYTES:
        msg = "universal Mach-O header is truncated"
        raise FetchError(msg)
    (count,) = struct.unpack(">I", library[_MACHO_MAGIC_BYTES:_FAT_HEADER_BYTES])
    is_64 = magic == _FAT_MAGIC_64
    entry_size = 32 if is_64 else 20
    if len(library) < 8 + count * entry_size:
        msg = "universal Mach-O architecture table is truncated"
        raise FetchError(msg)
    for index in range(count):
        start = 8 + index * entry_size
        entry = library[start : start + entry_size]
        if is_64:
            slice_cpu, _subtype, offset, size, _align, _reserved = struct.unpack(">IIQQII", entry)
        else:
            slice_cpu, _subtype, offset, size, _align = struct.unpack(">IIIII", entry)
        if slice_cpu == cpu:
            if offset + size > len(library):
                msg = f"universal Mach-O slice for CPU type {cpu:#x} exceeds binary size"
                raise FetchError(msg)
            return library[offset : offset + size]
    msg = f"universal library has no slice for CPU type {cpu:#x}"
    raise FetchError(msg)


def download(url: str) -> bytes:
    """Read `url` whole; honours the usual proxy and CA environment."""
    with urllib.request.urlopen(url, timeout=300) as response:  # noqa: S310 - fixed https URL
        return response.read()


class _ReplaceState(StrEnum):
    STAGING = "staging"
    BACKED_UP = "backed_up"
    PROMOTED = "promoted"
    ROLLED_BACK = "rolled_back"
    ROLLBACK_FAILED = "rollback_failed"


def _replace_directory(staging: Path, destination: Path) -> None:
    backup_holder: Path | None = None
    backup_path: Path | None = None
    state = _ReplaceState.STAGING
    try:
        if destination.exists():
            backup_holder = Path(
                tempfile.mkdtemp(prefix=f".{destination.name}.bak-", dir=destination.parent)
            )
            backup_path = backup_holder / destination.name
            destination.replace(backup_path)
            state = _ReplaceState.BACKED_UP
        staging.replace(destination)
        state = _ReplaceState.PROMOTED
    except Exception:
        if state == _ReplaceState.BACKED_UP and backup_path is not None:
            try:
                backup_path.replace(destination)
                state = _ReplaceState.ROLLED_BACK
            except OSError:
                state = _ReplaceState.ROLLBACK_FAILED
        raise
    finally:
        if backup_holder is not None and state in {
            _ReplaceState.STAGING,
            _ReplaceState.PROMOTED,
            _ReplaceState.ROLLED_BACK,
        }:
            shutil.rmtree(backup_holder, ignore_errors=True)


def fetch(target: str, destination: Path, payload: bytes | None = None) -> Path:
    """Extract the pinned library for `target` into `destination`; return it."""
    archive = ARCHIVES.get(target)
    if archive is None:
        msg = f"no pinned libduckdb for target {target!r}; known: {', '.join(ARCHIVES)}"
        raise FetchError(msg)
    if payload is None:
        payload = download(_URL.format(version=DUCKDB_VERSION, archive=archive.name))
    digest = hashlib.sha256(payload).hexdigest()
    if digest != archive.sha256:
        msg = f"{archive.name}: sha256 {digest} does not match the pin {archive.sha256}"
        raise FetchError(msg)
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{destination.name}.tmp-", dir=destination.parent))
    try:
        with zipfile.ZipFile(io.BytesIO(payload)) as zipped:
            for member in (*_HEADERS, *_LINK_ONLY):
                if member in zipped.namelist():
                    (staging / member).write_bytes(zipped.read(member))
            library = zipped.read(archive.library)
        if archive.macho_cpu is not None:
            library = thin(library, archive.macho_cpu)
        (staging / archive.library).write_bytes(library)
        (staging / ".pin-version").write_text(f"{DUCKDB_VERSION}\n", encoding="utf-8")
        _replace_directory(staging, destination)
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return destination / archive.library


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default=None, help="Rust target triple (default: this host)")
    parser.add_argument(
        "--root",
        type=Path,
        default=None,
        help="repository root (default: cwd, respecting CARGO_TARGET_DIR)",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=None,
        help="explicit Cargo target directory for libduckdb extraction",
    )
    parser.add_argument(
        "--github-env",
        action="store_true",
        help="export DUCKDB_LIB_DIR, DUCKDB_INCLUDE_DIR and DUCKDB_LIBRARY to $GITHUB_ENV",
    )
    parser.add_argument(
        "--runtime",
        action="store_true",
        help="also put the library on the loader path, for tests run from target/",
    )
    return parser


def check_pins(lockfile: Path) -> None:
    """Refuse pins for a DuckDB other than the one the locked crate wraps."""
    locked = crate_duckdb_version(lockfile)
    if locked != DUCKDB_VERSION:
        msg = f"Cargo.lock wraps DuckDB {locked}, but the pins are for {DUCKDB_VERSION}"
        raise FetchError(msg)


def _resolve_paths(
    root_arg: Path | None,
    target: str,
    target_dir_arg: Path | None = None,
) -> tuple[Path, Path]:
    root = (root_arg if root_arg is not None else Path.cwd()).resolve()
    if target_dir_arg is not None:
        target_dir = target_dir_arg if target_dir_arg.is_absolute() else root / target_dir_arg
        return root / "Cargo.lock", target_dir / "libduckdb" / target
    if root_arg is not None:
        return root / "Cargo.lock", root / "target" / "libduckdb" / target
    raw_target_dir = os.environ.get("CARGO_TARGET_DIR")
    if raw_target_dir:
        target_dir = Path(raw_target_dir)
        if not target_dir.is_absolute():
            target_dir = root / target_dir
    else:
        target_dir = root / "target"
    return root / "Cargo.lock", target_dir / "libduckdb" / target


def main(argv: list[str] | None = None) -> int:
    """Fetch, verify and extract; optionally export the build environment."""
    arguments = _parser().parse_args(argv)
    target = arguments.target or host_target()
    lockfile, destination = _resolve_paths(arguments.root, target, arguments.target_dir)
    try:
        check_pins(lockfile)
        library = fetch(target, destination)
        directory = library.parent
        exports = {
            "DUCKDB_LIB_DIR": str(directory),
            "DUCKDB_INCLUDE_DIR": str(directory),
            "DUCKDB_LIBRARY": str(library),
        }
        github_path_entry: str | None = None
        if arguments.runtime:
            if target.endswith("pc-windows-msvc"):
                github_path_entry = str(directory)
            else:
                variable = (
                    "DYLD_LIBRARY_PATH" if target.endswith("apple-darwin") else "LD_LIBRARY_PATH"
                )
                previous = os.environ.get(variable)
                exports[variable] = str(directory) + (os.pathsep + previous if previous else "")
        if arguments.github_env:
            with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as handle:
                handle.writelines(f"{key}={value}\n" for key, value in exports.items())
            if github_path_entry is not None:
                with Path(os.environ["GITHUB_PATH"]).open("a", encoding="utf-8") as handle:
                    handle.write(f"{github_path_entry}\n")
        if github_path_entry is not None:
            previous = os.environ.get("PATH")
            exports["PATH"] = github_path_entry + (os.pathsep + previous if previous else "")
    except (FetchError, OSError, KeyError, zipfile.BadZipFile) as exc:
        sys.stderr.write(f"fetch_libduckdb: {exc}\n")
        return 1
    for key, value in exports.items():
        sys.stdout.write(f"{key}={value}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
