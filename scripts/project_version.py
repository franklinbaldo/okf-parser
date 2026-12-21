#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Read the release version from the root Cargo workspace manifest.

The workspace owns the version shared by Rust, Python, npm and DuckDB artifacts.
The normal reader never falls back to a generated or legacy manifest. The
``--ref`` mode also understands the old pyproject.toml declaration so CI can
compare a migrated branch with a base that predates workspace versioning.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Iterable

_STABLE_SEMVER = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
_FULL_SEMVER = re.compile(
    r"^(?P<major>0|[1-9][0-9]*)"
    r"\.(?P<minor>0|[1-9][0-9]*)"
    r"\.(?P<patch>0|[1-9][0-9]*)"
    r"(?:-(?P<pre>(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
    r"(?:\.(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?"
    r"(?:\+(?P<build>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)


class VersionError(ValueError):
    """Report a missing or malformed project version."""


class _MissingVersionError(VersionError):
    """Identify a historical manifest that predates workspace versioning."""


@dataclass(frozen=True)
class SemVer:
    """Parsed SemVer 2.0.0 version with precedence ordering."""

    major: int
    minor: int
    patch: int
    prerelease: tuple[str, ...]
    build: tuple[str, ...]
    raw: str

    @property
    def is_stable(self) -> bool:
        """Return True when the version has no pre-release or build metadata."""
        return not self.prerelease and not self.build


def parse_semver(version: str) -> SemVer:
    """Parse a SemVer 2.0.0 version string."""
    match = _FULL_SEMVER.fullmatch(version)
    if match is None:
        message = f"invalid SemVer version: {version!r}"
        raise VersionError(message)
    pre = match.group("pre")
    build = match.group("build")
    return SemVer(
        major=int(match.group("major")),
        minor=int(match.group("minor")),
        patch=int(match.group("patch")),
        prerelease=tuple(pre.split(".")) if pre is not None else (),
        build=tuple(build.split(".")) if build is not None else (),
        raw=version,
    )


def _compare_identifier(left_part: str, right_part: str) -> int:
    left_is_num = left_part.isdigit()
    right_is_num = right_part.isdigit()
    if left_is_num and right_is_num:
        diff = int(left_part) - int(right_part)
        return -1 if diff < 0 else (1 if diff > 0 else 0)
    if left_is_num != right_is_num:
        return -1 if left_is_num else 1
    return -1 if left_part < right_part else (1 if left_part > right_part else 0)


def _compare_prerelease(left: tuple[str, ...], right: tuple[str, ...]) -> int:
    if not left or not right:
        return 0 if left == right else (1 if not left else -1)
    for left_part, right_part in zip(left, right, strict=False):
        if (diff := _compare_identifier(left_part, right_part)) != 0:
            return diff
    return 0 if len(left) == len(right) else (-1 if len(left) < len(right) else 1)


def _compare_parsed(left: SemVer, right: SemVer) -> int:
    left_core = (left.major, left.minor, left.patch)
    right_core = (right.major, right.minor, right.patch)
    if left_core != right_core:
        return -1 if left_core < right_core else 1
    return _compare_prerelease(left.prerelease, right.prerelease)


def compare_semver(left: str, right: str) -> int:
    """Compare two SemVer 2.0.0 versions (-1, 0, or +1)."""
    return _compare_parsed(parse_semver(left), parse_semver(right))


def outranks(candidate: str, baseline: str) -> bool:
    """Return True if `candidate` has strictly higher SemVer precedence than `baseline`."""
    return compare_semver(candidate, baseline) > 0


def latest_semver(candidates: Iterable[str], *, stable_only: bool = False) -> str | None:
    """Return the highest-precedence valid SemVer version (stripping an optional `v` prefix)."""
    best: SemVer | None = None
    for raw in candidates:
        token = raw.strip()
        if not token:
            continue
        normalized = token.removeprefix("v")
        try:
            parsed = parse_semver(normalized)
        except VersionError:
            continue
        if stable_only and not parsed.is_stable:
            continue
        if best is None or _compare_parsed(parsed, best) > 0:
            best = parsed
    return best.raw if best is not None else None


def _declared_version(contents: str, source: str, *, legacy: bool = False) -> str:
    try:
        data = tomllib.loads(contents)
    except tomllib.TOMLDecodeError as exc:
        message = f"cannot read {source}: {exc}"
        raise VersionError(message) from exc
    keys = ("project", "version") if legacy else ("workspace", "package", "version")
    value: object = data
    for key in keys:
        if not isinstance(value, dict):
            message = f"{source} has a malformed {'.'.join(keys)} declaration"
            raise VersionError(message)
        if key not in value:
            message = f"{source} has no {'.'.join(keys)}"
            raise _MissingVersionError(message)
        value = value[key]
    if not isinstance(value, str) or not _STABLE_SEMVER.fullmatch(value):
        message = f"{source}: {'.'.join(keys)} must be a stable SemVer (X.Y.Z), got {value!r}"
        raise VersionError(message)
    return value


def project_version(cargo_manifest: Path) -> str:
    """Return the stable `workspace.package.version` from a root Cargo.toml."""
    try:
        contents = cargo_manifest.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        message = f"cannot read {cargo_manifest}: {exc}"
        raise VersionError(message) from exc
    return _declared_version(contents, str(cargo_manifest))


def _git(directory: Path, *arguments: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(  # noqa: S603 - fixed git executable, no shell
            ["git", "-C", str(directory), *arguments],  # noqa: S607
            capture_output=True,
            check=False,
            encoding="utf-8",
        )
    except (OSError, UnicodeError) as exc:
        message = f"cannot read Git history in {directory}: {exc}"
        raise VersionError(message) from exc


def _path_exists_in_commit(repository: Path, commit: str, relative_path: Path) -> bool:
    listing = _git(repository, "ls-tree", "-z", commit, "--", relative_path.as_posix())
    if listing.returncode:
        message = f"cannot inspect {commit}:{relative_path.as_posix()}: {listing.stderr.strip()}"
        raise VersionError(message)
    return bool(listing.stdout)


def _version_at_ref(cargo_manifest: Path, ref: str) -> str:
    manifest = cargo_manifest.resolve()
    location = _git(manifest.parent, "rev-parse", "--show-toplevel")
    if location.returncode:
        message = f"cannot find Git repository for {manifest}: {location.stderr.strip()}"
        raise VersionError(message)
    repository = Path(location.stdout.strip())
    revision = _git(repository, "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")
    if revision.returncode:
        message = f"cannot resolve Git ref {ref!r}: {revision.stderr.strip()}"
        raise VersionError(message)
    commit = revision.stdout.strip()
    try:
        relative_manifest = manifest.relative_to(repository)
    except ValueError as exc:
        message = f"{manifest} is outside Git repository {repository}"
        raise VersionError(message) from exc
    object_name = f"{commit}:{relative_manifest.as_posix()}"
    if _path_exists_in_commit(repository, commit, relative_manifest):
        historical = _git(repository, "show", object_name)
        if historical.returncode:
            message = (
                f"cannot read {ref}:{relative_manifest.as_posix()}: {historical.stderr.strip()}"
            )
            raise VersionError(message)
        try:
            return _declared_version(historical.stdout, f"{ref}:{relative_manifest.as_posix()}")
        except _MissingVersionError:
            pass

    # Only a historical comparison may consult the old Python declaration.
    # Invalid TOML or a declared-but-invalid workspace version fails above.
    legacy_relative = relative_manifest.with_name("pyproject.toml")
    legacy_path = legacy_relative.as_posix()
    if not _path_exists_in_commit(repository, commit, legacy_relative):
        message = f"{ref} has neither workspace.package.version nor a legacy {legacy_path}"
        raise VersionError(message)
    legacy = _git(repository, "show", f"{commit}:{legacy_path}")
    if legacy.returncode:
        message = f"cannot read {ref}:{legacy_path}: {legacy.stderr.strip()}"
        raise VersionError(message)
    return _declared_version(legacy.stdout, f"{ref}:{legacy_path}", legacy=True)


def main(argv: list[str] | None = None) -> int:
    """CLI entry point: print the project version or compare SemVer tags."""
    parser = argparse.ArgumentParser(description="Print workspace.package.version from Cargo.toml.")
    parser.add_argument("--manifest", type=Path, default=Path("Cargo.toml"))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--ref",
        help="Read a base Git ref, allowing legacy pyproject.toml for pre-migration comparisons.",
    )
    mode.add_argument(
        "--outranks",
        nargs=2,
        metavar=("CANDIDATE", "BASELINE"),
        help="Exit 0 iff CANDIDATE has strictly higher SemVer precedence than BASELINE.",
    )
    mode.add_argument(
        "--latest-tag",
        action="store_true",
        help="Print the highest-precedence SemVer tag from arguments or stdin.",
    )
    parser.add_argument(
        "--stable-only",
        action="store_true",
        help="With --latest-tag, ignore pre-release and build-metadata tags.",
    )
    parser.add_argument("tags", nargs="*", help="Optional tag list for --latest-tag.")
    args = parser.parse_args(argv)

    if args.outranks is not None:
        try:
            return 0 if outranks(args.outranks[0], args.outranks[1]) else 1
        except VersionError as exc:
            sys.stderr.write(f"{exc}\n")
            return 2

    if args.latest_tag:
        candidates = args.tags or sys.stdin.read().splitlines()
        latest = latest_semver(candidates, stable_only=args.stable_only)
        if latest is not None:
            sys.stdout.write(f"{latest}\n")
        return 0

    try:
        version = (
            _version_at_ref(args.manifest, args.ref)
            if args.ref is not None
            else project_version(args.manifest)
        )
    except VersionError as exc:
        sys.stderr.write(f"{exc}\n")
        return 1
    sys.stdout.write(f"{version}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
