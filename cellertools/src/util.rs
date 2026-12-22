//! Helpers shared by the subcommands: exit codes of child programs, the environment as the shell scripts read it,
//! lines of a file as `read -r` sees them, the `comm -23` of two sorted lists and a sha256 in hex.

use std::io::{ErrorKind, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};

/// A failed run: the exit status the program ends with (the messages are printed where the failure is found).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fail(pub i32);

pub type Res<T> = Result<T, Fail>;

/// Status of bash 5.3 for a missing required variable (`${X:?}`), an unset one under `set -u` and a bad `${1:?}`.
pub const EXPANSION_ERROR: i32 = 127;

/// The values of the options `names`, each given as `--name value` or `--name=value` (the last one counts), in the order of
/// `names`. `None` for anything else on the command line, or an option without its value: a command that acts must not
/// ignore an argument it does not know.
pub fn options<const N: usize>(args: &[String], names: [&str; N]) -> Option<[Option<String>; N]> {
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let slot = names.iter().position(|name| *name == flag)?;
        values[slot] = Some(inline.or_else(|| it.next().cloned())?);
    }
    Some(values)
}

/// `${NAME:-}`: the value, or `None` when unset or empty.
pub fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `${NAME:?}`: the value, or a message and the status of an expansion error.
pub fn env_required(prog: &str, name: &str) -> Res<String> {
    env_nonempty(name).ok_or_else(|| {
        eprintln!("{prog}: {name}: parameter null or not set");
        Fail(EXPANSION_ERROR)
    })
}

pub fn status_code(st: ExitStatus) -> i32 {
    st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0))
}

/// The status a shell reports when a program cannot be started.
pub fn spawn_failure(prog: &str, e: &std::io::Error) -> i32 {
    if e.kind() == ErrorKind::PermissionDenied {
        eprintln!("{prog}: Permission denied");
        126
    } else {
        eprintln!("{prog}: command not found");
        127
    }
}

pub fn prog_name(cmd: &Command) -> String {
    cmd.get_program().to_string_lossy().into_owned()
}

/// Run a command with stdin closed and its output inherited; its exit status.
pub fn run(cmd: &mut Command) -> i32 {
    cmd.stdin(Stdio::null());
    match cmd.status() {
        Ok(st) => status_code(st),
        Err(e) => spawn_failure(&prog_name(cmd), &e),
    }
}

/// Like [`run`], with stdout to /dev/null (`>/dev/null`).
pub fn run_quiet(cmd: &mut Command) -> i32 {
    cmd.stdout(Stdio::null());
    run(cmd)
}

/// Like [`run`], with stdout and stderr to /dev/null (`>/dev/null 2>&1`).
pub fn run_silent(cmd: &mut Command) -> i32 {
    cmd.stderr(Stdio::null());
    run_quiet(cmd)
}

/// Run a command and collect its stdout (stderr is inherited unless the caller set it): (status, stdout).
pub fn capture(cmd: &mut Command) -> (i32, String) {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    match cmd.output() {
        Ok(o) => (
            status_code(o.status),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        ),
        Err(e) => (spawn_failure(&prog_name(cmd), &e), String::new()),
    }
}

/// `timeout SECONDS cmd < input`: the command in its own process group, with the bytes of `input` on stdin when given.
/// On expiry the group gets SIGTERM and the status is 124, as GNU timeout says. `None` or zero seconds: no limit.
pub fn run_timeout(cmd: &mut Command, secs: Option<f64>, input: Option<Vec<u8>>) -> i32 {
    run_timeout_signal(cmd, secs, input).0
}

/// Like [`run_timeout`], and also the signal that killed the command, when it
/// was killed by one (a timeout expiry is a plain 124, never a signal here):
/// the exit status (128 + signal for a killed command), and the signal.
pub fn run_timeout_signal(
    cmd: &mut Command,
    secs: Option<f64>,
    input: Option<Vec<u8>>,
) -> (i32, Option<i32>) {
    cmd.process_group(0);
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (spawn_failure(&prog_name(cmd), &e), None),
    };
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        // a writer thread: the program may read late or not at all (a broken pipe is not our failure)
        thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    let limit = secs.filter(|s| *s > 0.0).map(Duration::from_secs_f64);
    match limit {
        Some(d) => match rx.recv_timeout(d) {
            Ok(r) => finish(r),
            Err(_) => {
                if let Some(p) = i32::try_from(pid)
                    .ok()
                    .and_then(rustix::process::Pid::from_raw)
                {
                    let _ = rustix::process::kill_process_group(p, rustix::process::Signal::TERM);
                }
                let _ = rx.recv();
                (124, None)
            }
        },
        None => match rx.recv() {
            Ok(r) => finish(r),
            Err(_) => (1, None),
        },
    }
}

fn finish(r: std::io::Result<ExitStatus>) -> (i32, Option<i32>) {
    match r {
        Ok(st) => (status_code(st), st.signal()),
        Err(_) => (1, None),
    }
}

/// `timeout` accepts a number of seconds with an optional suffix s, m, h or d.
pub fn parse_duration(text: &str) -> Option<f64> {
    let t = text.trim();
    let (num, mult) = match t.chars().last()? {
        's' => (&t[..t.len() - 1], 1.0),
        'm' => (&t[..t.len() - 1], 60.0),
        'h' => (&t[..t.len() - 1], 3600.0),
        'd' => (&t[..t.len() - 1], 86400.0),
        _ => (t, 1.0),
    };
    let v: f64 = num.parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v * mult)
}

/// Lines of a file for `while IFS= read -r line`: only the lines that end in a newline (a last line without one makes
/// `read` fail, and the loop ends before it).
pub fn terminated_lines(text: &str) -> Vec<&str> {
    match text.rfind('\n') {
        Some(end) => text[..end].split('\n').collect(),
        None => Vec::new(),
    }
}

/// `mapfile -t`: every line, the last one also when it has no newline.
pub fn mapfile_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').map(str::to_owned).collect()
}

/// `sort -u` (C locale: bytes).
pub fn sort_unique(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines.dedup();
    lines
}

/// `comm -23 A B` for two sorted lists: the lines only A has (a line held twice by A and once by B stays once).
pub fn comm_only_first(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut j = 0;
    for line in a {
        while j < b.len() && b[j] < *line {
            j += 1;
        }
        if j < b.len() && b[j] == *line {
            j += 1;
        } else {
            out.push(line.clone());
        }
    }
    out
}

pub fn lines_text(lines: &[String]) -> String {
    let mut s = String::new();
    for l in lines {
        s.push_str(l);
        s.push('\n');
    }
    s
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(data) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// The system message of an OS error, as the C locale coreutils print it:
/// Rust's `io::Error` display appends ` (os error N)`, which is dropped.
///
/// The text is the target libc's `strerror`, not a table of ours. glibc and
/// musl share the common texts (for example `File exists`, `Not a directory`,
/// `Permission denied`, `No such file or directory`) but are not guaranteed
/// to match on every errno, so a rarer error may read differently on the
/// musl release build than on a glibc build.
pub fn os_message(e: &std::io::Error) -> String {
    let text = e.to_string();
    match e.raw_os_error() {
        Some(code) => {
            let suffix = format!(" (os error {code})");
            text.strip_suffix(&suffix)
                .map_or_else(|| text.clone(), str::to_owned)
        }
        None => text,
    }
}

/// A path quoted as coreutils quotes operands in its diagnostics (the C
/// locale's escape style): wrapped in ASCII single quotes, a single quote
/// written `\'`, a backslash `\\`, the bytes `\a \b \t \n \v \f \r` as their
/// C escapes, and any other non-printable byte as a three-digit octal escape.
pub fn quoted_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('\'');
    for &b in path.as_bytes() {
        match b {
            b'\'' => out.push_str("\\'"),
            b'\\' => out.push_str("\\\\"),
            0x07 => out.push_str("\\a"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0a => out.push_str("\\n"),
            0x0b => out.push_str("\\v"),
            0x0c => out.push_str("\\f"),
            0x0d => out.push_str("\\r"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{:03o}", b)),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_is_escaped_as_coreutils_does() {
        assert_eq!(quoted_path("it's"), "'it\\'s'");
        assert_eq!(quoted_path("a\\b"), "'a\\\\b'");
        assert_eq!(quoted_path("plain/path"), "'plain/path'");
    }

    #[test]
    fn control_bytes_use_the_c_escapes_or_octal() {
        assert_eq!(
            quoted_path("\x07\x08\x09\x0a\x0b\x0c\x0d"),
            "'\\a\\b\\t\\n\\v\\f\\r'"
        );
        assert_eq!(quoted_path("\x01\x7f\u{e9}"), "'\\001\\177\\303\\251'");
    }
}
