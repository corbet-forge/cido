//! Every command that acts refuses what it does not know (exit 2, nothing done), and an input file that cannot be read
//! ends the run with exit 1 and a line naming it; it is never taken for an empty one.

mod common;
use common::{run, stub, Outcome};
use std::fs;
use std::path::{Path, PathBuf};

struct Case {
    root: tempfile::TempDir,
}

impl Case {
    /// A writer lease of `owner`, a targets file, a results file, a plan that pins one package, and stubs that log
    /// their own call.
    fn new() -> Case {
        let c = Case {
            root: tempfile::tempdir().unwrap(),
        };
        for d in ["lock", "bin"] {
            fs::create_dir(c.path(d)).unwrap();
        }
        fs::write(c.path("lock/owner"), "owner\n").unwrap();
        fs::write(c.path("targets"), "{}\n").unwrap();
        fs::write(c.path("results"), "pkg-a|pkg a|/nix/store/1-pkg-a\n").unwrap();
        fs::write(c.path("plan"), "package|pkg-a|-|-|-|-|pkg-a|-\n").unwrap();
        fs::write(c.path("token"), "token\n").unwrap();
        for name in ["celler", "nix", "nix-store", "curl"] {
            stub(&c.path("bin"), name, "echo \"$0 $*\" >> \"$CALLS\"\n");
        }
        c
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn s(&self, name: &str) -> String {
        self.path(name).to_string_lossy().into_owned()
    }

    fn run(&self, args: &[&str], extra: &[(&str, String)], stdin: &str) -> Outcome {
        let mut env = vec![
            ("FLEET_CACHE_LOCK", self.s("lock")),
            ("NIXDEPLOY_CACHE_PIN_DIR", self.s("pins")),
            ("CALLS", self.s("calls")),
        ];
        env.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        run(args, &env, Some(&self.path("bin")), stdin)
    }

    fn untouched(&self) -> bool {
        !Path::new(&self.path("calls")).exists() && !self.path("pins").exists()
    }
}

fn apply(c: &Case, plan: &str, results: &str, targets: &str) -> Outcome {
    let (plan, results, targets) = (c.s(plan), c.s(results), c.s(targets));
    c.run(
        &[
            "apply-plan",
            "--plan",
            &plan,
            "--results",
            &results,
            "--targets",
            &targets,
            "--lock-owner",
            "owner",
        ],
        &[],
        "",
    )
}

#[test]
fn apply_plan_needs_its_three_files_named() {
    let c = Case::new();
    let (plan, results, targets) = (c.s("plan"), c.s("results"), c.s("targets"));
    let all = [
        ["--plan", plan.as_str()],
        ["--results", results.as_str()],
        ["--targets", targets.as_str()],
    ];
    for left_out in 0..3 {
        let mut args = vec!["apply-plan", "--lock-owner", "owner"];
        for (i, pair) in all.iter().enumerate() {
            if i != left_out {
                args.extend(pair);
            }
        }
        let o = c.run(&args, &[], "");
        assert_eq!(o.code, 2, "without {}: {}", all[left_out][0], o.err);
        assert!(
            o.err.starts_with("usage: cellertools apply-plan"),
            "{}",
            o.err
        );
        let empty = format!("{}=", all[left_out][0]);
        args.push(&empty);
        assert_eq!(c.run(&args, &[], "").code, 2, "empty {empty}");
    }
    assert!(c.untouched());
}

#[test]
fn apply_plan_does_not_read_an_unreadable_file_as_empty() {
    let c = Case::new();
    let plane = "plane|h|p|home-manager|-|-|pkg-a|-\n";
    fs::write(
        c.path("plan"),
        format!("package|pkg-a|-|-|-|-|pkg-a|-\n{plane}"),
    )
    .unwrap();
    fs::create_dir(c.path("dir")).unwrap();
    fs::write(c.path("latin1"), [b'p', 0xe9, b'\n']).unwrap();
    for bad in ["missing", "dir", "latin1"] {
        for (plan, results, targets) in [
            (bad, "results", "targets"),
            ("plan", bad, "targets"),
            ("plan", "results", bad),
        ] {
            let o = apply(&c, plan, results, targets);
            assert_eq!(o.code, 1, "{plan} {results} {targets}: {}", o.err);
            assert!(o.err.contains(&c.s(bad)), "{}", o.err);
            assert!(c.untouched(), "{plan} {results} {targets}");
        }
    }
    let o = apply(&c, "plan", "results", "token");
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(o.err.contains("not a JSON object"), "{}", o.err);
    assert!(c.untouched());
}

/// A build of packages alone writes no targets file; its packages are pinned all the same.
#[test]
fn apply_plan_of_packages_alone_needs_no_targets_file() {
    let c = Case::new();
    let o = apply(&c, "plan", "results", "missing");
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(c.path("pins/pkg-a").is_file());
}

#[test]
fn push_realized_and_seed_refuse_what_they_do_not_know() {
    let c = Case::new();
    let (results, token, client) = (c.s("results"), c.s("token"), c.s("bin/celler"));
    let push = [
        "push-realized",
        "--results",
        &results,
        "--url",
        "http://cache.invalid",
        "--cache",
        "a:b",
        "--token-file",
        &token,
        "--client",
        &client,
        "--lock-owner",
        "owner",
    ];
    let seed = [
        "seed",
        "--flake",
        "flake",
        "--url",
        "http://cache.invalid",
        "--cache",
        "a:b",
        "--token-file",
        &token,
        "--client",
        &client,
    ];
    for command in [&push[..], &seed[..]] {
        for extra in [&["--dry-run"][..], &["stray"], &["--lock-owner"]] {
            let args: Vec<&str> = command.iter().chain(extra).copied().collect();
            let o = c.run(&args, &[], "");
            assert_eq!(o.code, 2, "{args:?}: {}", o.err);
            assert!(o.err.starts_with("usage: cellertools"), "{}", o.err);
            assert!(c.untouched(), "{args:?}");
        }
    }
    // `--name=value` is the same option, as for the other commands.
    let joined = [
        "push-realized".to_owned(),
        format!("--results={results}"),
        "--url=http://cache.invalid".to_owned(),
        "--cache=a:b".to_owned(),
        format!("--token-file={token}"),
        format!("--client={client}"),
        "--lock-owner=owner".to_owned(),
    ];
    let args: Vec<&str> = joined.iter().map(String::as_str).collect();
    let o = c.run(&args, &[], "");
    assert_eq!(o.code, 0, "{}", o.err);
}

#[test]
fn the_commands_without_options_refuse_arguments() {
    let c = Case::new();
    for args in [
        &["fleetsync", "--dry-run"][..],
        &["fleetmirror", "--help"],
        &["mirrorpush", "a:b", "--dry-run"],
        &["mirrorpush", "--dry-run"],
        &["mirror-request", "--results", "r", "-n", "h1"],
        &["foreign-hostname", "--dry-run"],
        &["foreign-hostname", "--legacy", "--dry-run"],
    ] {
        let o = c.run(args, &[], "/nix/store/1-pkg-a\n");
        assert_eq!(o.code, 2, "{args:?}: {}", o.err);
        assert!(o.err.contains("usage:"), "{args:?}: {}", o.err);
        assert!(c.untouched(), "{args:?}");
    }
}

#[test]
fn an_unreadable_targets_file_is_named() {
    let c = Case::new();
    let missing = c.s("missing");
    for args in [
        &["targets-hosts", missing.as_str()][..],
        &["targets-planes", &missing],
        &[
            "record",
            "--targets-file",
            &missing,
            "--host",
            "h",
            "--plane",
            "p",
            "--backend",
            "home-manager",
            "--artifact-json",
            "{}",
        ],
    ] {
        let o = c.run(args, &[], "");
        assert_eq!(o.code, 1, "{args:?}: {}", o.err);
        assert!(o.err.contains(&missing), "{args:?}: {}", o.err);
    }
}
