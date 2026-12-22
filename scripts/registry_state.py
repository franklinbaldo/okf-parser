#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Inspect public package registries without performing any mutation."""

from __future__ import annotations

import argparse
import json
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import BinaryIO, Final, Never, cast
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

MAX_RESPONSE_BYTES: Final = 2 * 1024 * 1024
USER_AGENT: Final = "okf-parser-release-contract/1"
PYPI_BASE: Final = "https://pypi.org/pypi"
NPM_BASE: Final = "https://registry.npmjs.org"
HTTP_OK: Final = 200
HTTP_NOT_FOUND: Final = 404

RegistryEntry = dict[str, object]
RegistryReport = dict[str, object]


class TargetState(StrEnum):
    """Per-registry artifact state in the publication FSM."""

    ABSENT = "absent"
    PRESENT_PARTIAL_MATCH = "present_partial_match"
    PRESENT_EXPECTED = "present_expected"
    PRESENT_CONFLICT = "present_conflict"
    UNVERIFIABLE = "unverifiable"


class PublishAction(StrEnum):
    """Action selected for one registry target."""

    PUBLISH = "publish"
    RESUME_MISSING = "resume_missing"
    SKIP = "skip"
    BLOCK = "block"


class ReleaseState(StrEnum):
    """Aggregate publication state across all targets in a release."""

    FRESH = "fresh"
    PARTIAL = "partial"
    COMPLETE = "complete"
    BLOCKED = "blocked"


class RegistryScope(StrEnum):
    """Which registries participate in inspection and completeness checks."""

    ALL = "all"
    PYPI = "pypi"
    NPM = "npm"


class RegistryStateError(ValueError):
    """Report an invalid manifest or unreadable registry response."""


@dataclass(frozen=True)
class HttpResult:
    """Bounded HTTP response used by registry inspection and test doubles."""

    status: int
    body: bytes
    url: str


@dataclass(frozen=True)
class RegistryTarget:
    """One registry package/version endpoint pair."""

    registry: str
    package: str
    version: str
    version_url: str
    package_url: str


Fetch = Callable[[str, float], HttpResult]


def _fail(message: str) -> Never:
    raise RegistryStateError(message)


def _read_bounded(stream: BinaryIO) -> bytes:
    data = stream.read(MAX_RESPONSE_BYTES + 1)
    if len(data) > MAX_RESPONSE_BYTES:
        _fail(f"registry response exceeds {MAX_RESPONSE_BYTES} bytes")
    return data


def fetch_https(url: str, timeout: float) -> HttpResult:
    """Fetch one public HTTPS registry document with a strict size limit."""
    if not url.startswith("https://"):
        _fail(f"registry URL must use HTTPS: {url!r}")
    request = Request(  # noqa: S310 -- HTTPS is enforced immediately above.
        url, headers={"Accept": "application/json", "User-Agent": USER_AGENT}
    )
    try:
        with urlopen(request, timeout=timeout) as response:  # noqa: S310
            return HttpResult(
                status=response.status,
                body=_read_bounded(cast("BinaryIO", response)),
                url=response.geturl(),
            )
    except HTTPError as exc:
        return HttpResult(
            status=exc.code,
            body=_read_bounded(cast("BinaryIO", exc)),
            url=url,
        )
    except OSError as exc:
        message = f"cannot fetch {url}: {exc}"
        raise RegistryStateError(message) from exc


def _json_object(result: HttpResult) -> dict[str, object]:
    try:
        value = json.loads(result.body.decode("utf-8"))
    except (UnicodeError, json.JSONDecodeError) as exc:
        _fail(f"cannot decode registry JSON from {result.url}: {exc}")
    if not isinstance(value, dict):
        _fail(f"registry response from {result.url} is not an object")
    return cast("dict[str, object]", value)


def _mapping(value: object, label: str) -> dict[str, object]:
    if not isinstance(value, dict):
        _fail(f"expected {label} to be an object")
    return cast("dict[str, object]", value)


def _string(mapping: dict[str, object], key: str, label: str) -> str:
    value = mapping.get(key)
    if not isinstance(value, str) or not value:
        _fail(f"expected {label}.{key} to be a non-empty string")
    return value


# Not a fixed enum here on purpose: registry_state.py stays decoupled from
# release_contract.py's exact wheel-kind names (one per supported platform,
# e.g. "python-wheel-linux-x86_64") so adding/removing a target platform
# never requires touching this file. Any kind other than npm package kinds is
# treated as a PyPI artifact for okf-parser.
_NPM_BASE_KINDS: Final = {"npm-parser"}
_NPM_OPTIONAL_KINDS: Final = {"npm-duckdb"}
_MIN_PYPI_ARTIFACTS: Final = 2  # at least one wheel + the sdist


def _is_npm_native_kind(kind: str) -> bool:
    return kind == "npm-native" or (
        kind.startswith("npm-native-") and bool(kind.removeprefix("npm-native-").strip())
    )


@dataclass(frozen=True)
class PypiArtifactSpec:
    """Validated manifest specification for one PyPI artifact."""

    kind: str
    filename: str
    sha256: str


@dataclass(frozen=True)
class NpmArtifactSpec:
    """Validated manifest specification for one npm artifact."""

    kind: str
    package: str
    version: str
    sri: str


@dataclass(frozen=True)
class ManifestSpec:
    """Validated manifest parsed before any registry network request."""

    version: str
    pypi: tuple[PypiArtifactSpec, ...]
    npm: dict[str, NpmArtifactSpec]


def _parse_pypi_specs(
    indexed: dict[str, dict[str, object]], pypi_kinds: list[str]
) -> tuple[PypiArtifactSpec, ...]:
    pypi_specs: list[PypiArtifactSpec] = []
    seen_filenames: set[str] = set()
    for kind in pypi_kinds:
        item = indexed[kind]
        filename = _string(item, "filename", kind)
        sha256 = _string(item, "sha256", kind)
        if filename in seen_filenames:
            _fail(f"duplicate manifest PyPI filename {filename!r}")
        seen_filenames.add(filename)
        pypi_specs.append(PypiArtifactSpec(kind=kind, filename=filename, sha256=sha256))
    return tuple(pypi_specs)


def _parse_npm_specs(
    indexed: dict[str, dict[str, object]], npm_kinds: list[str]
) -> dict[str, NpmArtifactSpec]:
    npm_specs: dict[str, NpmArtifactSpec] = {}
    seen_packages: set[str] = set()
    for kind in npm_kinds:
        item = indexed[kind]
        package = _string(item, "package", kind)
        if package in seen_packages:
            _fail(f"duplicate manifest npm package {package!r}")
        seen_packages.add(package)
        npm_specs[kind] = NpmArtifactSpec(
            kind=kind,
            package=package,
            version=_string(item, "version", kind),
            sri=_string(item, "sri", kind),
        )
    return npm_specs


def _parse_manifest(manifest: dict[str, object]) -> ManifestSpec:
    version = manifest.get("version")
    artifacts = manifest.get("artifacts")
    if not isinstance(version, str) or not version:
        _fail("manifest version must be a non-empty string")
    if not isinstance(artifacts, list):
        _fail("manifest artifacts must be a list")
    indexed: dict[str, dict[str, object]] = {}
    for raw in artifacts:
        item = _mapping(raw, "manifest artifact")
        kind = _string(item, "kind", "manifest artifact")
        if kind in indexed:
            _fail(f"duplicate manifest artifact kind {kind!r}")
        indexed[kind] = item
    if not _NPM_BASE_KINDS.issubset(indexed):
        _fail("manifest artifact set is missing an npm package")
    npm_kinds = sorted(
        kind
        for kind in indexed
        if kind in _NPM_BASE_KINDS or kind in _NPM_OPTIONAL_KINDS or _is_npm_native_kind(kind)
    )
    pypi_kinds = sorted(set(indexed) - set(npm_kinds))
    unknown_npm = sorted(kind for kind in pypi_kinds if kind.startswith("npm-"))
    if unknown_npm:
        _fail(f"unsupported npm artifact kind {unknown_npm[0]!r}")
    if len(pypi_kinds) < _MIN_PYPI_ARTIFACTS:
        _fail("manifest artifact set is missing a PyPI wheel or sdist")
    if "python-sdist" not in pypi_kinds:
        _fail("manifest artifact set is missing the python-sdist")
    return ManifestSpec(
        version=version,
        pypi=_parse_pypi_specs(indexed, pypi_kinds),
        npm=_parse_npm_specs(indexed, npm_kinds),
    )


def _probe_package(url: str, fetch: Fetch, timeout: float) -> tuple[bool | None, str]:
    try:
        result = fetch(url, timeout)
    except RegistryStateError as exc:
        return None, str(exc)
    if result.status == HTTP_NOT_FOUND:
        return False, "package name is currently unregistered"
    if result.status == HTTP_OK:
        return True, "package already exists"
    return None, f"package lookup returned HTTP {result.status}"


def _unverifiable_entry(
    *, registry: str, package: str, version: str, url: str, reason: str
) -> RegistryEntry:
    return {
        "registry": registry,
        "package": package,
        "version": version,
        "state": TargetState.UNVERIFIABLE.value,
        "reason": reason,
        "version_url": url,
        "package_exists": None,
    }


def _absent_entry(target: RegistryTarget, fetch: Fetch, timeout: float) -> RegistryEntry:
    package_exists, bootstrap_reason = _probe_package(target.package_url, fetch, timeout)
    if package_exists is None:
        return _unverifiable_entry(
            registry=target.registry,
            package=target.package,
            version=target.version,
            url=target.version_url,
            reason=bootstrap_reason,
        )
    return {
        "registry": target.registry,
        "package": target.package,
        "version": target.version,
        "state": TargetState.ABSENT.value,
        "reason": "target version is not published",
        "version_url": target.version_url,
        "package_exists": package_exists,
        "bootstrap_reason": bootstrap_reason,
    }


def _pypi_digests(document: dict[str, object]) -> dict[str, str]:
    urls = document.get("urls")
    if not isinstance(urls, list):
        _fail("PyPI response has no urls list")
    digests: dict[str, str] = {}
    for raw in urls:
        item = _mapping(raw, "PyPI file")
        filename = _string(item, "filename", "PyPI file")
        digest_map = _mapping(item.get("digests"), f"PyPI file {filename}.digests")
        digests[filename] = _string(digest_map, "sha256", f"PyPI file {filename}.digests")
    return digests


def _classify_pypi_digests(
    version: str,
    version_url: str,
    expected: dict[str, str],
    actual: dict[str, str],
) -> RegistryEntry:
    package = "okf-parser"
    missing = sorted(set(expected) - set(actual))
    unexpected = sorted(set(actual) - set(expected))
    mismatched = sorted(
        name for name, digest in expected.items() if name in actual and actual[name] != digest
    )
    if unexpected or mismatched:
        details = []
        if missing:
            details.append(f"missing files: {', '.join(missing)}")
        if unexpected:
            details.append(f"unexpected files: {', '.join(unexpected)}")
        if mismatched:
            details.append(f"digest mismatch: {', '.join(mismatched)}")
        return {
            "registry": "pypi",
            "package": package,
            "version": version,
            "state": TargetState.PRESENT_CONFLICT.value,
            "reason": "; ".join(details),
            "version_url": version_url,
            "package_exists": True,
        }
    if missing:
        if not actual:
            return {
                "registry": "pypi",
                "package": package,
                "version": version,
                "state": TargetState.PRESENT_CONFLICT.value,
                "reason": "PyPI version exists with no published files",
                "version_url": version_url,
                "package_exists": True,
            }
        return {
            "registry": "pypi",
            "package": package,
            "version": version,
            "state": TargetState.PRESENT_PARTIAL_MATCH.value,
            "reason": f"missing files: {', '.join(missing)}",
            "missing_files": missing,
            "version_url": version_url,
            "package_exists": True,
        }
    return {
        "registry": "pypi",
        "package": package,
        "version": version,
        "state": TargetState.PRESENT_EXPECTED.value,
        "reason": "wheel and source distribution match the manifest",
        "version_url": version_url,
        "package_exists": True,
    }


def _pypi_state(
    version: str,
    artifacts: tuple[PypiArtifactSpec, ...],
    fetch: Fetch,
    timeout: float,
) -> RegistryEntry:
    package = "okf-parser"
    version_url = f"{PYPI_BASE}/{package}/{version}/json"
    package_url = f"{PYPI_BASE}/{package}/json"
    try:
        result = fetch(version_url, timeout)
    except RegistryStateError as exc:
        return _unverifiable_entry(
            registry="pypi", package=package, version=version, url=version_url, reason=str(exc)
        )
    if result.status == HTTP_NOT_FOUND:
        target = RegistryTarget("pypi", package, version, version_url, package_url)
        return _absent_entry(target, fetch, timeout)
    if result.status != HTTP_OK:
        return _unverifiable_entry(
            registry="pypi",
            package=package,
            version=version,
            url=version_url,
            reason=f"version lookup returned HTTP {result.status}",
        )
    try:
        actual = _pypi_digests(_json_object(result))
    except RegistryStateError as exc:
        return _unverifiable_entry(
            registry="pypi", package=package, version=version, url=version_url, reason=str(exc)
        )
    expected = {item.filename: item.sha256 for item in artifacts}
    return _classify_pypi_digests(version, version_url, expected, actual)


def _npm_state(
    artifact: NpmArtifactSpec,
    fetch: Fetch,
    timeout: float,
) -> RegistryEntry:
    package = artifact.package
    version = artifact.version
    encoded = quote(package, safe="")
    version_url = f"{NPM_BASE}/{encoded}/{quote(version, safe='')}"
    package_url = f"{NPM_BASE}/{encoded}"
    try:
        result = fetch(version_url, timeout)
    except RegistryStateError as exc:
        return _unverifiable_entry(
            registry="npm", package=package, version=version, url=version_url, reason=str(exc)
        )
    if result.status == HTTP_NOT_FOUND:
        target = RegistryTarget("npm", package, version, version_url, package_url)
        return _absent_entry(target, fetch, timeout)
    if result.status != HTTP_OK:
        return _unverifiable_entry(
            registry="npm",
            package=package,
            version=version,
            url=version_url,
            reason=f"version lookup returned HTTP {result.status}",
        )
    try:
        document = _json_object(result)
        if _string(document, "name", "npm version") != package:
            _fail("npm package identity differs from the manifest")
        if _string(document, "version", "npm version") != version:
            _fail("npm version identity differs from the manifest")
        distribution = _mapping(document.get("dist"), "npm version.dist")
        actual = _string(distribution, "integrity", "npm version.dist")
    except RegistryStateError as exc:
        return _unverifiable_entry(
            registry="npm", package=package, version=version, url=version_url, reason=str(exc)
        )
    if actual != artifact.sri:
        return {
            "registry": "npm",
            "package": package,
            "version": version,
            "state": TargetState.PRESENT_CONFLICT.value,
            "reason": "registry integrity differs from the manifest",
            "version_url": version_url,
            "package_exists": True,
        }
    return {
        "registry": "npm",
        "package": package,
        "version": version,
        "state": TargetState.PRESENT_EXPECTED.value,
        "reason": "registry integrity matches the manifest",
        "version_url": version_url,
        "package_exists": True,
    }


def _action(state: TargetState) -> PublishAction:
    if state == TargetState.ABSENT:
        return PublishAction.PUBLISH
    if state == TargetState.PRESENT_PARTIAL_MATCH:
        return PublishAction.RESUME_MISSING
    if state == TargetState.PRESENT_EXPECTED:
        return PublishAction.SKIP
    return PublishAction.BLOCK


def _release_state(states: list[TargetState]) -> ReleaseState:
    allowed = {
        TargetState.ABSENT,
        TargetState.PRESENT_PARTIAL_MATCH,
        TargetState.PRESENT_EXPECTED,
    }
    if not all(state in allowed for state in states):
        return ReleaseState.BLOCKED
    if all(state == TargetState.PRESENT_EXPECTED for state in states):
        return ReleaseState.COMPLETE
    if all(state == TargetState.ABSENT for state in states):
        return ReleaseState.FRESH
    return ReleaseState.PARTIAL


def _parse_registry_scope(registry: RegistryScope | str) -> RegistryScope:
    if isinstance(registry, RegistryScope):
        return registry
    try:
        return RegistryScope(registry)
    except ValueError as exc:
        msg = f"unsupported registry scope {registry!r}; expected all, pypi, or npm"
        raise RegistryStateError(msg) from exc


def inspect_registry_state(
    manifest: dict[str, object],
    *,
    fetch: Fetch | None = None,
    timeout: float = 15.0,
    registry: RegistryScope | str = RegistryScope.ALL,
) -> RegistryReport:
    """Classify registry state for targets matching the requested scope."""
    if timeout <= 0:
        _fail("registry timeout must be positive")
    scope = _parse_registry_scope(registry)
    active_fetch = fetch_https if fetch is None else fetch
    spec = _parse_manifest(manifest)

    entries: list[RegistryEntry] = []
    plan_entries: list[RegistryEntry] = []
    if scope in {RegistryScope.ALL, RegistryScope.PYPI}:
        pypi_entry = _pypi_state(spec.version, spec.pypi, active_fetch, timeout)
        entries.append(pypi_entry)
        plan_entries.append(pypi_entry)
    if scope in {RegistryScope.ALL, RegistryScope.NPM}:
        parser_entry = _npm_state(spec.npm["npm-parser"], active_fetch, timeout)
        entries.append(parser_entry)
        duckdb_entry: RegistryEntry | None = None
        if "npm-duckdb" in spec.npm:
            duckdb_entry = _npm_state(spec.npm["npm-duckdb"], active_fetch, timeout)
            entries.append(duckdb_entry)
        for kind in sorted(k for k in spec.npm if _is_npm_native_kind(k)):
            native_entry = _npm_state(spec.npm[kind], active_fetch, timeout)
            entries.append(native_entry)
            # Publish native companions before npm-parser (and legacy npm-duckdb).
            plan_entries.append(native_entry)
        plan_entries.append(parser_entry)
        if duckdb_entry is not None:
            plan_entries.append(duckdb_entry)

    states = [TargetState(str(entry["state"])) for entry in entries]
    release_state = _release_state(states)
    plan: list[dict[str, object]] = []
    for entry in plan_entries:
        item: dict[str, object] = {
            "registry": entry["registry"],
            "package": entry["package"],
            "action": _action(TargetState(str(entry["state"]))).value,
        }
        if "missing_files" in entry:
            item["missing_files"] = entry["missing_files"]
        plan.append(item)
    return {
        "schema_version": 1,
        "registry_scope": scope.value,
        "version": spec.version,
        "release_state": release_state.value,
        "safe_to_publish": release_state != ReleaseState.BLOCKED,
        "complete": release_state == ReleaseState.COMPLETE,
        "entries": entries,
        "plan": plan,
    }


def wait_for_complete_registry_state(  # noqa: PLR0913 - injectable clock/sleep for deterministic tests
    manifest: dict[str, object],
    *,
    fetch: Fetch | None = None,
    timeout: float = 15.0,
    registry: RegistryScope | str = RegistryScope.ALL,
    wait_seconds: float = 0.0,
    poll_interval: float = 10.0,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
) -> RegistryReport:
    """Poll registries until complete, conflicted, or wait_seconds elapses."""
    if wait_seconds < 0:
        _fail("wait-complete-seconds must not be negative")
    if poll_interval <= 0:
        _fail("poll-interval must be positive")
    deadline = monotonic() + wait_seconds
    while True:
        report = inspect_registry_state(manifest, fetch=fetch, timeout=timeout, registry=registry)
        entries = cast("list[RegistryEntry]", report["entries"])
        has_conflict = any(
            entry["state"] == TargetState.PRESENT_CONFLICT.value for entry in entries
        )
        if report["complete"] is True or has_conflict or wait_seconds == 0:
            return report
        remaining = deadline - monotonic()
        if remaining <= 0:
            return report
        sleep(min(poll_interval, remaining))


def write_registry_report(path: Path, report: RegistryReport) -> None:
    """Write one deterministic registry-state report."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def _read_manifest(path: Path) -> dict[str, object]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        _fail(f"cannot read manifest {path}: {exc}")
    if not isinstance(value, dict):
        _fail(f"manifest {path} is not a JSON object")
    return cast("dict[str, object]", value)


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=Path("release/manifest.json"))
    parser.add_argument("--output", type=Path, default=Path("release/registry-state.json"))
    parser.add_argument("--timeout", type=float, default=15.0)
    parser.add_argument(
        "--registry",
        choices=tuple(scope.value for scope in RegistryScope),
        default=RegistryScope.ALL.value,
        help="Limit inspection and completeness checks to all registries, pypi, or npm.",
    )
    parser.add_argument(
        "--require-complete",
        action="store_true",
        help="Exit non-zero unless every target in the selected scope is present and matching.",
    )
    parser.add_argument(
        "--wait-complete-seconds",
        type=float,
        default=0.0,
        help="Poll for up to this many seconds when --require-complete sees eventual lag.",
    )
    parser.add_argument(
        "--poll-interval",
        type=float,
        default=10.0,
        help="Seconds between registry polls while waiting for completion.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    """Run the read-only registry preflight CLI."""
    arguments = _parser().parse_args(argv)
    try:
        if arguments.wait_complete_seconds < 0:
            _fail("wait-complete-seconds must not be negative")
        if arguments.poll_interval <= 0:
            _fail("poll-interval must be positive")
        if arguments.wait_complete_seconds > 0 and not arguments.require_complete:
            _fail("--wait-complete-seconds requires --require-complete")
        manifest = _read_manifest(arguments.manifest.resolve())
        if arguments.require_complete and arguments.wait_complete_seconds > 0:
            report = wait_for_complete_registry_state(
                manifest,
                timeout=arguments.timeout,
                registry=arguments.registry,
                wait_seconds=arguments.wait_complete_seconds,
                poll_interval=arguments.poll_interval,
            )
        else:
            report = inspect_registry_state(
                manifest,
                timeout=arguments.timeout,
                registry=arguments.registry,
            )
        write_registry_report(arguments.output.resolve(), report)
    except RegistryStateError as exc:
        sys.stderr.write(f"registry preflight error: {exc}\n")
        return 2
    sys.stdout.write(json.dumps(report, indent=2, sort_keys=True) + "\n")
    if arguments.require_complete:
        if report["complete"] is True:
            return 0
        sys.stderr.write(
            f"registry preflight error: release is not complete for registry scope "
            f"{arguments.registry}\n"
        )
        return 3 if report["safe_to_publish"] is not True else 4
    return 0 if report["safe_to_publish"] is True else 3


if __name__ == "__main__":
    raise SystemExit(main())
