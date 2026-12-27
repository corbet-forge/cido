//! `mirrorpush` against a fake celler and a fake nix-store: the tiers, the order, the retries, the timeouts and the exit
//! statuses (the cases of the script's own test).

mod common;
use common::{run, stub, Outcome};
use std::fs;
use std::path::Path;
use std::time::Instant;

const STORE: &str = "/nix/store";
fn p(hash: char, name: &str) -> String {
    format!("{STORE}/{}-{name}", hash.to_string().repeat(32))
}

struct Fixture {
    dir: tempfile::TempDir,
    r1: String,
    r2: String,
    s1: String,
    s2: String,
    edge: String,
    bigger: String,
    biggest: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture {
            r1: p('a', "nixos-system-a"),
            r2: p('b', "nixos-system-b"),
            s1: p('c', "etc"),
            s2: p('d', "system-units"),
            edge: p('e', "exactly-64-mib"),
            bigger: p('f', "tools.tar.gz"),
            biggest: p('g', "docker-image-big.tar.gz"),
            dir,
        };
        let rows = [
            (&f.r1, 1000),
            (&f.r2, 2000),
            (&f.s1, 300_000),
            (&f.s2, 400_000),
            (&f.edge, 67_108_864),
            (&f.bigger, 185_000_000),
            (&f.biggest, 520_000_000),
        ];
        let sizes: String = rows.iter().map(|(p, n)| format!("{p} {n}\n")).collect();
        fs::write(f.dir.path().join("sizes"), sizes).unwrap();
        // nix-store -qR ROOTS...: the closure; nix-store -q --size PATHS...: one NAR size per argument, in order
        stub(
            f.dir.path(),
            "nix-store",
            "if [ \"$1\" = -qR ]; then\n  shift\n  [ -z \"${FAKE_QR_FAIL:-}\" ] || { printf '%s\\n' \"$1\"; exit \"$FAKE_QR_FAIL\"; }\n  for r in \"$@\"; do printf '%s\\n' \"$r\"; done\n  grep -v -F -e \"$FAKE_ROOT_1\" -e \"$FAKE_ROOT_2\" \"$FAKE_SIZES\" | cut -d' ' -f1\n  exit 0\nfi\n[ \"$1 $2\" = \"-q --size\" ] || exit 64\nshift 2\n[ -z \"${FAKE_SIZE_FAIL:-}\" ] || exit \"$FAKE_SIZE_FAIL\"\nfor p in \"$@\"; do grep -F \"$p \" \"$FAKE_SIZES\" | cut -d' ' -f2; done\n",
        );
        // nix path-info --sigs P...: a path listed in FAKE_PUBLIC carries the public store's signature
        stub(
            f.dir.path(),
            "nix",
            "[ -z \"${FAKE_SIGS_FAIL:-}\" ] || exit 1\nfor p in \"$@\"; do case $p in /nix/store/*) k=ours-1:x; case \" ${FAKE_PUBLIC:-} \" in *\" $p \"*) k=\"cache.nixos.org-1:x ours-1:x\" ;; esac; printf '%s\\t%s\\n' \"$p\" \"$k\" ;; esac; done\n",
        );
        // celler push [-j N] --no-closure --ignore-upstream-cache-filter [--stdin] CACHE [PATHS...]; behaviour from the environment
        stub(
            f.dir.path(),
            "celler",
            "line=\"celler|$*\"\nif printf '%s\\n' \"$*\" | grep -Fq -e '--stdin'; then\n  paths=$(cat)\n  line=\"$line|stdin:$(printf '%s' \"$paths\" | tr '\\n' ',')\"\nelse\n  paths=$(printf '%s\\n' \"$*\" | tr ' ' '\\n' | grep '^/nix/store/')\nfi\nprintf '%s\\n' \"$line\" >> \"$FAKE_CELLER_LOG\"\n[ \"${FAKE_SMALL_FAIL:-0}\" != 1 ] || { printf '%s\\n' \"$*\" | grep -Fq -e '--stdin' && exit 1; }\nif [ -n \"${FAKE_FAIL_PATH:-}\" ] && printf '%s\\n' \"$paths\" | grep -Fq \"$FAKE_FAIL_PATH\"; then\n  n=$(grep -c \"FAIL-MARK $FAKE_FAIL_PATH\" \"$FAKE_CELLER_LOG.marks\" 2>/dev/null || true)\n  echo \"FAIL-MARK $FAKE_FAIL_PATH\" >> \"$FAKE_CELLER_LOG.marks\"\n  if [ \"${n:-0}\" -lt \"${FAKE_FAIL_TIMES:-99}\" ]; then exit 1; fi\nfi\nif [ -n \"${FAKE_HANG_PATH:-}\" ] && printf '%s\\n' \"$paths\" | grep -Fq \"$FAKE_HANG_PATH\"; then exec sleep 30; fi\nexit 0\n",
        );
        f
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.path().join("celler.log")).unwrap_or_default()
    }

    fn run(&self, extra: &[(&str, &str)], roots: &str) -> Outcome {
        let d: &Path = self.dir.path();
        let _ = fs::remove_file(d.join("celler.log"));
        let _ = fs::remove_file(d.join("celler.log.marks"));
        fs::write(d.join("celler.log"), "").unwrap();
        let mut env = vec![
            (
                "FAKE_CELLER_LOG",
                d.join("celler.log").to_string_lossy().into_owned(),
            ),
            ("FAKE_SIZES", d.join("sizes").to_string_lossy().into_owned()),
            ("FAKE_ROOT_1", self.r1.clone()),
            ("FAKE_ROOT_2", self.r2.clone()),
            ("CELLER", d.join("celler").to_string_lossy().into_owned()),
            ("NIX", d.join("nix").to_string_lossy().into_owned()),
            (
                "NIX_STORE",
                d.join("nix-store").to_string_lossy().into_owned(),
            ),
        ];
        for (k, v) in extra {
            env.push((k, (*v).to_owned()));
        }
        run(&["mirrorpush", "mirror:fleet"], &env, None, roots)
    }

    fn roots(&self) -> String {
        format!("{}\n{}\n", self.r1, self.r2)
    }
}

const FAST: [(&str, &str); 2] = [("MIRROR_SMALL_TIMEOUT", "20"), ("MIRROR_BIG_TIMEOUT", "20")];

fn with<'a>(more: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut v = FAST.to_vec();
    v.extend_from_slice(more);
    v
}

#[test]
fn the_tiers_one_small_batch_then_one_push_per_big_path_smallest_first() {
    let f = Fixture::new();
    let o = f.run(&with(&[("MIRROR_BIG_JOBS", "1")]), &f.roots());
    assert_eq!(o.code, 0, "{}", o.err);
    let log = f.log();
    let lines: Vec<&str> = log.lines().filter(|l| l.starts_with("celler|")).collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[0].starts_with(
        "celler|push -j 4 --no-closure --ignore-upstream-cache-filter --stdin mirror:fleet|stdin:"
    ));
    for path in [&f.r1, &f.r2, &f.s1, &f.s2, &f.edge] {
        assert!(lines[0].contains(path.as_str()), "small tier lacks {path}");
    }
    assert!(!lines[0].contains(&f.bigger) && !lines[0].contains(&f.biggest));
    assert!(lines[1].contains(&format!(
        "celler|push -j 1 --no-closure --ignore-upstream-cache-filter mirror:fleet {}",
        f.bigger
    )));
    assert!(lines[2].contains(&format!(
        "celler|push -j 1 --no-closure --ignore-upstream-cache-filter mirror:fleet {}",
        f.biggest
    )));
    assert!(o
        .out
        .contains("done, every path of the closure is in mirror:fleet"));
    assert!(o.out.contains("celler-mirror-push: 2 roots, closure of 7 paths: 5 small (<= 64 MiB), 2 big, to mirror:fleet"), "{}", o.out);
}

#[test]
fn a_failing_big_path_costs_only_itself() {
    let f = Fixture::new();
    let o = f.run(&with(&[("FAKE_FAIL_PATH", &f.biggest)]), &f.roots());
    assert_eq!(o.code, 1);
    let log = f.log();
    assert_eq!(
        log.matches(f.biggest.as_str()).count(),
        2,
        "tried exactly twice"
    );
    assert_eq!(
        log.matches(f.bigger.as_str()).count(),
        1,
        "the healthy one pushed once"
    );
    assert!(o
        .err
        .contains(&format!("celler-mirror-push:   {}", f.biggest)));
    assert!(o.err.contains("1 of 2 big paths did not land:"));
}

#[test]
fn a_flaky_big_path_that_lands_on_the_retry_ends_zero() {
    let f = Fixture::new();
    let o = f.run(
        &with(&[("FAKE_FAIL_PATH", &f.biggest), ("FAKE_FAIL_TIMES", "1")]),
        &f.roots(),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(f.log().matches(f.biggest.as_str()).count(), 2);
}

#[test]
fn a_dead_small_tier_ends_the_run_and_the_big_tier_is_not_tried() {
    let f = Fixture::new();
    let o = f.run(&with(&[("FAKE_SMALL_FAIL", "1")]), &f.roots());
    assert_eq!(o.code, 1);
    let log = f.log();
    assert_eq!(log.lines().filter(|l| l.starts_with("celler|")).count(), 3);
    assert!(!log.contains(&f.bigger) && !log.contains(&f.biggest));
    assert!(o.err.contains("small tier attempt 3/3 failed (rc=1)"));
    assert!(o
        .err
        .contains("the small tier did not land after 3 attempts; the big tier is not tried"));
}

#[test]
fn a_hanging_push_is_cut_by_its_timeout() {
    let f = Fixture::new();
    let start = Instant::now();
    let o = f.run(
        &[
            ("MIRROR_SMALL_TIMEOUT", "20"),
            ("MIRROR_BIG_TIMEOUT", "1"),
            ("FAKE_HANG_PATH", &f.biggest),
        ],
        &f.roots(),
    );
    assert_eq!(o.code, 1);
    assert!(start.elapsed().as_secs() < 15, "not cut by its 1 s timeout");
    assert!(o.err.contains("(rc=124)"), "{}", o.err);
}

#[test]
fn no_roots_is_status_two() {
    let f = Fixture::new();
    assert_eq!(f.run(&FAST, "").code, 2);
}

#[test]
fn no_target_is_the_status_of_a_shell_expansion_error() {
    let o = run(&["mirrorpush"], &[], None, "x\n");
    assert_eq!(o.code, 127);
    assert!(o
        .err
        .contains("usage: celler-mirror-push SERVER:CACHE < roots"));
}

// Pipeline sweep: the script ran under `set -euo pipefail`, so `nix-store -qR roots | sort -u > closure` ended it with the
// status of nix-store when only the left side failed (sort succeeded on the partial output).
#[test]
fn a_failing_closure_listing_ends_the_run_with_its_status_and_pushes_nothing() {
    let f = Fixture::new();
    let o = f.run(&with(&[("FAKE_QR_FAIL", "3")]), &f.roots());
    assert_eq!(o.code, 3, "{}", o.err);
    assert_eq!(o.out, "", "no header, no summary line");
    assert_eq!(f.log(), "", "nothing is pushed");
}

// The size listing (`xargs ... nix-store -q --size < closure`) ended the old script the same way, with xargs' status 123.
#[test]
fn a_failing_size_listing_ends_the_run_with_the_xargs_status_and_pushes_nothing() {
    let f = Fixture::new();
    let o = f.run(&with(&[("FAKE_SIZE_FAIL", "4")]), &f.roots());
    assert_eq!(o.code, 123, "{}", o.err);
    assert_eq!(o.out, "");
    assert_eq!(f.log(), "");
}

/// The celler calls of a run as the paths each one carried.
fn pushes(f: &Fixture) -> Vec<Vec<String>> {
    f.log()
        .lines()
        .filter(|l| l.starts_with("celler|"))
        .map(|l| {
            l.split(['|', ' ', ',', ':'])
                .filter(|w| w.starts_with(STORE))
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

#[test]
fn our_own_paths_cross_before_the_public_ones_whatever_their_size() {
    let f = Fixture::new();
    let public = format!("{} {}", f.s1, f.bigger);
    let o = f.run(
        &with(&[("MIRROR_BIG_JOBS", "1"), ("FAKE_PUBLIC", &public)]),
        &f.roots(),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    let p = pushes(&f);
    assert_eq!(p.len(), 4, "{p:?}");
    assert_eq!(p[0].len(), 4, "our small paths: {p:?}");
    assert!(!p[0].contains(&f.s1));
    assert_eq!(p[1], std::slice::from_ref(&f.biggest), "our big path");
    assert_eq!(
        p[2],
        std::slice::from_ref(&f.s1),
        "then the public small one"
    );
    assert_eq!(
        p[3],
        std::slice::from_ref(&f.bigger),
        "and the public big one"
    );
    assert!(o.out.contains("every path of our own is in mirror:fleet"));
}

#[test]
fn signatures_that_cannot_be_read_make_every_path_ours() {
    let f = Fixture::new();
    let public = f.bigger.clone();
    let o = f.run(
        &with(&[("FAKE_PUBLIC", &public), ("FAKE_SIGS_FAIL", "1")]),
        &f.roots(),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(pushes(&f).len(), 3);
    assert!(o.err.contains("every path counts as our own"), "{}", o.err);
}

#[test]
fn a_failing_public_part_does_not_hide_that_our_own_is_complete() {
    let f = Fixture::new();
    let public = f.bigger.clone();
    let o = f.run(
        &with(&[("FAKE_PUBLIC", &public), ("FAKE_FAIL_PATH", &public)]),
        &f.roots(),
    );
    assert_eq!(o.code, 1);
    assert!(o.out.contains("every path of our own is in mirror:fleet"));
    assert!(!o.out.contains("done, every path of the closure"));
}

#[test]
fn a_failing_big_path_of_our_own_does_not_stop_the_public_part() {
    let f = Fixture::new();
    let public = f.bigger.clone();
    let o = f.run(
        &with(&[("FAKE_PUBLIC", &public), ("FAKE_FAIL_PATH", &f.biggest)]),
        &f.roots(),
    );
    assert_eq!(o.code, 1);
    assert!(f.log().contains(&f.bigger));
    assert!(!o.out.contains("every path of our own"));
}

#[test]
fn a_changed_request_puts_the_public_paths_off() {
    let f = Fixture::new();
    let request = f.dir.path().join("request");
    fs::write(&request, "newer\n").unwrap();
    let request = request.to_string_lossy().into_owned();
    let public = f.bigger.clone();
    let o = f.run(
        &with(&[
            ("FAKE_PUBLIC", &public),
            ("MIRROR_REQUEST", &request),
            ("MIRROR_REQUEST_SHA", "of-the-old-request"),
        ]),
        &f.roots(),
    );
    assert_eq!(o.code, 3, "{}", o.err);
    assert!(o.out.contains("every path of our own is in mirror:fleet"));
    assert!(!f.log().contains(&f.bigger));
}

#[test]
fn mirror_part_own_pushes_no_public_path() {
    let f = Fixture::new();
    let public = format!("{} {}", f.s1, f.bigger);
    let request = f.dir.path().join("request");
    fs::write(&request, "newer\n").unwrap();
    let request = request.to_string_lossy().into_owned();
    let o = f.run(
        &with(&[
            ("MIRROR_BIG_JOBS", "1"),
            ("FAKE_PUBLIC", &public),
            ("MIRROR_PART", "own"),
            // even with a stale request sha, own-only finishes our own part and never puts off
            ("MIRROR_REQUEST", &request),
            ("MIRROR_REQUEST_SHA", "of-the-old-request"),
        ]),
        &f.roots(),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    let p = pushes(&f);
    assert_eq!(p.len(), 2, "{p:?}");
    assert_eq!(p[0].len(), 4, "our small paths: {p:?}");
    assert!(!p[0].contains(&f.s1));
    assert_eq!(p[1], std::slice::from_ref(&f.biggest), "our big path");
    assert!(!f.log().contains(&f.s1));
    assert!(!f.log().contains(&f.bigger));
    assert!(o.out.contains("every path of our own is in mirror:fleet"));
    assert!(!o.out.contains("done, every path of the closure"));

    // a failing big own path still fails with status 1 in own-only mode
    let o = f.run(
        &with(&[
            ("FAKE_PUBLIC", &public),
            ("MIRROR_PART", "own"),
            ("FAKE_FAIL_PATH", &f.biggest),
        ]),
        &f.roots(),
    );
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(!f.log().contains(&f.s1));
    assert!(!f.log().contains(&f.bigger));
}

#[test]
fn unknown_mirror_part_is_refused() {
    let f = Fixture::new();
    for bad in ["public", "both", "bogus"] {
        let o = f.run(&with(&[("MIRROR_PART", bad)]), &f.roots());
        assert_eq!(o.code, 2, "{bad}: {}", o.err);
        assert!(o.err.contains("MIRROR_PART"), "{bad}: {}", o.err);
        assert!(o.err.contains(bad), "{bad}: {}", o.err);
        assert_eq!(f.log(), "", "{bad} must push nothing");
    }
}
