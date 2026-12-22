"""Regression tests for uv-first release workflow policy."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import textwrap
import tomllib
from pathlib import Path

import pytest

from scripts.project_version import project_version

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = (
    ROOT / ".github/workflows/publish.yml",
    ROOT / ".github/workflows/release-dry-run.yml",
)
PEP723_HELPERS = (
    "changelog_notes.py",
    "check_duckdb_shipped.py",
    "fetch_libduckdb.py",
    "ship_libduckdb.py",
    "release_contract.py",
    "native_from_wheel.py",
    "registry_state.py",
    "project_version.py",
    "sync_versions.py",
    "verify_wheel_scripts.py",
    "release_summary.py",
)
# The one `python -c` the workflows may keep: it records which interpreter built
# the release, for the manifest's provenance. Running it through
# `uv run --script` would report the ephemeral script's interpreter instead, so
# converting it would quietly change what the manifest claims.
PROVENANCE_PYTHON_C = "python -c 'import platform; print(platform.python_version())'"


def _workflow_text(path: Path) -> str:
    return path.read_text(encoding="utf-8-sig")


def test_release_workflows_are_uv_first() -> None:
    for path in WORKFLOWS:
        text = _workflow_text(path)
        assert "python -m venv" not in text
        assert "python3 -m venv" not in text
        assert "rustup self uninstall" not in text
        assert re.search(r"(?<!uv )\bpip install\b", text) is None

        for helper in PEP723_HELPERS:
            assert f"python scripts/{helper}" not in text
            assert f"python3 scripts/{helper}" not in text
            assert f"python -m scripts.{helper.removesuffix('.py')}" not in text


def test_public_index_smoke_retries_real_binary_install() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    assert "uv venv --python 3.12" in publish
    assert "uv pip install" in publish
    assert "--refresh-package okf-parser" in publish
    assert "--only-binary :all:" in publish
    assert "https://pypi.org/pypi/" not in publish
    assert "run: sleep 30" not in publish


def _job(text: str, name: str) -> str:
    return re.split(r"\n  [a-z][a-z-]*:\n", text.split(f"\n  {name}:\n", 1)[1], maxsplit=1)[0]


def test_dry_run_keeps_wheel_and_sdist_paths_distinct() -> None:
    dry_run = _workflow_text(WORKFLOWS[1])
    source = _job(dry_run, "verify-sdist")
    aggregate = _job(dry_run, "build-release-set")
    assert "needs: [sdist]" in source
    assert "needs: [wheels-linux, wheels-windows, wheels-macos, sdist, verify-sdist]" in aggregate
    assert 'uv pip install --no-cache --python "$environment/bin/python" "$artifact"' in source
    assert (
        'uv pip install --python "$environment/bin/python" --only-binary :all: "$artifact"'
        in aggregate
    )
    assert "for artifact" not in aggregate
    for consumer in (source, aggregate):
        assert 'importlib.metadata.version("okf-parser")' in consumer
        assert "resolve_rust_core()" in consumer
        assert "bundle.markdown_count != 1" in consumer
        assert '"$environment/bin/okf-parser" check' in consumer


def test_sdist_consumer_is_always_a_cold_bundled_build() -> None:
    source = _job(_workflow_text(WORKFLOWS[1]), "verify-sdist")
    assert "runner.temp" not in source.split("    steps:", 1)[0]
    assert "CARGO_HOME: ${{ runner.temp }}/sdist-cargo" in source
    assert "CARGO_TARGET_DIR: ${{ runner.temp }}/sdist-target" in source
    assert "UV_CACHE_DIR: ${{ runner.temp }}/sdist-uv" in source
    assert "MATURIN_PEP517_ARGS: --locked" in source
    assert "enable-cache: false" in source
    for forbidden in (
        "uses: Swatinem/rust-cache",
        "uses: actions/cache",
        "fetch_libduckdb.py",
        "--no-default-features",
        "--only-binary",
    ):
        assert forbidden not in source
    # Both consumers download the same immutable artifact from the same run.
    assert "name: sdist\n          path: release/python" in source


def test_native_cargo_caches_are_segregated_and_never_skip_validation() -> None:
    for path in WORKFLOWS:
        workflow = _workflow_text(path)
        for name, key in (
            ("wheels-windows", "wheel-windows-${{ runner.arch }}-v1"),
            ("wheels-macos", "wheel-${{ matrix.runner }}-${{ matrix.target }}-v1"),
        ):
            job = _job(workflow, name)
            assert "uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6" in job
            assert f"shared-key: {key}-no-default-features-" in job
            assert (
                "${{ hashFiles('Cargo.toml', 'scripts/fetch_libduckdb.py', 'pyproject.toml') }}"
                in job
            )
            assert "cache-bin: false" in job
            assert job.index("uses: Swatinem/rust-cache") < job.index("fetch_libduckdb.py --target")
            assert "cache-hit" not in job  # A hit never substitutes for build/test.
            assert "--release --locked --no-default-features" in job
            assert "scripts/ship_libduckdb.py" in job
            assert "scripts/check_duckdb_shipped.py" in job
            assert "Install and exercise the wheel" in job
        linux = _job(workflow, "wheels-linux")
        assert "uses: Swatinem/rust-cache" not in linux  # Different container toolchain.
        assert "runner: macos-15-intel" in workflow
        assert "runner: macos-15" in workflow
        assert "runner: ubuntu-24.04-arm" in workflow


def test_ci_reuses_an_absolute_target_for_pep517_and_cargo() -> None:
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    engine = _workflow_text(ROOT / ".github/workflows/rust-engine.yml")
    for job in (_job(ci, "quality"), _job(ci, "rust-core"), _job(engine, "engine")):
        assert "CARGO_TARGET_DIR: ${{ github.workspace }}/target" in job
        assert "MATURIN_PEP517_ARGS: --no-default-features" in job
        assert (
            "shared-key: native-ubuntu-${{ runner.arch }}-${{ github.job }}-v1-no-default-features-"
            in job
        )
        assert job.index("uses: Swatinem/rust-cache") < job.index("fetch_libduckdb.py --github-env")
    quality = _job(ci, "quality")
    assert "uv sync --frozen --all-groups" in quality
    assert "run: uv build" in quality
    assert "--cov-fail-under=85" in quality
    profile = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]["release"]
    assert profile == {"lto": "thin", "codegen-units": 1, "strip": True}


def test_public_index_smoke_installs_duckdb_before_readback() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    smoke = publish.split("  smoke-test-public-index:", 1)[1].split("  finalize:", 1)[0]
    install = 'uv pip install --python "$python" --quiet "duckdb>=1.4,<2"'
    assert install in smoke
    assert smoke.index(install) < smoke.index("import duckdb")


def test_release_registry_requests_have_bounded_network_tolerance() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    environment = publish.split("\nenv:\n", 1)[1].split("\njobs:\n", 1)[0]
    assert 'UV_HTTP_CONNECT_TIMEOUT: "30"' in environment
    assert 'UV_HTTP_TIMEOUT: "120"' in environment
    assert 'UV_HTTP_RETRIES: "3"' in environment


def test_no_inline_python_beyond_the_provenance_probe() -> None:
    """Standalone Python belongs in a PEP 723 helper, not in a workflow heredoc.

    Inline `python - <<PY` and `python -c` reach for whatever interpreter the
    runner happens to expose, cannot be run or tested off CI, and get copied
    between steps until the copies drift -- the release-set verification carried
    the same wheel-scripts check twice and the project version five times.
    """
    for path in WORKFLOWS:
        text = _workflow_text(path)
        assert "python - <<" not in text
        assert "python3 - <<" not in text
        for line in text.splitlines():
            if "python -c" in line:
                assert PROVENANCE_PYTHON_C in line, line.strip()


def test_release_helpers_are_invoked_as_scripts() -> None:
    invocations = {
        ".github/workflows/publish.yml": (
            "uv run --script scripts/project_version.py",
            "uv run --script scripts/verify_wheel_scripts.py",
            "uv run --script scripts/release_contract.py",
            "uv run --script scripts/registry_state.py",
        ),
        ".github/workflows/release-dry-run.yml": (
            "uv run --script scripts/project_version.py",
            "uv run --script scripts/verify_wheel_scripts.py",
            "uv run --script scripts/release_summary.py",
            "uv run --script scripts/release_contract.py",
            "uv run --script scripts/registry_state.py",
        ),
    }
    for name, expected in invocations.items():
        text = _workflow_text(ROOT / name)
        for invocation in expected:
            assert invocation in text, f"{name}: {invocation}"


def test_every_scripts_helper_declares_pep723() -> None:
    for helper in sorted((ROOT / "scripts").glob("*.py")):
        if helper.name == "__init__.py":
            continue
        header = helper.read_text(encoding="utf-8").splitlines()[:8]
        assert header[0] == "#!/usr/bin/env -S uv run --script", helper.name
        assert "# /// script" in header, helper.name


def test_the_version_gate_lets_changes_share_a_release() -> None:
    """A version identifies a release, not a pull request.

    The rule this replaces compared the head against `origin/$BASE` and refused
    equality. On a stack the base is the previous PR's branch, so the gate
    itself numbered the #180 -> #186 chain 0.45.3 through 0.45.8, and #175 and
    #178 still asked for numbers that had already shipped. What must never
    happen is reusing a published version, so that is what the gate checks.
    """
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    assert "A versão continua" not in ci
    assert "Cada PR deve adicionar exatamente um changelog" not in ci
    assert "git tag --list 'v*.*.*'" in ci
    assert "não supera a última publicada" in ci


def test_release_notes_are_assembled_from_fragments() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    assert "uv run --script scripts/changelog_notes.py" in publish
    assert 'notes="changelog/${version}.md"' not in publish


def test_the_current_release_has_fragments_not_a_flat_file() -> None:
    version = project_version(ROOT / "Cargo.toml")
    assert not (ROOT / "changelog" / f"{version}.md").exists()
    assert sorted((ROOT / "changelog" / version).glob("*.md"))


def test_version_gate_uses_the_workspace_reader_and_generated_version_check() -> None:
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    gate = ci.split("  version-bump:", 1)[1].split("  quality:", 1)[0]
    assert gate.index("uses: astral-sh/setup-uv@") < gate.index("uv run --script")
    assert "uv run --script scripts/sync_versions.py --check" in gate
    assert "head_version=$(uv run --script scripts/project_version.py)" in gate
    assert 'base_version=$(uv run --script scripts/project_version.py --ref "origin/$BASE")' in gate
    assert "pyproject.toml" not in gate
    assert "read_version()" not in gate
    assert "package_version=" not in gate
    assert '[[ "$base_version" != "$head_version" ]]' in gate
    assert 'git diff --name-only --diff-filter=ACMR "origin/$BASE...HEAD"' in gate


def _git(path: Path, *arguments: str) -> None:
    subprocess.run(  # noqa: S603 - isolated local test repository
        ["git", "-C", str(path), *arguments],  # noqa: S607
        capture_output=True,
        check=True,
        text=True,
    )


def _commit(path: Path) -> None:
    _git(path, "add", ".")
    _git(
        path,
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "test",
    )


def _workspace(path: Path, version: str) -> None:
    (path / "Cargo.toml").write_text(
        f'[workspace.package]\nversion = "{version}"\n', encoding="utf-8"
    )


@pytest.mark.parametrize(
    ("base", "head", "published", "fragment", "expected"),
    [
        ("1.2.3", "1.2.3", "1.2.2", "new", "OK: release 1.2.3"),
        ("1.2.3", "1.3.0", "1.2.2", "new", "OK: release 1.3.0"),
        ("1.2.3", "1.2.3", "1.2.3", "new", "não supera a última publicada"),
        ("1.2.3", "1.2.3", "1.3.0", "new", "não supera a última publicada"),
        ("1.3.0", "1.2.3", "1.2.2", "new", "regride em relação"),
        ("1.2.3", "1.2.3", "1.2.2", "inherited", "não contribui nenhum fragmento"),
        ("1.2.3", "1.2.3", "1.2.2", "deleted", "não contribui nenhum fragmento"),
        ("1.2.3", "1.2.3", "1.2.2", "absent", "precisa de ao menos um fragmento"),
    ],
)
@pytest.mark.parametrize("legacy_base", [True, False])
def test_version_gate_policy_runs_against_git_history(  # noqa: PLR0913
    tmp_path: Path,
    base: str,
    head: str,
    published: str,
    fragment: str,
    expected: str,
    *,
    legacy_base: bool,
) -> None:
    _git(tmp_path, "init", "-q", "--initial-branch=main")
    _git(tmp_path, "remote", "add", "origin", str(tmp_path))
    # Exercise both sides of the migration; HEAD must use only Cargo.toml.
    if not legacy_base:
        _workspace(tmp_path, base)
    (tmp_path / "pyproject.toml").write_text(f'[project]\nversion = "{base}"\n', encoding="utf-8")
    note = tmp_path / "changelog" / head / "change.md"
    if fragment in {"inherited", "deleted"}:
        note.parent.mkdir(parents=True)
        note.write_text("A change already on the base.\n", encoding="utf-8")
        if fragment == "deleted":
            extra = tmp_path / "changelog" / head / "other.md"
            extra.write_text("Another existing note on the base.\n", encoding="utf-8")
    _commit(tmp_path)
    _git(tmp_path, "tag", f"v{published}")
    _git(tmp_path, "checkout", "-qb", "feature")
    _workspace(tmp_path, head)
    (tmp_path / "pyproject.toml").write_text('[project]\ndynamic = ["version"]\n', encoding="utf-8")
    if fragment == "new":
        note.parent.mkdir(parents=True)
        note.write_text("The current PR contributes this change.\n", encoding="utf-8")
    elif fragment == "deleted":
        note.unlink()
    _commit(tmp_path)

    scripts = tmp_path / "scripts"
    scripts.mkdir()
    shutil.copyfile(ROOT / "scripts/project_version.py", scripts / "project_version.py")
    executables = tmp_path / "bin"
    executables.mkdir()
    uv = executables / "uv"
    # Exercise the actual PEP 723 helper without downloading a test interpreter.
    uv.write_text(f'#!/bin/sh\nshift 2\nexec "{sys.executable}" "$@"\n', encoding="utf-8")
    uv.chmod(0o755)
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    step = ci.split("      - name: Require an unpublished version and a note fragment", 1)[1]
    script = step.split("        run: |\n", 1)[1].split("\n  quality:", 1)[0]
    result = subprocess.run(  # noqa: S603 - test the checked-in CI script in an isolated repo
        ["bash", "-c", textwrap.dedent(script)],  # noqa: S607
        cwd=tmp_path,
        env={
            **os.environ,
            "BASE": "main",
            "PATH": f"{executables}{os.pathsep}{os.environ['PATH']}",
        },
        capture_output=True,
        check=False,
        text=True,
    )
    assert expected in result.stdout, result.stdout + result.stderr
    assert result.returncode == (0 if expected.startswith("OK:") else 1)


def test_coverage_scope_survives_subprocess_working_directory_changes() -> None:
    """Keep the configured product coverage scope when a child runs in a fixture repo."""
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    sources = pyproject["tool"]["coverage"]["run"]["source"]
    # The CLI override must match the configured scope exactly; only its path
    # resolution changes. Passing the config alone leaves source paths relative
    # to each subprocess's cwd and can silently miss actual product execution.
    assert sources == ["src/okf_parser"]
    assert f'--cov="$PWD/{sources[0]}" --cov-config=pyproject.toml' in ci
    assert "--cov-report=term-missing --cov-fail-under=85" in ci


def test_publish_workflow_enforces_tag_guard_changelog_and_registry_fsm() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    validate_ref = _job(publish, "validate-ref")
    build = _job(publish, "build")
    pub = _job(publish, "publish")
    pub_npm = _job(publish, "publish-npm")
    finalize = _job(publish, "finalize")

    assert 'GITHUB_REF_TYPE:-}" != "tag"' in validate_ref
    for wheel_job in ("conformance", "wheels-linux", "wheels-windows", "wheels-macos", "sdist"):
        assert "needs: [validate-ref]" in _job(publish, wheel_job)
    assert 'uv run --script scripts/changelog_notes.py "$version" > /dev/null' in build
    assert "uv run --script scripts/registry_state.py" in pub
    assert "uv run --script scripts/registry_state.py" in pub_npm
    assert "--require-complete" in finalize
    assert finalize.index("--require-complete") < finalize.index("gh release create")


def test_version_gate_ignores_prerelease_and_non_release_tags(tmp_path: Path) -> None:
    _git(tmp_path, "init", "-q", "--initial-branch=main")
    _git(tmp_path, "remote", "add", "origin", str(tmp_path))
    _workspace(tmp_path, "1.2.2")
    _commit(tmp_path)
    _git(tmp_path, "tag", "v1.2.2")
    _git(tmp_path, "tag", "v1.2.3-rc.1")
    _git(tmp_path, "tag", "v9.9.9-experimental")
    _git(tmp_path, "checkout", "-qb", "feature")
    _workspace(tmp_path, "1.2.3")
    note = tmp_path / "changelog" / "1.2.3" / "change.md"
    note.parent.mkdir(parents=True)
    note.write_text("Release note.\n", encoding="utf-8")
    _commit(tmp_path)

    scripts = tmp_path / "scripts"
    scripts.mkdir()
    shutil.copyfile(ROOT / "scripts/project_version.py", scripts / "project_version.py")
    executables = tmp_path / "bin"
    executables.mkdir()
    uv = executables / "uv"
    uv.write_text(f'#!/bin/sh\nshift 2\nexec "{sys.executable}" "$@"\n', encoding="utf-8")
    uv.chmod(0o755)
    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    step = ci.split("      - name: Require an unpublished version and a note fragment", 1)[1]
    script = step.split("        run: |\n", 1)[1].split("\n  quality:", 1)[0]
    result = subprocess.run(  # noqa: S603 - test the checked-in CI script in an isolated repo
        ["bash", "-c", textwrap.dedent(script)],  # noqa: S607
        cwd=tmp_path,
        env={
            **os.environ,
            "BASE": "main",
            "PATH": f"{executables}{os.pathsep}{os.environ['PATH']}",
        },
        capture_output=True,
        check=False,
        text=True,
    )
    assert "OK: release 1.2.3" in result.stdout, result.stdout + result.stderr
    assert result.returncode == 0


def test_build_observability_isolates_libduckdb_from_cold_target_wipe() -> None:
    workflow = _workflow_text(ROOT / ".github/workflows/build-observability.yml")
    measure = _job(workflow, "measure")
    job_env = measure.split("    steps:", 1)[0]
    assert "CARGO_TARGET_DIR: ${{ github.workspace }}/target-observe" in job_env
    fetch_step = measure.split("      - name: Fetch pinned prebuilt libduckdb\n", 1)[1].split(
        "      - name: Measure cold full development build\n", 1
    )[0]
    cold_step = measure.split("      - name: Measure cold full development build\n", 1)[1].split(
        "      - name: Measure no-op full rebuild\n", 1
    )[0]
    assert "CARGO_TARGET_DIR: ${{ github.workspace }}/target-libduckdb" in fetch_step
    assert "scripts/fetch_libduckdb.py --github-env --runtime" in fetch_step
    assert 'rm -rf "$CARGO_TARGET_DIR"' in cold_step
    assert "--copy-timings-to build-metrics/timings/" in cold_step
    assert "path: build-metrics/" in measure


def test_wave6_workflow_state_machine_invariants() -> None:
    publish = _workflow_text(ROOT / ".github/workflows/publish.yml")
    conformance = _job(publish, "conformance")
    assert "MATURIN_PEP517_ARGS: --no-default-features --features full" in conformance
    assert conformance.index("fetch_libduckdb.py --github-env --runtime") < conformance.index(
        "uv sync --frozen"
    )
    assert "OKF_CORE: ${{ github.workspace }}/.venv/bin/okf-parser" in conformance
    assert "resume_run_id:" in publish
    assert "resume_missing)" in _job(publish, "publish")
    assert "install -m 600 /dev/null" in _job(publish, "publish-npm")
    assert "--wait-complete-seconds 300 --poll-interval 10" in _job(publish, "finalize")

    ci = _workflow_text(ROOT / ".github/workflows/ci.yml")
    assert '--diff-filter=ACMR "origin/$BASE...HEAD"' in ci

    dispatch = _workflow_text(ROOT / ".github/workflows/release-dispatch.yml")
    assert "group: release-dispatch\n" in dispatch
    assert 'git checkout --quiet --detach "$tag"' in dispatch

    dry_run = _workflow_text(ROOT / ".github/workflows/release-dry-run.yml")
    assert "name: release-dry-run-${{ steps.source.outputs.sha }}" in dry_run
    assert "github.event_name == 'workflow_dispatch' && inputs.ref || github.ref" in dry_run

    for wf in ("build-profiles.yml", "engine-fast.yml", "rust-engine.yml"):
        assert "if-no-files-found: warn" in _workflow_text(ROOT / ".github/workflows" / wf)


def test_publish_resume_downstream_jobs_guard_against_skipped_ancestors() -> None:
    publish = _workflow_text(WORKFLOWS[0])
    validate_ref = _job(publish, "validate-ref")
    build = _job(publish, "build")
    pub = _job(publish, "publish")
    pub_npm = _job(publish, "publish-npm")
    smoke = _job(publish, "smoke-test-public-index")
    finalize = _job(publish, "finalize")

    assert "publish_npm:" in publish
    assert "VARS_PUBLISH_NPM: ${{ vars.PUBLISH_NPM || 'false' }}" in validate_ref
    assert "publish_npm: ${{ steps.validate.outputs.publish_npm }}" in validate_ref
    assert '--registry "$REGISTRY_SCOPE"' in build
    assert "if: ${{ !cancelled() && needs.build.result == 'success' }}" in pub
    assert '--registry "$REGISTRY_SCOPE"' in pub
    assert (
        "if: ${{ !cancelled() && needs.validate-ref.outputs.publish_npm == 'true' "
        "&& needs.publish.result == 'success' }}" in pub_npm
    )
    assert "--registry npm" in pub_npm
    assert (
        "if: ${{ !cancelled() && needs.publish.result == 'success' && "
        "((needs.validate-ref.outputs.publish_npm == 'true' "
        "&& needs.publish-npm.result == 'success') || "
        "(needs.validate-ref.outputs.publish_npm == 'false' "
        "&& needs.publish-npm.result == 'skipped')) }}" in smoke
    )
    assert "if: ${{ !cancelled() && needs.smoke-test-public-index.result == 'success' }}" in (
        finalize
    )
    assert '--registry "$REGISTRY_SCOPE" --require-complete' in finalize
