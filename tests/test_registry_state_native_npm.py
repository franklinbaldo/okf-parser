"""Regression coverage for the native npm artifact in registry preflight."""

from __future__ import annotations

import json
from typing import TYPE_CHECKING, cast

import pytest

from scripts.registry_state import NPM_BASE, PYPI_BASE, HttpResult, inspect_registry_state

if TYPE_CHECKING:
    from collections.abc import Callable

VERSION = "1.2.3"


def _result(url: str, status: int, payload: object | None = None) -> HttpResult:
    body = b"" if payload is None else json.dumps(payload).encode()
    return HttpResult(status=status, body=body, url=url)


def _fetcher(routes: dict[str, HttpResult]) -> Callable[[str, float], HttpResult]:
    def fetch(url: str, timeout: float) -> HttpResult:
        assert timeout > 0
        return routes[url]

    return fetch


def _npm_payload(package: str, integrity: str) -> object:
    return {
        "name": package,
        "version": VERSION,
        "dist": {"integrity": integrity},
    }


def _manifest() -> dict[str, object]:
    return {
        "schema_version": 1,
        "version": VERSION,
        "artifacts": [
            {
                "kind": "python-wheel",
                "package": "okf-parser",
                "version": VERSION,
                "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
                "sha256": "a" * 64,
                "sri": "sha512-wheel",
            },
            {
                "kind": "python-sdist",
                "package": "okf-parser",
                "version": VERSION,
                "filename": f"okf_parser-{VERSION}.tar.gz",
                "sha256": "b" * 64,
                "sri": "sha512-sdist",
            },
            {
                "kind": "npm-parser",
                "package": "okf-parser",
                "version": VERSION,
                "filename": f"okf-parser-{VERSION}.tgz",
                "sha256": "c" * 64,
                "sri": "sha512-parser",
            },
            {
                "kind": "npm-duckdb",
                "package": "okf-parser-duckdb",
                "version": VERSION,
                "filename": f"okf-parser-duckdb-{VERSION}.tgz",
                "sha256": "d" * 64,
                "sri": "sha512-duckdb",
            },
            {
                "kind": "npm-native",
                "package": "okf-parser-native-linux-x64",
                "version": VERSION,
                "filename": f"okf-parser-native-linux-x64-{VERSION}.tgz",
                "sha256": "e" * 64,
                "sri": "sha512-native",
            },
        ],
    }


def test_native_npm_package_is_not_mistaken_for_a_pypi_file() -> None:
    pypi_version = f"{PYPI_BASE}/okf-parser/{VERSION}/json"
    parser_version = f"{NPM_BASE}/okf-parser/{VERSION}"
    duckdb_version = f"{NPM_BASE}/okf-parser-duckdb/{VERSION}"
    native_version = f"{NPM_BASE}/okf-parser-native-linux-x64/{VERSION}"
    routes = {
        pypi_version: _result(
            pypi_version,
            200,
            {
                "urls": [
                    {
                        "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
                        "digests": {"sha256": "a" * 64},
                    },
                    {
                        "filename": f"okf_parser-{VERSION}.tar.gz",
                        "digests": {"sha256": "b" * 64},
                    },
                ]
            },
        ),
        parser_version: _result(parser_version, 200, _npm_payload("okf-parser", "sha512-parser")),
        duckdb_version: _result(
            duckdb_version, 200, _npm_payload("okf-parser-duckdb", "sha512-duckdb")
        ),
        native_version: _result(
            native_version,
            200,
            _npm_payload("okf-parser-native-linux-x64", "sha512-native"),
        ),
    }

    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    entries = cast("list[dict[str, object]]", report["entries"])

    assert report["complete"] is True
    assert report["safe_to_publish"] is True
    assert [entry["package"] for entry in entries] == [
        "okf-parser",
        "okf-parser",
        "okf-parser-duckdb",
        "okf-parser-native-linux-x64",
    ]
    assert all(entry["state"] == "present_expected" for entry in entries)


def test_native_npm_integrity_conflict_blocks_publication() -> None:
    pypi_version = f"{PYPI_BASE}/okf-parser/{VERSION}/json"
    parser_version = f"{NPM_BASE}/okf-parser/{VERSION}"
    duckdb_version = f"{NPM_BASE}/okf-parser-duckdb/{VERSION}"
    native_version = f"{NPM_BASE}/okf-parser-native-linux-x64/{VERSION}"
    routes = {
        pypi_version: _result(
            pypi_version,
            200,
            {
                "urls": [
                    {
                        "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
                        "digests": {"sha256": "a" * 64},
                    },
                    {
                        "filename": f"okf_parser-{VERSION}.tar.gz",
                        "digests": {"sha256": "b" * 64},
                    },
                ]
            },
        ),
        parser_version: _result(parser_version, 200, _npm_payload("okf-parser", "sha512-parser")),
        duckdb_version: _result(
            duckdb_version, 200, _npm_payload("okf-parser-duckdb", "sha512-duckdb")
        ),
        native_version: _result(
            native_version,
            200,
            _npm_payload("okf-parser-native-linux-x64", "sha512-conflict"),
        ),
    }

    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    entries = cast("list[dict[str, object]]", report["entries"])
    native = entries[-1]

    assert report["safe_to_publish"] is False
    assert native["package"] == "okf-parser-native-linux-x64"
    assert native["state"] == "present_conflict"


def test_plan_publishes_native_npm_before_parser_and_duckdb() -> None:
    pypi_version = f"{PYPI_BASE}/okf-parser/{VERSION}/json"
    pypi_pkg = f"{PYPI_BASE}/okf-parser/json"
    parser_version = f"{NPM_BASE}/okf-parser/{VERSION}"
    parser_pkg = f"{NPM_BASE}/okf-parser"
    duckdb_version = f"{NPM_BASE}/okf-parser-duckdb/{VERSION}"
    duckdb_pkg = f"{NPM_BASE}/okf-parser-duckdb"
    native_version = f"{NPM_BASE}/okf-parser-native-linux-x64/{VERSION}"
    native_pkg = f"{NPM_BASE}/okf-parser-native-linux-x64"
    routes = {
        pypi_version: _result(pypi_version, 404),
        pypi_pkg: _result(pypi_pkg, 200),
        parser_version: _result(parser_version, 404),
        parser_pkg: _result(parser_pkg, 200),
        duckdb_version: _result(duckdb_version, 404),
        duckdb_pkg: _result(duckdb_pkg, 200),
        native_version: _result(native_version, 404),
        native_pkg: _result(native_pkg, 200),
    }

    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    entries = cast("list[dict[str, object]]", report["entries"])
    plan = cast("list[dict[str, object]]", report["plan"])

    assert [entry["package"] for entry in entries] == [
        "okf-parser",
        "okf-parser",
        "okf-parser-duckdb",
        "okf-parser-native-linux-x64",
    ]
    assert [item["package"] for item in plan] == [
        "okf-parser",
        "okf-parser-native-linux-x64",
        "okf-parser",
        "okf-parser-duckdb",
    ]
    assert all(item["action"] == "publish" for item in plan)


def test_plan_publishes_all_five_native_npm_packages_before_parser_and_duckdb() -> None:
    native_specs = (
        ("npm-native-linux-x64", "okf-parser-native-linux-x64"),
        ("npm-native-linux-arm64", "okf-parser-native-linux-arm64"),
        ("npm-native-darwin-x64", "okf-parser-native-darwin-x64"),
        ("npm-native-darwin-arm64", "okf-parser-native-darwin-arm64"),
        ("npm-native-win32-x64", "okf-parser-native-win32-x64"),
    )
    artifacts: list[dict[str, object]] = [
        {
            "kind": "python-wheel",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
            "sha256": "a" * 64,
            "sri": "sha512-wheel",
        },
        {
            "kind": "python-sdist",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}.tar.gz",
            "sha256": "b" * 64,
            "sri": "sha512-sdist",
        },
        {
            "kind": "npm-parser",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf-parser-{VERSION}.tgz",
            "sha256": "c" * 64,
            "sri": "sha512-parser",
        },
        {
            "kind": "npm-duckdb",
            "package": "okf-parser-duckdb",
            "version": VERSION,
            "filename": f"okf-parser-duckdb-{VERSION}.tgz",
            "sha256": "d" * 64,
            "sri": "sha512-duckdb",
        },
    ]
    routes: dict[str, HttpResult] = {
        f"{PYPI_BASE}/okf-parser/{VERSION}/json": _result(
            f"{PYPI_BASE}/okf-parser/{VERSION}/json", 404
        ),
        f"{PYPI_BASE}/okf-parser/json": _result(f"{PYPI_BASE}/okf-parser/json", 200),
        f"{NPM_BASE}/okf-parser/{VERSION}": _result(f"{NPM_BASE}/okf-parser/{VERSION}", 404),
        f"{NPM_BASE}/okf-parser": _result(f"{NPM_BASE}/okf-parser", 200),
        f"{NPM_BASE}/okf-parser-duckdb/{VERSION}": _result(
            f"{NPM_BASE}/okf-parser-duckdb/{VERSION}", 404
        ),
        f"{NPM_BASE}/okf-parser-duckdb": _result(f"{NPM_BASE}/okf-parser-duckdb", 200),
    }
    for index, (kind, package) in enumerate(native_specs):
        artifacts.append(
            {
                "kind": kind,
                "package": package,
                "version": VERSION,
                "filename": f"{package}-{VERSION}.tgz",
                "sha256": f"{index}" * 64,
                "sri": f"sha512-{kind}",
            }
        )
        routes[f"{NPM_BASE}/{package}/{VERSION}"] = _result(f"{NPM_BASE}/{package}/{VERSION}", 404)
        routes[f"{NPM_BASE}/{package}"] = _result(f"{NPM_BASE}/{package}", 200)

    manifest: dict[str, object] = {
        "schema_version": 1,
        "version": VERSION,
        "artifacts": artifacts,
    }
    report = inspect_registry_state(manifest, fetch=_fetcher(routes))
    plan = cast("list[dict[str, object]]", report["plan"])
    planned_packages = [item["package"] for item in plan]

    assert report["complete"] is False
    assert report["safe_to_publish"] is True
    assert planned_packages == [
        "okf-parser",
        *sorted(package for _kind, package in native_specs),
        "okf-parser",
        "okf-parser-duckdb",
    ]
    assert all(item["action"] == "publish" for item in plan)


def test_plan_allows_five_native_packages_and_parser_without_npm_duckdb() -> None:
    native_specs = (
        ("npm-native-linux-x64", "okf-parser-native-linux-x64"),
        ("npm-native-linux-arm64", "okf-parser-native-linux-arm64"),
        ("npm-native-darwin-x64", "okf-parser-native-darwin-x64"),
        ("npm-native-darwin-arm64", "okf-parser-native-darwin-arm64"),
        ("npm-native-win32-x64", "okf-parser-native-win32-x64"),
    )
    artifacts: list[dict[str, object]] = [
        {
            "kind": "python-wheel",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
            "sha256": "a" * 64,
            "sri": "sha512-wheel",
        },
        {
            "kind": "python-sdist",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}.tar.gz",
            "sha256": "b" * 64,
            "sri": "sha512-sdist",
        },
        {
            "kind": "npm-parser",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf-parser-{VERSION}.tgz",
            "sha256": "c" * 64,
            "sri": "sha512-parser",
        },
    ]
    routes: dict[str, HttpResult] = {
        f"{PYPI_BASE}/okf-parser/{VERSION}/json": _result(
            f"{PYPI_BASE}/okf-parser/{VERSION}/json", 404
        ),
        f"{PYPI_BASE}/okf-parser/json": _result(f"{PYPI_BASE}/okf-parser/json", 200),
        f"{NPM_BASE}/okf-parser/{VERSION}": _result(f"{NPM_BASE}/okf-parser/{VERSION}", 404),
        f"{NPM_BASE}/okf-parser": _result(f"{NPM_BASE}/okf-parser", 200),
    }
    for index, (kind, package) in enumerate(native_specs):
        artifacts.append(
            {
                "kind": kind,
                "package": package,
                "version": VERSION,
                "filename": f"{package}-{VERSION}.tgz",
                "sha256": f"{index}" * 64,
                "sri": f"sha512-{kind}",
            }
        )
        routes[f"{NPM_BASE}/{package}/{VERSION}"] = _result(f"{NPM_BASE}/{package}/{VERSION}", 404)
        routes[f"{NPM_BASE}/{package}"] = _result(f"{NPM_BASE}/{package}", 200)

    manifest: dict[str, object] = {
        "schema_version": 1,
        "version": VERSION,
        "artifacts": artifacts,
    }
    report = inspect_registry_state(manifest, fetch=_fetcher(routes))
    plan = cast("list[dict[str, object]]", report["plan"])

    assert report["complete"] is False
    assert report["safe_to_publish"] is True
    assert [item["package"] for item in plan] == [
        "okf-parser",
        *sorted(package for _kind, package in native_specs),
        "okf-parser",
    ]
    assert all(item["action"] == "publish" for item in plan)


def test_parse_manifest_rejects_empty_npm_native_suffix_and_duplicate_npm_packages() -> None:
    from scripts.registry_state import RegistryStateError, _parse_manifest  # noqa: PLC0415

    base_artifacts: list[dict[str, object]] = [
        {
            "kind": "python-wheel",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
            "sha256": "a" * 64,
            "sri": "sha512-wheel",
        },
        {
            "kind": "python-sdist",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf_parser-{VERSION}.tar.gz",
            "sha256": "b" * 64,
            "sri": "sha512-sdist",
        },
        {
            "kind": "npm-parser",
            "package": "okf-parser",
            "version": VERSION,
            "filename": f"okf-parser-{VERSION}.tgz",
            "sha256": "c" * 64,
            "sri": "sha512-parser",
        },
    ]

    with pytest.raises(RegistryStateError, match="unsupported npm artifact kind 'npm-native-'"):
        _parse_manifest(
            {
                "version": VERSION,
                "artifacts": [
                    *base_artifacts,
                    {
                        "kind": "npm-native-",
                        "package": "okf-parser-native-empty",
                        "version": VERSION,
                        "sri": "sha512-empty",
                    },
                ],
            }
        )

    with pytest.raises(RegistryStateError, match="duplicate manifest npm package"):
        _parse_manifest(
            {
                "version": VERSION,
                "artifacts": [
                    *base_artifacts,
                    {
                        "kind": "npm-native-linux-x64",
                        "package": "okf-parser",
                        "version": VERSION,
                        "sri": "sha512-dup",
                    },
                ],
            }
        )
