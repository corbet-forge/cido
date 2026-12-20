//! The publication records (slice 1): `record`, `foreign-hostname`, `descriptor`,
//! `targets-hosts`, `targets-planes` and `partial` against the goldens made once from the
//! old shell (`tests/publication/regen.sh`, outputs under `tests/publication/golden/`).
//! The tests run the real binary; for `record --target` a stub `nix` on PATH cats a fixture
//! closure, as `tests/common/mod.rs` stubs other programs.

mod common;
use common::{run, stub};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/publication/golden")
        .join(name)
}

fn read_golden(name: &str) -> String {
    fs::read_to_string(golden(name)).unwrap_or_else(|e| panic!("golden {name}: {e}"))
}

/// The invented artifact record of the goldens (`regen.sh` builds the same value with jq).
fn artifact_json() -> &'static str {
    r#"{
  "target": "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a",
  "narHash": "sha256-root=",
  "closureDigest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "provenance": {
    "source": {"repository": "https://example.invalid/infra", "revision": "0123456789abcdef0123456789abcdef01234567", "lockDigest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
    "builder": {"id": "builder/x86_64-linux", "nixVersion": "nix (Determinate Nix rolling) 2.35.1", "storeVersion": "2.35.1"}
  },
  "requirements": {"system": "x86_64-linux", "minimumStoreVersion": "2.18.0"}
}"#
}

fn fact_env() -> Vec<(&'static str, String)> {
    vec![
        (
            "NIXDEPLOY_SOURCE_REPOSITORY",
            "https://example.invalid/infra".to_owned(),
        ),
        (
            "NIXDEPLOY_SOURCE_REVISION",
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
        ),
        (
            "NIXDEPLOY_SOURCE_LOCK_DIGEST",
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        ),
        ("NIXDEPLOY_BUILDER_ID", "builder/x86_64-linux".to_owned()),
        (
            "NIXDEPLOY_BUILDER_NIX_VERSION",
            "nix (Determinate Nix rolling) 2.35.1".to_owned(),
        ),
        ("NIXDEPLOY_BUILDER_STORE_VERSION", "2.35.1".to_owned()),
        ("NIXDEPLOY_ARTIFACT_SYSTEM", "x86_64-linux".to_owned()),
        ("NIXDEPLOY_MINIMUM_STORE_VERSION", "2.18.0".to_owned()),
        ("NIXDEPLOY_STORE_ROOT", "/nix/store".to_owned()),
    ]
}

/// A stub `nix` that cats the fixture closure (the fictional store paths of the goldens).
fn stub_nix(dir: &Path) -> PathBuf {
    let host_a = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a";
    let host_b = "/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b";
    let dep = "/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-dep";
    let closure = format!(
        "{{\"{host_a}\": {{\"deriver\": \"{host_a}.drv\", \"narHash\": \"sha256-root=\", \"references\": [\"{dep}\", \"{host_a}\"]}}, \"{host_b}\": {{\"deriver\": \"{host_b}.drv\", \"narHash\": \"sha256-other=\", \"references\": [\"{host_b}\", \"{dep}\"]}}, \"{dep}\": {{\"deriver\": \"{dep}.drv\", \"narHash\": \"sha256-dep=\", \"references\": []}}}}"
    );
    let fixture = dir.join("closure.json");
    fs::write(&fixture, closure).unwrap();
    stub(
        dir,
        "nix",
        &format!("exec cat -- \"{}\"", fixture.display()),
    )
}

fn record_fresh(dir: &Path, extra: &[&str]) -> (common::Outcome, PathBuf) {
    let targets = dir.join("targets.json");
    fs::write(&targets, "{}\n").unwrap();
    let mut args = vec![
        "record",
        "--targets-file",
        targets.to_str().unwrap(),
        "--artifact-json",
        artifact_json(),
    ];
    args.extend_from_slice(extra);
    let o = run(&args, &fact_env(), None, "");
    (o, targets)
}

#[test]
fn targets_file_main_scenario() {
    let dir = tempfile::tempdir().unwrap();
    let (o, targets) = record_fresh(
        dir.path(),
        &[
            "--host",
            "host-server",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--boot-mode",
            "managed",
            "--rescue-artifact-json",
            artifact_json(),
        ],
    );
    assert_eq!(o.code, 0, "{}", o.err);
    // then the other three calls of the old test's shape, in sequence
    let step = |extra: &[&str]| {
        let mut args = vec![
            "record",
            "--targets-file",
            targets.to_str().unwrap(),
            "--artifact-json",
            artifact_json(),
        ];
        args.extend_from_slice(extra);
        let o = run(&args, &fact_env(), None, "");
        assert_eq!(o.code, 0, "{}", o.err);
    };
    step(&[
        "--host",
        "host-b",
        "--plane",
        "system-manager",
        "--backend",
        "system-manager",
        "--boot-mode",
        "managed",
        "--rescue-artifact-json",
        artifact_json(),
    ]);
    step(&[
        "--host",
        "host-a",
        "--plane",
        "system-manager",
        "--backend",
        "system-manager",
        "--boot-mode",
        "none",
    ]);
    step(&[
        "--host",
        "host-b",
        "--plane",
        "home-manager",
        "--backend",
        "home-manager",
        "--identity",
        "user-a",
    ]);
    assert_eq!(
        fs::read_to_string(&targets).unwrap(),
        read_golden("targets-main.json")
    );
}

#[test]
fn targets_file_variants() {
    let cases: &[(&str, &[&str])] = &[
        (
            "targets-managed-norescue.json",
            &[
                "--host",
                "host-server",
                "--plane",
                "nixos",
                "--backend",
                "nixos",
                "--boot-mode",
                "managed",
            ],
        ),
        (
            "targets-boot-none.json",
            &[
                "--host",
                "host-a",
                "--plane",
                "system-manager",
                "--backend",
                "system-manager",
                "--boot-mode",
                "none",
            ],
        ),
        (
            "targets-identity.json",
            &[
                "--host",
                "host-b",
                "--plane",
                "home-manager",
                "--backend",
                "home-manager",
                "--identity",
                "user-a",
            ],
        ),
    ];
    for (golden_name, extra) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (o, targets) = record_fresh(dir.path(), extra);
        assert_eq!(o.code, 0, "{golden_name}: {}", o.err);
        assert_eq!(
            fs::read_to_string(&targets).unwrap(),
            read_golden(golden_name),
            "{golden_name}"
        );
    }
}

#[test]
fn targets_file_two_hosts_and_insertion_order() {
    let dir = tempfile::tempdir().unwrap();
    // two hosts
    let two = dir.path().join("two.json");
    fs::write(&two, "{}\n").unwrap();
    for host in ["host-a", "host-b"] {
        let o = run(
            &[
                "record",
                "--targets-file",
                two.to_str().unwrap(),
                "--host",
                host,
                "--plane",
                "nixos",
                "--backend",
                "nixos",
                "--boot-mode",
                "managed",
                "--artifact-json",
                artifact_json(),
                "--rescue-artifact-json",
                artifact_json(),
            ],
            &fact_env(),
            None,
            "",
        );
        assert_eq!(o.code, 0, "{}", o.err);
    }
    assert_eq!(
        fs::read_to_string(&two).unwrap(),
        read_golden("targets-two-hosts.json")
    );

    // recorded in two different host orders: the file order follows insertion
    for (order, golden_name) in [
        (["host-a", "host-b"], "targets-order-ab.json"),
        (["host-b", "host-a"], "targets-order-ba.json"),
    ] {
        let f = dir.path().join(format!("order-{golden_name}"));
        fs::write(&f, "{}\n").unwrap();
        for host in order {
            let o = run(
                &[
                    "record",
                    "--targets-file",
                    f.to_str().unwrap(),
                    "--host",
                    host,
                    "--plane",
                    "system-manager",
                    "--backend",
                    "system-manager",
                    "--boot-mode",
                    "none",
                    "--artifact-json",
                    artifact_json(),
                ],
                &fact_env(),
                None,
                "",
            );
            assert_eq!(o.code, 0, "{}", o.err);
        }
        assert_eq!(fs::read_to_string(&f).unwrap(), read_golden(golden_name));
    }
}

#[test]
fn record_via_target_matches_golden() {
    let dir = tempfile::tempdir().unwrap();
    stub_nix(dir.path());
    let targets = dir.path().join("targets.json");
    fs::write(&targets, "{}\n").unwrap();
    let host_a = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a";
    let o = run(
        &[
            "record",
            "--targets-file",
            targets.to_str().unwrap(),
            "--host",
            "host-server",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--boot-mode",
            "managed",
            "--target",
            host_a,
            "--rescue-target",
            host_a,
        ],
        &fact_env(),
        Some(dir.path()),
        "",
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(
        fs::read_to_string(&targets).unwrap(),
        read_golden("targets-via-target.json")
    );
}

fn descriptor_case(name: &str, extra: &[&str], expected_base: &str) {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("request.json");
    let mut args = vec![
        "descriptor",
        "--output",
        out.to_str().unwrap(),
        "--targets",
        "/nix/store/dddddddddddddddddddddddddddddddd-targets.json",
        "--expected-base",
        expected_base,
        "--built-at",
        "2001-08-12T08:00:00Z",
    ];
    args.extend_from_slice(extra);
    let o = run(&args, &fact_env(), None, "");
    assert_eq!(o.code, 0, "{name}: {}", o.err);
    assert_eq!(
        fs::read(&out).unwrap(),
        fs::read(golden(&format!("request-{name}.json"))).unwrap(),
        "{name}"
    );
    let id_file = read_golden(&format!("request-{name}.id"));
    assert_eq!(o.out, id_file, "{name} printed id");
    assert_eq!(
        fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o444,
        "{name} mode"
    );
}

#[test]
fn descriptor_goldens() {
    descriptor_case("full", &[], "none");
    descriptor_case("partial-host", &["--hosts", "host-b"], "none");
    descriptor_case("partial-plane", &["--planes", "nixos"], "none");
    descriptor_case("base", &[], &format!("sha256:{}", "c".repeat(64)));
    // partial by exclusion: hosts/planes from the targets file, newline-separated
    let dir = tempfile::tempdir().unwrap();
    let targets = golden("targets-main.json");
    let hosts = run(&["targets-hosts", targets.to_str().unwrap()], &[], None, "");
    let planes = run(
        &["targets-planes", targets.to_str().unwrap()],
        &[],
        None,
        "",
    );
    assert_eq!(hosts.code, 0, "{}", hosts.err);
    assert_eq!(planes.code, 0, "{}", planes.err);
    descriptor_case(
        "partial-exclude",
        &["--hosts", &hosts.out, "--planes", &planes.out],
        "none",
    );
    let _ = dir;
}

#[test]
fn descriptor_multiline_selectors() {
    let hosts = read_golden("request-multiline.hosts");
    let planes = read_golden("request-multiline.planes");
    descriptor_case(
        "multiline",
        &["--hosts", &hosts, "--planes", &planes],
        "none",
    );
}

fn refusal_line(name: &str) -> (i32, String) {
    let text = read_golden("refusals.txt");
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(name) {
            let rest = rest.trim();
            let code: i32 = rest
                .strip_prefix("exit=")
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(-1);
            let stderr = rest.split("stderr=").nth(1).unwrap_or("").to_owned();
            return (code, stderr);
        }
    }
    panic!("refusal {name} not in refusals.txt");
}

#[test]
fn refusals_match_goldens() {
    let dir = tempfile::tempdir().unwrap();
    let targets = dir.path().join("targets.json");
    fs::write(&targets, "{}\n").unwrap();
    let t = targets.to_str().unwrap().to_owned();
    let out = dir.path().join("out.json");
    let out_s = out.to_str().unwrap().to_owned();

    // boot: missing declaration for a nixos backend (old :117-120)
    let (code, stderr) = refusal_line("boot-missing");
    let o = run(
        &[
            "record",
            "--targets-file",
            &t,
            "--host",
            "missing",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--artifact-json",
            artifact_json(),
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));

    // boot: a home-manager artifact with boot authority (old :121-125)
    let (code, stderr) = refusal_line("boot-foreign");
    let o = run(
        &[
            "record",
            "--targets-file",
            &t,
            "--host",
            "user",
            "--plane",
            "home-manager",
            "--backend",
            "home-manager",
            "--identity",
            "user-a",
            "--boot-mode",
            "none",
            "--artifact-json",
            artifact_json(),
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));

    // boot: an unmanaged artifact carrying a rescue (old :126-130)
    let (code, stderr) = refusal_line("boot-unmanaged-rescue");
    let o = run(
        &[
            "record",
            "--targets-file",
            &t,
            "--host",
            "unmanaged",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--boot-mode",
            "none",
            "--artifact-json",
            artifact_json(),
            "--rescue-artifact-json",
            artifact_json(),
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));

    // descriptor: a non-store targets path (old :111-115), silent
    let (code, stderr) = refusal_line("descriptor-relative");
    let o = run(
        &[
            "descriptor",
            "--output",
            &out_s,
            "--targets",
            "relative",
            "--expected-base",
            "none",
            "--built-at",
            "2001-08-12T08:00:00Z",
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));

    // descriptor: a short base, silent
    let (code, stderr) = refusal_line("descriptor-short-base");
    let o = run(
        &[
            "descriptor",
            "--output",
            &out_s,
            "--targets",
            "/nix/store/dddddddddddddddddddddddddddddddd-targets.json",
            "--expected-base",
            "sha256:abc",
            "--built-at",
            "2001-08-12T08:00:00Z",
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));

    // descriptor: a malformed built-at, silent
    let (code, stderr) = refusal_line("descriptor-bad-built-at");
    let o = run(
        &[
            "descriptor",
            "--output",
            &out_s,
            "--targets",
            "/nix/store/dddddddddddddddddddddddddddddddd-targets.json",
            "--expected-base",
            "none",
            "--built-at",
            "2001-08-12 08:00:00",
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));
}

#[test]
fn foreign_hostname_goldens() {
    let env: Vec<(&str, String)> = vec![
        (
            "NIXDEPLOY_FOREIGN_HOSTNAMES",
            "laptop=host-laptop desk=desk".to_owned(),
        ),
        ("NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES", String::new()),
    ];
    let o = run(&["foreign-hostname", "laptop"], &env, None, "");
    assert_eq!((o.code, o.out.as_str()), (0, "host-laptop\n"));
    let o = run(&["foreign-hostname", "desk"], &env, None, "");
    assert_eq!((o.code, o.out.as_str()), (0, "desk\n"));
    let (code, stderr) = refusal_line("foreign-unknown");
    let o = run(&["foreign-hostname", "unknown"], &env, None, "");
    assert_eq!((o.code, o.err.trim().to_owned()), (code, stderr));
    // legacy not found: nothing, exit 0
    let o = run(&["foreign-hostname", "--legacy", "laptop"], &env, None, "");
    assert_eq!((o.code, o.out.as_str(), o.err.as_str()), (0, "", ""));
    let env2: Vec<(&str, String)> = vec![(
        "NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES",
        "laptop=old-laptop".to_owned(),
    )];
    let o = run(&["foreign-hostname", "--legacy", "laptop"], &env2, None, "");
    assert_eq!((o.code, o.out.as_str()), (0, "old-laptop\n"));
}

#[test]
fn targets_hosts_and_planes() {
    let targets = golden("targets-main.json");
    let o = run(&["targets-hosts", targets.to_str().unwrap()], &[], None, "");
    assert_eq!(
        (o.code, o.out.as_str()),
        (0, "host-a\nhost-b\nhost-server\n")
    );
    let o = run(
        &["targets-planes", targets.to_str().unwrap()],
        &[],
        None,
        "",
    );
    assert_eq!(
        (o.code, o.out.as_str()),
        (0, "home-manager\nnixos\nsystem-manager\n")
    );
    // empty targets file: nothing, exit 0 (jq `keys[]` on `{}` prints nothing)
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.json");
    fs::write(&empty, "{}\n").unwrap();
    let o = run(&["targets-hosts", empty.to_str().unwrap()], &[], None, "");
    assert_eq!((o.code, o.out.as_str()), (0, ""));
    let o = run(&["targets-planes", empty.to_str().unwrap()], &[], None, "");
    assert_eq!((o.code, o.out.as_str()), (0, ""));
}

#[test]
fn partial_rule() {
    let o = run(&["partial"], &[], None, "");
    assert_eq!(o.code, 1);
    for var in [
        "NIXDEPLOY_HOSTS",
        "NIXDEPLOY_PLANES",
        "NIXDEPLOY_EXCLUDE_TARGETS",
    ] {
        let env: Vec<(&str, String)> = vec![(var, "x".to_owned())];
        let o = run(&["partial"], &env, None, "");
        assert_eq!(o.code, 0, "{var}");
        let env_empty: Vec<(&str, String)> = vec![(var, String::new())];
        let o = run(&["partial"], &env_empty, None, "");
        assert_eq!(o.code, 1, "{var} empty");
    }
}

#[test]
fn missing_build_fact_refusal() {
    // Review fix 2: the old text carries the shell's prefix (`<script>: line N: VAR: ...`),
    // so only the part from `NIXDEPLOY_X:` to the end of the line is compared.
    let dir = tempfile::tempdir().unwrap();
    let targets = dir.path().join("targets.json");
    fs::write(&targets, "{}\n").unwrap();
    let mut env = fact_env();
    env.retain(|(k, _)| *k != "NIXDEPLOY_SOURCE_REVISION");
    let o = run(
        &[
            "record",
            "--targets-file",
            targets.to_str().unwrap(),
            "--host",
            "host-a",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--target",
            "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a",
        ],
        &env,
        Some(dir.path()),
        "",
    );
    assert_eq!(o.code, 1);
    assert!(
        o.err
            .contains("NIXDEPLOY_SOURCE_REVISION: missing source revision"),
        "{}",
        o.err
    );
    // a non-store path is refused before the facts are read
    let o = run(
        &[
            "record",
            "--targets-file",
            targets.to_str().unwrap(),
            "--host",
            "host-a",
            "--plane",
            "nixos",
            "--backend",
            "nixos",
            "--target",
            "/elsewhere/x",
        ],
        &fact_env(),
        Some(dir.path()),
        "",
    );
    assert_eq!(o.code, 1);
    assert!(
        o.err
            .contains("nixdeploy: refusing non-store artifact: /elsewhere/x"),
        "{}",
        o.err
    );
}

#[test]
fn descriptor_refuses_non_ascii() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.json");
    let o = run(
        &[
            "descriptor",
            "--output",
            out.to_str().unwrap(),
            "--targets",
            "/nix/store/dddddddddddddddddddddddddddddddd-targets.json",
            "--expected-base",
            "none",
            "--built-at",
            "2001-08-12T08:00:00Z",
            "--hosts",
            "höst-a",
        ],
        &fact_env(),
        None,
        "",
    );
    assert_eq!(o.code, 1);
    assert!(o.err.contains("höst-a"), "{}", o.err);
    assert!(!out.exists());
}

#[test]
fn worker_accepts_every_golden_request() {
    // The worker proof of brief point 6, run here only when both worker copies are handed
    // over by path through the environment; the script is also run directly from the shell.
    let workers = [
        std::env::var("NIXDEPLOY_WORKER_INFRA").ok(),
        std::env::var("NIXDEPLOY_WORKER_CDPL").ok(),
    ];
    if workers.iter().all(Option::is_none) {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/publication/worker-accepts.py");
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    fs::create_dir_all(&store).unwrap();
    let names = [
        "request-full.json",
        "request-partial-host.json",
        "request-partial-plane.json",
        "request-partial-exclude.json",
        "request-base.json",
        "request-multiline.json",
    ];
    for worker in workers.into_iter().flatten() {
        for name in names {
            let _exec = common::exec_lock();
            let status = std::process::Command::new("python3")
                .arg("-I")
                .arg(&script)
                .arg(&worker)
                .arg(golden(name))
                .arg(&store)
                .status()
                .unwrap();
            assert!(status.success(), "{worker} {name}: {status}");
        }
        // Negative control: hosts unsorted. Build it with the binary, then check with the
        // worker script (which recomputes the id, so only the sort rule can refuse it).
        let bad = dir
            .path()
            .join(format!("request-bad-{}.json", std::process::id()));
        let o = run(
            &[
                "descriptor",
                "--output",
                bad.to_str().unwrap(),
                "--targets",
                "/nix/store/dddddddddddddddddddddddddddddddd-targets.json",
                "--expected-base",
                "none",
                "--built-at",
                "2001-08-12T08:00:00Z",
                "--hosts",
                "host-b host-a",
            ],
            &fact_env(),
            None,
            "",
        );
        assert_eq!(o.code, 0, "{}", o.err);
        let _exec = common::exec_lock();
        let status = std::process::Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg(&worker)
            .arg(&bad)
            .arg(&store)
            .status()
            .unwrap();
        assert_eq!(
            status.code(),
            Some(1),
            "{worker} unsorted hosts must be refused"
        );
    }
}

// An empty --boot-mode, --rescue-target or --rescue-artifact-json is the flag absent, as the old
// positional functions read it (`boot_mode="${7:-}"`, `[ -n "$rescue_target" ]`): a caller that forwards
// the old positional values gets the same file as without the flag.
#[test]
fn empty_optional_flags_are_absent() {
    let base: &[&str] = &[
        "--host",
        "host-b",
        "--plane",
        "home-manager",
        "--backend",
        "home-manager",
        "--identity",
        "user-a",
    ];
    for flag in ["--boot-mode", "--rescue-target", "--rescue-artifact-json"] {
        let dir = tempfile::tempdir().unwrap();
        let mut extra = base.to_vec();
        extra.extend_from_slice(&[flag, ""]);
        let (o, targets) = record_fresh(dir.path(), &extra);
        assert_eq!(o.code, 0, "{flag} \"\": {}", o.err);
        assert_eq!(
            fs::read_to_string(&targets).unwrap(),
            read_golden("targets-identity.json"),
            "{flag} \"\""
        );
    }
}

// jq's `.[$host].planes[$plane] = ...` creates a missing or null host and planes, and fails on any other
// value there; the old function then returns 1 and the file is left as it was.
#[test]
fn a_host_or_planes_that_is_not_an_object_is_refused() {
    for (before, ok) in [
        ("{\"host-a\": null}\n", true),
        ("{\"host-a\": {\"planes\": null}}\n", true),
        ("{\"host-a\": \"text\"}\n", false),
        ("{\"host-a\": [1]}\n", false),
        ("{\"host-a\": {\"planes\": 3}}\n", false),
        ("{\"host-a\": {\"planes\": [\"x\"]}}\n", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let targets = dir.path().join("targets.json");
        fs::write(&targets, before).unwrap();
        let args = [
            "record",
            "--targets-file",
            targets.to_str().unwrap(),
            "--artifact-json",
            artifact_json(),
            "--host",
            "host-a",
            "--plane",
            "system-manager",
            "--backend",
            "system-manager",
        ];
        let o = run(&args, &fact_env(), None, "");
        if ok {
            assert_eq!(o.code, 0, "{before}: {}", o.err);
        } else {
            assert_eq!(o.code, 1, "{before}");
            assert_eq!(
                fs::read_to_string(&targets).unwrap(),
                before,
                "{before}: file unchanged"
            );
        }
    }
}
