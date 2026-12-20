//! `seed`: the old `fleet_celler_client` + `fleet_celler_seed` (fleet-build.sh).
//! Archives the locked flake inputs of a commit into the fleet Celler cache. It
//! never blocks a publication: without a push token it is a note and exit 0.
//! The paths come from the `path` values of the flake archive JSON at any depth
//! (the old `jq -r '.. | .path? // empty'`), sorted unique, and are pushed with
//! the same private configuration as `push-realized`, split into calls the way
//! the old `xargs` split them (a 128 KiB command-line budget). No retry; the
//! exit code is `xargs`'s: 0 when every batch exits 0, 123 when any batch exits
//! 1-125 (the later batches still run, and a batch timeout at 124 counts
//! here), 124 when a batch exits 255 (no later batch runs), and 125 when a
//! batch is killed by a signal.

use std::process::Command;

use crate::publish::realized::{parse_cache, take_batch, ConfigFailure, PushConfig};
use crate::util::{capture, run_timeout_signal};

/// The `xargs` command-line budget: a push call's argv (the `timeout 1800`
/// words — the old run invokes the client through `timeout` — the client
/// path, the fixed prefix and the paths, each with its NUL) stays within
/// 128 KiB, and the list is then split into further calls, in order.
const ARG_LIMIT: usize = 128 * 1024;
const TIMEOUT_WORDS: usize = "timeout".len() + 1 + "1800".len() + 1;

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn which(name: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let candidate = format!("{dir}/{name}");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .map(|m| m.mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The celler client: `--client`, else `celler` on PATH, else built from the
/// installable under a 600 s limit (the old `timeout 600 nix build`).
fn resolve_client(client: Option<&str>, installable: Option<&str>) -> Option<String> {
    if let Some(c) = client {
        return Some(c.to_owned());
    }
    if let Some(c) = which("celler") {
        return Some(c);
    }
    let installable = installable?;
    let mut cmd = Command::new("nix");
    cmd.arg("build")
        .arg("--no-link")
        .arg("--print-out-paths")
        .arg(installable);
    let (rc, out) = capture_timeout(&mut cmd, 600.0);
    if rc != 0 {
        return None;
    }
    let out = out.trim();
    if out.is_empty() {
        return None;
    }
    Some(format!("{out}/bin/celler"))
}

/// [`capture`] under a `timeout SECONDS` limit: (status, stdout). On expiry the
/// child's process group gets SIGTERM and the status is 124, as GNU timeout says.
fn capture_timeout(cmd: &mut Command, secs: f64) -> (i32, String) {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    cmd.process_group(0);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                crate::util::spawn_failure(&crate::util::prog_name(cmd), &e),
                String::new(),
            )
        }
    };
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(std::time::Duration::from_secs_f64(secs)) {
        Ok(Ok(o)) => (
            crate::util::status_code(o.status),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        ),
        Ok(Err(e)) => (
            crate::util::spawn_failure(&crate::util::prog_name(cmd), &e),
            String::new(),
        ),
        Err(_) => {
            if let Some(p) = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process_group(p, rustix::process::Signal::TERM);
            }
            let _ = rx.recv();
            (124, String::new())
        }
    }
}

/// Every `path` value at any depth of the JSON, in traversal order (the old
/// `jq -r '.. | .path? // empty'`).
fn collect_paths(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(s)) = map.get("path") {
                out.push(s.clone());
            }
            for v in map.values() {
                collect_paths(v, out);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                collect_paths(v, out);
            }
        }
        _ => {}
    }
}

pub fn run_seed(args: &[String]) -> i32 {
    let flake = option(args, "--flake");
    let url = option(args, "--url");
    let token_file = option(args, "--token-file");
    let client = option(args, "--client");
    let installable = option(args, "--client-installable");
    let cache = option(args, "--cache");
    let (Some(flake), Some(url), Some(token_file), Some(cache)) = (flake, url, token_file, cache)
    else {
        eprintln!("usage: cellertools seed --flake REF --url URL --cache SERVER:CACHE --token-file PATH [--client PATH | --client-installable INSTALLABLE]");
        return 2;
    };
    let Some((server, _cache_name)) = parse_cache(cache) else {
        eprintln!("usage: cellertools seed --flake REF --url URL --cache SERVER:CACHE --token-file PATH [--client PATH | --client-installable INSTALLABLE]");
        return 2;
    };

    // Without a readable token the seeding is a note, exactly as the old code
    // (`[ -r "$token_file" ]` tested by opening the file for reading).
    if !crate::publish::realized::is_readable(token_file) {
        println!("note: no Celler push token; flake inputs not archived");
        return 0;
    }
    let Some(client) = resolve_client(client, installable) else {
        return 1;
    };

    let config = match PushConfig::new(server, url, token_file) {
        Ok(c) => c,
        Err(ConfigFailure::Config) => return 1,
        Err(ConfigFailure::TempDir) => return 1,
    };

    let mut archive = Command::new("nix");
    archive.arg("flake").arg("archive").arg("--json").arg(flake);
    let (rc, stdout) = capture(&mut archive);
    if rc != 0 {
        return 1;
    }
    // The old pipeline (`nix flake archive --json | jq | sort -u`) fails when
    // the JSON does not parse; an unparseable output has no paths here.
    let mut paths: Vec<String> = Vec::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&stdout) {
        collect_paths(&value, &mut paths);
    }
    let paths = crate::util::sort_unique(paths);
    if paths.is_empty() {
        return 1;
    }

    // Push in calls within the xargs 128 KiB budget, in order; each call is
    // under the old 1800 s limit. The exit code is xargs': 0 when every batch
    // exits 0; 123 when any batch exits 1-125 (a batch timeout at 124 counts
    // here, and the later batches still run); 124 when a batch exits 255 (no
    // later batch runs); 125 when a batch is killed by a signal.
    let fixed: Vec<&str> = vec!["push", "-j", "3", "--ignore-upstream-cache-filter", cache];
    let base: usize =
        TIMEOUT_WORDS + fixed.iter().map(|a| a.len() + 1).sum::<usize>() + client.len() + 1;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let mut rest: &[&str] = &refs;
    let mut outcome = 0;
    while !rest.is_empty() {
        let batch = take_batch(rest, base, ARG_LIMIT);
        let mut cmd = Command::new(&client);
        cmd.args(&fixed)
            .args(batch)
            .env("XDG_CONFIG_HOME", config.dir());
        let (rc, signal) = run_timeout_signal(&mut cmd, Some(1800.0), None);
        if signal.is_some() {
            outcome = 125;
            break;
        }
        if rc == 255 {
            outcome = 124;
            break;
        }
        if rc != 0 {
            outcome = 123;
        }
        rest = &rest[batch.len()..];
    }
    outcome
}
