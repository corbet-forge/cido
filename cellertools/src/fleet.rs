//! The two jobs that keep a Celler cache complete for a signed deployment set: `fleetsync` (the retained roots pushed to the
//! local cache) and `fleetmirror` (the closures some hosts read first pushed to a second cache). Replace the scripts
//! `celler-fleet-sync.sh` and `celler-fleet-mirror.sh`; every setting is an environment variable, as before.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::mirrorpush::PUT_OFF;
use crate::setfile::{set_id, set_targets, SetError};
use crate::util::{
    capture, comm_only_first, env_nonempty, env_required, lines_text, mapfile_lines, run,
    run_quiet, run_silent, sha256_hex, sort_unique, status_code, terminated_lines, Fail, Res,
    EXPANSION_ERROR,
};

const SYNC: &str = "celler-fleet-sync";
const MIRROR: &str = "celler-fleet-mirror";
const DAY: i64 = 86400;
/// How often `fleetmirror` polls the request file while a push is in flight, so a newer request's own paths start promptly
/// beside slow public uploads without waiting for them to end.
const REQUEST_POLL: Duration = Duration::from_secs(2);

/// A command with the state directory as HOME (the client keeps its login there).
fn tool(state: &Path, prog: &str) -> Command {
    let mut c = Command::new(prog);
    c.env("HOME", state);
    c
}

fn jq_fail(e: SetError) -> Fail {
    eprintln!("{}", e.msg);
    Fail(e.code)
}

fn write(path: &Path, text: &str) -> Res<()> {
    fs::write(path, text).map_err(|e| {
        eprintln!("{}: {e}", path.display());
        Fail(1)
    })
}

/// A state file moved into place (`mv -f`).
fn replace(from: &Path, to: &Path) -> Res<()> {
    fs::rename(from, to).map_err(|e| {
        eprintln!("{}: {e}", to.display());
        Fail(1)
    })
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The API may still be coming up (the unit starts beside a restart of the server): wait up to 60 s before the first request.
fn wait_api(state: &Path, url: &str, cache: &str, who: &str) -> Res<()> {
    let target = format!("{url}/{cache}/nix-cache-info");
    for _ in 0..30 {
        if run(tool(state, "curl").args(["-fsS", "--max-time", "5", "-o", "/dev/null", &target]))
            == 0
        {
            return Ok(());
        }
        sleep(Duration::from_secs(2));
    }
    eprintln!("{who}: the Celler API does not answer on {url}");
    Err(Fail(1))
}

/// `celler login NAME URL "$(cat "$CREDENTIALS_DIRECTORY/push-token")"`. The token goes in the argument list as it always did
/// (the client takes it there); an unreadable token file is a message and the end of the run.
fn login(state: &Path, name: &str, url: &str) -> Res<()> {
    let dir = std::env::var("CREDENTIALS_DIRECTORY").map_err(|_| {
        eprintln!("CREDENTIALS_DIRECTORY: unbound variable");
        Fail(EXPANSION_ERROR)
    })?;
    let file = format!("{dir}/push-token");
    let token = match fs::read(&file) {
        Ok(b) => String::from_utf8_lossy(&b)
            .trim_end_matches('\n')
            .to_owned(),
        Err(e) => {
            eprintln!("{file}: {e}");
            return Err(Fail(1));
        }
    };
    match run_quiet(tool(state, "celler").args(["login", name, url, &token])) {
        0 => Ok(()),
        rc => Err(Fail(rc)),
    }
}

/// What a read gave, `None` when there is no such file. Any other failure ends the run: a file that is there but cannot
/// be read is never taken for an empty one.
fn present<T>(who: &str, path: &str, read: std::io::Result<T>) -> Res<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            eprintln!("{who}: {path}: {e}");
            Err(Fail(1))
        }
    }
}

fn read_state(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim_end_matches('\n').to_owned())
        .unwrap_or_default()
}

/// Seconds since the file was last written, and 0 as its time when it does not exist (`stat -c %Y ... || echo 0`).
fn age_of(path: &Path) -> i64 {
    let stamp = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    now() - stamp
}

/// Paths per question to a cache, and questions under way at once. Nix asks one path at a time, so over a long line the
/// check is as fast as the number of askers.
const ASK_BATCH: usize = 100;
const ASKERS: usize = 8;

/// The paths of `paths` that `store` does not serve, sorted. `path-info -r` prints nothing as soon as one path is missing, so
/// this asks for every path, past the store's memory of earlier answers: of misses (a path pushed since) and of hits (a path
/// the cache has lost since). A question that gets no answer proves nothing: its paths count as missing.
fn not_served(state: &Path, who: &str, store: &str, paths: &[String], what: &str) -> Vec<String> {
    let queue = Mutex::new(paths.chunks(ASK_BATCH));
    let missing: Mutex<Vec<String>> = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..ASKERS.min(paths.len().div_ceil(ASK_BATCH)) {
            scope.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.next());
                let Some(chunk) = next else { break };
                let (rc, out) = capture(
                    tool(state, "nix-store")
                        .args([
                            "--store",
                            store,
                            "--option",
                            "narinfo-cache-negative-ttl",
                            "0",
                            "--option",
                            "narinfo-cache-positive-ttl",
                            "0",
                            "--check-validity",
                            "--print-invalid",
                        ])
                        .args(chunk),
                );
                let found = if rc == 0 {
                    mapfile_lines(&out)
                } else {
                    eprintln!("{who}: the {what} could not be asked (rc={rc})");
                    chunk.to_vec()
                };
                if let Ok(mut m) = missing.lock() {
                    m.extend(found);
                }
            });
        }
    });
    sort_unique(missing.into_inner().unwrap_or_default())
}

/// Is every path of the closures of `roots` served by `store`? Each distinct path is asked once, however many roots hold it.
/// Prints what is missing per root; the number of distinct paths missing.
fn missing_from(
    state: &Path,
    who: &str,
    store: &str,
    roots: &[String],
    files: (&str, &str),
    log: Option<&Path>,
    what: &str,
) -> Res<usize> {
    let mut closures: Vec<(&String, Vec<String>)> = Vec::with_capacity(roots.len());
    for root in roots {
        let (rc, out) = capture(tool(state, "nix-store").args(["-qR", root]));
        if rc != 0 {
            return Err(Fail(rc));
        }
        closures.push((root, sort_unique(mapfile_lines(&out))));
    }
    let want = sort_unique(closures.iter().flat_map(|(_, c)| c.clone()).collect());
    write(&state.join(files.0), &lines_text(&want))?;
    let missing = not_served(state, who, store, &want, what);
    write(
        &state.join(files.1),
        &lines_text(&comm_only_first(&want, &missing)),
    )?;
    if let Some(log) = log {
        if let Ok(mut f) = fs::OpenOptions::new().append(true).create(true).open(log) {
            let _ = f.write_all(lines_text(&missing).as_bytes());
        }
    }
    for (root, closure) in &closures {
        let n = closure
            .iter()
            .filter(|p| missing.binary_search(p).is_ok())
            .count();
        if n > 0 {
            eprintln!("{who}: {n} paths of {root} are missing from the {what}");
        }
    }
    Ok(missing.len())
}

// ---------------------------------------------------------------------------------------------------------------------
// fleetsync

pub fn run_fleetsync() -> i32 {
    match fleetsync() {
        Ok(()) => 0,
        Err(Fail(c)) => c,
    }
}

/// Keep a Celler cache complete for a signed deployment set and bounded to what is retained.
///
/// The retained roots: every store target the signed stable set names (wherever it sits in the set), the sets promoted before
/// it (up to RETAIN_SETS sets with stable, from the publisher's promotion journal) and the package pins. A changed root set is
/// realized and pushed (upstream-signed paths too: the cache must hold the WHOLE closure); an unchanged one is pushed again
/// once a day, which refreshes the cache's retention clock. Then every path of every closure of stable and the pins must be
/// served by the cache, else the run fails; an older set that no longer realizes is only a note.
///
/// Environment: STATE (state directory, also HOME: the retained lists, the last pushed id), CELLER_URL (the Celler API),
/// CELLER_NAME (the name the server gets in the client's login), CACHE (the cache to push to and check), ORIGIN (the publisher's
/// origin: channels/stable.json, promotions/<generation>-<hex>.json, releases/<hex>.json), PINS (a directory of pin files, each
/// holding one store path in its first line), RETAIN_SETS (how many signed sets are retained, stable included),
/// CREDENTIALS_DIRECTORY (holds push-token, as systemd gives it). Commands used from PATH: celler, curl, nix-store, nix.
fn fleetsync() -> Res<()> {
    let state_s = env_required(SYNC, "STATE")?;
    let url = env_required(SYNC, "CELLER_URL")?;
    let name = env_required(SYNC, "CELLER_NAME")?;
    let cache = env_required(SYNC, "CACHE")?;
    let origin = env_required(SYNC, "ORIGIN")?;
    let pins = env_required(SYNC, "PINS")?;
    let retain = env_required(SYNC, "RETAIN_SETS")?;
    let state = PathBuf::from(&state_s);

    wait_api(&state, &url, &cache, SYNC)?;
    login(&state, &name, &url)?;
    let stable = format!("{origin}/channels/stable.json");
    let stable_id = set_id(&stable).map_err(jq_fail)?;
    if stable_id.is_empty() {
        eprintln!("{SYNC}: the stable set has no id");
        return Err(Fail(1));
    }
    write(&state.join("required.next"), "")?;
    write(&state.join("history.next"), "")?;
    let mut required = set_targets(&stable, "[]").map_err(jq_fail)?;
    if required.is_empty() {
        eprintln!("{SYNC}: the stable set names no artifact");
        return Err(Fail(1));
    }
    // the package pins: the first line of every plain file, a store path
    let mut pin_names: Vec<String> = Vec::new();
    if let Some(entries) = present(SYNC, &pins, fs::read_dir(&pins))? {
        for entry in entries {
            let Some(entry) = present(SYNC, &pins, entry)? else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                pin_names.push(name);
            }
        }
    }
    pin_names.sort();
    for pin_name in pin_names {
        let pin = format!("{pins}/{pin_name}");
        let Some(meta) = present(SYNC, &pin, fs::metadata(&pin))? else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(text) = present(SYNC, &pin, fs::read_to_string(&pin))? else {
            continue;
        };
        let Some(end) = text.find('\n') else { continue }; // `read` fails on a first line without a newline
        let p = &text[..end];
        if p.starts_with("/nix/store/") {
            required.push(p.to_owned());
        } else {
            eprintln!("{SYNC}: pin {pin} is not a store path");
        }
    }
    // the promotion journal (promotions/<20-digit generation>-<set hex>.json, newest first): the sets promoted before stable,
    // distinct, up to RETAIN_SETS sets with stable
    let promotions = format!("{origin}/promotions");
    let mut journal: Vec<String> = match fs::read_dir(&promotions) {
        Ok(d) => d
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect(),
        Err(e) => {
            eprintln!("find: {promotions}: {e}");
            return Err(Fail(1));
        }
    };
    journal.sort_by(|a, b| b.cmp(a));
    write(&state.join("journal"), &lines_text(&journal))?;
    let mut history: Vec<String> = Vec::new();
    let mut kept: i64 = 1;
    let mut seen = format!(" {stable_id} ");
    let limit: Option<i64> = retain.trim().parse().ok();
    for record in &journal {
        let Some(limit) = limit else {
            eprintln!("[: {retain}: integer expression expected");
            break;
        };
        if kept >= limit {
            break;
        }
        let hex = record.split_once('-').map(|(_, h)| h).unwrap_or(record);
        let hex = hex.strip_suffix(".json").unwrap_or(hex);
        if seen.contains(&format!(" sha256:{hex} ")) {
            continue;
        }
        seen = format!("{seen} sha256:{hex} ");
        let release = format!("{origin}/releases/{hex}.json");
        if present(SYNC, &release, fs::File::open(&release))?.is_none() {
            eprintln!("{SYNC}: note: the promoted set {hex} has no release file");
            continue;
        }
        history.extend(set_targets(&release, "[]").map_err(jq_fail)?);
        kept += 1;
    }
    let required = sort_unique(required);
    let history: Vec<String> = comm_only_first(&sort_unique(history), &required);
    write(&state.join("required.next"), &lines_text(&required))?;
    write(&state.join("history.sorted"), &lines_text(&history))?;
    replace(&state.join("required.next"), &state.join("required"))?;
    replace(&state.join("history.sorted"), &state.join("history"))?;
    let _ = fs::remove_file(state.join("history.next"));

    let id = sha256_hex(format!("{}{}", lines_text(&required), lines_text(&history)).as_bytes());
    let last = read_state(&state.join("last-id"));
    let age = age_of(&state.join("last-id"));
    if id != last || age > DAY {
        for r in &required {
            match run_quiet(tool(&state, "nix-store").args(["-r", r])) {
                0 => {}
                rc => return Err(Fail(rc)),
            }
        }
        let mut roots = required.clone();
        // an older set is best effort: a path this store no longer holds and cannot substitute is dropped with a note
        for r in &history {
            if run_silent(tool(&state, "nix-store").args(["-r", r])) == 0 {
                roots.push(r.clone());
            } else {
                eprintln!("{SYNC}: note: the older set's {r} does not realize; not pushed");
            }
        }
        let target = format!("{name}:{cache}");
        match run(tool(&state, "celler")
            .args(["push", "-j", "3", "--ignore-upstream-cache-filter", &target])
            .args(&roots))
        {
            0 => {}
            rc => return Err(Fail(rc)),
        }
        write(&state.join("last-id"), &id)?;
        println!(
            "{SYNC}: pushed {} roots (stable {stable_id}, {} from older sets)",
            roots.len(),
            history.len()
        );
    } else {
        println!(
            "{SYNC}: the retained set is unchanged (stable {stable_id}) and was pushed {age}s ago"
        );
    }

    // completeness of stable and the pins, as the cache serves them
    write(&state.join("missing"), "")?;
    let store = format!("{url}/{cache}");
    let missing = missing_from(
        &state,
        SYNC,
        &store,
        &required,
        ("want", "have"),
        Some(&state.join("missing")),
        "cache",
    )?;
    if missing != 0 {
        return Err(Fail(1));
    }
    println!("{SYNC}: all roots complete");
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// fleetmirror

pub fn run_fleetmirror() -> i32 {
    match fleetmirror() {
        Ok(()) => 0,
        Err(Fail(c)) => c,
    }
}

/// The command that pushes to the mirror: CELLERTOOLS_MIRROR_PUSH when set (a program that takes SERVER:CACHE and reads the
/// store paths on stdin), else this program's own `mirrorpush`.
fn mirror_push_command(state: &Path, target: &str) -> Command {
    match env_nonempty("CELLERTOOLS_MIRROR_PUSH") {
        Some(program) => {
            let mut c = tool(state, &program);
            c.arg(target);
            c
        }
        None => {
            let me = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cellertools"));
            let mut c = tool(state, &me.to_string_lossy());
            c.args(["mirrorpush", target]);
            c
        }
    }
}

fn push_with_stdin(cmd: &mut Command, input: &str) -> i32 {
    cmd.stdin(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return crate::util::spawn_failure(&crate::util::prog_name(cmd), &e),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    match child.wait() {
        Ok(st) => status_code(st),
        Err(_) => 1,
    }
}

/// Read and realize the store paths of a request file (best effort: a path this store no longer holds and cannot substitute
/// from the local cache is dropped with a note).
fn request_roots(state: &Path, bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut roots = Vec::new();
    for r in terminated_lines(&text) {
        if !r.starts_with("/nix/store/") {
            continue;
        }
        if run_silent(tool(state, "nix-store").args(["-r", r])) == 0 {
            roots.push(r.to_owned());
        } else {
            eprintln!("{MIRROR}: note: the requested {r} does not realize; not pushed");
        }
    }
    sort_unique(roots)
}

/// Push only the own paths of a newer request beside a running pass; a failure is reported on stderr and does not end the
/// run because the next pass pushes everything anyway.
fn push_own_request(state: &Path, target: &str, bytes: &[u8]) {
    let roots = request_roots(state, bytes);
    if roots.is_empty() {
        return;
    }
    let first = String::from_utf8_lossy(bytes)
        .split('\n')
        .next()
        .unwrap_or("")
        .to_owned();
    println!(
        "{MIRROR}: a newer mirror request arrived while pushing; sending its own paths ({} roots, {first})",
        roots.len()
    );
    let mut push = mirror_push_command(state, target);
    push.env("MIRROR_PART", "own")
        .env_remove("MIRROR_REQUEST")
        .env_remove("MIRROR_REQUEST_SHA");
    let rc = push_with_stdin(&mut push, &lines_text(&roots));
    if rc != 0 {
        eprintln!(
            "{MIRROR}: own-only push for newer mirror request failed (rc={rc}); the next pass will push everything"
        );
    }
}

/// Run a pass's push and, while it is in flight, check the request file every `REQUEST_POLL`: whenever a newer request
/// arrives, run an own-only push (`MIRROR_PART=own`) for its roots beside the running uploads without killing them. Several
/// newer requests during one push are served one after the other; a request already served is not served again before the
/// next pass.
fn push_watching(
    cmd: &mut Command,
    input: &str,
    state: &Path,
    target: &str,
    request: &Path,
    seen: &str,
) -> i32 {
    cmd.stdin(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return crate::util::spawn_failure(&crate::util::prog_name(cmd), &e),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let (tx, rx) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let rc = match child.wait() {
            Ok(st) => status_code(st),
            Err(_) => 1,
        };
        let _ = tx.send(rc);
    });

    let mut served: HashSet<String> = HashSet::from([seen.to_owned()]);
    let mut read_error_reported = false;
    let rc = loop {
        match rx.recv_timeout(REQUEST_POLL) {
            Ok(rc) => break rc,
            Err(mpsc::RecvTimeoutError::Disconnected) => break 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Drain every newer request that arrived (including one written while the previous own-only push ran), stopping as
        // soon as the main push has ended so the next pass can take over immediately.
        loop {
            match rx.try_recv() {
                Ok(rc) => {
                    let _ = waiter.join();
                    return rc;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = waiter.join();
                    return 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let bytes = match fs::read(request) {
                Ok(b) => {
                    read_error_reported = false;
                    Some(b)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    read_error_reported = false;
                    None
                }
                Err(e) => {
                    if !read_error_reported {
                        eprintln!("{MIRROR}: {}: {e}", request.display());
                        read_error_reported = true;
                    }
                    break;
                }
            };
            let sha = bytes.as_deref().map(sha256_hex).unwrap_or_default();
            if !served.insert(sha) {
                break;
            }
            if let Some(bytes) = bytes {
                push_own_request(state, target, &bytes);
            }
        }
    };
    let _ = waiter.join();
    rc
}

/// Push to a second Celler (the mirror) the closures of the hosts that read it first.
///
/// Its roots: the store targets the signed stable set names for MIRROR_HOSTS, plus the request file of the last publication
/// (SPOOL/request: store paths, best effort). A changed root set is pushed through the two-tier pusher (the store paths arrive
/// on stdin); an unchanged one is pushed again once a day. While a push is in flight, a newer request gets an own-only push
/// (`MIRROR_PART=own`) beside the running uploads without killing them, and every pass puts remaining public paths off
/// (status 3) when a newer request arrives; put-offs do not count towards the three-pass limit (which still bounds requests
/// that arrive after a completed push or during the completeness check). Then every path of every root's closure must be
/// served by the mirror, else the run fails.
///
/// Environment: STATE, MIRROR_URL (the mirror's Celler API, without the cache), MIRROR_NAME (the name the mirror gets in the
/// client's login), MIRROR_HOSTS (a JSON array of the host names whose targets are mirrored; `[]` = nothing to push), CACHE (the
/// cache on the mirror), ORIGIN, SPOOL (the directory of the publication's request file), CREDENTIALS_DIRECTORY.
fn fleetmirror() -> Res<()> {
    let state_s = env_required(MIRROR, "STATE")?;
    let mirror = env_required(MIRROR, "MIRROR_URL")?;
    let name = env_required(MIRROR, "MIRROR_NAME")?;
    let hosts = env_required(MIRROR, "MIRROR_HOSTS")?;
    let cache = env_required(MIRROR, "CACHE")?;
    let origin = env_required(MIRROR, "ORIGIN")?;
    let spool = env_required(MIRROR, "SPOOL")?;
    let state = PathBuf::from(&state_s);

    if hosts == "[]" {
        println!("{MIRROR}: no host reads the mirror (MIRROR_HOSTS is empty): nothing to push");
        return Ok(());
    }
    wait_api(&state, &mirror, &cache, MIRROR)?;
    login(&state, &name, &mirror)?;
    let request = PathBuf::from(format!("{spool}/request"));
    let request_id = || {
        fs::read(&request)
            .ok()
            .map(|b| sha256_hex(&b))
            .unwrap_or_default()
    };
    let stable = format!("{origin}/channels/stable.json");
    let target = format!("{name}:{cache}");
    // A pass per request seen at its start. Put-offs (status 3 with a changed request) do not count towards the three-pass
    // limit and every pass receives MIRROR_REQUEST: each put-off needs a new publication and what landed stays in the cache,
    // so it cannot run forever, whereas dropping MIRROR_REQUEST on pass 3 would strand newer own paths behind hours of old
    // public uploads. Non-put-off re-passes (after a completed push or during the check) stay bounded to three (the 30-minute
    // run covers the rest).
    let store = format!("{mirror}/{cache}");
    let mut put_off: Vec<String> = Vec::new();
    let mut pass = 0usize;
    let mut full_passes = 0usize;
    let missing = loop {
        pass += 1;
        let seen = request_id();
        // as `mapfile < <(...)` does: a failing read of the set shows as an empty list
        let mut roots = set_targets(&stable, &hosts).unwrap_or_else(|e| {
            eprintln!("{}", e.msg);
            Vec::new()
        });
        if roots.is_empty() {
            eprintln!("{MIRROR}: the stable set names no artifact for {hosts}");
            return Err(Fail(1));
        }
        for r in &roots {
            match run_quiet(tool(&state, "nix-store").args(["-r", r])) {
                0 => {}
                rc => return Err(Fail(rc)),
            }
        }
        // the last publication's request: best effort (a path this store no longer holds and cannot substitute from the local
        // Celler is dropped with a note)
        let request_name = request.to_string_lossy();
        if let Some(bytes) = present(MIRROR, &request_name, fs::read(&request))? {
            roots.extend(request_roots(&state, &bytes));
        }
        // the roots whose public paths were put off stay in this pass: everything is still pushed
        roots.append(&mut put_off);
        roots = sort_unique(roots);
        let pushed = lines_text(&roots);
        let id = sha256_hex(pushed.as_bytes());
        let last_id = state.join("mirror-last-id");
        let last = read_state(&last_id);
        let age = age_of(&last_id);
        if id != last || age > DAY {
            let mut push = mirror_push_command(&state, &target);
            // Every pass lets a newer request's own files go before remaining public paths.
            push.env("MIRROR_REQUEST", &request)
                .env("MIRROR_REQUEST_SHA", &seen)
                .env_remove("MIRROR_PART");
            match push_watching(&mut push, &pushed, &state, &target, &request, &seen) {
                0 => {}
                PUT_OFF if request_id() != seen => {
                    println!("{MIRROR}: a newer mirror request arrived during pass {pass}; its own paths go first");
                    put_off = roots.clone();
                    continue;
                }
                rc => return Err(Fail(rc)),
            }
            write(&last_id, &id)?;
            let first = fs::read_to_string(&request)
                .map(|t| t.split('\n').next().unwrap_or("").to_owned())
                .unwrap_or_else(|_| "no request".to_owned());
            println!(
                "{MIRROR}: pushed {} roots (pass {pass}, {first})",
                roots.len()
            );
        } else {
            println!("{MIRROR}: unchanged and pushed {age}s ago");
        }
        full_passes += 1;
        if full_passes < 3 && request_id() != seen {
            println!("{MIRROR}: a newer mirror request arrived during pass {pass}");
            continue;
        }
        let missing = missing_from(
            &state,
            MIRROR,
            &store,
            &roots,
            ("mirror-want", "mirror-have"),
            None,
            "mirror",
        )?;
        // the check takes minutes over a long line, and nothing else starts this job meanwhile
        if full_passes < 3 && request_id() != seen {
            println!("{MIRROR}: a newer mirror request arrived during the check of pass {pass}");
            continue;
        }
        break missing;
    };
    if missing != 0 {
        return Err(Fail(1));
    }
    println!("{MIRROR}: all mirrored roots complete");
    Ok(())
}
