//! `pin`, `mirror-request` and `apply-plan` against the recordings the old
//! shell made (`publication/regen-plan.sh`, goldens in
//! `publication/golden-plan/`). The tests run the real binary; a stub `nix`
//! on PATH cats the same fixed fictional closure the old shell was recorded
//! with, and the build facts are the invented ones of slice 1's regen.

mod common;
use common::{run, stub};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const HOST_A: &str = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a";
const HOST_B: &str = "/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b";
const HOST_C: &str = "/nix/store/33333333333333333333333333333333-host-c";
const HOST_D: &str = "/nix/store/44444444444444444444444444444444-host-d";
const SYSMAN: &str = "/nix/store/55555555555555555555555555555555-sysman";
const HM: &str = "/nix/store/66666666666666666666666666666666-hm";
const RESCUE: &str = "/nix/store/ffffffffffffffffffffffffffffffff-rescue";
const DEP: &str = "/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-dep";
const PKG_A: &str = "/nix/store/11111111111111111111111111111111-pkg-a";
const PKG_B: &str = "/nix/store/22222222222222222222222222222222-pkg-b";
const PKG_C: &str = "/nix/store/99999999999999999999999999999999-pkg-c";
const PKG_D: &str = "/nix/store/12121212121212121212121212121212-pkg-d";
const NODE_1: &str = "/nix/store/77777777777777777777777777777777-node-1";
const NODE_2: &str = "/nix/store/88888888888888888888888888888888-node-2";
const REV: &str = "0123456789abcdef0123456789abcdef01234567";

/// The closure entries as `{path: {narHash, references}}`, the shape the
/// recordings' stub `nix` cats (same paths, narHashes and references).
fn closure_json() -> String {
    let entry = |nar: &str, refs: &[&str]| {
        let refs: Vec<String> = refs.iter().map(|r| format!("\"{r}\"")).collect();
        format!(
            "{{\"deriver\": \"x.drv\", \"narHash\": \"{nar}\", \"references\": [{}]}}",
            refs.join(", ")
        )
    };
    let pkg = || entry("sha256-pkg=", &[DEP]);
    let entries: Vec<String> = vec![
        format!("\"{HOST_A}\": {}", entry("sha256-root=", &[DEP, HOST_A])),
        format!("\"{HOST_B}\": {}", entry("sha256-other=", &[HOST_B, DEP])),
        format!("\"{RESCUE}\": {}", entry("sha256-rescue=", &[DEP])),
        format!("\"{DEP}\": {}", entry("sha256-dep=", &[])),
        format!("\"{PKG_A}\": {}", pkg()),
        format!("\"{PKG_B}\": {}", pkg()),
        format!("\"{HOST_C}\": {}", pkg()),
        format!("\"{HOST_D}\": {}", pkg()),
        format!("\"{SYSMAN}\": {}", pkg()),
        format!("\"{HM}\": {}", pkg()),
        format!("\"{NODE_1}\": {}", pkg()),
        format!("\"{NODE_2}\": {}", pkg()),
        format!("\"{PKG_C}\": {}", pkg()),
        format!("\"{PKG_D}\": {}", pkg()),
    ];
    format!("{{{}}}", entries.join(", "))
}

/// The temp-name placeholders of `regen-plan.sh`: the pin temp is
/// `.<name>.<pid>.next` and the mirror temp `.request.<six alphanumerics>`.
fn normalize_names(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        if bytes[i] == b'.' && i + 1 < s.len() {
            // pin temp: `.` + name + `.` + digits + `.next`
            let rest = &s[i + 1..];
            if let Some(dot) = rest.find('.') {
                let after = &rest[dot + 1..];
                let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
                if digits > 0 && after[digits..].starts_with(".next") {
                    out.push('.');
                    out.push_str(&rest[..dot]);
                    out.push_str(".<PIN>.next");
                    i += 1 + dot + 1 + digits + 5;
                    continue;
                }
            }
            // mirror temp: `.request.` + six alphanumerics
            if let Some(after) = s[i..].strip_prefix(".request.") {
                let six = after.bytes().take(6).count();
                if six == 6 && after[..6].bytes().all(|b| b.is_ascii_alphanumeric()) {
                    out.push_str(".request.<RANDOM>");
                    i += ".request.".len() + 6;
                    continue;
                }
            }
        }
        let ch_len = s[i..].chars().next().map_or(1, |c| c.len_utf8());
        out.push_str(&s[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn golden_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/publication/golden-plan")
        .join(name)
}

fn read_golden(name: &str, file: &str) -> String {
    let path = golden_dir(name).join(file);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("golden {name}/{file}: {e}"))
}

/// Run the real binary with `env` (the recordings pin `umask 022`, so the
/// modes the binary's creations get match theirs).
fn run_case(args: &[String], env: &[(String, String)], stub_dir: Option<&Path>) -> common::Outcome {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env_refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    run(&arg_refs, &env_refs, stub_dir, "")
}

struct Case {
    dir: tempfile::TempDir,
    lock: PathBuf,
    pins: PathBuf,
    spool: PathBuf,
    results: PathBuf,
    plan: PathBuf,
    targets: PathBuf,
    bin: PathBuf,
}

impl Case {
    fn new() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lock = root.join("lock");
        fs::create_dir(&lock).unwrap();
        fs::write(lock.join("owner"), "lock-owner-1\n").unwrap();
        let pins = root.join("pins");
        let spool = root.join("spool");
        let results = root.join("results");
        let plan = root.join("plan");
        let targets = root.join("targets.json");
        fs::write(&targets, "{}\n").unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let fixture = bin.join("closure.json");
        fs::write(&fixture, closure_json()).unwrap();
        stub(
            &bin,
            "nix",
            &format!("exec cat -- \"{}\"", fixture.display()),
        );
        Case {
            dir,
            lock,
            pins,
            spool,
            results,
            plan,
            targets,
            bin,
        }
    }

    fn env(&self, extra: &[(&str, String)]) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = vec![
            (
                "FLEET_CACHE_LOCK".into(),
                self.lock.to_string_lossy().into_owned(),
            ),
            (
                "NIXDEPLOY_CACHE_PIN_DIR".into(),
                self.pins.to_string_lossy().into_owned(),
            ),
            ("NIXDEPLOY_STORE_ROOT".into(), "/nix/store".into()),
            (
                "NIXDEPLOY_SOURCE_REPOSITORY".into(),
                "https://example.invalid/infra".into(),
            ),
            ("NIXDEPLOY_SOURCE_REVISION".into(), REV.into()),
            (
                "NIXDEPLOY_SOURCE_LOCK_DIGEST".into(),
                "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            ),
            ("NIXDEPLOY_BUILDER_ID".into(), "builder/x86_64-linux".into()),
            (
                "NIXDEPLOY_BUILDER_NIX_VERSION".into(),
                "nix (Determinate Nix rolling) 2.35.1".into(),
            ),
            ("NIXDEPLOY_BUILDER_STORE_VERSION".into(), "2.35.1".into()),
            ("NIXDEPLOY_ARTIFACT_SYSTEM".into(), "x86_64-linux".into()),
            ("NIXDEPLOY_MINIMUM_STORE_VERSION".into(), "2.18.0".into()),
        ];
        for (k, v) in extra {
            env.push(((*k).to_owned(), v.clone()));
        }
        env
    }

    fn results_std(&self) {
        fs::write(
            &self.results,
            format!(
                "nixos-host-a|host-a/nixos|{HOST_A}\n\
                 nixos-host-b|host-b/nixos|{HOST_B}\n\
                 host-a-rescue|host-a/nixrescue|{RESCUE}\n\
                 pkg-a-old|pkg a|{PKG_A}\n"
            ),
        )
        .unwrap();
    }

    fn results_mirror(&self) {
        fs::write(
            &self.results,
            format!(
                "nixos-host-a|host-a/nixos|{HOST_A}\n\
                 nixos-host-b|host-b/nixos|{HOST_B}\n\
                 nixos-host-c|host-c/nixos|{HOST_C}\n\
                 fra-node-1|node-1/fra|{NODE_1}\n\
                 fra-node-2|node-2/fra|{NODE_2}\n\
                 pkg-a|pkg a|{PKG_A}\n"
            ),
        )
        .unwrap();
    }

    /// The recorded octal mode of a path's metadata. The modes the code
    /// itself sets (0444 pin files, the 0750 pin directory, the 0644 mirror
    /// request) are compared exactly; the modes of entries the scenario
    /// creates itself (the targets file, the spool directory, a directory
    /// at a pin name) come from the process umask, which the recording ran
    /// under 022 and this test runner under 002 — those are normalized to
    /// the 022 shape (664→644, 775→755) before the comparison.
    fn recorded_mode(&self, path: &Path) -> u32 {
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        match mode {
            0o664 => 0o644,
            0o775 => 0o755,
            other => other,
        }
    }

    fn tree_lines(&self, path: &Path) -> String {
        let case = self.dir.path().to_string_lossy();
        let shown =
            |p: &Path| normalize_names(&p.to_string_lossy().replace(case.as_ref(), "<CASE>"));
        if !path.exists() && path.symlink_metadata().is_err() {
            return format!("absent {}\n", shown(path));
        }
        let mut out = String::new();
        let meta = fs::metadata(path).unwrap();
        let kind = if meta.is_dir() {
            "directory"
        } else if meta.len() == 0 {
            "regular empty file"
        } else {
            "regular file"
        };
        out.push_str(&format!(
            "{:o} {kind} {}\n",
            self.recorded_mode(path),
            shown(path)
        ));
        if meta.is_dir() {
            let mut paths: Vec<PathBuf> = Vec::new();
            let mut stack = vec![path.to_path_buf()];
            while let Some(d) = stack.pop() {
                let mut entries: Vec<PathBuf> = fs::read_dir(&d)
                    .unwrap()
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .collect();
                entries.sort();
                for e in entries {
                    if e.is_dir() {
                        stack.push(e.clone());
                    }
                    paths.push(e);
                }
            }
            paths.sort();
            for p in paths {
                let m = fs::metadata(&p).unwrap();
                let k = if m.is_dir() {
                    "directory"
                } else if m.len() == 0 {
                    "regular empty file"
                } else {
                    "regular file"
                };
                out.push_str(&format!("{:o} {k} {}\n", self.recorded_mode(&p), shown(&p)));
                if m.is_file() {
                    out.push_str(&format!(
                        "--- {}\n{}",
                        shown(&p),
                        fs::read_to_string(&p).unwrap_or_default()
                    ));
                }
            }
        } else if meta.is_file() {
            out.push_str(&fs::read_to_string(path).unwrap_or_default());
        }
        out
    }

    /// The recorded text of one run: exit, stdout, stderr and the trees the
    /// scenario recorded, normalized as `regen-plan.sh` does (the pin temp
    /// carries this process's pid, the mirror temp a random suffix).
    fn recorded(&self, o: &common::Outcome, trees: &[(&str, PathBuf)]) -> String {
        let case = self.dir.path().to_string_lossy();
        let clean = |s: &str| normalize_names(&s.replace(case.as_ref(), "<CASE>"));
        let mut out = format!(
            "exit={}\n--- stdout\n{}--- stderr\n{}",
            o.code,
            clean(&o.out),
            clean(&o.err)
        );
        for (label, path) in trees {
            out.push_str(&format!("== {label}\n{}", self.tree_lines(path)));
        }
        out
    }

    fn golden_recorded(&self, name: &str, labels: &[&str]) -> String {
        let mut s = format!(
            "{}\n--- stdout\n{}--- stderr\n{}",
            read_golden(name, "status.txt").trim_end_matches('\n'),
            read_golden(name, "stdout.txt"),
            read_golden(name, "stderr.txt")
        );
        let tree = read_golden(name, "tree.txt");
        for label in labels {
            s.push_str(&format!("== {label}\n"));
            // The golden tree.txt holds the sections in order; take this
            // label's section.
            let marker = format!("== {label}\n");
            if let Some(start) = tree.find(&marker) {
                let rest = &tree[start + marker.len()..];
                let end = rest.find("\n== ").map(|i| i + 1).unwrap_or(rest.len());
                s.push_str(&rest[..end]);
            }
        }
        s
    }
}

fn pin_args(name: &str, target: &str) -> Vec<String> {
    vec![
        "pin".into(),
        "--name".into(),
        name.into(),
        "--target".into(),
        target.into(),
        "--lock-owner".into(),
        "lock-owner-1".into(),
    ]
}

fn check_recording(name: &str, outcome: &common::Outcome, case: &Case, trees: &[(&str, PathBuf)]) {
    assert_eq!(
        case.recorded(outcome, trees),
        case.golden_recorded(name, &trees.iter().map(|(l, _)| *l).collect::<Vec<_>>()),
        "recording {name} differs from the old shell"
    );
}

#[test]
fn pin_over_existing_matches_golden() {
    let c = Case::new();
    fs::create_dir(&c.pins).unwrap();
    fs::write(c.pins.join("pkg-a"), format!("{HOST_B}\n")).unwrap();
    fs::set_permissions(c.pins.join("pkg-a"), fs::Permissions::from_mode(0o644)).unwrap();
    let o = run_case(&pin_args("pkg-a", HOST_A), &c.env(&[]), Some(&c.bin));
    check_recording("pin-over-existing", &o, &c, &[("pins", c.pins.clone())]);
}

#[test]
fn pin_refusals_match_goldens() {
    // bad name: exit 2, no message, nothing created
    let c = Case::new();
    let o = run_case(&pin_args("bad/name", HOST_A), &c.env(&[]), Some(&c.bin));
    check_recording("pin-bad-name", &o, &c, &[("pins", c.pins.clone())]);

    // relative target
    let c = Case::new();
    let o = run_case(
        &pin_args("pkg-a", "relative/path"),
        &c.env(&[]),
        Some(&c.bin),
    );
    check_recording("pin-relative-target", &o, &c, &[("pins", c.pins.clone())]);

    // relative pin dir
    let c = Case::new();
    let env = c.env(&[("NIXDEPLOY_CACHE_PIN_DIR", "relative-pins".into())]);
    let o = run_case(&pin_args("pkg-a", HOST_A), &env, Some(&c.bin));
    check_recording("pin-relative-dir", &o, &c, &[]);
}

#[test]
fn pin_over_directory_fails_and_leaves_no_temp() {
    let c = Case::new();
    fs::create_dir_all(c.pins.join("pkg-a")).unwrap();
    let o = run_case(&pin_args("pkg-a", HOST_A), &c.env(&[]), Some(&c.bin));
    check_recording("pin-over-directory", &o, &c, &[("pins", c.pins.clone())]);
    for entry in fs::read_dir(&c.pins).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with('.') || !name.ends_with(".next"),
            "temp pin left behind: {name}"
        );
    }
}

#[test]
fn pin_write_failures_print_the_tools_line() {
    // the pin dir cannot be created: the `install:` line, exit 1
    let c = Case::new();
    let ro = c.dir.path().join("ro");
    fs::create_dir(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o500)).unwrap();
    let pins = ro.join("pins");
    let pins_text = pins.to_string_lossy().into_owned();
    let env = c.env(&[("NIXDEPLOY_CACHE_PIN_DIR", pins_text)]);
    let o = run_case(&pin_args("pkg-a", HOST_A), &env, Some(&c.bin));
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o700)).unwrap();
    check_recording("pin-dir-uncreatable", &o, &c, &[("pins", pins)]);

    // The temp write whose name is a directory cannot be staged for the
    // Rust binary (its temp name carries its own pid, not the test's);
    // `pin-temp-is-directory` is therefore recorded from the old shell
    // only, and the line it prints is the one the code prints here.
}

fn apply_args(c: &Case) -> Vec<String> {
    vec![
        "apply-plan".into(),
        "--plan".into(),
        c.plan.to_string_lossy().into_owned(),
        "--results".into(),
        c.results.to_string_lossy().into_owned(),
        "--targets".into(),
        c.targets.to_string_lossy().into_owned(),
        "--lock-owner".into(),
        "lock-owner-1".into(),
    ]
}

#[test]
fn plan_boot_matches_golden() {
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue\n\
         plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording("plan-boot", &o, &c, &[("targets", c.targets.clone())]);
}

#[test]
fn plan_full_matches_golden() {
    let c = Case::new();
    fs::write(
        &c.results,
        format!(
            "nixos-host-a|host-a/nixos|{HOST_A}\n\
             host-a-rescue|host-a/nixrescue|{RESCUE}\n\
             nixos-host-b|host-b/nixos|{HOST_B}\n\
             nixos-host-c|host-c/nixos|{HOST_C}\n\
             host-c-sysman|host-c/system-manager|{SYSMAN}\n\
             host-d-hm|host-d/home-manager|{HM}\n\
             pkg-a|pkg a|{PKG_A}\n\
             pkg-b|pkg b|{PKG_B}\n"
        ),
    )
    .unwrap();
    fs::write(
        &c.plan,
        "plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue\n\
         plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n\
         plane|host-c|nixos|nixos|-|none|nixos-host-c|-\n\
         plane|host-c|system-manager|system-manager|-|none|host-c-sysman|-\n\
         plane|host-d|home-manager|home-manager|user-a|-|host-d-hm|-\n\
         plane|host-d|nix-darwin|nix-darwin|-|-|nixos-host-c|-\n\
         package|pkg-a|-|-|-|-|pkg-a|-\n\
         package|pkg-b|-|-|-|-|pkg-b|-\n",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-full",
        &o,
        &c,
        &[("targets", c.targets.clone()), ("pins", c.pins.clone())],
    );
}

#[test]
fn plan_failures_match_goldens_and_every_line_is_tried() {
    // missing target id: the line fails, the next one is still recorded
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "plane|host-a|system-manager|system-manager|-|none|no-such-id|-\n\
         plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-missing-target",
        &o,
        &c,
        &[("targets", c.targets.clone())],
    );
    let targets = fs::read_to_string(&c.targets).unwrap();
    assert!(
        targets.contains("\"host-b\""),
        "the line after the failure was not tried:\n{targets}"
    );

    // missing rescue id
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "plane|host-server|nixos|nixos|-|managed|nixos-host-a|no-such-rescue\n",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-missing-rescue",
        &o,
        &c,
        &[("targets", c.targets.clone())],
    );

    // unknown kind
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "frobnicate|host-a|nixos|nixos|-|none|nixos-host-a|-\n",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-unknown-kind",
        &o,
        &c,
        &[("targets", c.targets.clone())],
    );

    // last line without a final newline is not read
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n\
         plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue",
    )
    .unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-no-final-newline",
        &o,
        &c,
        &[("targets", c.targets.clone())],
    );
    let targets = fs::read_to_string(&c.targets).unwrap();
    assert!(
        !targets.contains("host-server"),
        "the unterminated last line was read:\n{targets}"
    );
}

fn mirror_args(c: &Case, hosts: &[&str]) -> Vec<String> {
    let mut args = vec![
        "mirror-request".into(),
        "--results".into(),
        c.results.to_string_lossy().into_owned(),
        "--spool".into(),
        c.spool.to_string_lossy().into_owned(),
        "--revision".into(),
        REV.into(),
        "--lock-owner".into(),
        "lock-owner-1".into(),
    ];
    args.extend(hosts.iter().map(|h| (*h).to_owned()));
    args
}

#[test]
fn plan_package_pin_failure_is_named_and_other_lines_apply() {
    // a package line whose pin fails (`mv -T` over a directory): stderr
    // names the reason, exit 1, the plane line after it is still recorded
    let c = Case::new();
    c.results_std();
    fs::write(
        &c.plan,
        "package|pkg-a|-|-|-|-|pkg-a-old|-\n\
         plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n",
    )
    .unwrap();
    fs::create_dir_all(c.pins.join("pkg-a")).unwrap();
    let o = run_case(&apply_args(&c), &c.env(&[]), Some(&c.bin));
    check_recording(
        "plan-package-pin-fails",
        &o,
        &c,
        &[("targets", c.targets.clone()), ("pins", c.pins.clone())],
    );
    assert_eq!(o.code, 1);
    assert!(
        o.err.contains("mv: cannot overwrite directory"),
        "{}",
        o.err
    );
    let targets = fs::read_to_string(&c.targets).unwrap();
    assert!(
        targets.contains("\"host-b\""),
        "the line after the failed package was not tried:\n{targets}"
    );
}

#[test]
fn mirror_request_matches_goldens() {
    // two matching hosts, one not matching
    let c = Case::new();
    c.results_mirror();
    let o = run_case(
        &mirror_args(&c, &["host-a", "host-c", "host-missing"]),
        &c.env(&[]),
        Some(&c.bin),
    );
    check_recording("mirror-two-match", &o, &c, &[("spool", c.spool.clone())]);

    // fra- ids
    let c = Case::new();
    c.results_mirror();
    let o = run_case(
        &mirror_args(&c, &["node-1", "node-2"]),
        &c.env(&[]),
        Some(&c.bin),
    );
    check_recording("mirror-fra", &o, &c, &[("spool", c.spool.clone())]);

    // no match: skipped, nothing written
    let c = Case::new();
    c.results_mirror();
    let o = run_case(
        &mirror_args(&c, &["host-missing"]),
        &c.env(&[]),
        Some(&c.bin),
    );
    check_recording("mirror-no-match", &o, &c, &[("spool", c.spool.clone())]);
}

#[test]
fn mirror_refusals_match_goldens() {
    // relative spool
    let c = Case::new();
    c.results_mirror();
    let mut args = mirror_args(&c, &["host-a"]);
    let pos = args.iter().position(|a| a == "--spool").unwrap();
    args[pos + 1] = "relative-spool".into();
    let o = run_case(&args, &c.env(&[]), Some(&c.bin));
    check_recording(
        "mirror-relative-spool",
        &o,
        &c,
        &[("spool", PathBuf::from("relative-spool"))],
    );

    // empty revision
    let c = Case::new();
    c.results_mirror();
    let mut args = mirror_args(&c, &["host-a"]);
    let pos = args.iter().position(|a| a == "--revision").unwrap();
    args[pos + 1] = String::new();
    let o = run_case(&args, &c.env(&[]), Some(&c.bin));
    check_recording(
        "mirror-empty-revision",
        &o,
        &c,
        &[("spool", c.spool.clone())],
    );

    // non-hex revision
    let c = Case::new();
    c.results_mirror();
    let mut args = mirror_args(&c, &["host-a"]);
    let pos = args.iter().position(|a| a == "--revision").unwrap();
    args[pos + 1] = "not-a-revision".into();
    let o = run_case(&args, &c.env(&[]), Some(&c.bin));
    check_recording("mirror-bad-revision", &o, &c, &[("spool", c.spool.clone())]);

    // absent results
    let c = Case::new();
    let o = run_case(&mirror_args(&c, &["host-a"]), &c.env(&[]), Some(&c.bin));
    check_recording(
        "mirror-absent-results",
        &o,
        &c,
        &[("spool", c.spool.clone())],
    );
}

#[test]
fn mirror_unwritable_spool_is_a_note_and_leaves_no_temp() {
    let c = Case::new();
    c.results_mirror();
    fs::write(&c.spool, "").unwrap();
    let o = run_case(&mirror_args(&c, &["host-a"]), &c.env(&[]), Some(&c.bin));
    // The `mkdir:` line and the note line go to stderr and the exit is 0.
    check_recording(
        "mirror-unwritable-spool",
        &o,
        &c,
        &[("spool", c.spool.clone())],
    );
    assert_eq!(o.code, 0);
    assert!(o.err.contains("NIXDEPLOY_MIRROR_FAILED"), "{}", o.err);
}

#[test]
fn mirror_spool_uncreatable_prints_mkdir_line_then_note() {
    let c = Case::new();
    c.results_mirror();
    let ro = c.dir.path().join("ro");
    fs::create_dir(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o500)).unwrap();
    let spool = ro.join("spool");
    let mut args = mirror_args(&c, &["host-a"]);
    let pos = args.iter().position(|a| a == "--spool").unwrap();
    args[pos + 1] = spool.to_string_lossy().into_owned();
    let o = run_case(&args, &c.env(&[]), Some(&c.bin));
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o700)).unwrap();
    check_recording("mirror-spool-uncreatable", &o, &c, &[("spool", spool)]);
    assert_eq!(o.code, 0);
    assert!(
        o.err.contains("mkdir: cannot create directory"),
        "{}",
        o.err
    );
}

#[test]
fn lease_refusals_match_goldens_for_each_subcommand() {
    // pin: owner value absent from the call
    for (sub_name, golden) in [
        ("pin", "lease-pin-owner-empty"),
        ("mirror", "lease-mirror-owner-empty"),
        ("plan", "lease-plan-owner-empty"),
    ] {
        let (case, o, trees) = run_lease_case(sub_name, LeaseCase::OwnerEmpty);
        check_recording(golden, &o, &case, &trees);
    }
    // pin: owner record absent
    for (sub_name, golden) in [
        ("pin", "lease-pin-record-absent"),
        ("mirror", "lease-mirror-record-absent"),
        ("plan", "lease-plan-record-absent"),
    ] {
        let (case, o, trees) = run_lease_case(sub_name, LeaseCase::RecordAbsent);
        check_recording(golden, &o, &case, &trees);
    }
    // pin: another owner's record
    for (sub_name, golden) in [
        ("pin", "lease-pin-other-owner"),
        ("mirror", "lease-mirror-other-owner"),
        ("plan", "lease-plan-other-owner"),
    ] {
        let (case, o, trees) = run_lease_case(sub_name, LeaseCase::OtherOwner);
        check_recording(golden, &o, &case, &trees);
    }
}

enum LeaseCase {
    OwnerEmpty,
    RecordAbsent,
    OtherOwner,
}

fn run_lease_case(
    sub: &str,
    kind: LeaseCase,
) -> (Case, common::Outcome, Vec<(&'static str, PathBuf)>) {
    let c = Case::new();
    match kind {
        LeaseCase::OwnerEmpty => {}
        LeaseCase::RecordAbsent => {
            fs::remove_file(c.lock.join("owner")).unwrap();
        }
        LeaseCase::OtherOwner => {
            fs::write(c.lock.join("owner"), "another-owner\n").unwrap();
        }
    }
    c.results_std();
    c.results_mirror();
    fs::write(&c.plan, "plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n").unwrap();
    let mut args: Vec<String> = match sub {
        "pin" => pin_args("pkg-a", HOST_A),
        "mirror" => mirror_args(&c, &["host-a"]),
        _ => apply_args(&c),
    };
    if matches!(kind, LeaseCase::OwnerEmpty) {
        let pos = args.iter().position(|a| a == "--lock-owner").unwrap();
        args.remove(pos);
        args.remove(pos);
    }
    let trees: Vec<(&'static str, PathBuf)> = match sub {
        "pin" => vec![("pins", c.pins.clone())],
        "mirror" => vec![("spool", c.spool.clone())],
        _ => vec![("targets", c.targets.clone())],
    };
    let o = run_case(&args, &c.env(&[]), Some(&c.bin));
    (c, o, trees)
}

/// The mirror temp file starts with `.request.` (the proof the unit tests of
/// the function cover directly, here through the crate).
#[test]
fn mirror_temp_name_starts_with_request_prefix() {
    assert!(cellertools::publish::mirror::mirror_temp_name().starts_with(".request."));
}
