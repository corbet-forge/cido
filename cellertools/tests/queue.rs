//! `queue` against the recordings the old shell made
//! (`publication/regen-queue.sh`, goldens in `publication/golden-queue/`).
//! The stubs are the same programs the recording used (content-derived
//! store copy in `nix`, root link in `nix-store`, scripted body and code in
//! `curl`); the fixed time the recording took from a stub `date` is passed
//! here by `--built-at`. The recording shape is rebuilt from the real
//! binary's run (exit, stdout, stderr, stub argv lines, queue tree) with
//! the work directory and request ids replaced by `<WORK>` / `request-<ID>`,
//! exactly as the recording normalized them, and compared byte for byte —
//! except the bad-200 jq texts (`nopayload-200`, `badid-200`), where the
//! new binary prints its one own line and only the exit code, the tree and
//! the argv lines are shared.

mod common;
use common::{run, stub};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

const STABLE_URL: &str = "https://rollout.invalid/stable.json";
const BUILT_AT: &str = "2001-08-12T08:00:00Z";
const GOOD_PAYLOAD: &str =
    "eyJkZXBsb3ltZW50U2V0SWQiOiJzaGEyNTY6Y2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjYyJ9";
const BAD_PAYLOAD: &str = "eyJkZXBsb3ltZW50U2V0SWQiOiJzaGEyNTY6bm90LXZhbGlkIn0=";
const MAIN_TARGETS: &str = "{\"host-a\":{\"planes\":{\"nixos\":{\"backend\":\"nixos\",\"artifact\":{\"target\":\"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a\"}}}},\"host-b\":{\"planes\":{\"system-manager\":{\"backend\":\"system-manager\",\"artifact\":{\"target\":\"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b\"}}}}}\n";
const SMALL_TARGETS: &str = "{\"host-a\":{\"planes\":{\"system-manager\":{\"backend\":\"system-manager\",\"artifact\":{\"target\":\"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a\"}}}}}\n";

struct Fixture {
    dir: tempfile::TempDir,
    bin: PathBuf,
    store: PathBuf,
    tmpdir: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bin = root.join("bin");
        let store = root.join("store");
        let tmpdir = root.join("tmpdir");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        let log = root.join("calls.log");
        stub(
            &bin,
            "nix",
            r#"{
  printf 'nix'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
  printf 'nix-env: NIXDEPLOY_TARGETS_FILE=%s\n' "${NIXDEPLOY_TARGETS_FILE:-}"
} >> "$QUEUE_STUB_LOG"
out_link=
prev=
for a in "$@"; do
  if [ "$prev" = "--out-link" ]; then out_link=$a; fi
  prev=$a
done
hash=$(sha256sum -- "$NIXDEPLOY_TARGETS_FILE" | awk '{print substr($1,1,32)}')
dest="$NIXDEPLOY_STORE_ROOT/$hash-nixdeploy-targets.json"
[ -e "$dest" ] || cp -- "$NIXDEPLOY_TARGETS_FILE" "$dest"
chmod 0444 "$dest" 2>/dev/null || true
ln -s "$dest" "$out_link"
exit 0
"#,
        );
        stub(
            &bin,
            "nix-store",
            r#"{
  printf 'nix-store'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
root=
target=
prev=
for a in "$@"; do
  if [ "$prev" = "--add-root" ]; then root=$a; fi
  if [ "$prev" = "-r" ]; then target=$a; fi
  prev=$a
done
if [ "${STUB_NIXSTORE_RC:-0}" != "0" ]; then
  exit "$STUB_NIXSTORE_RC"
fi
ln -sf "$target" "$root"
exit 0
"#,
        );
        stub(
            &bin,
            "curl",
            r#"{
  printf 'curl'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
if [ -n "${STUB_CURL_FAIL:-}" ]; then
  printf 'curl: (6) stub resolve failure\n' >&2
  exit 6
fi
out=
prev=
for a in "$@"; do
  if [ "$prev" = "-o" ]; then out=$a; fi
  prev=$a
done
cp -- "$STUB_CURL_BODY" "$out"
printf '%s' "${STUB_CURL_CODE:-404}"
exit 0
"#,
        );
        Fixture {
            dir,
            bin,
            store,
            tmpdir,
            log,
        }
    }

    fn scenario(&self, name: &str, targets: &str) -> PathBuf {
        let sdir = self.dir.path().join(name);
        fs::create_dir_all(sdir.join("run")).unwrap();
        fs::write(sdir.join("targets.json"), targets).unwrap();
        let lock = sdir.join("lock");
        fs::create_dir_all(&lock).unwrap();
        fs::write(lock.join("owner"), "lock-owner-1\n").unwrap();
        sdir
    }

    fn env(&self, sdir: &Path, extra: &[(&str, String)]) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = vec![
            (
                "QUEUE_STUB_LOG".into(),
                self.log.to_string_lossy().into_owned(),
            ),
            (
                "NIXDEPLOY_STORE_ROOT".into(),
                self.store.to_string_lossy().into_owned(),
            ),
            ("TMPDIR".into(), self.tmpdir.to_string_lossy().into_owned()),
            (
                "FLEET_CACHE_LOCK".into(),
                sdir.join("lock").to_string_lossy().into_owned(),
            ),
            ("STUB_CURL_FAIL".into(), String::new()),
            ("STUB_CURL_CODE".into(), "404".into()),
            ("STUB_NIXSTORE_RC".into(), "0".into()),
        ];
        for (k, v) in extra {
            env.push(((*k).to_owned(), v.clone()));
        }
        env
    }

    fn queue_args(&self, sdir: &Path, extra: &[&str]) -> Vec<String> {
        let mut args = vec![
            "queue".to_string(),
            "--targets".into(),
            sdir.join("targets.json").to_string_lossy().into_owned(),
            "--out-link".into(),
            sdir.join("run/result-targets")
                .to_string_lossy()
                .into_owned(),
            "--queue-dir".into(),
            sdir.join("queue").to_string_lossy().into_owned(),
            "--stable-url".into(),
            STABLE_URL.into(),
            "--lock-owner".into(),
            "lock-owner-1".into(),
            "--selected".into(),
            "7".into(),
            "--built-at".into(),
            BUILT_AT.into(),
        ];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        args
    }

    fn run_q(
        &self,
        sdir: &Path,
        extra_env: &[(&str, String)],
        extra_args: &[&str],
    ) -> common::Outcome {
        let env = self.env(sdir, extra_env);
        let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let args = self.queue_args(sdir, extra_args);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run(&arg_refs, &refs, Some(&self.bin), "")
    }

    fn curl_body(&self, name: &str, text: &str) -> String {
        let p = self.dir.path().join(name);
        fs::write(&p, text).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// Rebuild the recording shape for a finished run in `sdir`.
    fn recorded(&self, sdir: &Path, o: &common::Outcome) -> String {
        let queue = sdir.join("queue");
        let mut s = format!(
            "exit={}\n--- stdout\n{}--- stderr\n{}--- calls\n",
            o.code, o.out, o.err
        );
        s.push_str(&fs::read_to_string(&self.log).unwrap_or_default());
        s.push_str("--- tree\n");
        if queue.is_dir() {
            let mut entries: Vec<PathBuf> = Vec::new();
            collect(&queue, &queue, &mut entries);
            entries.sort();
            for e in entries {
                let rel = e.strip_prefix(&queue).unwrap();
                let disp = format!("./{}", rel.display());
                let mode = fs::symlink_metadata(&e).unwrap().permissions().mode() & 0o777;
                if fs::symlink_metadata(&e).unwrap().file_type().is_symlink() {
                    let target = fs::read_link(&e).unwrap();
                    s.push_str(&format!("{disp} mode={mode:o} link={}\n", target.display()));
                } else if e.is_dir() {
                    s.push_str(&format!("{disp} mode={mode:o} dir\n"));
                } else {
                    s.push_str(&format!("{disp} mode={mode:o}\n"));
                    if e.extension().map(|x| x == "json").unwrap_or(false) {
                        s.push_str("--- file begin\n");
                        s.push_str(&fs::read_to_string(&e).unwrap());
                        s.push_str("--- file end\n");
                    }
                }
            }
        }
        s.push_str("--- queue-mode\n");
        match fs::metadata(&queue) {
            Ok(m) => s.push_str(&format!("{:o}\n", m.permissions().mode() & 0o777)),
            Err(_) => s.push_str("absent\n"),
        }
        // Normalize exactly as regen-queue.sh does.
        let work = self.dir.path().to_string_lossy().into_owned();
        s = s.replace(&work, "<WORK>");
        s = normalize_ids(&s);
        // The curl temp file carries our pid; the recording carries its own.
        normalize_pid(&s)
    }

    fn check(&self, name: &str, sdir: &Path, o: &common::Outcome) {
        let got = self.recorded(sdir, o);
        let want = read_golden(name);
        assert_eq!(got, want, "recording {name} differs from the old shell");
    }
}

fn collect(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        out.push(path.clone());
        if path.is_dir() && !path.is_symlink() {
            collect(base, &path, out);
        }
    }
    let _ = base;
}

fn normalize_ids(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.split_inclusive('\n') {
        out.push_str(&normalize_id_line(line));
    }
    out
}

fn normalize_id_line(line: &str) -> String {
    // request-<64 hex>
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if line[i..].starts_with("request-") {
            let hex_start = i + 8;
            let hex_end = (hex_start..line.len().min(hex_start + 64))
                .take_while(|&j| bytes[j].is_ascii_hexdigit() && !bytes[j].is_ascii_uppercase())
                .last()
                .map(|j| j + 1)
                .unwrap_or(hex_start);
            if hex_end - hex_start == 64 {
                out.push_str("request-<ID>");
                i = hex_end;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn normalize_pid(s: &str) -> String {
    // nixdeploy-stable.<digits>.json -> nixdeploy-stable.<PID>.json
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("nixdeploy-stable.") {
        out.push_str(&rest[..pos + "nixdeploy-stable.".len()]);
        rest = &rest[pos + "nixdeploy-stable.".len()..];
        let digits: usize = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && rest[digits..].starts_with(".json") {
            out.push_str("<PID>");
            rest = &rest[digits..];
        }
    }
    out.push_str(rest);
    out
}

fn read_golden(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/publication/golden-queue")
        .join(format!("{name}.txt"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("golden {name}: {e}"))
}

fn clear_log(f: &Fixture) {
    let _ = fs::remove_file(&f.log);
    fs::write(&f.log, "").unwrap();
}

#[test]
fn full_404() {
    let f = Fixture::new();
    let sdir = f.scenario("full-404", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    f.check("full-404", &sdir, &o);
}

#[test]
fn full_200() {
    let f = Fixture::new();
    let sdir = f.scenario("full-200", MAIN_TARGETS);
    let body = f.curl_body(
        "curl-200.json",
        &format!("{{\"payload\":\"{GOOD_PAYLOAD}\"}}\n"),
    );
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[("STUB_CURL_BODY", body), ("STUB_CURL_CODE", "200".into())],
        &[],
    );
    f.check("full-200", &sdir, &o);
}

#[test]
fn partial_by_host() {
    let f = Fixture::new();
    let sdir = f.scenario("partial-host", SMALL_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[
            ("STUB_CURL_BODY", body),
            ("NIXDEPLOY_HOSTS", "host-a".into()),
        ],
        &[],
    );
    f.check("partial-host", &sdir, &o);
}

#[test]
fn partial_by_exclusion() {
    let f = Fixture::new();
    let sdir = f.scenario("partial-exclude", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[
            ("STUB_CURL_BODY", body),
            ("NIXDEPLOY_EXCLUDE_TARGETS", "host-b".into()),
        ],
        &[],
    );
    f.check("partial-exclude", &sdir, &o);
}

#[test]
fn second_identical_run() {
    let f = Fixture::new();
    let sdir = f.scenario("full-404", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o1 = f.run_q(&sdir, &[("STUB_CURL_BODY", body.clone())], &[]);
    assert_eq!(o1.code, 0, "{}", o1.err);
    // The out-link of the first run must go, as in the recording (a real
    // caller uses a fresh run dir).
    let _ = fs::remove_file(sdir.join("run/result-targets"));
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    f.check("second-identical", &sdir, &o);
}

#[test]
fn collision() {
    let f = Fixture::new();
    let first = f.scenario("full-404", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let o1 = f.run_q(&first, &[("STUB_CURL_BODY", body.clone())], &[]);
    assert_eq!(o1.code, 0, "{}", o1.err);
    let planted_name = fs::read_dir(first.join("queue"))
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("request-"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .unwrap();
    let sdir = f.scenario("collision", MAIN_TARGETS);
    let queue = sdir.join("queue");
    fs::create_dir_all(&queue).unwrap();
    let planted = queue.join(&planted_name);
    fs::write(&planted, "{\"different\":1}\n").unwrap();
    fs::set_permissions(&planted, fs::Permissions::from_mode(0o444)).unwrap();
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    f.check("collision", &sdir, &o);
}

#[test]
fn curl_fails() {
    let f = Fixture::new();
    let sdir = f.scenario("curl-fails", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[("STUB_CURL_BODY", body), ("STUB_CURL_FAIL", "1".into())],
        &[],
    );
    f.check("curl-fails", &sdir, &o);
}

#[test]
fn http_500() {
    let f = Fixture::new();
    let sdir = f.scenario("http-500", MAIN_TARGETS);
    let body = f.curl_body("curl-500.json", "{\"error\":\"server error\"}\n");
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[("STUB_CURL_BODY", body), ("STUB_CURL_CODE", "500".into())],
        &[],
    );
    f.check("http-500", &sdir, &o);
}

/// The bad-200 cases: exit code, tree and argv lines are shared with the
/// recording; only the stderr text differs (jq's versus our one line).
#[test]
fn bad_200_cases() {
    for (name, body_text) in [
        ("nopayload-200", "{\"other\":1}\n"),
        ("badid-200", &format!("{{\"payload\":\"{BAD_PAYLOAD}\"}}\n")),
    ] {
        let f = Fixture::new();
        let sdir = f.scenario(name, MAIN_TARGETS);
        let body = f.curl_body("curl-body.json", body_text);
        clear_log(&f);
        let o = f.run_q(
            &sdir,
            &[("STUB_CURL_BODY", body), ("STUB_CURL_CODE", "200".into())],
            &[],
        );
        assert_eq!(o.code, 1, "{name}: {}", o.err);
        assert_eq!(
            o.err, "nixdeploy: stable channel payload is invalid\n",
            "{name}"
        );
        let got = f.recorded(&sdir, &o);
        // Compare everything except the stderr section's content.
        let want = read_golden(name);
        let strip = |s: &str| -> String {
            let mut out = String::new();
            let mut in_err = false;
            for line in s.lines() {
                if line == "--- stderr" {
                    in_err = true;
                    out.push_str("--- stderr\n<own line>\n");
                    continue;
                }
                if line == "--- calls" {
                    in_err = false;
                }
                if !in_err {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out
        };
        assert_eq!(strip(&got), strip(&want), "{name}");
    }
}

/// The queue directory cannot be created: a regular file holds its name.
/// The old run exits 1 and prints install's own lines; the new one exits 1
/// with one line of its own (declared: not byte-equal). Everything else of
/// the recording (stdout, calls, tree, the file's mode) is equal. A regular
/// file stops root too, so the scenario holds when the suite runs as root.
#[test]
fn queue_is_file() {
    let f = Fixture::new();
    let sdir = f.scenario("queue-is-file", MAIN_TARGETS);
    let queue = sdir.join("queue");
    fs::write(&queue, "not a directory\n").unwrap();
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o644)).unwrap();
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(
        o.err.starts_with("nixdeploy-build: ") && o.err.contains("queue") && o.err.ends_with('\n'),
        "one line naming the path: {:?}",
        o.err
    );
    assert_eq!(o.err.lines().count(), 1, "{:?}", o.err);
    let want = read_golden("queue-is-file");
    assert!(want.starts_with("exit=1\n"), "the old run exits 1");
    let old_err = want
        .split("--- stderr\n")
        .nth(1)
        .and_then(|r| r.split("--- calls\n").next())
        .unwrap_or_default();
    assert!(!old_err.is_empty(), "the old run prints its own error");
    let strip = |s: &str| -> String {
        let mut out = String::new();
        let mut in_err = false;
        for line in s.lines() {
            if line == "--- stderr" {
                in_err = true;
                out.push_str("--- stderr\n<own line>\n");
                continue;
            }
            if line == "--- calls" {
                in_err = false;
            }
            if !in_err {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    };
    assert_eq!(strip(&f.recorded(&sdir, &o)), strip(&want));
}

#[test]
fn outlink_present() {
    let f = Fixture::new();
    let sdir = f.scenario("outlink-present", MAIN_TARGETS);
    fs::write(sdir.join("run/result-targets"), "").unwrap();
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    f.check("outlink-present", &sdir, &o);
}

#[test]
fn lease_refusals() {
    let body_text = "{\"error\":\"not found\"}\n";
    // owner absent (no --lock-owner value reaches the assert as empty)
    {
        let f = Fixture::new();
        let sdir = f.scenario("lease-owner-absent", MAIN_TARGETS);
        let body = f.curl_body("curl-404.json", body_text);
        clear_log(&f);
        let mut args = f.queue_args(&sdir, &[]);
        let pos = args.iter().position(|a| a == "--lock-owner").unwrap();
        args[pos + 1] = String::new();
        let env = f.env(&sdir, &[("STUB_CURL_BODY", body)]);
        let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&arg_refs, &refs, Some(&f.bin), "");
        f.check("lease-owner-absent", &sdir, &o);
    }
    // record absent
    {
        let f = Fixture::new();
        let sdir = f.scenario("lease-record-absent", MAIN_TARGETS);
        fs::remove_file(sdir.join("lock/owner")).unwrap();
        let body = f.curl_body("curl-404.json", body_text);
        clear_log(&f);
        let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
        f.check("lease-record-absent", &sdir, &o);
    }
    // other owner
    {
        let f = Fixture::new();
        let sdir = f.scenario("lease-other-owner", MAIN_TARGETS);
        fs::write(sdir.join("lock/owner"), "another-owner\n").unwrap();
        let body = f.curl_body("curl-404.json", body_text);
        clear_log(&f);
        let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
        f.check("lease-other-owner", &sdir, &o);
    }
}

#[test]
fn existing_queue_mode() {
    let f = Fixture::new();
    let sdir = f.scenario("existing-queue-mode", MAIN_TARGETS);
    let queue = sdir.join("queue");
    fs::create_dir_all(&queue).unwrap();
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o755)).unwrap();
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    f.check("existing-queue-mode", &sdir, &o);
}

/// The GC root is added before the temp descriptor is written: the stub
/// `nix-store` runs first and lists the queue, and at that point there is
/// no `.request.*.tmp` and no `request-*.json`. That is all this test
/// proves about order; the temp-then-rename half (C2.2) is covered by
/// `request_is_never_written_in_place`. After a success the queue holds
/// exactly one request file (mode 0444) and no dot file.
#[test]
fn descriptor_written_after_the_gc_root() {
    let f = Fixture::new();
    let sdir = f.scenario("tmp-window", MAIN_TARGETS);
    let queue = sdir.join("queue");
    // Replace the nix-store stub with a listing one.
    stub(
        &f.bin,
        "nix-store",
        r#"{
  printf 'nix-store'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
{
  printf 'queue-at-nix-store:'
  ls -1a -- "$STUB_QUEUE_DIR" 2>/dev/null | while IFS= read -r n; do printf ' %s' "$n"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
root=
target=
prev=
for a in "$@"; do
  if [ "$prev" = "--add-root" ]; then root=$a; fi
  if [ "$prev" = "-r" ]; then target=$a; fi
  prev=$a
done
ln -sf "$target" "$root"
exit 0
"#,
    );
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    clear_log(&f);
    let o = f.run_q(
        &sdir,
        &[
            ("STUB_CURL_BODY", body),
            ("STUB_QUEUE_DIR", queue.to_string_lossy().into_owned()),
        ],
        &[],
    );
    assert_eq!(o.code, 0, "{}", o.err);
    let calls = fs::read_to_string(&f.log).unwrap();
    let line = calls
        .lines()
        .find(|l| l.starts_with("queue-at-nix-store:"))
        .expect("listing not recorded");
    assert!(
        !line.contains("request-"),
        "a request-*.json existed before the GC root: {line}"
    );
    assert!(
        !line.contains(".request."),
        "the temp descriptor existed before the GC root: {line}"
    );
    let names = queue_names(&queue);
    let requests: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with("request-") && n.ends_with(".json"))
        .collect();
    assert_eq!(requests.len(), 1, "queue after a success: {names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with(".request.")),
        "a temp is left after a success: {names:?}"
    );
    let mode = fs::metadata(queue.join(requests[0]))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o444, "request file mode");
}

fn queue_names(queue: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(queue)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// C2.2: the request file appears by rename only, never by a write in
/// place. A different file already sits at the request's name (mode 0444).
/// Written in place the run would fail on the write (or replace the file);
/// with temp-then-rename it reaches the collision check, says so, and
/// leaves the planted file and the queue otherwise untouched.
#[test]
fn request_is_never_written_in_place() {
    let f = Fixture::new();
    let first = f.scenario("full-404", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let o1 = f.run_q(&first, &[("STUB_CURL_BODY", body.clone())], &[]);
    assert_eq!(o1.code, 0, "{}", o1.err);
    let planted_name = queue_names(&first.join("queue"))
        .into_iter()
        .find(|n| n.starts_with("request-"))
        .unwrap();
    let sdir = f.scenario("in-place", MAIN_TARGETS);
    let queue = sdir.join("queue");
    fs::create_dir_all(&queue).unwrap();
    let planted = queue.join(&planted_name);
    fs::write(&planted, "{\"different\":1}\n").unwrap();
    fs::set_permissions(&planted, fs::Permissions::from_mode(0o444)).unwrap();
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(
        o.err.contains("request ID collision"),
        "no collision report: {}",
        o.err
    );
    assert_eq!(fs::read_to_string(&planted).unwrap(), "{\"different\":1}\n");
    let names = queue_names(&queue);
    assert!(
        !names.iter().any(|n| n.starts_with(".request.")),
        "temp left behind: {names:?}"
    );
}

/// `nix-store` stub that adds the root and then makes the queue directory
/// read-only: the root is accepted, the temp descriptor cannot be written.
fn lock_queue_after_root(f: &Fixture) {
    stub(
        &f.bin,
        "nix-store",
        r#"root=
target=
prev=
for a in "$@"; do
  if [ "$prev" = "--add-root" ]; then root=$a; fi
  if [ "$prev" = "-r" ]; then target=$a; fi
  prev=$a
done
ln -sf "$target" "$root"
chmod 0555 "$STUB_QUEUE_DIR"
exit 0
"#,
    );
}

/// Gives the queue directory its write bit back, also when a test panics,
/// so the temporary directory can be removed.
struct Unlock(PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o770));
    }
}

/// A read-only directory does not stop root; the write-failure tests then
/// have nothing to observe.
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self")
        .map(|m| m.uid() == 0)
        .unwrap_or(false)
}

/// The root added by this run is removed when the descriptor cannot be
/// written; no temp and no request file is left; exit 1.
#[test]
fn a_failed_write_removes_the_root_this_run_added() {
    if running_as_root() {
        return;
    }
    let f = Fixture::new();
    let sdir = f.scenario("write-fails", MAIN_TARGETS);
    let queue = sdir.join("queue");
    let _unlock = Unlock(queue.clone());
    lock_queue_after_root(&f);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let o = f.run_q(
        &sdir,
        &[
            ("STUB_CURL_BODY", body),
            ("STUB_QUEUE_DIR", queue.to_string_lossy().into_owned()),
        ],
        &[],
    );
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(
        queue_names(&queue).iter().all(|n| n == "gcroots"),
        "queue holds more than gcroots: {:?}",
        queue_names(&queue)
    );
    let roots = queue_names(&queue.join("gcroots"));
    assert!(roots.is_empty(), "root left behind: {roots:?}");
}

/// An identical earlier run owns the same root name for a request that is
/// still queued. A later run whose write fails must not delete that root.
#[test]
fn a_failed_write_keeps_a_root_an_earlier_run_made() {
    if running_as_root() {
        return;
    }
    let f = Fixture::new();
    let sdir = f.scenario("write-fails-twice", MAIN_TARGETS);
    let queue = sdir.join("queue");
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let o1 = f.run_q(&sdir, &[("STUB_CURL_BODY", body.clone())], &[]);
    assert_eq!(o1.code, 0, "{}", o1.err);
    let roots_before = queue_names(&queue.join("gcroots"));
    assert_eq!(roots_before.len(), 1, "{roots_before:?}");
    let requests_before = queue_names(&queue);
    // A real caller uses a fresh run dir.
    let _ = fs::remove_file(sdir.join("run/result-targets"));
    let _unlock = Unlock(queue.clone());
    lock_queue_after_root(&f);
    let o2 = f.run_q(
        &sdir,
        &[
            ("STUB_CURL_BODY", body),
            ("STUB_QUEUE_DIR", queue.to_string_lossy().into_owned()),
        ],
        &[],
    );
    assert_eq!(o2.code, 1, "{}", o2.err);
    assert_eq!(
        queue_names(&queue.join("gcroots")),
        roots_before,
        "the earlier request's GC root was removed"
    );
    assert_eq!(queue_names(&queue), requests_before);
}

/// After each failure the temp descriptor and the stable temp file are gone.
/// (`nixstore-fail` fails before any temp is written, so there it holds by
/// construction; the write failure itself is covered by
/// `a_failed_write_removes_the_root_this_run_added`.)
#[test]
fn temps_gone_after_failures() {
    type Setup = Box<dyn Fn(&Fixture, &Path) -> Vec<(String, String)>>;
    let cases: Vec<(&str, Setup)> = vec![
        (
            "curl-fail",
            Box::new(|f: &Fixture, _s: &Path| {
                vec![
                    ("STUB_CURL_BODY".into(), f.curl_body("b.json", "{}\n")),
                    ("STUB_CURL_FAIL".into(), "1".into()),
                ]
            }),
        ),
        (
            "http-500",
            Box::new(|f: &Fixture, _s: &Path| {
                vec![
                    ("STUB_CURL_BODY".into(), f.curl_body("b.json", "{}\n")),
                    ("STUB_CURL_CODE".into(), "500".into()),
                ]
            }),
        ),
        (
            "nixstore-fail",
            Box::new(|f: &Fixture, _s: &Path| {
                vec![
                    (
                        "STUB_CURL_BODY".into(),
                        f.curl_body("b.json", "{\"error\":\"not found\"}\n"),
                    ),
                    ("STUB_NIXSTORE_RC".into(), "3".into()),
                ]
            }),
        ),
    ];
    for (name, setup) in cases {
        let f = Fixture::new();
        let sdir = f.scenario(name, MAIN_TARGETS);
        let extra = setup(&f, &sdir);
        let refs_extra: Vec<(&str, String)> =
            extra.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let o = f.run_q(&sdir, &refs_extra, &[]);
        assert_eq!(o.code, 1, "{name}");
        let queue = sdir.join("queue");
        if queue.exists() {
            for entry in fs::read_dir(&queue).unwrap().filter_map(|e| e.ok()) {
                let n = entry.file_name().to_string_lossy().into_owned();
                assert!(!n.starts_with(".request."), "{name}: temp left behind: {n}");
            }
        }
        for entry in fs::read_dir(&f.tmpdir).unwrap().filter_map(|e| e.ok()) {
            let n = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !n.starts_with("nixdeploy-stable."),
                "{name}: stable temp left behind: {n}"
            );
        }
    }
}

/// Without `--built-at` the value has the format and lies within the
/// test's clock window.
#[test]
fn built_at_defaults_to_the_clock() {
    let f = Fixture::new();
    let sdir = f.scenario("clock-window", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    // Drop --built-at from the args.
    let mut args = f.queue_args(&sdir, &[]);
    let pos = args.iter().position(|a| a == "--built-at").unwrap();
    args.remove(pos);
    args.remove(pos);
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let env = f.env(&sdir, &[("STUB_CURL_BODY", body)]);
    let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = run(&arg_refs, &refs, Some(&f.bin), "");
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(o.code, 0, "{}", o.err);
    let queue = sdir.join("queue");
    let req = fs::read_dir(&queue)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("request-"))
        .expect("request file");
    let text = fs::read_to_string(req.path()).unwrap();
    let built_at = text
        .lines()
        .find(|l| l.contains("\"builtAt\""))
        .and_then(|l| l.split('"').nth(3))
        .expect("builtAt field")
        .to_owned();
    assert_eq!(built_at.len(), 20, "{built_at}");
    assert!(built_at.ends_with('Z'), "{built_at}");
    let secs = parse_utc(&built_at).unwrap();
    assert!(
        (before - 2..=after + 2).contains(&secs),
        "builtAt {built_at} ({secs}) outside [{before}, {after}]"
    );
}

fn parse_utc(s: &str) -> Option<i64> {
    // YYYY-MM-DDTHH:MM:SSZ -> days via a small civil inverse (Howard
    // Hinnant's days_from_civil).
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let num = |a: usize, b2: usize| s[a..b2].parse::<i64>().ok();
    let y = num(0, 4)?;
    let m = num(5, 7)?;
    let d = num(8, 10)?;
    let hh = num(11, 13)?;
    let mm = num(14, 16)?;
    let ss = num(17, 19)?;
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Bad arguments: exit 2 with one usage line.
#[test]
fn bad_arguments_exit_2() {
    let f = Fixture::new();
    let sdir = f.scenario("bad-args", MAIN_TARGETS);
    for extra in [
        vec!["--bogus", "x"],
        vec!["--selected", "seven"],
        vec!["--targets"],
    ] {
        let mut args = f.queue_args(&sdir, &[]);
        // Replace the tail for the missing-value and bad-selected cases by
        // appending the extra (unknown flag / duplicate with bad value).
        if extra[0] == "--selected" {
            let pos = args.iter().position(|a| a == "--selected").unwrap();
            args[pos + 1] = "seven".into();
        } else if extra[0] == "--targets" {
            let pos = args.iter().position(|a| a == "--targets").unwrap();
            args.truncate(pos + 1);
        } else {
            args.extend(extra.iter().map(|s| (*s).to_owned()));
        }
        let env = f.env(&sdir, &[]);
        let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&arg_refs, &refs, Some(&f.bin), "");
        assert_eq!(o.code, 2, "{extra:?}: {} {}", o.out, o.err);
        assert_eq!(o.err.lines().count(), 1, "{extra:?}: {}", o.err);
        assert!(
            o.err.starts_with("usage: cellertools queue"),
            "{extra:?}: {}",
            o.err
        );
    }
    // Dangling out-link is refused before nix runs, with nothing on stderr.
    let dangling_dir = sdir.join("dangling-run");
    fs::create_dir_all(&dangling_dir).unwrap();
    let link = dangling_dir.join("result-targets");
    symlink(
        "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-ghost.json",
        &link,
    )
    .unwrap();
    let mut args = f.queue_args(&sdir, &[]);
    let pos = args.iter().position(|a| a == "--out-link").unwrap();
    args[pos + 1] = link.to_string_lossy().into_owned();
    args.retain(|a| a != "--built-at" && a != BUILT_AT);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let env = f.env(&sdir, &[("STUB_CURL_BODY", body)]);
    let refs: Vec<(&str, String)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    clear_log(&f);
    let o = run(&arg_refs, &refs, Some(&f.bin), "");
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(
        fs::read_to_string(&f.log).unwrap_or_default().is_empty(),
        "nix must not run"
    );
}

/// The produced request passes the worker (both copies, when handed over
/// by path) with the fake store as its store root.
#[test]
fn worker_accepts_produced_request() {
    let workers = [
        std::env::var("NIXDEPLOY_WORKER_INFRA").ok(),
        std::env::var("NIXDEPLOY_WORKER_CDPL").ok(),
    ];
    if workers.iter().all(Option::is_none) {
        return;
    }
    let f = Fixture::new();
    let sdir = f.scenario("worker-check", MAIN_TARGETS);
    let body = f.curl_body("curl-404.json", "{\"error\":\"not found\"}\n");
    let o = f.run_q(&sdir, &[("STUB_CURL_BODY", body)], &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    let req = fs::read_dir(sdir.join("queue"))
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("request-"))
        .expect("request file")
        .path();
    // `worker-accepts.py` creates the targets file under the store root it
    // is given; the fake store's copy is mode 0444 and cannot be overwritten,
    // so it gets a fresh store root (the file name is unchanged).
    let wstore = f.dir.path().join("worker-store");
    fs::create_dir_all(&wstore).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/publication/worker-accepts.py");
    for worker in workers.into_iter().flatten() {
        let _exec = common::exec_lock();
        let status = std::process::Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg(&worker)
            .arg(&req)
            .arg(&wstore)
            .status()
            .unwrap();
        assert!(status.success(), "{worker}: {}", req.display());
    }
}
