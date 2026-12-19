//! `push` against a fake celler that fails a set number of times (the cases of the script's own test).

mod common;
use common::{run, stub};
use std::fs;

fn fake(dir: &std::path::Path) -> String {
    stub(
        dir,
        "celler",
        "n=$(cat \"$COUNT\" 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > \"$COUNT\"\necho \"$*\" > \"$ARGS\"\n[ \"$n\" -gt \"$FAILS\" ]\n",
    )
    .to_string_lossy()
    .into_owned()
}

fn go(fails: u32, extra: &[(&str, &str)], args: &[&str]) -> (common::Outcome, u32, String) {
    let dir = tempfile::tempdir().unwrap();
    let celler = fake(dir.path());
    let count = dir.path().join("count");
    let argsf = dir.path().join("args");
    let mut env = vec![
        ("CELLER", celler),
        ("COUNT", count.to_string_lossy().into_owned()),
        ("ARGS", argsf.to_string_lossy().into_owned()),
        ("PUSH_BACKOFF", "0".to_owned()),
        ("FAILS", fails.to_string()),
    ];
    for (k, v) in extra {
        env.push((k, (*v).to_owned()));
    }
    let mut full = vec!["push"];
    full.extend_from_slice(args);
    let o = run(&full, &env, None, "");
    let tries = fs::read_to_string(&count)
        .map(|s| s.trim().parse().unwrap())
        .unwrap_or(0);
    let last = fs::read_to_string(&argsf)
        .unwrap_or_default()
        .trim()
        .to_owned();
    (o, tries, last)
}

#[test]
fn first_try_passes_the_arguments_through() {
    let (o, tries, last) = go(0, &[], &["local:ci", "/p/a", "/p/b"]);
    assert_eq!((o.code, tries), (0, 1));
    assert_eq!(last, "push local:ci /p/a /p/b");
}

#[test]
fn success_on_the_third_try() {
    let (o, tries, _) = go(2, &[], &["local:ci", "/p/a"]);
    assert_eq!((o.code, tries), (0, 3), "{}", o.err);
    assert!(o
        .err
        .contains("push to local:ci failed (try 1 of 4); retrying in 0s"));
}

#[test]
fn soft_fail_after_four_tries_names_the_paths() {
    let (o, tries, _) = go(9, &[], &["local:ci", "/p/a"]);
    assert_eq!((o.code, tries), (0, 4));
    assert!(
        o.err
            .contains("celler-push-retry: push to local:ci failed 4 times; paths not cached: /p/a"),
        "{}",
        o.err
    );
}

#[test]
fn hard_fail_with_the_status_asked_for() {
    let (o, tries, _) = go(9, &[("PUSH_FAIL_STATUS", "1")], &["local:fleet", "/p/a"]);
    assert_eq!((o.code, tries), (1, 4));
}

#[test]
fn attempts_are_a_setting() {
    let (o, tries, _) = go(
        9,
        &[("PUSH_ATTEMPTS", "2"), ("PUSH_FAIL_STATUS", "3")],
        &["local:ci", "/p/a", "/p/b"],
    );
    assert_eq!((o.code, tries), (3, 2));
    assert!(o
        .err
        .contains("failed 2 times; paths not cached: /p/a /p/b"));
}

#[test]
fn usage_is_status_two() {
    let (o, tries, _) = go(0, &[], &["local:ci"]);
    assert_eq!((o.code, tries), (2, 0));
    assert!(o
        .err
        .contains("usage: celler-push-retry SERVER:CACHE PATH..."));
}
