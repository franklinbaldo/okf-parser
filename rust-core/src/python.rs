//! The Python interpreter of the environment this binary was installed into.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

// The environment's interpreter, searched from the executable's own location.
// A sibling interpreter covers the ordinary layout, where installers place
// this executable in the environment's own scripts directory. Walking the
// remaining ancestors covers layouts that place it deeper, which packaging
// tools do when they relocate a binary; it costs nothing when the sibling
// is already there.
fn find_python(executable: &Path) -> Option<OsString> {
    let candidates: &[&[&str]] = if cfg!(windows) {
        &[&["python.exe"], &["Scripts", "python.exe"]]
    } else {
        &[
            &["python"],
            &["python3"],
            &["bin", "python"],
            &["bin", "python3"],
        ]
    };
    for dir in executable.ancestors().skip(1) {
        for parts in candidates {
            let mut candidate = dir.to_path_buf();
            for part in *parts {
                candidate.push(part);
            }
            if candidate.is_file() {
                return Some(candidate.into_os_string());
            }
        }
    }
    None
}

fn resolve_interpreter(configured: Option<OsString>, executable: &Path) -> PathBuf {
    if let Some(configured) = configured.filter(|value| !value.is_empty()) {
        return PathBuf::from(configured);
    }
    let fallback = if cfg!(windows) { "python" } else { "python3" };
    find_python(executable).map_or_else(|| PathBuf::from(fallback), PathBuf::from)
}

/// The interpreter to delegate to: non-empty `OKF_PYTHON` when set, else the
/// environment's own, else the one on `PATH`. The override serves a binary that
/// lives outside any Python environment, such as a `cargo build` output.
pub fn interpreter() -> std::io::Result<PathBuf> {
    let executable = std::env::current_exe()?;
    Ok(resolve_interpreter(
        std::env::var_os("OKF_PYTHON"),
        &executable,
    ))
}

fn run_renderer(program: &Path, args: &[&str], stdin_payload: &[u8]) -> std::io::Result<String> {
    use std::io::{self, Write};
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no stdin for the Pydantic renderer"));
    };
    let (write_result, output_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            let res = stdin.write_all(stdin_payload);
            drop(stdin);
            match res {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                other => other,
            }
        });
        let output = child.wait_with_output();
        let write = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("stdin writer thread panicked")));
        (write, output)
    });
    let output = output_result?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "the Pydantic renderer failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    write_result?;
    String::from_utf8(output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Pydantic v2 source for `contracts`, rendered by the Python shell: its
/// naming rules are Python's own (`keyword`, `str.isidentifier`, the
/// attributes of `BaseModel`), so they are not re-derived here.
pub fn render_pydantic(contracts: &serde_json::Value) -> std::io::Result<String> {
    let program = interpreter()?;
    let request = serde_json::json!({ "contracts": contracts }).to_string();
    run_renderer(
        &program,
        &["-m", "okf_parser.pydantic_source"],
        request.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("okf-python-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_interpreter_ignores_empty_override_and_honors_nonempty() {
        let fake_exe = Path::new("okf-test-dir/okf-parser");
        let fallback = if cfg!(windows) { "python" } else { "python3" };
        assert_eq!(
            resolve_interpreter(Some(OsString::from("")), fake_exe),
            PathBuf::from(fallback)
        );
        assert_eq!(
            resolve_interpreter(Some(OsString::from("/custom/python")), fake_exe),
            PathBuf::from("/custom/python")
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_python_discovers_sibling_python3() {
        let dir = temp_dir("sibling-python3");
        let py3 = dir.join("python3");
        std::fs::write(&py3, "#!/bin/sh\n").unwrap();
        let exe = dir.join("okf-parser");
        let found = find_python(&exe);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, Some(py3.into_os_string()));
    }

    #[test]
    fn run_renderer_preserves_stderr_when_child_exits_early_on_large_payload() {
        let py = if cfg!(windows) { "python" } else { "python3" };
        let payload = vec![b'x'; 256 * 1024];
        let err = run_renderer(
            Path::new(py),
            &["-c", "import sys; sys.stderr.write('boom\\n'); sys.exit(2)"],
            &payload,
        )
        .unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
    }

    #[test]
    fn run_renderer_handles_large_utf8_round_trip_without_deadlock() {
        let py = if cfg!(windows) { "python" } else { "python3" };
        let unit = "ação-é-日本語-";
        let payload = unit.repeat((200 * 1024) / unit.len() + 1);
        let output = run_renderer(
            Path::new(py),
            &[
                "-c",
                "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())",
            ],
            payload.as_bytes(),
        )
        .unwrap();
        assert_eq!(output, payload);
    }
}
