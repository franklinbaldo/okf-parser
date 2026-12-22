"""Tests for read-only PyPI and npm release preflight."""

from __future__ import annotations

import json
from typing import TYPE_CHECKING, cast

import pytest

from scripts import registry_state
from scripts.registry_state import (
    NPM_BASE,
    PYPI_BASE,
    HttpResult,
    PublishAction,
    RegistryStateError,
    ReleaseState,
    TargetState,
    _action,
    inspect_registry_state,
)

if TYPE_CHECKING:
    from collections.abc import Callable
    from pathlib import Path

VERSION = "1.2.3"
PYPI_VERSION_URL = f"{PYPI_BASE}/okf-parser/{VERSION}/json"
PYPI_PACKAGE_URL = f"{PYPI_BASE}/okf-parser/json"
NPM_PARSER_VERSION_URL = f"{NPM_BASE}/okf-parser/{VERSION}"
NPM_PARSER_PACKAGE_URL = f"{NPM_BASE}/okf-parser"
NPM_DUCKDB_VERSION_URL = f"{NPM_BASE}/okf-parser-duckdb/{VERSION}"
NPM_DUCKDB_PACKAGE_URL = f"{NPM_BASE}/okf-parser-duckdb"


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
        ],
    }


def _result(url: str, status: int, payload: object | None = None) -> HttpResult:
    body = b"" if payload is None else json.dumps(payload).encode()
    return HttpResult(status=status, body=body, url=url)


def _fetcher(
    routes: dict[str, HttpResult], failures: set[str] | None = None
) -> Callable[[str, float], HttpResult]:
    failed = failures or set()

    def fetch(url: str, timeout: float) -> HttpResult:
        assert timeout > 0
        if url in failed:
            message = f"network failure for {url}"
            raise RegistryStateError(message)
        return routes[url]

    return fetch


def _pypi_payload(
    *,
    include_sdist: bool = True,
    wheel_digest: str | None = None,
    extra_files: list[tuple[str, str]] | None = None,
) -> object:
    files = [
        {
            "filename": f"okf_parser-{VERSION}-py3-none-any.whl",
            "digests": {"sha256": wheel_digest or "a" * 64},
        }
    ]
    if include_sdist:
        files.append(
            {
                "filename": f"okf_parser-{VERSION}.tar.gz",
                "digests": {"sha256": "b" * 64},
            }
        )
    for filename, digest in extra_files or []:
        files.append({"filename": filename, "digests": {"sha256": digest}})
    return {"urls": files}


def _npm_payload(package: str, integrity: str) -> object:
    return {
        "name": package,
        "version": VERSION,
        "dist": {"integrity": integrity},
    }


def _expected_routes() -> dict[str, HttpResult]:
    return {
        PYPI_VERSION_URL: _result(PYPI_VERSION_URL, 200, _pypi_payload()),
        NPM_PARSER_VERSION_URL: _result(
            NPM_PARSER_VERSION_URL,
            200,
            _npm_payload("okf-parser", "sha512-parser"),
        ),
        NPM_DUCKDB_VERSION_URL: _result(
            NPM_DUCKDB_VERSION_URL,
            200,
            _npm_payload("okf-parser-duckdb", "sha512-duckdb"),
        ),
    }


def _entries(report: dict[str, object]) -> list[dict[str, object]]:
    raw = report["entries"]
    assert isinstance(raw, list)
    return [cast("dict[str, object]", item) for item in raw]


def test_absent_versions_report_available_bootstrap_names() -> None:
    routes = {
        PYPI_VERSION_URL: _result(PYPI_VERSION_URL, 404),
        PYPI_PACKAGE_URL: _result(PYPI_PACKAGE_URL, 404),
        NPM_PARSER_VERSION_URL: _result(NPM_PARSER_VERSION_URL, 404),
        NPM_PARSER_PACKAGE_URL: _result(NPM_PARSER_PACKAGE_URL, 404),
        NPM_DUCKDB_VERSION_URL: _result(NPM_DUCKDB_VERSION_URL, 404),
        NPM_DUCKDB_PACKAGE_URL: _result(NPM_DUCKDB_PACKAGE_URL, 404),
    }
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    entries = _entries(report)
    assert report["safe_to_publish"] is True
    assert report["complete"] is False
    assert [entry["state"] for entry in entries] == ["absent", "absent", "absent"]
    assert [entry["package_exists"] for entry in entries] == [False, False, False]
    assert [item["action"] for item in cast("list[dict[str, object]]", report["plan"])] == [
        "publish",
        "publish",
        "publish",
    ]


def test_absent_version_distinguishes_an_existing_package() -> None:
    routes = {
        PYPI_VERSION_URL: _result(PYPI_VERSION_URL, 404),
        PYPI_PACKAGE_URL: _result(PYPI_PACKAGE_URL, 200, {"info": {"name": "okf-parser"}}),
        NPM_PARSER_VERSION_URL: _result(NPM_PARSER_VERSION_URL, 404),
        NPM_PARSER_PACKAGE_URL: _result(NPM_PARSER_PACKAGE_URL, 200, {"name": "okf-parser"}),
        NPM_DUCKDB_VERSION_URL: _result(NPM_DUCKDB_VERSION_URL, 404),
        NPM_DUCKDB_PACKAGE_URL: _result(NPM_DUCKDB_PACKAGE_URL, 200, {"name": "okf-parser-duckdb"}),
    }
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert [entry["package_exists"] for entry in _entries(report)] == [True, True, True]
    assert report["safe_to_publish"] is True


def test_complete_release_matches_all_registry_digests() -> None:
    report = inspect_registry_state(_manifest(), fetch=_fetcher(_expected_routes()))
    assert report["complete"] is True
    assert report["safe_to_publish"] is True
    assert [entry["state"] for entry in _entries(report)] == [
        "present_expected",
        "present_expected",
        "present_expected",
    ]
    assert [item["action"] for item in cast("list[dict[str, object]]", report["plan"])] == [
        "skip",
        "skip",
        "skip",
    ]


def test_partial_release_produces_a_resumable_plan() -> None:
    routes = _expected_routes()
    routes[NPM_DUCKDB_VERSION_URL] = _result(NPM_DUCKDB_VERSION_URL, 404)
    routes[NPM_DUCKDB_PACKAGE_URL] = _result(
        NPM_DUCKDB_PACKAGE_URL, 200, {"name": "okf-parser-duckdb"}
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert report["safe_to_publish"] is True
    assert report["complete"] is False
    assert [item["action"] for item in cast("list[dict[str, object]]", report["plan"])] == [
        "skip",
        "skip",
        "publish",
    ]


def test_conflicting_npm_integrity_blocks_publication() -> None:
    routes = _expected_routes()
    routes[NPM_PARSER_VERSION_URL] = _result(
        NPM_PARSER_VERSION_URL,
        200,
        _npm_payload("okf-parser", "sha512-conflict"),
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert report["safe_to_publish"] is False
    parser = _entries(report)[1]
    assert parser["state"] == "present_conflict"
    assert "integrity" in str(parser["reason"])


def test_incomplete_matching_pypi_release_is_resumable_partial_match() -> None:
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(
        PYPI_VERSION_URL,
        200,
        _pypi_payload(include_sdist=False),
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    pypi = _entries(report)[0]
    assert report["safe_to_publish"] is True
    assert report["complete"] is False
    assert report["release_state"] == ReleaseState.PARTIAL.value
    assert pypi["state"] == TargetState.PRESENT_PARTIAL_MATCH.value
    assert pypi["missing_files"] == [f"okf_parser-{VERSION}.tar.gz"]
    assert "missing files" in str(pypi["reason"])
    pypi_plan = cast("list[dict[str, object]]", report["plan"])[0]
    assert pypi_plan["action"] == PublishAction.RESUME_MISSING.value
    assert pypi_plan["missing_files"] == [f"okf_parser-{VERSION}.tar.gz"]


def test_non_success_registry_response_is_unverifiable() -> None:
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(PYPI_VERSION_URL, 503)
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    pypi = _entries(report)[0]
    assert report["safe_to_publish"] is False
    assert pypi["state"] == "unverifiable"
    assert "503" in str(pypi["reason"])


def test_network_failure_is_unverifiable_without_hiding_other_states() -> None:
    routes = _expected_routes()
    report = inspect_registry_state(
        _manifest(),
        fetch=_fetcher(routes, failures={NPM_PARSER_VERSION_URL}),
    )
    entries = _entries(report)
    assert [entry["state"] for entry in entries] == [
        "present_expected",
        "unverifiable",
        "present_expected",
    ]
    assert report["safe_to_publish"] is False


def test_malformed_registry_json_is_unverifiable() -> None:
    routes = _expected_routes()
    routes[NPM_DUCKDB_VERSION_URL] = HttpResult(
        status=200,
        body=b"not-json",
        url=NPM_DUCKDB_VERSION_URL,
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert _entries(report)[2]["state"] == "unverifiable"


def test_invalid_manifest_is_rejected_before_network_access() -> None:
    manifest = _manifest()
    manifest["artifacts"] = []
    with pytest.raises(RegistryStateError, match="missing an npm package"):
        inspect_registry_state(manifest, fetch=_fetcher({}))


def _artifacts(manifest: dict[str, object]) -> list[dict[str, object]]:
    raw = manifest["artifacts"]
    assert isinstance(raw, list)
    return [cast("dict[str, object]", item) for item in raw]


def test_manifest_missing_sdist_is_rejected_before_network_access() -> None:
    manifest = _manifest()
    artifacts = _artifacts(manifest)
    wheel = next(item for item in artifacts if item["kind"] == "python-wheel")
    second_wheel = {**wheel, "kind": "python-wheel-second-platform"}
    manifest["artifacts"] = [
        *(item for item in artifacts if item["kind"] != "python-sdist"),
        second_wheel,
    ]
    with pytest.raises(RegistryStateError, match="missing the python-sdist"):
        inspect_registry_state(manifest, fetch=_fetcher({}))


def test_manifest_accepts_multiple_wheel_kinds() -> None:
    """One PyPI okf-parser package with several platform wheels, not one."""
    manifest = _manifest()
    artifacts = _artifacts(manifest)
    wheel = next(item for item in artifacts if item["kind"] == "python-wheel")
    second = dict(wheel)
    second["kind"] = "python-wheel-second-platform"
    second["filename"] = f"okf_parser-{VERSION}-py3-none-win_amd64.whl"
    manifest["artifacts"] = [*artifacts, second]
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(
        PYPI_VERSION_URL,
        200,
        _pypi_payload(extra_files=[(second["filename"], "a" * 64)]),
    )
    report = inspect_registry_state(manifest, fetch=_fetcher(routes))
    assert report["complete"] is True
    assert report["safe_to_publish"] is True


def test_incomplete_pypi_release_does_not_double_report_digest_mismatch() -> None:
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(
        PYPI_VERSION_URL,
        200,
        _pypi_payload(include_sdist=False, wheel_digest="f" * 64),
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    pypi = _entries(report)[0]
    assert pypi["state"] == "present_conflict"
    assert "missing files" in str(pypi["reason"])
    assert "digest mismatch: okf_parser-1.2.3-py3-none-any.whl" in str(pypi["reason"])
    assert "okf_parser-1.2.3.tar.gz" not in str(pypi["reason"]).split("digest mismatch:")[1]


def test_unexpected_pypi_file_is_reported_as_conflict() -> None:
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(
        PYPI_VERSION_URL,
        200,
        _pypi_payload(extra_files=[(f"okf_parser-{VERSION}-py3-none-extra.whl", "f" * 64)]),
    )
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    pypi = _entries(report)[0]
    assert report["safe_to_publish"] is False
    assert pypi["state"] == "present_conflict"
    assert "unexpected files" in str(pypi["reason"])


def test_package_probe_failure_fails_closed_as_unverifiable() -> None:
    routes = _expected_routes()
    routes[NPM_DUCKDB_VERSION_URL] = _result(NPM_DUCKDB_VERSION_URL, 404)
    routes[NPM_DUCKDB_PACKAGE_URL] = _result(NPM_DUCKDB_PACKAGE_URL, 503)
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    duckdb_entry = _entries(report)[2]
    assert duckdb_entry["state"] == "unverifiable"
    assert duckdb_entry["package_exists"] is None
    assert report["safe_to_publish"] is False
    assert report["release_state"] == "blocked"
    assert cast("list[dict[str, object]]", report["plan"])[2]["action"] == "block"

    network_report = inspect_registry_state(
        _manifest(),
        fetch=_fetcher(
            {**routes, NPM_DUCKDB_PACKAGE_URL: _result(NPM_DUCKDB_PACKAGE_URL, 200)},
            failures={NPM_DUCKDB_PACKAGE_URL},
        ),
    )
    assert _entries(network_report)[2]["state"] == "unverifiable"
    assert network_report["safe_to_publish"] is False


def test_fsm_enums_and_release_states() -> None:
    assert _action(TargetState.ABSENT) == PublishAction.PUBLISH
    assert _action(TargetState.PRESENT_PARTIAL_MATCH) == PublishAction.RESUME_MISSING
    assert _action(TargetState.PRESENT_EXPECTED) == PublishAction.SKIP
    assert _action(TargetState.PRESENT_CONFLICT) == PublishAction.BLOCK
    assert _action(TargetState.UNVERIFIABLE) == PublishAction.BLOCK

    routes = _expected_routes()
    complete = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert complete["release_state"] == ReleaseState.COMPLETE.value

    routes[NPM_DUCKDB_VERSION_URL] = _result(NPM_DUCKDB_VERSION_URL, 404)
    routes[NPM_DUCKDB_PACKAGE_URL] = _result(NPM_DUCKDB_PACKAGE_URL, 200)
    partial = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    assert partial["release_state"] == ReleaseState.PARTIAL.value


def test_cli_require_complete_exits_nonzero_unless_complete(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest_path = tmp_path / "manifest.json"
    output_path = tmp_path / "state.json"
    manifest_path.write_text(json.dumps(_manifest()), encoding="utf-8")

    partial_routes = _expected_routes()
    partial_routes[NPM_DUCKDB_VERSION_URL] = _result(NPM_DUCKDB_VERSION_URL, 404)
    partial_routes[NPM_DUCKDB_PACKAGE_URL] = _result(NPM_DUCKDB_PACKAGE_URL, 200)
    monkeypatch.setattr(registry_state, "fetch_https", _fetcher(partial_routes))

    assert (
        registry_state.main(["--manifest", str(manifest_path), "--output", str(output_path)]) == 0
    )
    assert (
        registry_state.main(
            [
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--require-complete",
            ]
        )
        != 0
    )

    monkeypatch.setattr(registry_state, "fetch_https", _fetcher(_expected_routes()))
    assert (
        registry_state.main(
            [
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--require-complete",
            ]
        )
        == 0
    )


def test_cli_registry_scope_filters_completeness_and_requests(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest_path = tmp_path / "manifest.json"
    output_path = tmp_path / "state.json"
    manifest_path.write_text(json.dumps(_manifest()), encoding="utf-8")

    # PyPI complete, npm completely absent: --registry all fails, --registry pypi passes.
    expected = _expected_routes()
    pypi_only_routes = {
        PYPI_VERSION_URL: expected[PYPI_VERSION_URL],
    }

    def fail_on_npm(url: str, timeout: float) -> HttpResult:
        if "registry.npmjs.org" in url:
            msg = f"npm should not be queried in pypi scope: {url}"
            raise AssertionError(msg)
        return _fetcher(pypi_only_routes)(url, timeout)

    monkeypatch.setattr(registry_state, "fetch_https", fail_on_npm)
    assert (
        registry_state.main(
            [
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--registry",
                "pypi",
                "--require-complete",
            ]
        )
        == 0
    )
    report = json.loads(output_path.read_text(encoding="utf-8"))
    assert report["registry_scope"] == "pypi"
    assert report["complete"] is True
    assert [entry["registry"] for entry in report["entries"]] == ["pypi"]

    # PyPI absent still fails in pypi scope.
    monkeypatch.setattr(
        registry_state,
        "fetch_https",
        _fetcher(
            {
                PYPI_VERSION_URL: _result(PYPI_VERSION_URL, 404),
                PYPI_PACKAGE_URL: _result(PYPI_PACKAGE_URL, 200),
            }
        ),
    )
    assert (
        registry_state.main(
            [
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--registry",
                "pypi",
                "--require-complete",
            ]
        )
        == 4
    )

    # npm scope ignores PyPI and verifies only npm targets.
    npm_routes = {
        url: res for url, res in expected.items() if url not in {PYPI_VERSION_URL, PYPI_PACKAGE_URL}
    }

    def fail_on_pypi(url: str, timeout: float) -> HttpResult:
        if "pypi.org" in url:
            msg = f"pypi should not be queried in npm scope: {url}"
            raise AssertionError(msg)
        return _fetcher(npm_routes)(url, timeout)

    monkeypatch.setattr(registry_state, "fetch_https", fail_on_pypi)
    assert (
        registry_state.main(
            [
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--registry",
                "npm",
                "--require-complete",
            ]
        )
        == 0
    )
    npm_report = json.loads(output_path.read_text(encoding="utf-8"))
    assert npm_report["registry_scope"] == "npm"
    assert all(entry["registry"] == "npm" for entry in npm_report["entries"])

    with pytest.raises(RegistryStateError, match="unsupported registry scope"):
        inspect_registry_state(_manifest(), registry="crates", fetch=fail_on_pypi)


def test_corrupt_manifest_missing_digest_or_sri_rejected_before_network() -> None:
    def fail_if_called(url: str, timeout: float) -> HttpResult:  # noqa: ARG001
        msg = f"network should not be called for corrupt manifest: {url}"
        raise AssertionError(msg)

    no_sha = _manifest()
    _artifacts(no_sha)[0].pop("sha256")
    with pytest.raises(RegistryStateError, match="sha256"):
        inspect_registry_state(no_sha, fetch=fail_if_called)

    no_sri = _manifest()
    _artifacts(no_sri)[2].pop("sri")
    with pytest.raises(RegistryStateError, match="sri"):
        inspect_registry_state(no_sri, fetch=fail_if_called)


def test_wait_for_complete_retries_lag_and_stops_immediately_on_conflict() -> None:
    attempts = 0
    now = 0.0
    slept: list[float] = []

    def flaky_fetch(url: str, timeout: float) -> HttpResult:
        nonlocal attempts
        assert timeout > 0
        if url == NPM_DUCKDB_VERSION_URL:
            attempts += 1
            if attempts < 2:
                return _result(url, 503)
        return _expected_routes()[url]

    def fake_monotonic() -> float:
        return now

    def fake_sleep(seconds: float) -> None:
        nonlocal now
        slept.append(seconds)
        now += seconds

    report = registry_state.wait_for_complete_registry_state(
        _manifest(),
        fetch=flaky_fetch,
        wait_seconds=30.0,
        poll_interval=10.0,
        sleep=fake_sleep,
        monotonic=fake_monotonic,
    )
    assert report["complete"] is True
    assert attempts == 2
    assert slept == [10.0]

    conflict_attempts = 0

    def conflict_fetch(url: str, timeout: float) -> HttpResult:
        nonlocal conflict_attempts
        assert timeout > 0
        if url == NPM_PARSER_VERSION_URL:
            conflict_attempts += 1
            return _result(url, 200, _npm_payload("okf-parser", "sha512-conflict"))
        return _expected_routes()[url]

    conflict_report = registry_state.wait_for_complete_registry_state(
        _manifest(),
        fetch=conflict_fetch,
        wait_seconds=60.0,
        poll_interval=10.0,
        sleep=lambda _s: (_ for _ in ()).throw(AssertionError("must not sleep on conflict")),
        monotonic=lambda: 0.0,
    )
    assert conflict_report["safe_to_publish"] is False
    assert conflict_attempts == 1


def test_empty_pypi_version_urls_is_conflict() -> None:
    routes = _expected_routes()
    routes[PYPI_VERSION_URL] = _result(PYPI_VERSION_URL, 200, {"urls": []})
    report = inspect_registry_state(_manifest(), fetch=_fetcher(routes))
    pypi = _entries(report)[0]
    assert report["safe_to_publish"] is False
    assert pypi["state"] == TargetState.PRESENT_CONFLICT.value
