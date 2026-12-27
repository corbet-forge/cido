//! `mirrorpush`: push the closures of the store paths given on stdin into a Celler cache over a slow, lossy line,
//! incrementally, in two tiers. Replaces the script `celler-mirror-push`.
//!
//!   cellertools mirrorpush SERVER:CACHE < roots
//!
//! Celler deduplicates only on the server, so every path the cache lacks crosses the line whole, and a failed upload keeps
//! nothing of that path (the paths that landed stay, and a later run asks the cache and sends only what it still lacks).
//!
//! Our own files cross first: what exists nowhere else, ahead of what the public store can serve as well. A path counts as
//! public only when the LOCAL store holds a signature of `cache.nixos.org-1` for it (our caches drop that signature, so they
//! are not asked); without one, or when signatures cannot be read, it counts as ours. Everything is pushed either way. Each
//! of the two parts, own and then public, is split by NAR size:
//!   small tier  every path of at most MIRROR_SMALL_MAX_MIB (default 64) in ONE batched push (-j MIRROR_SMALL_JOBS, default 4),
//!               at most MIRROR_SMALL_ATTEMPTS (default 3) attempts of MIRROR_SMALL_TIMEOUT seconds (default 3600) each; a small
//!               tier that fails every attempt ends the run.
//!   big tier    every other path, smallest first, one `celler push` each (MIRROR_BIG_JOBS at once, default 2), each with
//!               MIRROR_BIG_ATTEMPTS (default 2) attempts of MIRROR_BIG_TIMEOUT seconds (default 7200). One big path that fails
//!               costs only itself.
//! MIRROR_PART: when `own`, pushes only our own part (no public path, never puts off); unset pushes both parts; any other
//! value is refused (exit 2).
//! MIRROR_REQUEST (a file) with MIRROR_REQUEST_SHA (the sha256 of what the caller read from it): when the file no longer is
//! that, no further public path is started and the run ends with status 3, so that the newer request's own files go first.
//! Exit status: 0 everything requested is in the cache, 1 something did not land, 2 usage error or no roots on stdin, 3 the
//! public part was put off for a newer request (never when a path of this run failed).
//! Tools: CELLER (default `celler`), NIX_STORE (default `nix-store`) and NIX (default `nix`); the client's configuration (HOME, XDG_CONFIG_HOME)
//! must already know the server.

use std::collections::HashSet;
use std::io::Read;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;

use crate::util::{
    capture, env_nonempty, lines_text, mapfile_lines, parse_duration, run_timeout, sha256_hex,
    sort_unique, Fail, Res, EXPANSION_ERROR,
};

const PROG: &str = "celler-mirror-push";
/// Paths per `nix-store -q --size` or `nix path-info` call (the argument list stays far below the system limit).
const BATCH: usize = 2000;
/// The exit status of a run that put the public paths off for a newer request.
pub(crate) const PUT_OFF: i32 = 3;
/// The key name under which the public store signs.
const PUBLIC_KEY: &str = "cache.nixos.org-1:";

struct Settings {
    celler: String,
    nix_store: String,
    nix: String,
    /// The caller's request file and what it held when the caller read it.
    request: Option<(String, String)>,
    /// True when MIRROR_PART=own: push only our own part, skip public paths.
    own_only: bool,
    small_max_text: String,
    small_max: u64,
    small_jobs: String,
    small_attempts: i64,
    small_timeout: Option<f64>,
    big_jobs: usize,
    big_attempts: i64,
    big_timeout: Option<f64>,
}

fn int(name: &str, default: &str) -> Res<i64> {
    let v = env_nonempty(name).unwrap_or_else(|| default.to_owned());
    v.trim().parse().map_err(|_| {
        eprintln!("{PROG}: {name}: integer expression expected");
        Fail(1)
    })
}

fn secs(name: &str, default: &str) -> Res<Option<f64>> {
    let v = env_nonempty(name).unwrap_or_else(|| default.to_owned());
    match parse_duration(&v) {
        Some(d) => Ok(Some(d)),
        None => {
            eprintln!("{PROG}: {name}: invalid time interval '{v}'");
            Err(Fail(1))
        }
    }
}

fn settings() -> Res<Settings> {
    let own_only = match env_nonempty("MIRROR_PART").as_deref() {
        None => false,
        Some("own") => true,
        Some(other) => {
            eprintln!("{PROG}: MIRROR_PART: unknown value '{other}' (expected 'own' or unset)");
            return Err(Fail(2));
        }
    };
    let small_max_text = env_nonempty("MIRROR_SMALL_MAX_MIB").unwrap_or_else(|| "64".to_owned());
    let mib = int("MIRROR_SMALL_MAX_MIB", "64")?;
    Ok(Settings {
        celler: env_nonempty("CELLER").unwrap_or_else(|| "celler".to_owned()),
        nix_store: env_nonempty("NIX_STORE").unwrap_or_else(|| "nix-store".to_owned()),
        nix: env_nonempty("NIX").unwrap_or_else(|| "nix".to_owned()),
        // an empty sha is a request file that was not there
        request: env_nonempty("MIRROR_REQUEST").zip(std::env::var("MIRROR_REQUEST_SHA").ok()),
        own_only,
        small_max_text,
        small_max: u64::try_from(mib).unwrap_or(0).saturating_mul(1_048_576),
        small_jobs: int("MIRROR_SMALL_JOBS", "4")?.to_string(),
        small_attempts: int("MIRROR_SMALL_ATTEMPTS", "3")?,
        small_timeout: secs("MIRROR_SMALL_TIMEOUT", "3600")?,
        big_jobs: usize::try_from(int("MIRROR_BIG_JOBS", "2")?)
            .unwrap_or(0)
            .max(1),
        big_attempts: int("MIRROR_BIG_ATTEMPTS", "2")?,
        big_timeout: secs("MIRROR_BIG_TIMEOUT", "7200")?,
    })
}

/// Leading decimal digits as awk's `$1 + 0` reads them (anything else is 0).
fn leading_number(text: &str) -> u64 {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(0)
}

pub fn run_mirrorpush(args: &[String]) -> i32 {
    match mirrorpush(args) {
        Ok(()) => 0,
        Err(Fail(c)) => c,
    }
}

fn mirrorpush(args: &[String]) -> Res<()> {
    let target = match args.first().filter(|t| !t.is_empty()) {
        Some(t) => t.clone(),
        None => {
            eprintln!("{PROG}: 1: usage: celler-mirror-push SERVER:CACHE < roots");
            return Err(Fail(EXPANSION_ERROR));
        }
    };
    if args.len() > 1 || target.starts_with('-') {
        eprintln!("{PROG}: usage: celler-mirror-push SERVER:CACHE < roots");
        return Err(Fail(2));
    }
    let s = settings()?;

    let mut input = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut input) {
        eprintln!("{PROG}: cannot read the roots: {error}");
        return Err(Fail(1));
    }
    let roots = mapfile_lines(&input);
    if roots.is_empty() {
        eprintln!("{PROG}: no roots on stdin");
        return Err(Fail(2));
    }

    // the closure of the roots, with the NAR size of every path
    let (rc, out) = capture(Command::new(&s.nix_store).arg("-qR").args(&roots));
    if rc != 0 {
        return Err(Fail(rc));
    }
    let closure = sort_unique(out.lines().map(str::to_owned).collect());
    let mut sizes: Vec<String> = Vec::with_capacity(closure.len());
    for chunk in closure.chunks(BATCH) {
        let (rc, out) = capture(
            Command::new(&s.nix_store)
                .args(["-q", "--size"])
                .args(chunk),
        );
        if rc != 0 {
            // xargs: 123 when an invocation fails with 1-125
            return Err(Fail(if (1..=125).contains(&rc) { 123 } else { rc }));
        }
        sizes.extend(out.lines().map(str::to_owned));
    }
    if sizes.len() != closure.len() {
        eprintln!("{PROG}: {} sizes for {} paths", sizes.len(), closure.len());
        return Err(Fail(1));
    }
    let public = public_paths(&s, &closure);
    let mut own = Part::default();
    let mut others = Part::default();
    for (path, size) in closure.iter().zip(&sizes) {
        let n = leading_number(size);
        let part = if public.contains(path.as_str()) {
            &mut others
        } else {
            &mut own
        };
        if n <= s.small_max {
            part.small.push(path);
        } else {
            part.big.push((n, path));
        }
    }
    own.big.sort(); // sort -n, ties by the whole line
    others.big.sort();
    println!(
        "{PROG}: {} roots, closure of {} paths: {} small (<= {} MiB), {} big, to {target}",
        roots.len(),
        closure.len(),
        own.small.len() + others.small.len(),
        s.small_max_text,
        own.big.len() + others.big.len()
    );
    if s.own_only {
        println!(
            "{PROG}: our own only: {} small and {} big paths ({} small and {} big public skipped)",
            own.small.len(),
            own.big.len(),
            others.small.len(),
            others.big.len()
        );
    } else {
        println!(
            "{PROG}: our own first: {} small and {} big paths; then public (signed by cache.nixos.org): {} small and {} big",
            own.small.len(),
            own.big.len(),
            others.small.len(),
            others.big.len()
        );
    }

    let (own_failed, _) = push_part(&s, &target, &own, &|| false)?;
    if own_failed.is_empty() {
        println!("{PROG}: every path of our own is in {target}");
    } else {
        report(&own_failed, own.big.len());
    }
    // In own-only mode (used beside an in-flight public push for a newer request), stop before public paths and never put off.
    if s.own_only {
        return if own_failed.is_empty() {
            Ok(())
        } else {
            Err(Fail(1))
        };
    }
    let newer = || request_changed(&s);
    let public_count = others.small.len() + others.big.len();
    let (public_failed, put_off) = if public_count > 0 && newer() {
        (Vec::new(), true)
    } else {
        push_part(&s, &target, &others, &newer)?
    };
    if !public_failed.is_empty() {
        report(&public_failed, others.big.len());
    }
    if put_off {
        println!("{PROG}: a newer publication's request arrived: the remaining public paths wait for its own paths");
    }
    if !own_failed.is_empty() || !public_failed.is_empty() {
        return Err(Fail(1));
    }
    if put_off {
        return Err(Fail(PUT_OFF));
    }
    println!("{PROG}: done, every path of the closure is in {target}");
    Ok(())
}

/// The paths of one part: the small ones for one batched push, the big ones (NAR size, path) one push each.
#[derive(Default)]
struct Part<'a> {
    small: Vec<&'a str>,
    big: Vec<(u64, &'a str)>,
}

/// The paths the local store holds a signature of the public store for. When the signatures cannot be read there are none:
/// everything then counts as our own.
fn public_paths(s: &Settings, closure: &[String]) -> HashSet<String> {
    let mut public = HashSet::new();
    for chunk in closure.chunks(BATCH) {
        let (rc, out) = capture(
            Command::new(&s.nix)
                .args([
                    "--extra-experimental-features",
                    "nix-command",
                    "path-info",
                    "--sigs",
                ])
                .args(chunk),
        );
        if rc != 0 {
            eprintln!(
                "{PROG}: the signatures cannot be read (rc={rc}): every path counts as our own"
            );
            return HashSet::new();
        }
        for line in out.lines() {
            let mut words = line.split_whitespace();
            let Some(path) = words.next() else { continue };
            if words.any(|w| w.starts_with(PUBLIC_KEY)) {
                public.insert(path.to_owned());
            }
        }
    }
    public
}

fn request_changed(s: &Settings) -> bool {
    s.request.as_ref().is_some_and(|(file, seen)| {
        let now = std::fs::read(file)
            .ok()
            .map(|b| sha256_hex(&b))
            .unwrap_or_default();
        now != *seen
    })
}

fn report(failed: &[String], big: usize) {
    eprintln!("{PROG}: {} of {big} big paths did not land:", failed.len());
    for p in failed {
        eprintln!("{PROG}:   {p}");
    }
}

/// Push one part: (the big paths that did not land, whether `stop` kept big paths from being started). A small tier that
/// fails every attempt ends the run.
fn push_part(
    s: &Settings,
    target: &str,
    part: &Part<'_>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Res<(Vec<String>, bool)> {
    // small tier
    if !part.small.is_empty() {
        let stdin: Vec<u8> = lines_text(
            &part
                .small
                .iter()
                .map(|p| (*p).to_owned())
                .collect::<Vec<_>>(),
        )
        .into_bytes();
        let mut done = false;
        let mut attempt = 1;
        while attempt <= s.small_attempts {
            let rc = run_timeout(
                Command::new(&s.celler).args([
                    "push",
                    "-j",
                    &s.small_jobs,
                    "--no-closure",
                    "--ignore-upstream-cache-filter",
                    "--stdin",
                    target,
                ]),
                s.small_timeout,
                Some(stdin.clone()),
            );
            if rc == 0 {
                done = true;
                break;
            }
            eprintln!(
                "{PROG}: small tier attempt {attempt}/{} failed (rc={rc})",
                s.small_attempts
            );
            attempt += 1;
        }
        if !done {
            eprintln!(
                "{PROG}: the small tier did not land after {} attempts; the big tier is not tried",
                s.small_attempts
            );
            return Err(Fail(1));
        }
    }

    // big tier: smallest first, at most big_jobs at once
    let queue = Mutex::new(
        part.big
            .iter()
            .map(|(_, p)| *p)
            .collect::<Vec<_>>()
            .into_iter(),
    );
    let failed: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let stopped = AtomicBool::new(false);
    thread::scope(|scope| {
        for _ in 0..s.big_jobs {
            scope.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.next());
                let Some(path) = next else { break };
                if stop() {
                    stopped.store(true, Ordering::Relaxed);
                    break;
                }
                if !push_big(s, target, path) {
                    if let Ok(mut f) = failed.lock() {
                        f.push(path.to_owned());
                    }
                }
            });
        }
    });
    Ok((
        failed.into_inner().unwrap_or_default(),
        stopped.load(Ordering::Relaxed),
    ))
}

fn push_big(s: &Settings, target: &str, path: &str) -> bool {
    let mut n = 1;
    while n <= s.big_attempts {
        let rc = run_timeout(
            Command::new(&s.celler).args([
                "push",
                "-j",
                "1",
                "--no-closure",
                "--ignore-upstream-cache-filter",
                target,
                path,
            ]),
            s.big_timeout,
            None,
        );
        if rc == 0 {
            return true;
        }
        eprintln!(
            "{PROG}: big path {path} attempt {n}/{} failed (rc={rc})",
            s.big_attempts
        );
        n += 1;
    }
    false
}
