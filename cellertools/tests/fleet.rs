//! `fleetsync` and `fleetmirror` against stub `celler`, the mirror pusher, `nix-store`, `nix` and `curl` (the cases of the
//! contract test of the shell jobs). The fixtures are a publisher origin with a signed stable set, a promotion journal and older
//! releases, pin files and a publication request, all synthetic.

mod common;
use base64::Engine;
use common::{run, stub, Outcome};
use serde_json::{json, Value};
use sha2::Digest;
use std::fs;
use std::path::{Path, PathBuf};

const LOCAL: &str = "local";
const REMOTE: &str = "remote";

struct Case {
    root: tempfile::TempDir,
    n: usize,
}

struct Ran {
    o: Outcome,
    calls: String,
}

fn set_file(path: &Path, id: &str, hosts: Value) {
    let payload = json!({"deploymentSetId": id, "deploymentSet": {"hosts": hosts}}).to_string();
    let doc = json!({"payload": base64::engine::general_purpose::STANDARD.encode(payload)});
    fs::write(path, doc.to_string()).unwrap();
}

impl Case {
    fn new() -> Case {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        stub(&bin, "curl", "printf 'curl %s\\n' \"$*\" >> \"$CALLS\"\n");
        stub(
            &bin,
            "celler",
            "printf 'celler %s\\n' \"$*\" >> \"$CALLS\"\n",
        );
        stub(&bin, "celler-mirror-push", "printf 'celler-mirror-push %s\\n' \"$*\" >> \"$CALLS\"\ncat > \"$FIX/mirror-push.stdin\"\n[ ! -e \"$FIX/push-fail\" ] || exit \"$(cat \"$FIX/push-fail\")\"\n");
        // nix-store -r P: fails for a path listed in $FIX/unrealizable; nix-store -qR P: P and the lines of $FIX/closure/<name of P>;
        // nix-store --store URL ... --check-validity --print-invalid P...: the paths the cache does not serve ($FIX/have).
        // As Nix does, it answers a path it saw before from its memory ($FIX/memory) unless told not to remember hits
        stub(
            &bin,
            "nix-store",
            "case $1 in\n  -r) printf 'realize %s\\n' \"$2\" >> \"$CALLS\"; ! grep -qxF -- \"$2\" \"$FIX/unrealizable\" ;;\n  -qR) if [ -e \"$FIX/qr-fail\" ]; then printf '%s\\n' \"$2\"; exit \"$(cat \"$FIX/qr-fail\")\"; fi; printf '%s\\n' \"$2\"; c=$FIX/closure/${2##*/}; [ ! -r \"$c\" ] || cat \"$c\" ;;\n  --store) printf 'nix-store %s\\n' \"$*\" >> \"$CALLS\"; [ ! -e \"$FIX/validity-fail\" ] || exit 1; case \"$*\" in *\"narinfo-cache-positive-ttl 0\"*) ;; *) touch \"$FIX/memory\"; serve=memory ;; esac; shift 10; for p in \"$@\"; do if grep -qxF -- \"$p\" \"$FIX/have\"; then echo \"$p\" >> \"$FIX/memory\"; elif [ -z \"${serve:-}\" ] || ! grep -qxF -- \"$p\" \"$FIX/memory\"; then printf '%s\\n' \"$p\"; fi; done ;;\n  *) echo \"stub nix-store: unexpected: $*\" >&2; exit 2 ;;\nesac\n",
        );
        // nix path-info --sigs P...: the local signatures ($FIX/sigs, lines of `path<TAB>signature`)
        stub(&bin, "nix", "[ ! -r \"$FIX/sigs\" ] || cat \"$FIX/sigs\"\n");
        let mut c = Case { root, n: 0 };
        c.fixture();
        c
    }

    fn fix(&self) -> PathBuf {
        self.root.path().join("fix")
    }

    fn fixture(&mut self) {
        let fix = self.fix();
        let _ = fs::remove_dir_all(&fix);
        for d in [
            "closure",
            "origin/channels",
            "origin/promotions",
            "origin/releases",
            "pins",
            "spool",
            "state",
            "cred",
        ] {
            fs::create_dir_all(fix.join(d)).unwrap();
        }
        fs::write(fix.join("cred/push-token"), "token\n").unwrap();
        fs::write(fix.join("unrealizable"), "").unwrap();
        set_file(
            &fix.join("origin/channels/stable.json"),
            "sha256:aaa",
            json!({"h1": {"target": "/nix/store/1-h1"}, "h2": {"boot": {"target": "/nix/store/2-h2"}, "note": {"target": "not-a-store-path"}}}),
        );
        for f in [
            "00000000000000000003-aaa.json",
            "00000000000000000002-bbb.json",
            "00000000000000000001-ccc.json",
        ] {
            fs::write(fix.join("origin/promotions").join(f), "").unwrap();
        }
        set_file(
            &fix.join("origin/releases/bbb.json"),
            "sha256:bbb",
            json!({"h1": {"target": "/nix/store/3-old"}, "h2": {"target": "/nix/store/2-h2"}}),
        );
        fs::write(fix.join("pins/a"), "/nix/store/4-pin\n").unwrap();
        fs::write(fix.join("pins/b"), "garbage\n").unwrap();
        fs::write(fix.join("closure/1-h1"), "/nix/store/5-dep\n").unwrap();
        fs::write(
            fix.join("have"),
            ["1-h1", "2-h2", "3-old", "4-pin", "5-dep", "9-req"]
                .iter()
                .map(|n| format!("/nix/store/{n}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    fn run(&mut self, command: &str, extra: &[(&str, &str)]) -> Ran {
        self.n += 1;
        let fix = self.fix();
        let calls = self.root.path().join(format!("calls{}", self.n));
        fs::write(&calls, "").unwrap();
        let s = |p: &str| fix.join(p).to_string_lossy().into_owned();
        let mut env: Vec<(&str, String)> = vec![
            ("FIX", fix.to_string_lossy().into_owned()),
            ("CALLS", calls.to_string_lossy().into_owned()),
            ("CREDENTIALS_DIRECTORY", s("cred")),
            ("STATE", s("state")),
            ("CACHE", "fleet".into()),
            ("CELLER_URL", "http://127.0.0.1:8080".into()),
            ("CELLER_NAME", LOCAL.into()),
            ("ORIGIN", s("origin")),
            ("PINS", s("pins")),
            ("RETAIN_SETS", "2".into()),
            ("MIRROR_URL", "https://mirror.example".into()),
            ("MIRROR_NAME", REMOTE.into()),
            ("MIRROR_HOSTS", "[\"h1\"]".into()),
            ("SPOOL", s("spool")),
            ("CELLERTOOLS_MIRROR_PUSH", "celler-mirror-push".into()),
        ];
        for (k, v) in extra {
            env.retain(|(name, _)| name != k);
            env.push((k, (*v).to_owned()));
        }
        let o = run(&[command], &env, Some(&self.root.path().join("bin")), "");
        Ran {
            o,
            calls: fs::read_to_string(&calls).unwrap(),
        }
    }

    fn state(&self, name: &str) -> String {
        fs::read_to_string(self.fix().join("state").join(name)).unwrap_or_default()
    }
}

fn has(hay: &str, needle: &str) {
    assert!(hay.contains(needle), "expected: {needle}\n--- in:\n{hay}");
}
fn hasnt(hay: &str, needle: &str) {
    assert!(
        !hay.contains(needle),
        "unexpected: {needle}\n--- in:\n{hay}"
    );
}

// ── sync ──

#[test]
fn sync_first_pass_pushes_stable_the_pin_and_the_set_before_it() {
    let mut c = Case::new();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    has(
        &r.calls,
        "curl -fsS --max-time 5 -o /dev/null http://127.0.0.1:8080/fleet/nix-cache-info",
    );
    has(
        &r.calls,
        &format!("celler login {LOCAL} http://127.0.0.1:8080 token"),
    );
    has(&r.calls, &format!("celler push -j 3 --ignore-upstream-cache-filter {LOCAL}:fleet /nix/store/1-h1 /nix/store/2-h2 /nix/store/4-pin /nix/store/3-old"));
    has(
        &r.o.out,
        "celler-fleet-sync: pushed 4 roots (stable sha256:aaa, 1 from older sets)",
    );
    has(&r.o.out, "celler-fleet-sync: all roots complete");
    has(
        &r.o.err,
        &format!(
            "celler-fleet-sync: pin {}/pins/b is not a store path",
            c.fix().display()
        ),
    );
    hasnt(&r.calls, "ccc");
    assert_eq!(
        c.state("required"),
        "/nix/store/1-h1\n/nix/store/2-h2\n/nix/store/4-pin\n"
    );
    assert_eq!(c.state("history"), "/nix/store/3-old\n");
    has(&r.calls, "nix-store --store http://127.0.0.1:8080/fleet --option narinfo-cache-negative-ttl 0 --option narinfo-cache-positive-ttl 0 --check-validity --print-invalid /nix/store/1-h1");
    // the id is the sha256 of required and history, as sha256sum of `cat required history` gives it
    let id = c.state("last-id");
    let mut digest = String::new();
    for b in
        sha2::Sha256::digest(format!("{}{}", c.state("required"), c.state("history")).as_bytes())
    {
        digest.push_str(&format!("{b:02x}"));
    }
    assert_eq!(id, digest);
    assert!(!c.state("journal").is_empty());
}

#[test]
fn sync_the_same_set_within_a_day_pushes_nothing_but_still_checks() {
    let mut c = Case::new();
    assert_eq!(c.run("fleetsync", &[]).o.code, 0);
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    hasnt(&r.calls, "celler push");
    has(
        &r.o.out,
        "the retained set is unchanged (stable sha256:aaa) and was pushed ",
    );
    has(&r.o.out, "all roots complete");
}

#[test]
fn sync_older_sets_beyond_the_journal_and_an_older_path_that_does_not_realize() {
    let mut c = Case::new();
    fs::write(c.fix().join("unrealizable"), "/nix/store/3-old\n").unwrap();
    let r = c.run("fleetsync", &[("RETAIN_SETS", "3")]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    has(
        &r.o.err,
        "celler-fleet-sync: note: the promoted set ccc has no release file",
    );
    has(
        &r.o.err,
        "celler-fleet-sync: note: the older set's /nix/store/3-old does not realize; not pushed",
    );
    has(
        &r.o.out,
        "pushed 3 roots (stable sha256:aaa, 1 from older sets)",
    );
}

#[test]
fn sync_a_dependency_the_cache_does_not_serve_fails_and_is_named() {
    let mut c = Case::new();
    let have = fs::read_to_string(c.fix().join("have"))
        .unwrap()
        .replace("/nix/store/5-dep\n", "");
    fs::write(c.fix().join("have"), have).unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1);
    has(
        &r.o.err,
        "celler-fleet-sync: 1 paths of /nix/store/1-h1 are missing from the cache",
    );
    has(&c.state("missing"), "/nix/store/5-dep");
}

#[test]
fn sync_a_stable_set_without_an_id_or_without_an_artifact() {
    let mut c = Case::new();
    set_file(
        &c.fix().join("origin/channels/stable.json"),
        "",
        json!({"h1": {"target": "/nix/store/1-h1"}}),
    );
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1);
    has(&r.o.err, "celler-fleet-sync: the stable set has no id");
    c.fixture();
    set_file(
        &c.fix().join("origin/channels/stable.json"),
        "sha256:aaa",
        json!({}),
    );
    fs::remove_file(c.fix().join("pins/a")).unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1);
    has(
        &r.o.err,
        "celler-fleet-sync: the stable set names no artifact",
    );
}

#[test]
fn sync_a_required_path_that_does_not_realize_fails_the_run() {
    let mut c = Case::new();
    fs::write(c.fix().join("unrealizable"), "/nix/store/2-h2\n").unwrap();
    let r = c.run("fleetsync", &[]);
    assert_ne!(r.o.code, 0);
    hasnt(&r.calls, "celler push");
}

#[test]
fn sync_fails_where_the_shell_failed_a_missing_setting_or_credentials_directory() {
    let mut c = Case::new();
    for var in [
        "STATE",
        "CELLER_URL",
        "CELLER_NAME",
        "CACHE",
        "ORIGIN",
        "PINS",
        "RETAIN_SETS",
    ] {
        let r = c.run("fleetsync", &[(var, "")]);
        assert_eq!(r.o.code, 127, "{var} empty");
        has(&r.o.err, &format!("{var}: parameter null or not set"));
        hasnt(&r.calls, "curl");
    }
}

#[test]
fn sync_the_publisher_without_a_stable_set_fails() {
    let mut c = Case::new();
    fs::remove_file(c.fix().join("origin/channels/stable.json")).unwrap();
    let r = c.run("fleetsync", &[]);
    assert_ne!(r.o.code, 0);
    hasnt(&r.calls, "celler push");
}

// ── mirror ──

#[test]
fn mirror_no_mirrored_host_means_nothing_to_push_and_no_login() {
    let mut c = Case::new();
    let r = c.run("fleetmirror", &[("MIRROR_HOSTS", "[]")]);
    assert_eq!(r.o.code, 0);
    has(&r.o.out, "nothing to push");
    assert!(r.calls.is_empty());
}

#[test]
fn mirror_pushes_the_targets_of_the_hosts_and_the_request_paths() {
    let mut c = Case::new();
    fs::write(
        c.fix().join("spool/request"),
        "/nix/store/9-req\nrev 1234\n/nix/store/8-gone\n",
    )
    .unwrap();
    fs::write(c.fix().join("unrealizable"), "/nix/store/8-gone\n").unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    has(
        &r.calls,
        "curl -fsS --max-time 5 -o /dev/null https://mirror.example/fleet/nix-cache-info",
    );
    has(
        &r.calls,
        &format!("celler login {REMOTE} https://mirror.example token"),
    );
    has(&r.calls, &format!("celler-mirror-push {REMOTE}:fleet"));
    assert_eq!(
        fs::read_to_string(c.fix().join("mirror-push.stdin")).unwrap(),
        "/nix/store/1-h1\n/nix/store/9-req\n"
    );
    has(
        &r.o.err,
        "celler-fleet-mirror: note: the requested /nix/store/8-gone does not realize; not pushed",
    );
    has(
        &r.o.out,
        "celler-fleet-mirror: pushed 2 roots (pass 1, /nix/store/9-req)",
    );
    has(&r.o.out, "celler-fleet-mirror: all mirrored roots complete");
    has(&r.calls, "nix-store --store https://mirror.example/fleet --option narinfo-cache-negative-ttl 0 --option narinfo-cache-positive-ttl 0 --check-validity --print-invalid /nix/store/1-h1");
    hasnt(&r.calls, "2-h2");
    // unchanged within a day: no push
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    hasnt(&r.calls, "celler-mirror-push");
    has(&r.o.out, "celler-fleet-mirror: unchanged and pushed ");
}

#[test]
fn mirror_a_dependency_the_mirror_does_not_serve_fails() {
    let mut c = Case::new();
    let have = fs::read_to_string(c.fix().join("have"))
        .unwrap()
        .replace("/nix/store/5-dep\n", "");
    fs::write(c.fix().join("have"), have).unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 1);
    has(
        &r.o.err,
        "celler-fleet-mirror: 1 paths of /nix/store/1-h1 are missing from the",
    );
}

#[test]
fn mirror_the_stable_set_names_nothing_for_the_hosts() {
    let mut c = Case::new();
    let r = c.run("fleetmirror", &[("MIRROR_HOSTS", "[\"h9\"]")]);
    assert_eq!(r.o.code, 1);
    has(
        &r.o.err,
        "celler-fleet-mirror: the stable set names no artifact for [\"h9\"]",
    );
}

#[test]
fn mirror_a_request_replaced_during_a_pass_gets_another_pass() {
    let mut c = Case::new();
    fs::write(c.fix().join("spool/request"), "/nix/store/9-req\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(c.fix().join("have"), format!("{have}/nix/store/6-new\n")).unwrap();
    // the stub pusher replaces the request while it runs: the next pass sees a new request and pushes again
    stub(
        &c.root.path().join("bin"),
        "celler-mirror-push",
        "printf 'celler-mirror-push %s\\n' \"$*\" >> \"$CALLS\"\ncat > \"$FIX/mirror-push.stdin\"\nn=$(grep -c '^celler-mirror-push' \"$CALLS\")\n[ \"$n\" -gt 1 ] || printf '/nix/store/9-req\\n/nix/store/6-new\\n' > \"$SPOOL/request\"\n",
    );
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    assert_eq!(
        r.calls.matches("celler-mirror-push mirror").count()
            + r.calls.matches("celler-mirror-push remote").count(),
        2,
        "{}",
        r.calls
    );
    has(&r.o.out, "a newer mirror request arrived during pass 1");
    has(&r.o.out, "(pass 2, /nix/store/9-req)");
    assert_eq!(
        fs::read_to_string(c.fix().join("mirror-push.stdin")).unwrap(),
        "/nix/store/1-h1\n/nix/store/6-new\n/nix/store/9-req\n"
    );
}

#[test]
fn mirror_production_path_the_binarys_own_mirrorpush_pushes_the_closure_with_home_the_state() {
    let mut c = Case::new();
    let bin = c.root.path().join("bin");
    // celler records its arguments, its HOME and what it reads on stdin; nix-store also answers `-q --size` (every path small)
    stub(&bin, "celler", "printf 'celler %s home=%s\\n' \"$*\" \"$HOME\" >> \"$CALLS\"\ncase \"$1\" in push) cat >> \"$FIX/celler-push.stdin\" ;; esac\n");
    stub(
        &bin,
        "nix-store",
        "case $1 in\n  -r) printf 'realize %s\\n' \"$2\" >> \"$CALLS\" ;;\n  -qR) shift; for r in \"$@\"; do printf '%s\\n' \"$r\"; c=$FIX/closure/${r##*/}; [ ! -r \"$c\" ] || cat \"$c\"; done ;;\n  -q) shift 2; for p in \"$@\"; do echo 1000; done ;;\n  --store) ;;\n  *) exit 2 ;;\nesac\n",
    );
    // CELLERTOOLS_MIRROR_PUSH empty = unset: the binary calls itself
    let r = c.run("fleetmirror", &[("CELLERTOOLS_MIRROR_PUSH", "")]);
    assert_eq!(r.o.code, 0, "{}\n{}", r.o.err, r.calls);
    let state = c.fix().join("state").to_string_lossy().into_owned();
    has(
        &r.calls,
        &format!("celler login {REMOTE} https://mirror.example token home={state}"),
    );
    has(&r.calls, &format!("celler push -j 4 --no-closure --ignore-upstream-cache-filter --stdin {REMOTE}:fleet home={state}"));
    assert_eq!(
        fs::read_to_string(c.fix().join("celler-push.stdin")).unwrap(),
        "/nix/store/1-h1\n/nix/store/5-dep\n"
    );
    has(
        &r.o.out,
        "celler-mirror-push: 1 roots, closure of 2 paths: 2 small",
    );
    has(&r.o.out, "celler-fleet-mirror: all mirrored roots complete");
}

// ── pipeline sweep ──
//
// The shell jobs ran under `set -euo pipefail` (writeShellApplication): in `a | b` a failing left side ended the unit with
// its status although `b` succeeded. Each test fails only the left side of one pipe.

/// `find promotions | LC_ALL=C sort -r > journal`: a journal that cannot be listed ends the unit with status 1 and pushes nothing.
#[test]
fn sync_a_promotion_journal_that_cannot_be_listed_fails_and_pushes_nothing() {
    let mut c = Case::new();
    fs::remove_dir_all(c.fix().join("origin/promotions")).unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1, "{}", r.o.err);
    assert_eq!(r.o.out, "");
    has(&r.o.err, "find:");
    hasnt(&r.calls, "celler push");
    assert_eq!(c.state("last-id"), "");
}

/// `nix-store -qR root | sort > want`: the closure listing fails, `sort` succeeds on the partial output; the status is the one of
/// nix-store, and the run never reports "all roots complete".
#[test]
fn sync_a_failing_closure_listing_fails_with_its_status() {
    let mut c = Case::new();
    fs::write(c.fix().join("qr-fail"), "3\n").unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 3, "{}", r.o.err);
    hasnt(&r.o.out, "all roots complete");
}

#[test]
fn sync_a_path_the_cache_lost_after_it_was_remembered_is_missing() {
    let mut c = Case::new();
    assert_eq!(c.run("fleetsync", &[]).o.code, 0);
    let have = fs::read_to_string(c.fix().join("have"))
        .unwrap()
        .replace("/nix/store/5-dep\n", "");
    fs::write(c.fix().join("have"), have).unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1, "{}", r.o.out);
    has(&c.state("missing"), "/nix/store/5-dep");
}

#[test]
fn mirror_a_path_of_several_roots_is_asked_once() {
    let mut c = Case::new();
    fs::write(c.fix().join("closure/2-h2"), "/nix/store/5-dep\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have"))
        .unwrap()
        .replace("/nix/store/5-dep\n", "");
    fs::write(c.fix().join("have"), have).unwrap();
    let r = c.run("fleetmirror", &[("MIRROR_HOSTS", "[\"h1\",\"h2\"]")]);
    assert_eq!(r.o.code, 1);
    let asked = r
        .calls
        .lines()
        .filter(|l| l.contains("--check-validity"))
        .map(|l| l.matches("/nix/store/5-dep").count())
        .sum::<usize>();
    assert_eq!(asked, 1, "{}", r.calls);
    has(
        &r.o.err,
        "1 paths of /nix/store/1-h1 are missing from the mirror",
    );
    has(
        &r.o.err,
        "1 paths of /nix/store/2-h2 are missing from the mirror",
    );
}

#[test]
fn mirror_a_request_that_arrives_during_the_check_gets_another_pass() {
    let mut c = Case::new();
    fs::write(c.fix().join("spool/request"), "/nix/store/9-req\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(c.fix().join("have"), format!("{have}/nix/store/6-new\n")).unwrap();
    // the cache is asked, and meanwhile the publication writes a newer request
    stub(
        &c.root.path().join("bin"),
        "nix-store",
        "case $1 in\n  -r) ;;\n  -qR) printf '%s\\n' \"$2\" ;;\n  --store) printf '/nix/store/9-req\\n/nix/store/6-new\\n' > \"$SPOOL/request\" ;;\nesac\n",
    );
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 0, "{}", r.o.err);
    has(&r.o.out, "arrived during the check of pass 1");
    has(&r.o.out, "(pass 2, /nix/store/9-req)");
}

#[test]
fn mirror_what_an_earlier_pass_missed_and_a_later_one_pushed_is_no_failure() {
    let mut c = Case::new();
    fs::write(c.fix().join("spool/request"), "/nix/store/9-req\n").unwrap();
    // the first question finds a path missing while a newer request is written; every later one finds all there
    stub(
        &c.root.path().join("bin"),
        "nix-store",
        "case $1 in\n  -r) ;;\n  -qR) printf '%s\\n' \"$2\" ;;\n  --store) if [ ! -e \"$FIX/asked\" ]; then touch \"$FIX/asked\"; printf '/nix/store/1-h1\\n'; printf '/nix/store/9-req\\n/nix/store/6-new\\n' > \"$SPOOL/request\"; fi ;;\nesac\n",
    );
    let r = c.run("fleetmirror", &[]);
    has(&r.o.out, "(pass 2, ");
    assert_eq!(r.o.code, 0, "{}", r.o.err);
}

/// A cache that cannot be asked proves nothing: every path counts as missing.
#[test]
fn sync_a_cache_that_cannot_be_asked_fails() {
    let mut c = Case::new();
    fs::write(c.fix().join("validity-fail"), "").unwrap();
    let r = c.run("fleetsync", &[]);
    assert_eq!(r.o.code, 1, "{}", r.o.err);
    has(
        &r.o.err,
        "celler-fleet-sync: the cache could not be asked (rc=1)",
    );
    has(
        &r.o.err,
        "2 paths of /nix/store/1-h1 are missing from the cache",
    );
    hasnt(&r.o.out, "all roots complete");
}

/// `nix-store -qR root | sort > mirror-want` in the mirror job.
#[test]
fn mirror_a_failing_closure_listing_fails_with_its_status() {
    let mut c = Case::new();
    fs::write(c.fix().join("qr-fail"), "3\n").unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 3, "{}", r.o.err);
    hasnt(&r.o.out, "all mirrored roots complete");
}

#[test]
fn mirror_a_mirror_that_cannot_be_asked_fails() {
    let mut c = Case::new();
    fs::write(c.fix().join("validity-fail"), "").unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 1, "{}", r.o.err);
    has(
        &r.o.err,
        "2 paths of /nix/store/1-h1 are missing from the mirror",
    );
    hasnt(&r.o.out, "all mirrored roots complete");
}

/// The real pusher: a request that arrives while our own paths cross puts the public ones off; the next pass sends the new
/// request's own paths first and the public ones of both after them.
#[test]
fn mirror_a_newer_request_goes_before_the_old_public_paths() {
    let mut c = Case::new();
    let bin = c.root.path().join("bin");
    fs::write(c.fix().join("spool/request"), "/nix/store/9-req\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(c.fix().join("have"), format!("{have}/nix/store/6-new\n")).unwrap();
    fs::write(
        c.fix().join("sigs"),
        "/nix/store/5-dep\tcache.nixos.org-1:sig\n",
    )
    .unwrap();
    // every batch is recorded with its paths; during the first one the publication writes a newer request
    stub(&bin, "celler", "case \"$1\" in push) printf 'batch %s\\n' \"$(cat | tr '\\n' ' ')\" >> \"$CALLS\"; [ \"$(grep -c '^batch' \"$CALLS\")\" -gt 1 ] || printf '/nix/store/6-new\\n' > \"$SPOOL/request\" ;; esac\n");
    stub(
        &bin,
        "nix-store",
        "case $1 in\n  -r) ;;\n  -qR) shift; for r in \"$@\"; do printf '%s\\n' \"$r\"; c=$FIX/closure/${r##*/}; [ ! -r \"$c\" ] || cat \"$c\"; done ;;\n  -q) shift 2; for p in \"$@\"; do echo 1000; done ;;\n  --store) ;;\n  *) exit 2 ;;\nesac\n",
    );
    let r = c.run("fleetmirror", &[("CELLERTOOLS_MIRROR_PUSH", "")]);
    assert_eq!(r.o.code, 0, "{}\n{}", r.o.err, r.calls);
    let batches: Vec<&str> = r
        .calls
        .lines()
        .filter(|l| l.starts_with("batch "))
        .collect();
    assert_eq!(
        batches,
        [
            "batch /nix/store/1-h1 /nix/store/9-req ",
            "batch /nix/store/1-h1 /nix/store/6-new /nix/store/9-req ",
            "batch /nix/store/5-dep ",
        ],
        "{}",
        r.calls
    );
    has(&r.o.out, "its own paths go first");
    has(&r.o.out, "all mirrored roots complete");
}

/// Put-offs do not count towards the three-pass limit and every pass gets MIRROR_REQUEST: a third and a fourth newer
/// request still send their own paths before the old public paths.
#[test]
fn mirror_a_third_and_fourth_newer_request_still_go_first() {
    let mut c = Case::new();
    let bin = c.root.path().join("bin");
    fs::write(c.fix().join("spool/request"), "/nix/store/10-req1\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(
        c.fix().join("have"),
        format!(
            "{have}/nix/store/10-req1\n/nix/store/11-req2\n/nix/store/12-req3\n/nix/store/13-req4\n/nix/store/14-req5\n"
        ),
    )
    .unwrap();
    fs::write(
        c.fix().join("sigs"),
        "/nix/store/5-dep\tcache.nixos.org-1:sig\n",
    )
    .unwrap();
    // Each of the first four own batches sees a newer publication written to the spool before public paths start.
    stub(
        &bin,
        "celler",
        "case \"$1\" in\n  push)\n    printf 'batch %s\\n' \"$(cat | tr '\\n' ' ')\" >> \"$CALLS\"\n    n=$(grep -c '^batch ' \"$CALLS\")\n    case \"$n\" in\n      1) printf '/nix/store/11-req2\\n' > \"$SPOOL/request\" ;;\n      2) printf '/nix/store/12-req3\\n' > \"$SPOOL/request\" ;;\n      3) printf '/nix/store/13-req4\\n' > \"$SPOOL/request\" ;;\n      4) printf '/nix/store/14-req5\\n' > \"$SPOOL/request\" ;;\n    esac\n    ;;\nesac\n",
    );
    stub(
        &bin,
        "nix-store",
        "case $1 in\n  -r) ;;\n  -qR) shift; for r in \"$@\"; do printf '%s\\n' \"$r\"; c=$FIX/closure/${r##*/}; [ ! -r \"$c\" ] || cat \"$c\"; done ;;\n  -q) shift 2; for p in \"$@\"; do echo 1000; done ;;\n  --store) ;;\n  *) exit 2 ;;\nesac\n",
    );
    let r = c.run("fleetmirror", &[("CELLERTOOLS_MIRROR_PUSH", "")]);
    assert_eq!(r.o.code, 0, "{}\n{}", r.o.err, r.calls);
    let batches: Vec<&str> = r
        .calls
        .lines()
        .filter(|l| l.starts_with("batch "))
        .collect();
    assert_eq!(
        batches,
        [
            "batch /nix/store/1-h1 /nix/store/10-req1 ",
            "batch /nix/store/1-h1 /nix/store/10-req1 /nix/store/11-req2 ",
            "batch /nix/store/1-h1 /nix/store/10-req1 /nix/store/11-req2 /nix/store/12-req3 ",
            "batch /nix/store/1-h1 /nix/store/10-req1 /nix/store/11-req2 /nix/store/12-req3 /nix/store/13-req4 ",
            "batch /nix/store/1-h1 /nix/store/10-req1 /nix/store/11-req2 /nix/store/12-req3 /nix/store/13-req4 /nix/store/14-req5 ",
            "batch /nix/store/5-dep ",
        ],
        "{}",
        r.calls
    );
    assert_eq!(
        r.o.out.matches("its own paths go first").count(),
        4,
        "{}",
        r.o.out
    );
    has(&r.o.out, "all mirrored roots complete");
}

/// While a big public path is in flight, newer requests get own-only pushes beside it (one after the other) so their own
/// paths land before that big public upload finishes; the in-flight upload is never killed, and remaining public paths wait
/// for the next pass.
#[test]
fn mirror_own_paths_of_a_newer_request_land_before_an_in_flight_big_public_path_ends() {
    let mut c = Case::new();
    let bin = c.root.path().join("bin");
    fs::write(
        c.fix().join("closure/1-h1"),
        "/nix/store/5-pub1\n/nix/store/5-pub2\n",
    )
    .unwrap();
    fs::write(c.fix().join("closure/6-new1"), "/nix/store/6-pub\n").unwrap();
    fs::write(
        c.fix().join("sigs"),
        "/nix/store/5-pub1\tcache.nixos.org-1:sig\n/nix/store/5-pub2\tcache.nixos.org-1:sig\n/nix/store/6-pub\tcache.nixos.org-1:sig\n",
    )
    .unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(
        c.fix().join("have"),
        format!("{have}/nix/store/5-pub1\n/nix/store/5-pub2\n/nix/store/6-new1\n/nix/store/6-pub\n/nix/store/7-new2\n"),
    )
    .unwrap();
    stub(
        &bin,
        "nix-store",
        "case $1 in\n  -r) ;;\n  -qR) shift; for r in \"$@\"; do printf '%s\\n' \"$r\"; c=$FIX/closure/${r##*/}; [ ! -r \"$c\" ] || cat \"$c\"; done ;;\n  -q) shift 2; for p in \"$@\"; do case \"$p\" in /nix/store/5-pub1) echo 100000000 ;; /nix/store/5-pub2) echo 120000000 ;; *) echo 1000 ;; esac; done ;;\n  --store) ;;\n  *) exit 2 ;;\nesac\n",
    );
    stub(
        &bin,
        "celler",
        "case \"$1\" in\n  push)\n    if printf '%s\\n' \"$*\" | grep -Fq -- '--stdin'; then\n      paths=$(cat | tr '\\n' ' ')\n      printf 'stdin %s\\n' \"$paths\" >> \"$CALLS\"\n      case \" $paths \" in\n        *\" /nix/store/6-new1 \"*)\n          if [ ! -e \"$FIX/landed-new1\" ]; then\n            : > \"$FIX/landed-new1\"\n            printf '/nix/store/7-new2\\n' > \"$SPOOL/request\"\n          fi\n          ;;\n      esac\n      case \" $paths \" in\n        *\" /nix/store/7-new2 \"*)\n          : > \"$FIX/landed-new2\"\n          ;;\n      esac\n    else\n      path=\"\"\n      for a in \"$@\"; do case \"$a\" in /nix/store/*) path=$a ;; esac; done\n      if [ \"$path\" = \"/nix/store/5-pub1\" ] && [ ! -e \"$FIX/waited-pub1\" ]; then\n        : > \"$FIX/waited-pub1\"\n        printf 'start big %s\\n' \"$path\" >> \"$CALLS\"\n        printf '/nix/store/6-new1\\n' > \"$SPOOL/request\"\n        i=0\n        while [ ! -e \"$FIX/landed-new1\" ] || [ ! -e \"$FIX/landed-new2\" ]; do\n          i=$((i + 1))\n          [ \"$i\" -lt 80 ] || break\n          sleep 0.1\n        done\n        printf 'end big %s\\n' \"$path\" >> \"$CALLS\"\n      else\n        printf 'big %s\\n' \"$path\" >> \"$CALLS\"\n      fi\n    fi\n    ;;\nesac\n",
    );
    let r = c.run(
        "fleetmirror",
        &[("CELLERTOOLS_MIRROR_PUSH", ""), ("MIRROR_BIG_JOBS", "1")],
    );
    assert_eq!(r.o.code, 0, "{}\n{}\n{}", r.o.out, r.o.err, r.calls);
    let lines: Vec<&str> = r.calls.lines().collect();
    let pos = |needle: &str| -> usize {
        lines
            .iter()
            .position(|l| *l == needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in:\n{}", r.calls))
    };
    let start = pos("start big /nix/store/5-pub1");
    let new1 = pos("stdin /nix/store/6-new1 ");
    let new2 = pos("stdin /nix/store/7-new2 ");
    let end = pos("end big /nix/store/5-pub1");
    let pub2 = pos("big /nix/store/5-pub2");
    assert!(
        start < new1 && new1 < new2 && new2 < end && end < pub2,
        "unexpected order:\n{}",
        r.calls
    );
    // Neither the newer request's public path nor the queued big public path ran during the in-flight upload.
    for line in &lines[start..end] {
        hasnt(line, "/nix/store/6-pub");
        hasnt(line, "/nix/store/5-pub2");
    }
    has(&r.o.out, "its own paths go first");
    has(&r.o.out, "all mirrored roots complete");
}

/// A failing own-only push is reported on stderr, is not retried for the same request before the next pass, and does not
/// fail the run when the next pass pushes everything and succeeds.
#[test]
fn mirror_a_failing_own_only_push_does_not_fail_the_run_when_the_next_pass_succeeds() {
    let mut c = Case::new();
    fs::write(c.fix().join("spool/request"), "/nix/store/9-req\n").unwrap();
    let have = fs::read_to_string(c.fix().join("have")).unwrap();
    fs::write(c.fix().join("have"), format!("{have}/nix/store/6-new\n")).unwrap();
    stub(
        &c.root.path().join("bin"),
        "celler-mirror-push",
        "stdin=$(cat | tr '\\n' ' ')\nprintf 'push part=%s stdin=%s\\n' \"${MIRROR_PART:-both}\" \"$stdin\" >> \"$CALLS\"\nif [ \"${MIRROR_PART:-}\" = \"own\" ]; then\n  : > \"$FIX/own-tried\"\n  exit 1\nfi\nif [ ! -e \"$FIX/pass1-done\" ]; then\n  : > \"$FIX/pass1-done\"\n  printf '/nix/store/6-new\\n' > \"$SPOOL/request\"\n  i=0\n  while [ ! -e \"$FIX/own-tried\" ]; do\n    i=$((i + 1))\n    [ \"$i\" -lt 80 ] || break\n    sleep 0.1\n  done\n  sleep 2.2\n  exit 3\nfi\n",
    );
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 0, "{}\n{}\n{}", r.o.out, r.o.err, r.calls);
    has(
        &r.o.err,
        "own-only push for newer mirror request failed (rc=1)",
    );
    let pushes: Vec<&str> = r.calls.lines().filter(|l| l.starts_with("push ")).collect();
    assert_eq!(
        pushes,
        [
            "push part=both stdin=/nix/store/1-h1 /nix/store/9-req ",
            "push part=own stdin=/nix/store/6-new ",
            "push part=both stdin=/nix/store/1-h1 /nix/store/6-new /nix/store/9-req ",
        ],
        "{}",
        r.calls
    );
    has(&r.o.out, "all mirrored roots complete");
}

/// `printf roots | sort -u | celler-mirror-push fra:fleet`: the pusher is the last stage; its status ends the unit, nothing is
/// recorded as pushed (the next run pushes again) and no success line is printed.
#[test]
fn mirror_a_failing_pusher_fails_with_its_status_and_records_nothing() {
    let mut c = Case::new();
    fs::write(c.fix().join("push-fail"), "5\n").unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 5, "{}", r.o.err);
    hasnt(&r.o.out, "pushed");
    hasnt(&r.o.out, "all mirrored roots complete");
    assert_eq!(c.state("mirror-last-id"), "");
}

/// `mapfile -t roots < <(set_targets ...)`: a process substitution is outside pipefail, so a stable set that cannot be read
/// showed as an empty list and ended the unit with status 1 and the "names no artifact" line.
#[test]
fn mirror_a_stable_set_that_cannot_be_read_is_an_empty_list_and_fails() {
    let mut c = Case::new();
    fs::write(c.fix().join("origin/channels/stable.json"), "not json\n").unwrap();
    let r = c.run("fleetmirror", &[]);
    assert_eq!(r.o.code, 1, "{}", r.o.err);
    has(&r.o.err, "the stable set names no artifact for");
    hasnt(&r.calls, "celler-mirror-push");
}

#[test]
fn a_pin_release_request_or_token_that_cannot_be_read_ends_the_run() {
    // (what stands where the file is expected, the command that reads it)
    for (name, command) in [
        ("pins/c", "fleetsync"),
        ("pins", "fleetsync"),
        ("origin/releases/bbb.json", "fleetsync"),
        ("cred/push-token", "fleetsync"),
        ("spool/request", "fleetmirror"),
    ] {
        let mut c = Case::new();
        let path = c.fix().join(name);
        if path.is_dir() {
            fs::remove_dir_all(&path).unwrap();
        } else {
            let _ = fs::remove_file(&path);
        }
        match name {
            // a directory is no directory listing / a regular file is no directory
            "pins" => fs::write(&path, "x").unwrap(),
            // a link to itself: there, and unreadable even for root
            _ => std::os::unix::fs::symlink(&path, &path).unwrap(),
        }
        let r = c.run(command, &[]);
        assert_eq!(r.o.code, 1, "{name}: {}", r.o.err);
        assert!(
            r.o.err.contains(&path.to_string_lossy().into_owned()),
            "{name}: {}",
            r.o.err
        );
        assert!(!r.calls.contains("celler push "), "{name}: {}", r.calls);
        assert!(
            !r.calls.contains("celler-mirror-push "),
            "{name}: {}",
            r.calls
        );
    }
}
