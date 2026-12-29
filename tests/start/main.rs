//! The program itself, as a user starts it.

// Everything that needs a terminal, a shell or a fake program on the PATH.
#[cfg(unix)]
mod background;
#[cfg(unix)]
mod begin;
#[cfg(unix)]
mod brought;
#[cfg(unix)]
mod chat;
#[cfg(unix)]
mod format;
#[cfg(unix)]
mod harness;
#[cfg(unix)]
mod models;
#[cfg(unix)]
mod notice;
#[cfg(unix)]
mod pictures;
#[cfg(unix)]
mod tasks;

use std::process::Command;

/// Windows gives the main thread 1 MB of stack, and Linux 8.
#[test]
fn a_task_does_not_need_a_large_main_stack() {
    let dir = tempfile::tempdir().unwrap();
    let varuna = env!("CARGO_BIN_EXE_varuna");
    let mut command = if cfg!(windows) {
        Command::new(varuna)
    } else {
        let mut shell = Command::new("sh");
        shell.args(["-c", r#"ulimit -s 1024 && exec "$0" "$@""#, varuna]);
        shell
    };
    let out = command
        .args(["run", "hi", "--model", "ollama/x"])
        .current_dir(dir.path())
        .env("VARUNA_HOME", dir.path().join("home"))
        // Nobody listens there, so the task ends with an error of its own.
        .env("OLLAMA_HOST", "127.0.0.1:9")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("ollama serve"), "{}: {said}", out.status);
}

/// `varuna config | head -1`: like any program that lost its reader, and not as if all went well.
#[test]
fn a_closed_pipe_is_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_varuna"))
        .arg("config")
        .current_dir(dir.path())
        .env("VARUNA_HOME", dir.path().join("home"))
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(141));
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
