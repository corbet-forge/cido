//! `queue`, replacing `queue_publication` (fleet-build.sh:300-347),
//! `fleet_add_rooted_targets` (fleet-build-phases.sh:53-70) and
//! `nixdeploy_read_expected_base` (nixdeploy-publication.sh:179-200), in
//! that order. The descriptor body, canonical id, selectors and partial
//! rule are slice 1's (`descriptor.rs`); the lease check is slice 4's
//! [`lease::assert_owned`].
//!
//!   cellertools queue --targets FILE --out-link PATH --queue-dir DIR
//!     --stable-url URL --lock-owner VALUE --selected N [--built-at TIME]
//!
//! `--built-at` exists for the recordings and tests only; without it the
//! value is the UTC clock at that point (`%Y-%m-%dT%H:%M:%SZ`), taken right
//! before the base is read, as the old code does. `--stable-url` has no
//! default. `--selected N` is the old `$PLANE_SELECTED`, printed in the
//! last token only. Bad arguments exit 2 with one usage line; every other
//! failure exits 1 with the old stderr lines (the bad-200 jq texts are one
//! line of our own, see `read_expected_base`).
//!
//! The request id is computed in memory, the GC root is added under that
//! id, and only then is the temp descriptor written and renamed. The temp
//! is removed on every failure path, and a root added before a failed
//! write is removed again, but only if this run created it: the root name
//! comes from the body alone, so an identical earlier run may own the same
//! root for a request that is still queued, and that root is never removed.
//! Without `unsafe` and without a new crate no signal handler can be
//! installed, so SIGHUP/SIGINT/SIGTERM cannot be trapped the way the old
//! `trap ... EXIT HUP INT TERM` did. A kill between the root and the temp
//! write strands a root with no request file; a kill between the temp write
//! and the rename strands the root and a 0444 `.request.<pid>.tmp` (see the
//! report).

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;

use crate::publish::descriptor::{
    descriptor_text, is_partial, is_sha256_id, read_targets, target_hosts, target_planes,
    write_request_file,
};
use crate::publish::json::parse;
use crate::publish::lease;
use crate::util::os_message;

pub const QUEUE_USAGE: &str = "usage: cellertools queue --targets FILE --out-link PATH --queue-dir DIR --stable-url URL --lock-owner VALUE --selected N [--built-at TIME]";

const NIX_EXPR: &str =
    "builtins.path { path = builtins.getEnv \"NIXDEPLOY_TARGETS_FILE\"; name = \"nixdeploy-targets.json\"; recursive = false; }";

const BAD_200_LINE: &str = "nixdeploy: stable channel payload is invalid";

// ---- arguments ------------------------------------------------------------

struct QueueArgs {
    targets: String,
    out_link: String,
    queue_dir: String,
    stable_url: String,
    lock_owner: String,
    selected: String,
    built_at: Option<String>,
}

fn parse_queue_args(args: &[String]) -> Result<QueueArgs, i32> {
    let (
        mut targets,
        mut out_link,
        mut queue_dir,
        mut stable_url,
        mut lock_owner,
        mut selected,
        mut built_at,
    ) = (None, None, None, None, None, None, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            println!("{QUEUE_USAGE}");
            return Err(0);
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let slot = match flag.as_str() {
            "--targets" | "--out-link" | "--queue-dir" | "--stable-url" | "--lock-owner"
            | "--selected" | "--built-at" => flag.as_str(),
            _ => {
                eprintln!("{QUEUE_USAGE}");
                return Err(2);
            }
        };
        let Some(value) = inline.or_else(|| it.next().cloned()) else {
            eprintln!("{QUEUE_USAGE}");
            return Err(2);
        };
        match slot {
            "--targets" => targets = Some(value),
            "--out-link" => out_link = Some(value),
            "--queue-dir" => queue_dir = Some(value),
            "--stable-url" => stable_url = Some(value),
            "--lock-owner" => lock_owner = Some(value),
            "--selected" => selected = Some(value),
            _ => built_at = Some(value),
        }
    }
    let (targets, out_link, queue_dir, stable_url, lock_owner, selected) = match (
        targets, out_link, queue_dir, stable_url, lock_owner, selected,
    ) {
        (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) => (a, b, c, d, e, f),
        _ => {
            eprintln!("{QUEUE_USAGE}");
            return Err(2);
        }
    };
    if selected.is_empty() || !selected.bytes().all(|b| b.is_ascii_digit()) {
        eprintln!("{QUEUE_USAGE}");
        return Err(2);
    }
    Ok(QueueArgs {
        targets,
        out_link,
        queue_dir,
        stable_url,
        lock_owner,
        selected,
        built_at,
    })
}

// ---- built-at clock (no new crate) -----------------------------------------

/// Days since 1970-01-01 to a civil (year, month, day); Howard Hinnant's
/// algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn now_utc() -> Option<String> {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(format_utc(dur.as_secs() as i64))
}

// ---- rooted targets (fleet_add_rooted_targets) -----------------------------

fn lexists(p: &Path) -> bool {
    // `[ -e p ] || [ -L p ]`: `symlink_metadata` succeeds for a dangling link.
    fs::symlink_metadata(p).is_ok()
}

/// GNU `readlink -f` of the out-link: resolve the final symlink and every
/// parent component; all but the last must exist. `None` on a loop, a
/// missing component, or any metadata failure. Hand-rolled because
/// `canonicalize` requires the final component to exist and a purely
/// lexical resolution would wrongly accept a missing parent.
fn readlink_f(path: &Path) -> Option<PathBuf> {
    let mut cur: PathBuf = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().ok()?
    };
    // Owned components: a symlink expansion's components must outlive the
    // `raw` buffer they borrow from, so each expansion is owned.
    enum Owned {
        Root,
        Cur,
        Parent,
        Normal(std::ffi::OsString),
    }
    fn owned_of(p: &Path) -> VecDeque<Owned> {
        p.components()
            .map(|c| match c {
                Component::RootDir => Owned::Root,
                Component::CurDir => Owned::Cur,
                Component::ParentDir => Owned::Parent,
                Component::Normal(n) => Owned::Normal(n.to_owned()),
                Component::Prefix(_) => Owned::Parent,
            })
            .collect()
    }
    let mut todo: VecDeque<Owned> = owned_of(path);
    let mut expansions = 0u32;
    while let Some(comp) = todo.pop_front() {
        match comp {
            Owned::Root => cur = PathBuf::from("/"),
            Owned::Cur => {}
            Owned::Parent => {
                cur.pop();
            }
            Owned::Normal(name) => {
                let candidate = cur.join(&name);
                let md = fs::symlink_metadata(&candidate).ok()?;
                if md.file_type().is_symlink() {
                    // A loop yields metadata errors / hits the expansion cap.
                    let raw = fs::read_link(&candidate).ok()?;
                    expansions += 1;
                    if expansions > 40 {
                        return None;
                    }
                    if raw.is_absolute() {
                        cur = PathBuf::from("/");
                    }
                    let mut expanded = owned_of(&raw);
                    expanded.extend(todo);
                    todo = expanded;
                } else {
                    cur = candidate;
                }
            }
        }
    }
    Some(cur)
}

fn is_regular_file(p: &Path) -> bool {
    // `[ -f p ]` follows symlinks.
    fs::metadata(p).map(|m| m.is_file()).unwrap_or(false)
}

fn rooted_targets(targets_file: &str, out_link: &str) -> Option<String> {
    let link_path = Path::new(out_link);
    if !is_regular_file(Path::new(targets_file)) {
        eprintln!("nixdeploy-build: {targets_file}: not a file");
        return None;
    }
    if lexists(link_path) {
        return None;
    }
    let mut cmd = Command::new("nix");
    cmd.arg("build")
        .arg("--impure")
        .arg("--expr")
        .arg(NIX_EXPR)
        .arg("--out-link")
        .arg(out_link)
        .env("NIXDEPLOY_TARGETS_FILE", targets_file)
        .stdin(Stdio::null());
    let status = cmd.status().ok()?;
    if !status.success() {
        return None;
    }
    if !fs::symlink_metadata(link_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return None;
    }
    readlink_f(link_path).and_then(|p| p.to_str().map(str::to_owned))
}

// ---- queue directories (`install -m0770 -d`) -------------------------------

/// `install -m0770 -d PATH` for one path: missing parents are created with
/// mode 0755 (the recorded 0777-umask result, umask-independent), the leaf
/// is created or chmodded to exactly 0770 (an existing directory keeps
/// nothing of its old mode — recorded: 0755 becomes 0770; "never tighten"
/// in the old comment means the fixed 0770 above newer umasks, never a
/// chmod the group could not undo by removing entries). Parents that
/// already exist keep their mode. A leaf (or parent) that is a regular
/// file fails. Symlinks are followed, as `install` follows them.
///
/// A failed create or chmod is an error, as `install` exits 1 when it
/// cannot change the mode (also when the mode is already right but the
/// directory is someone else's). The error names the path and the io
/// error; the caller prints it as one line. That line is not byte-equal to
/// install's own message (declared, like the bad-200 line).
fn ensure_dir_0770(path: &Path) -> Result<(), String> {
    let fail = |at: &Path, e: &std::io::Error| format!("{}: {}", at.display(), os_message(e));
    // Collect the missing suffix (leaf first).
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut p = path.to_path_buf();
    loop {
        if fs::symlink_metadata(&p).is_ok() || fs::metadata(&p).is_ok() {
            break;
        }
        missing.push(p.clone());
        match p.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => p = parent.to_path_buf(),
            _ => break,
        }
    }
    for dir in missing.iter().rev() {
        if let Err(e) = fs::create_dir(dir) {
            // Created concurrently, or blocked: only an existing directory
            // (through a symlink too) may proceed.
            if !fs::metadata(dir).map(|m| m.is_dir()).unwrap_or(false) {
                return Err(fail(dir, &e));
            }
            continue;
        }
        let mode = if dir == path { 0o770 } else { 0o755 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).map_err(|e| fail(dir, &e))?;
    }
    let md = fs::metadata(path).map_err(|e| fail(path, &e))?;
    if !md.is_dir() {
        return Err(format!("{}: Not a directory", path.display()));
    }
    if !missing.iter().any(|d| d == path) {
        // Pre-existing (or a parent of a created child, created 0755 as a
        // parent and now the leaf): set exactly 0770.
        fs::set_permissions(path, fs::Permissions::from_mode(0o770)).map_err(|e| fail(path, &e))?;
    }
    Ok(())
}

// ---- expected base (nixdeploy_read_expected_base) --------------------------

enum BaseOutcome {
    Base(String),
    /// Silent exit 1: curl itself failed.
    Fail,
    /// A line was printed; exit 1.
    FailMessage,
}

fn base64_decode_repair(text: &str) -> Option<Vec<u8>> {
    // jq's `@base64d` accepts a missing or surplus padding; the crate's
    // setfile reader repairs the padding the same way. Whitespace is not
    // accepted (jq rejects it too).
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    engine.decode(text.trim_end_matches('=')).ok()
}

/// The `.payload` field, base64-decoded, parsed as JSON, its
/// `.deploymentSetId` when it matches `^sha256:[0-9a-f]{64}$`.
fn extract_base(temp: &Path) -> Option<String> {
    let text = fs::read_to_string(temp).ok()?;
    let doc = parse(&text).ok()?;
    let payload = doc.get("payload")?.as_str()?;
    let bytes = base64_decode_repair(payload)?;
    let inner_text = String::from_utf8(bytes).ok()?;
    let inner = parse(&inner_text).ok()?;
    let id = inner.get("deploymentSetId")?.as_str()?;
    is_sha256_id(id).then(|| id.to_owned())
}

/// A new file of our own for the answer of the stable channel. The name can be guessed and the directory is shared, so a
/// name which exists already (another user's file or link) is never written through or read from.
fn reserve_temp(dir: &str, pid: u32) -> Option<PathBuf> {
    let dir = dir.trim_end_matches('/');
    (0..100u32).find_map(|n| {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("{n:02}")
        };
        let path = PathBuf::from(format!("{dir}/nixdeploy-stable.{pid}{suffix}.json"));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .ok()
            .map(|_| path)
    })
}

fn read_expected_base(url: &str) -> BaseOutcome {
    let tmpdir = std::env::var("TMPDIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/tmp".to_owned());
    let Some(temp) = reserve_temp(&tmpdir, std::process::id()) else {
        eprintln!("nixdeploy: cannot create a temporary file in {tmpdir}");
        return BaseOutcome::FailMessage;
    };
    let temp_str = temp.to_string_lossy().into_owned();
    let mut cmd = Command::new("curl");
    cmd.arg("-sS")
        .arg("-o")
        .arg(&temp_str)
        .arg("-w")
        .arg("%{http_code}")
        .arg(url)
        .stdin(Stdio::null())
        // curl's own diagnostics reach our stderr, as in the shell.
        .stderr(Stdio::inherit());
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => {
            let _ = fs::remove_file(&temp);
            return BaseOutcome::Fail;
        }
    };
    // The temp file is removed on every path out of here (the old trap).
    let result = if !out.status.success() {
        BaseOutcome::Fail
    } else {
        let code = String::from_utf8_lossy(&out.stdout).into_owned();
        match code.trim_end_matches('\n') {
            "404" => BaseOutcome::Base("none".to_owned()),
            "200" => match extract_base(&temp) {
                Some(id) => BaseOutcome::Base(id),
                None => {
                    eprintln!("{BAD_200_LINE}");
                    BaseOutcome::FailMessage
                }
            },
            other => {
                eprintln!("nixdeploy: stable channel returned HTTP {other} from {url}");
                BaseOutcome::FailMessage
            }
        }
    };
    let _ = fs::remove_file(&temp);
    result
}

// ---- partial selectors (slice 1's helpers) ---------------------------------

fn targets_selectors(path: &str) -> Option<(String, String)> {
    let root = read_targets(path).ok()?;
    let join = |v: Vec<String>| v.iter().map(|s| format!("{s}\n")).collect::<String>();
    Some((join(target_hosts(&root)), join(target_planes(&root))))
}

pub fn run_queue(args: &[String]) -> i32 {
    let a = match parse_queue_args(args) {
        Ok(a) => a,
        Err(code) => return code,
    };
    // 1. Lease.
    if lease::assert_owned(Path::new(&lease::lock_dir()), Some(&a.lock_owner)) != 0 {
        return 1;
    }
    // 2. Rooted targets.
    let Some(targets_store) = rooted_targets(&a.targets, &a.out_link) else {
        return 1;
    };
    // 3. Queue directories.
    let queue = PathBuf::from(&a.queue_dir);
    let gcroots = queue.join("gcroots");
    for dir in [&queue, &gcroots] {
        if let Err(message) = ensure_dir_0770(dir) {
            eprintln!("nixdeploy-build: {message}");
            return 1;
        }
    }
    // 4. Partial selectors.
    let (descriptor_hosts, descriptor_planes) = if is_partial() {
        match targets_selectors(&a.targets) {
            Some(pair) => pair,
            None => return 1,
        }
    } else {
        (String::new(), String::new())
    };
    // 5. built-at, right before the base is read.
    let built_at = match &a.built_at {
        Some(v) => v.clone(),
        None => match now_utc() {
            Some(v) => v,
            None => return 1,
        },
    };
    // 6. Expected base.
    let base = match read_expected_base(&a.stable_url) {
        BaseOutcome::Base(b) => b,
        BaseOutcome::Fail | BaseOutcome::FailMessage => return 1,
    };
    println!("NIXDEPLOY_BASE_CAPTURED base={base}");
    // 7. Descriptor text and its id, in memory (nothing on disk yet). The
    // temp name never matches `request-*.json`.
    let tmp = queue.join(format!(".request.{}.tmp", std::process::id()));
    let tmp_s = tmp.to_string_lossy().into_owned();
    let Some((request_id, text)) = descriptor_text(
        &tmp_s,
        &targets_store,
        &base,
        &built_at,
        &descriptor_hosts,
        &descriptor_planes,
    ) else {
        return 1;
    };
    // 8. GC root, named by the id, before the temp descriptor exists: a kill
    // in this span strands no temp file.
    let root = gcroots.join(format!("{request_id}-targets"));
    // The name is the same for an identical earlier run, whose request may
    // still be queued; `--add-root` is idempotent on it. Remember whether it
    // was ours to create.
    let root_existed = lexists(&root);
    let mut store_cmd = Command::new("nix-store");
    store_cmd
        .arg("--add-root")
        .arg(root.to_string_lossy().as_ref())
        .arg("-r")
        .arg(&targets_store)
        .stdout(Stdio::null())
        .stdin(Stdio::null());
    let store_ok = store_cmd.status().map(|s| s.success()).unwrap_or(false);
    if !store_ok {
        return 1;
    }
    // 9. Temp descriptor (mode 0444), then the collision check and rename.
    if !write_request_file(&tmp_s, &text) {
        let _ = fs::remove_file(&tmp);
        if !root_existed {
            let _ = fs::remove_file(&root);
        }
        return 1;
    }
    let dest = queue.join(format!("{request_id}.json"));
    if lexists(&dest) {
        let same = fs::read(&tmp)
            .ok()
            .zip(fs::read(&dest).ok())
            .map(|(x, y)| x == y)
            .unwrap_or(false);
        if same {
            let _ = fs::remove_file(&tmp);
        } else {
            eprintln!(
                "nixdeploy-build: request ID collision at {}",
                dest.display()
            );
            let _ = fs::remove_file(&tmp);
            return 1;
        }
    } else if let Err(e) = fs::rename(&tmp, &dest) {
        // Not byte-equal to mv's own message (declared, like the bad-200 line).
        eprintln!(
            "nixdeploy-build: {} -> {}: {}",
            tmp.display(),
            dest.display(),
            os_message(&e)
        );
        let _ = fs::remove_file(&tmp);
        return 1;
    }
    // 10. Done. `--selected` is printed in the last token only.
    println!(
        "NIXDEPLOY_PUBLICATION_QUEUED request={request_id} base={base} targets={}",
        a.selected
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planted_link_is_not_the_temporary_file() {
        let dir = std::env::temp_dir().join(format!("reserve-temp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        fs::write(&victim, "kept").unwrap();
        let planted = dir.join("nixdeploy-stable.7.json");
        let _ = fs::remove_file(&planted);
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        let got = reserve_temp(dir.to_str().unwrap(), 7).unwrap();
        assert_ne!(got, planted);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_format_known_instants() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(997_603_200), "2001-08-12T08:00:00Z");
        assert_eq!(format_utc(1_735_689_599), "2024-12-31T23:59:59Z");
        assert_eq!(format_utc(4_102_444_800), "2100-01-01T00:00:00Z");
    }

    #[test]
    fn a_directory_under_a_regular_file_is_an_error_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "x").unwrap();
        let leaf = blocker.join("queue");
        let err = ensure_dir_0770(&leaf).unwrap_err();
        assert!(err.contains("blocker"), "{err}");
        let err = ensure_dir_0770(&blocker).unwrap_err();
        assert!(err.ends_with("Not a directory"), "{err}");
    }

    #[test]
    fn temp_name_never_matches_request_glob() {
        let name = format!(".request.{}.tmp", 4242u32);
        assert!(!name.starts_with("request-"));
        assert!(name.starts_with('.'));
    }
}
