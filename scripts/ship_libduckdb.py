#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Put the linked libduckdb into a wheel, next to the `okf-parser` executable.

A release binary links DuckDB's own prebuilt library (`fetch_libduckdb.py`)
and looks for it in its own directory (`$ORIGIN`, `@executable_path`, or
the `.exe`'s folder on Windows; see `rust-core/build.rs`). Installers copy
everything in a wheel's `.data/scripts/` into the same directory, so the
library goes there, and the wheel's RECORD is rewritten to list it.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import os
import shutil
import sys
import tempfile
import zipfile
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

_EXECUTABLES = (".data/scripts/okf-parser", ".data/scripts/okf-parser.exe")


class _WheelTxState(StrEnum):
    """Per-wheel atomic replacement state."""

    STAGED = "staged"
    BACKED_UP = "backed_up"
    COMMITTED = "committed"
    RESTORED = "restored"
    RESTORE_FAILED = "restore_failed"


@dataclass
class _WheelTx:
    """Mutable transaction record for one wheel being patched."""

    wheel: Path
    member: str
    temp: Path
    backup: Path | None = None
    state: _WheelTxState = _WheelTxState.STAGED


class ShipError(ValueError):
    """The wheel is not a single-executable okf-parser wheel."""


def _record_line(name: str, payload: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(payload).digest()).rstrip(b"=").decode()
    return f"{name},sha256={digest},{len(payload)}"


def _stage_wheel(wheel: Path, library_name: str, payload: bytes) -> tuple[str, Path]:
    with zipfile.ZipFile(wheel) as source:
        entries = [(info, source.read(info.filename)) for info in source.infolist()]
    names = [info.filename for info, _ in entries]
    executables = [name for name in names if name.endswith(_EXECUTABLES)]
    if len(executables) != 1:
        msg = f"{wheel.name}: expected one okf-parser executable, found {executables}"
        raise ShipError(msg)
    member = executables[0].rsplit("/", 1)[0] + "/" + library_name
    if member in names:
        msg = f"{wheel.name}: already ships {member}"
        raise ShipError(msg)
    records = [name for name in names if name.endswith(".dist-info/RECORD")]
    if len(records) != 1:
        msg = f"{wheel.name}: expected one RECORD, found {records}"
        raise ShipError(msg)
    fd, tmp_name = tempfile.mkstemp(dir=wheel.parent, prefix=f".{wheel.name}.", suffix=".tmp")
    os.close(fd)
    temporary = Path(tmp_name)
    library_info = zipfile.ZipInfo(member, date_time=(1980, 1, 1, 0, 0, 0))
    library_info.external_attr = 0o100755 << 16
    library_info.compress_type = zipfile.ZIP_DEFLATED
    shipped = False
    try:
        with zipfile.ZipFile(temporary, "w", compression=zipfile.ZIP_DEFLATED) as target:
            for info, data in entries:
                # The library goes in before the .dist-info files, which stay last.
                if not shipped and ".dist-info/" in info.filename:
                    target.writestr(library_info, payload)
                    shipped = True
                if info.filename != records[0]:
                    target.writestr(info, data)
                    continue
                lines = data.decode("utf-8").splitlines()
                rest = [line for line in lines if not line.startswith(records[0] + ",")]
                rest.extend((_record_line(member, payload), f"{records[0]},,"))
                target.writestr(info, ("\n".join(rest) + "\n").encode("utf-8"))
    except Exception:
        temporary.unlink(missing_ok=True)
        raise
    return member, temporary


def ship(wheel: Path, library: Path) -> str:
    """Add `library` beside the wheel's executable and return its member name."""
    payload = library.read_bytes()
    member, temporary = _stage_wheel(wheel, library.name, payload)
    try:
        temporary.replace(wheel)
    finally:
        temporary.unlink(missing_ok=True)
    return member


def _validate_unique_wheels(wheels: list[Path]) -> None:
    seen_wheels: set[Path] = set()
    for wheel in wheels:
        resolved = wheel.resolve()
        if resolved in seen_wheels:
            msg = f"duplicate wheel argument: {wheel}"
            raise ShipError(msg)
        seen_wheels.add(resolved)


def _rollback_txs(txs: list[_WheelTx]) -> None:
    for tx in reversed(txs):
        if (
            tx.state in {_WheelTxState.BACKED_UP, _WheelTxState.COMMITTED}
            and tx.backup is not None
            and tx.backup.exists()
        ):
            try:
                tx.backup.replace(tx.wheel)
                tx.state = _WheelTxState.RESTORED
            except OSError as rollback_exc:
                tx.state = _WheelTxState.RESTORE_FAILED
                sys.stderr.write(
                    f"ship_libduckdb: rollback failed for {tx.wheel} "
                    f"(backup kept at {tx.backup}): {rollback_exc}\n"
                )


def main(argv: list[str] | None = None) -> int:
    """CLI entry point: ship the library into every given wheel."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--library", type=Path, required=True)
    parser.add_argument("wheels", nargs="+", type=Path)
    arguments = parser.parse_args(argv)
    txs: list[_WheelTx] = []
    try:
        _validate_unique_wheels(arguments.wheels)
        payload = arguments.library.read_bytes()
        for wheel in arguments.wheels:
            member, temporary = _stage_wheel(wheel, arguments.library.name, payload)
            txs.append(_WheelTx(wheel=wheel, member=member, temp=temporary))
        for tx in txs:
            fd, bak_name = tempfile.mkstemp(
                dir=tx.wheel.parent, prefix=f".{tx.wheel.name}.", suffix=".bak"
            )
            os.close(fd)
            tx.backup = Path(bak_name)
            shutil.copy2(tx.wheel, tx.backup)
            tx.state = _WheelTxState.BACKED_UP
            tx.temp.replace(tx.wheel)
            tx.state = _WheelTxState.COMMITTED
        for tx in txs:
            sys.stdout.write(f"{tx.wheel.name}: ships {tx.member}\n")
    except (ShipError, OSError, UnicodeDecodeError, zipfile.BadZipFile) as exc:
        _rollback_txs(txs)
        sys.stderr.write(f"ship_libduckdb: {exc}\n")
        return 1
    finally:
        for tx in txs:
            tx.temp.unlink(missing_ok=True)
            if tx.backup is not None and tx.state != _WheelTxState.RESTORE_FAILED:
                tx.backup.unlink(missing_ok=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
