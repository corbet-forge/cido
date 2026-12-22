//! `mirrorpush`: push the closures of the store paths given on stdin into a Celler cache over a slow, lossy line,
//! incrementally, in two tiers. Replaces the script `celler-mirror-push`.
//!
//!   cellertools mirrorpush SERVER:CACHE < roots
//!
//! Celler deduplicates only on the server, so every path the cache lacks crosses the line whole, and a failed upload keeps
//! nothing. The closure is split by NAR size:
//!   small tier  every path of at most MIRROR_SMALL_MAX_MIB (default 64) in ONE batched push (-j MIRROR_SMALL_JOBS, default 4),
//!               at most MIRROR_SMALL_ATTEMPTS (default 3) attempts of MIRROR_SMALL_TIMEOUT seconds (default 3600) each; a small
//!               tier that fails every attempt ends the run.
//!   big tier    every other path, smallest first, one `celler push` each (MIRROR_BIG_JOBS at once, default 2), each with
//!               MIRROR_BIG_ATTEMPTS (default 2) attempts of MIRROR_BIG_TIMEOUT seconds (default 7200). One big path that fails
//!               costs only itself.
//! Exit status: 0 everything the roots need is in the cache, 1 something did not land, 2 no roots on stdin.
//! Tools: CELLER (default `celler`) and NIX_STORE (default `nix-store`); the client's configuration (HOME, XDG_CONFIG_HOME)
//! must already know the server.

use std::io::Read;
use std::process::Command;
use std::sync::Mutex;
use std::thread;

use crate::util::{
    capture, env_nonempty, lines_text, mapfile_lines, parse_duration, run_timeout, sort_unique,
    Fail, Res, EXPANSION_ERROR,
};

const PROG: &str = "celler-mirror-push";
/// Paths per `nix-store -q --size` call (the argument list stays far below the system limit).
const SIZE_BATCH: usize = 2000;

struct Settings {
    celler: String,
    nix_store: String,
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
    let small_max_text = env_nonempty("MIRROR_SMALL_MAX_MIB").unwrap_or_else(|| "64".to_owned());
    let mib = int("MIRROR_SMALL_MAX_MIB", "64")?;
    Ok(Settings {
        celler: env_nonempty("CELLER").unwrap_or_else(|| "celler".to_owned()),
        nix_store: env_nonempty("NIX_STORE").unwrap_or_else(|| "nix-store".to_owned()),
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
    for chunk in closure.chunks(SIZE_BATCH) {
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
    let mut small: Vec<&str> = Vec::new();
    let mut big: Vec<(u64, &str)> = Vec::new();
    for (path, size) in closure.iter().zip(&sizes) {
        let n = leading_number(size);
        if n <= s.small_max {
            small.push(path);
        } else {
            big.push((n, path));
        }
    }
    big.sort(); // sort -n, ties by the whole line
    println!(
        "{PROG}: {} roots, closure of {} paths: {} small (<= {} MiB), {} big, to {target}",
        roots.len(),
        closure.len(),
        small.len(),
        s.small_max_text,
        big.len()
    );

    // small tier
    if !small.is_empty() {
        let stdin: Vec<u8> =
            lines_text(&small.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>()).into_bytes();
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
                    &target,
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
    let queue = Mutex::new(big.iter().map(|(_, p)| *p).collect::<Vec<_>>().into_iter());
    let failed: Mutex<Vec<String>> = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..s.big_jobs {
            scope.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.next());
                let Some(path) = next else { break };
                if !push_big(&s, &target, path) {
                    if let Ok(mut f) = failed.lock() {
                        f.push(path.to_owned());
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap_or_default();
    if !failed.is_empty() {
        eprintln!(
            "{PROG}: {} of {} big paths did not land:",
            failed.len(),
            big.len()
        );
        for p in &failed {
            eprintln!("{PROG}:   {p}");
        }
        return Err(Fail(1));
    }
    println!("{PROG}: done, every path of the closure is in {target}");
    Ok(())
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
