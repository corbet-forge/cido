//! `push-realized` and `seed` against stub `celler` and `nix` programs, compared
//! with the recordings the old shell made (`publication/regen-push.sh`, goldens in
//! `publication/golden-push/`). The stubs append one line per call (argv
//! space-joined, the config dir replaced by `<CONFIG>`) and copy the config text;
//! the token value is never read by cellertools and reaches no argv.

mod common;
use common::{run, stub};
use std::fs;
use std::path::{Path, PathBuf};

const FLAKE: &str = "git+file:///some/repo?rev=0123456789abcdef0123456789abcdef01234567&shallow=1";
const URL: &str = "http://cache.invalid:8080";
const TOKEN_VALUE: &str = "secret-token-value";

struct Fixture {
    dir: tempfile::TempDir,
    bin: PathBuf,
    log: PathBuf,
    config_copy: PathBuf,
    lock: PathBuf,
    token: PathBuf,
    results: PathBuf,
    credentials: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::in_dir(tempfile::tempdir().unwrap())
    }

    /// A fixture whose paths have the same length on every machine: where `xargs` ends a batch depends on the size
    /// of the environment, which holds these paths, so a recording of two batches cannot sit below `TMPDIR`.
    fn short() -> Fixture {
        Fixture::in_dir(
            tempfile::Builder::new()
                .prefix("ct")
                .tempdir_in("/tmp")
                .unwrap(),
        )
    }

    fn in_dir(dir: tempfile::TempDir) -> Fixture {
        let root = dir.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let log = root.join("calls.log");
        let config_copy = root.join("config.copy");
        let celler_body = r#"{
  printf 'celler'
  for a in "$@"; do printf ' %s' "$a"; done
  printf ' xdg=<CONFIG>\n'
  printf 'env:'
  env | while IFS='=' read -r n _v; do
    case "$n" in
      CALL_LOG|CONFIG_COPY|STUB_*|XDG_CONFIG_HOME|PATH) printf ' %s' "$n" ;;
    esac
  done | sort | tr '\n' ' ' | sed 's/ $//'
  printf '\n'
} >> "$CALL_LOG"
if [ -n "${XDG_CONFIG_HOME:-}" ]; then
  printf '%s\n' "--- config begin" >> "$CONFIG_COPY"
  cat "$XDG_CONFIG_HOME/celler/config.toml" >> "$CONFIG_COPY"
  printf '%s\n' "--- config end" >> "$CONFIG_COPY"
fi
exit "${STUB_CELLER_RC:-0}"
"#;
        stub(&bin, "celler", celler_body);
        let nix_body = r#"{
  printf 'nix'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$CALL_LOG"
case "$1 ${2:-}" in
  "flake archive")
    printf '%s\n' "$STUB_ARCHIVE_JSON"
    ;;
  "build --no-link")
    printf '%s\n' "$STUB_BUILD_OUT"
    ;;
  "path-info --store")
    case " $* " in
      *"${STUB_VERIFY_FAIL:-__never__}"*) exit 1 ;;
    esac
    ;;
esac
exit "${STUB_NIX_RC:-0}"
"#;
        stub(&bin, "nix", nix_body);
        // The installable build lands the client at <out>/bin/celler.
        let out_bin = root.join("out/bin");
        fs::create_dir_all(&out_bin).unwrap();
        common::install_exec(
            &out_bin.join("celler"),
            &fs::read(bin.join("celler")).unwrap(),
        );
        let lock = root.join("lock");
        fs::create_dir(&lock).unwrap();
        fs::write(lock.join("owner"), "lock-owner-1\n").unwrap();
        let token = root.join("celler.token");
        fs::write(&token, format!("{TOKEN_VALUE}\n")).unwrap();
        let results = root.join("results");
        fs::write(
            &results,
            "id-a|label a|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a\n\
             id-b|label b|/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b\n\
             id-c|label c|/nix/store/cccccccccccccccccccccccccccccccc-pkg-c\n",
        )
        .unwrap();
        let credentials = root.join("credentials");
        fs::create_dir(&credentials).unwrap();
        fs::write(credentials.join("celler.token"), format!("{TOKEN_VALUE}\n")).unwrap();
        Fixture {
            dir,
            bin,
            log,
            config_copy,
            lock,
            token,
            results,
            credentials,
        }
    }

    fn env(&self, extra: &[(&str, String)]) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = vec![
            ("CALL_LOG".into(), self.log.to_string_lossy().into_owned()),
            (
                "CONFIG_COPY".into(),
                self.config_copy.to_string_lossy().into_owned(),
            ),
            (
                "STUB_ARCHIVE_JSON".into(),
                "{\"version\":1,\"nodes\":{\"root\":{\"path\":\"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a\"},\"nixpkgs\":{\"locked\":{\"path\":\"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b\"},\"inputs\":[\"/nix/store/cccccccccccccccccccccccccccccccc-pkg-c\"]},\"duplicate\":{\"path\":\"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b\"}}}"
                    .to_owned(),
            ),
            (
                "STUB_BUILD_OUT".into(),
                self.dir.path().join("out").to_string_lossy().into_owned(),
            ),
            ("STUB_CELLER_RC".into(), "0".into()),
            ("STUB_VERIFY_FAIL".into(), String::new()),
            (
                "STUB_CONFIG_PATHS".into(),
                format!(
                    "{} {}",
                    self.token.display(),
                    self.results.display()
                ),
            ),
            ("FLEET_CACHE_LOCK".into(), self.lock.to_string_lossy().into_owned()),
            ("TMPDIR".into(), self.dir.path().to_string_lossy().into_owned()),
        ];
        for (k, v) in extra {
            env.push(((*k).to_owned(), v.clone()));
        }
        env
    }

    fn recorded(&self, o: &common::Outcome) -> String {
        let work = self.dir.path().to_string_lossy();
        let calls = fs::read_to_string(&self.log).unwrap_or_default();
        let mut clean = String::new();
        for line in calls.lines() {
            let line = line.replace(
                &format!("{} ", self.bin.join("celler").display()),
                "celler ",
            );
            let line = line.replace(
                &format!("{} ", self.dir.path().join("out/bin/celler").display()),
                "celler ",
            );
            let line = line.replace(&format!("{} ", self.bin.join("nix").display()), "nix ");
            clean.push_str(&line);
            clean.push('\n');
        }
        let mut s = format!(
            "exit={}\n--- stdout\n{}--- stderr\n{}--- calls\n{}",
            o.code, o.out, o.err, clean
        );
        if let Ok(cfg) = fs::read_to_string(&self.config_copy) {
            s.push_str(&cfg);
        }
        // The work directory and the stub PATH prefix become <WORK>, as in regen.
        s.replace(work.as_ref(), "<WORK>")
    }

    fn golden(&self, name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/publication/golden-push")
            .join(format!("{name}.txt"));
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("golden {name}: {e}"))
    }

    fn check(&self, name: &str, o: &common::Outcome) {
        let got = self.recorded(o);
        let want = self.golden(name);
        assert_eq!(got, want, "recording {name} differs from the old shell");
    }
}

fn push_realized_args(f: &Fixture) -> Vec<String> {
    vec![
        "push-realized".into(),
        "--results".into(),
        f.results.to_string_lossy().into_owned(),
        "--url".into(),
        URL.into(),
        "--cache".into(),
        "cache-a:fleet".into(),
        "--token-file".into(),
        f.token.to_string_lossy().into_owned(),
        "--client".into(),
        f.bin.join("celler").to_string_lossy().into_owned(),
        "--lock-owner".into(),
        "lock-owner-1".into(),
    ]
}

fn run_with(f: &Fixture, args: &[&str], extra: &[(&str, String)]) -> common::Outcome {
    let env = f.env(extra);
    let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    run(args, &refs, Some(&f.bin), "")
}

#[test]
fn push_success_three_paths() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("push-success", &o);
}

#[test]
fn push_failure() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_CELLER_RC", "7".into())]);
    f.check("push-failure", &o);
}

#[test]
fn verify_failure() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_VERIFY_FAIL", "pkg-b".into())]);
    f.check("verify-failure", &o);
}

#[test]
fn refuse_relative_token() {
    let f = Fixture::new();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--token-file").unwrap();
    args[pos + 1] = "relative.token".into();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-relative-token", &o);
}

#[test]
fn refuse_unreadable_token() {
    let f = Fixture::new();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--token-file").unwrap();
    args[pos + 1] = f
        .dir
        .path()
        .join("absent.token")
        .to_string_lossy()
        .into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-unreadable-token", &o);
}

#[test]
fn refuse_empty_results() {
    let f = Fixture::new();
    let empty = f.dir.path().join("empty-results");
    fs::write(&empty, "").unwrap();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--results").unwrap();
    args[pos + 1] = empty.to_string_lossy().into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-empty-results", &o);
}

#[test]
fn refuse_absent_client() {
    let f = Fixture::new();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--client").unwrap();
    args[pos + 1] = f.bin.join("absent").to_string_lossy().into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-absent-client", &o);
}

#[test]
fn lease_owner_absent() {
    let f = Fixture::new();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--lock-owner").unwrap();
    args.remove(pos);
    args.remove(pos);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("lease-owner-absent", &o);
}

#[test]
fn lease_record_absent() {
    let f = Fixture::new();
    fs::remove_file(f.lock.join("owner")).unwrap();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("lease-record-absent", &o);
}

#[test]
fn lease_other_owner() {
    let f = Fixture::new();
    fs::write(f.lock.join("owner"), "another-owner\n").unwrap();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("lease-other-owner", &o);
}

fn seed_args(f: &Fixture, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "seed".to_string(),
        "--flake".into(),
        FLAKE.into(),
        "--url".into(),
        URL.into(),
        "--cache".into(),
        "cache-a:fleet".into(),
        "--token-file".into(),
        f.credentials
            .join("celler.token")
            .to_string_lossy()
            .into_owned(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    args
}

#[test]
fn seed_no_token() {
    let f = Fixture::new();
    let mut args = seed_args(&f, &[]);
    let pos = args.iter().position(|a| a == "--token-file").unwrap();
    args[pos + 1] = f
        .dir
        .path()
        .join("no-credentials/celler.token")
        .to_string_lossy()
        .into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("seed-no-token", &o);
}

#[test]
fn seed_success() {
    let f = Fixture::new();
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("seed-success", &o);
}

#[test]
fn seed_no_paths() {
    let f = Fixture::new();
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(
        &f,
        &arg_refs,
        &[("STUB_ARCHIVE_JSON", "{\"version\":1,\"nodes\":{}}".into())],
    );
    f.check("seed-no-paths", &o);
}

#[test]
fn seed_client_built() {
    let f = Fixture::new();
    let extra = [
        "--client-installable",
        "git+https://example.invalid/nixcache?rev=0123456789abcdef0123456789abcdef01234567#packages.x86_64-linux.celler",
    ];
    let args = seed_args(&f, &extra);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // No celler on PATH: only the nix stub directory is prepended.
    let nix_only = f.dir.path().join("nix-only");
    fs::create_dir(&nix_only).unwrap();
    common::install_exec(&nix_only.join("nix"), &fs::read(f.bin.join("nix")).unwrap());
    let env = f.env(&[]);
    let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let o = run(&arg_refs, &refs, Some(&nix_only), "");
    f.check("seed-client-built", &o);
}

/// Fix 1: a failed seed batch exits 123, exactly as `xargs` did — the
/// recording of the old shell now matches byte for byte.
#[test]
fn seed_push_failure_exit_is_xargs_123() {
    let f = Fixture::new();
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_CELLER_RC", "5".into())]);
    f.check("seed-push-failure", &o);
}

/// Fix 1: a batch that exits 255 stops the seeding with 124, and no later
/// batch runs.
#[test]
fn seed_exit_255_stops_with_124() {
    let f = Fixture::new();
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_CELLER_RC", "255".into())]);
    assert_eq!(o.code, 124, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    let pushes = calls
        .lines()
        .filter(|l| l.starts_with("celler push"))
        .count();
    assert_eq!(pushes, 1, "later batches must not run:\n{calls}");
}

/// Fix 1: a batch killed by a signal stops the seeding with 125.
#[test]
fn seed_signal_killed_batch_exits_125() {
    let f = Fixture::new();
    let celler = f.bin.join("celler");
    let mut cbody = fs::read_to_string(&celler).unwrap();
    cbody = cbody.replace(
        "exit \"${STUB_CELLER_RC:-0}\"",
        "if [ -n \"${STUB_CELLER_SIGNAL:-}\" ]; then kill -\"$STUB_CELLER_SIGNAL\" $$; fi\nexit \"${STUB_CELLER_RC:-0}\"",
    );
    common::install_exec(&celler, cbody.as_bytes());
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_CELLER_SIGNAL", "TERM".into())]);
    assert_eq!(o.code, 125, "{}", o.err);
}

/// The token value never appears in any recorded argv, and the stub recorded
/// only the names of the environment variables it was started with.
#[test]
fn token_value_never_in_argv_or_env_names() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    assert!(
        !calls.contains(TOKEN_VALUE),
        "token value in argv log:\n{calls}"
    );
    assert!(
        calls.contains("env: CALL_LOG STUB_VERIFY_FAIL STUB_CELLER_RC XDG_CONFIG_HOME STUB_CONFIG_PATHS CONFIG_COPY STUB_BUILD_OUT STUB_ARCHIVE_JSON PATH"),
        "stub env names differ:\n{calls}"
    );
    let cfg = fs::read_to_string(&f.config_copy).unwrap_or_default();
    assert!(!cfg.contains(TOKEN_VALUE), "token value in config:\n{cfg}");
}

/// A seed path list whose arguments exceed 128 KiB is split into further push
/// calls, in order, each below the limit. The archive JSON is read by the stub
/// `nix` from a file, not the environment (whose size the exec would refuse).
#[test]
fn seed_splits_the_path_list_into_two_calls() {
    let f = Fixture::new();
    // 2600 paths of 60 bytes: one call cannot hold them under 128 KiB.
    let long = format!("/nix/store/{}", "a".repeat(45));
    let mut nodes = String::new();
    for i in 0..2600 {
        if i > 0 {
            nodes.push(',');
        }
        nodes.push_str(&format!("\"n{i:05}\":{{\"path\":\"{long}{i:05}\"}}"));
    }
    let json_file = f.dir.path().join("archive.json");
    fs::write(&json_file, format!("{{\"nodes\":{{{nodes}}}}}")).unwrap();
    // The stub nix reads the archive JSON from $STUB_ARCHIVE_FILE when set.
    let nix = f.bin.join("nix");
    let mut body = fs::read_to_string(&nix).unwrap();
    let needle = "printf '%s\\n' \"$STUB_ARCHIVE_JSON\"";
    assert!(body.contains(needle), "stub nix body:\n{body}");
    body = body.replace(
        needle,
        "if [ -n \"${STUB_ARCHIVE_FILE:-}\" ]; then cat \"$STUB_ARCHIVE_FILE\"; else printf '%s\\n' \"$STUB_ARCHIVE_JSON\"; fi",
    );
    common::install_exec(&nix, body.as_bytes());
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(
        &f,
        &arg_refs,
        &[(
            "STUB_ARCHIVE_FILE",
            json_file.to_string_lossy().into_owned(),
        )],
    );
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    let pushes: Vec<&str> = calls
        .lines()
        .filter(|l| l.starts_with("celler push"))
        .collect();
    assert_eq!(pushes.len(), 2, "expected two push calls:\n{calls}");
    for line in &pushes {
        assert!(line.len() < 128 * 1024 + 512, "push call above the limit");
    }
}

/// Fix 2: the lease owner comparison strips trailing newlines only — an
/// owner record of `lock-owner-1\n\n` still matches owner `lock-owner-1`.
#[test]
fn lease_owner_strips_trailing_newlines_only() {
    let f = Fixture::new();
    fs::write(f.lock.join("owner"), "lock-owner-1\n\n\n").unwrap();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
}

/// Fix 2: an owner record with a trailing space does not match (only `\n`
/// is stripped, nothing else): the third message.
#[test]
fn lease_owner_trailing_space_differs() {
    let f = Fixture::new();
    fs::write(f.lock.join("owner"), "lock-owner-1 \n").unwrap();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 1);
    assert_eq!(
        o.err,
        "fleet cache writer lease belongs to another process\n"
    );
}

/// Fix 2: an owner file that exists but cannot be read compares as empty,
/// which gives the third message. The record is a regular file with mode 000;
/// root can still read it, so the test proves nothing there and returns early.
#[test]
fn lease_unreadable_owner_reads_as_empty() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let record = f.lock.join("owner");
    fs::set_permissions(&record, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&record).is_ok() {
        // running as root: the file stays readable, nothing to prove here
        fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
        return;
    }
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(o.code, 1);
    assert_eq!(
        o.err,
        "fleet cache writer lease belongs to another process\n"
    );
}

/// The old `[ -f owner ]`: an owner record that is a directory is "absent" (the second message).
#[test]
fn lease_owner_record_that_is_a_directory_is_absent() {
    let f = Fixture::new();
    fs::remove_file(f.lock.join("owner")).unwrap();
    fs::create_dir(f.lock.join("owner")).unwrap();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 1);
    assert_eq!(o.err, "fleet cache writer lease owner record is absent\n");
}

/// Fix 3: a results line whose path contains `|` pushes the whole rest of
/// the line after the second `|`.
#[test]
fn results_path_may_contain_a_pipe() {
    let f = Fixture::new();
    let results = f.dir.path().join("results-pipe");
    fs::write(
        &results,
        "id-a|label a|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a|extra\n",
    )
    .unwrap();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--results").unwrap();
    args[pos + 1] = results.to_string_lossy().into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    assert!(
        calls.contains("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a|extra"),
        "third field with a pipe not pushed whole:\n{calls}"
    );
}

/// Fix 3: an empty third field becomes an empty argument.
#[test]
fn results_empty_third_field_is_an_empty_argument() {
    let f = Fixture::new();
    let results = f.dir.path().join("results-empty-third");
    fs::write(&results, "id-a|label a|\n").unwrap();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--results").unwrap();
    args[pos + 1] = results.to_string_lossy().into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    assert!(
        calls.contains("cache-a:fleet  xdg="),
        "empty third field not passed as an empty argument:\n{calls}"
    );
}

/// Fix 3: a last results line without a final newline is not read (the old
/// `read` loop drops it) — recording of the old shell, byte for byte.
#[test]
fn results_last_line_without_newline_is_dropped() {
    let f = Fixture::new();
    let results = f.dir.path().join("results-no-final-newline");
    fs::write(
        &results,
        "id-a|label a|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a\n\
         id-b|label b|/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b",
    )
    .unwrap();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--results").unwrap();
    args[pos + 1] = results.to_string_lossy().into_owned();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-missing-final-newline", &o);
}

/// Fix 4: `--client ""` is accepted and refused as rc 2, with the trailing
/// space after the colon — recording of the old shell, byte for byte.
#[test]
fn refuse_empty_client() {
    let f = Fixture::new();
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--client").unwrap();
    args[pos + 1] = String::new();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    f.check("refuse-empty-client", &o);
}

/// Fix 5: a failure creating the temp directory itself (an unwritable
/// `TMPDIR`) is exit 1 with no message.
#[test]
fn unwritable_tmpdir_is_exit_1_without_a_message() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // The config dir is created under TMPDIR; a regular file there cannot
    // hold it, so the temp directory itself cannot be created.
    let not_a_dir = f.dir.path().join("not-a-directory");
    fs::write(&not_a_dir, "x").unwrap();
    let o = run_with(
        &f,
        &arg_refs,
        &[("TMPDIR", not_a_dir.to_string_lossy().into_owned())],
    );
    assert_eq!(o.code, 1);
    assert_eq!(o.err, "");
    assert_eq!(o.out, "");
}

/// Fix 1: with a seed path list split into two calls, a failure in the
/// first batch still runs the second batch, and the exit code is 123 —
/// recording of the old shell, byte for byte.
#[test]
fn seed_two_batches_first_fails_second_still_runs() {
    let f = Fixture::short();
    // 2600 paths of 60 bytes: two `xargs` batches, as in the split test.
    let long = format!("/nix/store/{}", "a".repeat(45));
    let mut nodes = String::new();
    for i in 0..2600 {
        if i > 0 {
            nodes.push(',');
        }
        nodes.push_str(&format!("\"n{i:05}\":{{\"path\":\"{long}{i:05}\"}}"));
    }
    let json_file = f.dir.path().join("archive-two.json");
    fs::write(&json_file, format!("{{\"nodes\":{{{nodes}}}}}")).unwrap();
    let nix = f.bin.join("nix");
    let mut body = fs::read_to_string(&nix).unwrap();
    let needle = "printf '%s\\n' \"$STUB_ARCHIVE_JSON\"";
    assert!(body.contains(needle), "stub nix body:\n{body}");
    body = body.replace(
        needle,
        "if [ -n \"${STUB_ARCHIVE_FILE:-}\" ]; then cat \"$STUB_ARCHIVE_FILE\"; else printf '%s\\n' \"$STUB_ARCHIVE_JSON\"; fi",
    );
    common::install_exec(&nix, body.as_bytes());
    // The stub celler fails only its first call.
    let celler = f.bin.join("celler");
    let mut cbody = fs::read_to_string(&celler).unwrap();
    let needle = "exit \"${STUB_CELLER_RC:-0}\"";
    assert!(cbody.contains(needle), "stub celler body:\n{cbody}");
    cbody = cbody.replace(
        needle,
        "if [ -n \"${STUB_CELLER_FAIL_FIRST:-}\" ]; then\n  if [ -f \"$CALL_LOG.fail-first-done\" ]; then\n    :\n  else\n    : > \"$CALL_LOG.fail-first-done\"\n    exit \"$STUB_CELLER_FAIL_FIRST\"\n  fi\nfi\nexit \"${STUB_CELLER_RC:-0}\"",
    );
    common::install_exec(&celler, cbody.as_bytes());
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(
        &f,
        &arg_refs,
        &[
            (
                "STUB_ARCHIVE_FILE",
                json_file.to_string_lossy().into_owned(),
            ),
            ("STUB_CELLER_FAIL_FIRST", "5".into()),
        ],
    );
    f.check("seed-two-batch-failure", &o);
}

/// `--cache` is required by both subcommands: missing or malformed is the
/// usage error (exit 2), and a well-formed value reaches the stub `celler`
/// as `<SERVER>:<CACHE>` with a config naming `[servers.<SERVER>]`.
#[test]
fn cache_option_is_required_and_well_formed() {
    let f = Fixture::new();

    // Missing --cache on push-realized.
    let mut args = push_realized_args(&f);
    let pos = args.iter().position(|a| a == "--cache").unwrap();
    args.remove(pos);
    args.remove(pos);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 2, "push-realized without --cache: {}", o.err);
    assert!(o.err.contains("--cache"), "{}", o.err);

    // Missing --cache on seed.
    let mut args = seed_args(&f, &[]);
    let pos = args.iter().position(|a| a == "--cache").unwrap();
    args.remove(pos);
    args.remove(pos);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 2, "seed without --cache: {}", o.err);
    assert!(o.err.contains("--cache"), "{}", o.err);

    // Malformed --cache values on both subcommands.
    for bad in ["fleet", ":fleet", "cache-a:", "a:b:c", "a b:c", "a:c/d"] {
        let mut args = push_realized_args(&f);
        let pos = args.iter().position(|a| a == "--cache").unwrap();
        args[pos + 1] = bad.into();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run_with(&f, &arg_refs, &[]);
        assert_eq!(o.code, 2, "push-realized --cache {bad:?}: {}", o.err);

        let mut args = seed_args(&f, &[]);
        let pos = args.iter().position(|a| a == "--cache").unwrap();
        args[pos + 1] = bad.into();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run_with(&f, &arg_refs, &[]);
        assert_eq!(o.code, 2, "seed --cache {bad:?}: {}", o.err);
    }

    // A well-formed value: the stub sees `<SERVER>:<CACHE>`, the verify
    // store ends in `/fleet`, and the config names the server.
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap();
    assert!(
        calls.contains("--ignore-upstream-cache-filter cache-a:fleet "),
        "stub celler argv:\n{calls}"
    );
    assert!(
        calls.contains(&format!("nix path-info --store {URL}/fleet ")),
        "consumer verification store:\n{calls}"
    );
    let cfg = fs::read_to_string(&f.config_copy).unwrap();
    assert!(
        cfg.contains("[servers.cache-a]\n"),
        "config server name:\n{cfg}"
    );
}

/// Another server and cache name reach every place the option feeds (the
/// config's server table, the push argument, the verification store), on
/// both subcommands: nothing still carries the names the other tests use.
#[test]
fn another_cache_name_reaches_every_place() {
    let f = Fixture::new();
    let swap = |mut args: Vec<String>| {
        let pos = args.iter().position(|a| a == "--cache").unwrap();
        args[pos + 1] = "cache-b:other".into();
        args
    };

    let args = swap(push_realized_args(&f));
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap();
    assert!(
        calls.contains("--ignore-upstream-cache-filter cache-b:other "),
        "push argument:\n{calls}"
    );
    assert!(
        calls.contains(&format!("nix path-info --store {URL}/other ")),
        "verification store:\n{calls}"
    );
    assert!(
        !calls.contains("fleet") && !calls.contains("cache-a"),
        "an old name is left:\n{calls}"
    );
    let cfg = fs::read_to_string(&f.config_copy).unwrap();
    assert!(cfg.contains("[servers.cache-b]\n"), "config:\n{cfg}");
    assert!(
        !cfg.contains("cache-a") && !cfg.contains("fleet"),
        "config:\n{cfg}"
    );

    fs::write(&f.log, "").unwrap();
    let args = swap(seed_args(&f, &[]));
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap();
    assert!(
        calls.contains("--ignore-upstream-cache-filter cache-b:other "),
        "seed push argument:\n{calls}"
    );
    assert!(
        !calls.contains("fleet") && !calls.contains("cache-a"),
        "an old name is left in seed:\n{calls}"
    );
}

/// After a failed push the private config directory is gone.
#[test]
fn temp_config_is_gone_after_a_push_failure() {
    let f = Fixture::new();
    let args = push_realized_args(&f);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(&f, &arg_refs, &[("STUB_CELLER_RC", "7".into())]);
    assert_eq!(o.code, 1);
    let leftovers: Vec<_> = fs::read_dir(f.dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("celler-config.")
        })
        .collect();
    assert!(leftovers.is_empty(), "config left behind: {leftovers:?}");
}

/// Pipeline sweep: the old seed ran `nix flake archive --json | jq | sort -u > paths || exit 1` in a shell without pipefail, so
/// a failing `nix` that printed nothing left an empty path list and the subshell ended with status 1 before any push (the
/// check `[ -s paths ]`). The port ends the same way, with nothing pushed.
#[test]
fn seed_a_failing_flake_archive_without_output_exits_one_and_pushes_nothing() {
    let f = Fixture::new();
    let args = seed_args(&f, &[]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run_with(
        &f,
        &arg_refs,
        &[
            ("STUB_ARCHIVE_JSON", String::new()),
            ("STUB_NIX_RC", "1".into()),
        ],
    );
    assert_eq!(o.code, 1, "{}", o.err);
    assert_eq!(o.out, "");
    let calls = fs::read_to_string(&f.log).unwrap_or_default();
    assert!(!calls.contains("celler push"), "{calls}");
}
