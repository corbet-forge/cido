//! Helpers of the integration tests: stub programs written to a temporary directory and the binary run against them.
#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};

/// Held while a test writes an executable and while it forks a child. Tests run as threads of one
/// process: a child forked by one test while another test still has its stub open for writing
/// inherits that descriptor until its exec, and the stub then cannot be run (`ETXTBSY`, which the
/// binary reports as "command not found"). With this lock no fork overlaps an open stub.
static EXEC_LOCK: Mutex<()> = Mutex::new(());

pub fn exec_lock() -> MutexGuard<'static, ()> {
    EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write `bytes` to `path` as an executable (mode 0755) under the exec lock.
pub fn install_exec(path: &Path, bytes: &[u8]) {
    let _guard = exec_lock();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub struct Outcome {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// A shell stub `dir/name` with the given body.
pub fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    install_exec(&path, format!("#!/bin/sh\n{body}").as_bytes());
    path
}

/// Run `cellertools args...` with `env` added (and the stub directory first on PATH), `stdin` on its standard input.
pub fn run(args: &[&str], env: &[(&str, String)], path_dir: Option<&Path>, stdin: &str) -> Outcome {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellertools"));
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = path_dir {
        let old = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{old}", dir.display()));
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = {
        let _guard = exec_lock();
        cmd.spawn().unwrap()
    };
    let mut pipe = child.stdin.take().unwrap();
    let data = stdin.to_owned();
    let writer = std::thread::spawn(move || {
        let _ = pipe.write_all(data.as_bytes());
    });
    let o = child.wait_with_output().unwrap();
    writer.join().unwrap();
    Outcome {
        code: o.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}
