//! `bootstrap` against a fake Celler server that holds scripted caches and logs every request it gets.

mod common;
use common::{run, Outcome};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Default)]
struct State {
    caches: BTreeMap<String, Value>,
    log: Vec<String>,
    /// requests that get a 500: "METHOD name"
    broken: Vec<String>,
}

struct Fake {
    url: String,
    state: Arc<Mutex<State>>,
}

fn answer(stream: &mut TcpStream, status: u16, body: &str) {
    let text = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(text.as_bytes());
}

fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let (method, path) = (
            parts.next().unwrap_or("").to_owned(),
            parts.next().unwrap_or("").to_owned(),
        );
        let (mut length, mut auth, mut ctype) = (0usize, String::new(), String::new());
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end().to_owned();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => length = v.trim().parse().unwrap_or(0),
                    "authorization" => auth = v.trim().to_owned(),
                    "content-type" => ctype = v.trim().to_owned(),
                    _ => {}
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body = String::from_utf8_lossy(&body).into_owned();
        let name = path.rsplit('/').next().unwrap_or("").to_owned();
        let mut st = state.lock().unwrap();
        st.log.push(format!(
            "{method} {path} auth={auth} type={ctype} body={body}"
        ));
        if st.broken.contains(&format!("{method} {name}")) {
            drop(st);
            answer(&mut stream, 500, "boom");
            continue;
        }
        match method.as_str() {
            "GET" => match st.caches.get(&name) {
                Some(c) => {
                    let text = c.to_string();
                    drop(st);
                    answer(&mut stream, 200, &text);
                }
                None => {
                    drop(st);
                    answer(&mut stream, 404, "no such cache");
                }
            },
            "POST" => {
                let b: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                st.caches.insert(name.clone(), json!({"is_public": b["is_public"], "priority": b["priority"], "retention_period": "Global", "public_key": format!("{name}:generated")}));
                drop(st);
                answer(&mut stream, 200, "");
            }
            "PATCH" => {
                let b: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if let Some(c) = st.caches.get_mut(&name) {
                    for k in ["is_public", "retention_period", "priority"] {
                        c[k] = b[k].clone();
                    }
                }
                drop(st);
                answer(&mut stream, 200, "");
            }
            _ => {
                drop(st);
                answer(&mut stream, 405, "");
            }
        }
    }
}

impl Fake {
    fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let s = shared.clone();
                thread::spawn(move || serve(stream, s));
            }
        });
        Fake { url, state }
    }

    fn cache(&self, name: &str, key: &str, public: bool, days: u64, priority: u64) {
        self.state.lock().unwrap().caches.insert(
            name.to_owned(),
            json!({"is_public": public, "priority": priority, "retention_period": {"Period": days * 86400}, "public_key": format!("{key}:abc")}),
        );
    }

    fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }
}

struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new(list: &Value) -> Files {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("token"), "tok\n").unwrap();
        fs::write(dir.path().join("caches.json"), list.to_string()).unwrap();
        Files { dir }
    }
    fn go(&self, url: &str, extra: &[&str]) -> Outcome {
        let token = self.dir.path().join("token");
        let caches = self.dir.path().join("caches.json");
        let mut args = vec![
            "bootstrap",
            "--url",
            url,
            "--token-file",
            token.to_str().unwrap(),
            "--caches",
            caches.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        run(&args, &[], None, "")
    }
}

fn list() -> Value {
    json!({"_comment": "synthetic", "caches": [
        {"name": "ci", "public": true, "retentionDays": 14, "priority": 41},
        {"name": "fleet", "public": true, "retentionDays": 90, "priority": 30, "keyName": {"one": "fleet", "two": "fleet.two"}},
        {"name": "dev", "public": false, "retentionDays": 30, "priority": 41}
    ]})
}

fn declared(fake: &Fake) {
    fake.cache("ci", "ci.key", true, 14, 41);
    fake.cache("fleet", "fleet", true, 90, 30);
    fake.cache("dev", "dev.key", false, 30, 41);
}

#[test]
fn every_cache_as_declared_changes_nothing() {
    let fake = Fake::start();
    declared(&fake);
    let o = Files::new(&list()).go(&fake.url, &["--instance", "one"]);
    assert_eq!(o.code, 0, "{}", o.err);
    for n in ["ci", "fleet", "dev"] {
        assert!(
            o.out
                .contains(&format!("celler-bootstrap: {n} is as declared")),
            "{}",
            o.out
        );
    }
    let log = fake.log();
    assert!(
        log.iter()
            .all(|l| l.starts_with("GET ") && l.contains("auth=Bearer tok")),
        "{log:?}"
    );
    assert!(log[0].starts_with("GET /_api/v1/cache-config/ci "));
}

#[test]
fn a_missing_cache_is_created_with_the_bytes_of_pythons_json_dumps_then_configured() {
    let fake = Fake::start();
    fake.cache("ci", "ci.key", true, 14, 41);
    fake.cache("fleet", "fleet", true, 90, 30);
    let o = Files::new(&list()).go(fake.url.trim_end_matches('/'), &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("celler-bootstrap: created dev"));
    assert!(
        o.out.contains(
            "celler-bootstrap: configured dev (public=False, retention 30 days, priority 41)"
        ),
        "{}",
        o.out
    );
    let log = fake.log();
    let post = log.iter().find(|l| l.starts_with("POST ")).unwrap();
    assert!(post.contains("type=application/json"));
    assert!(
        post.ends_with(r#"body={"keypair": "Generate", "is_public": false, "priority": 41, "store_dir": "/nix/store", "upstream_cache_key_names": ["cache.nixos.org-1"]}"#),
        "{post}"
    );
    let patch = log.iter().find(|l| l.starts_with("PATCH ")).unwrap();
    assert!(patch.starts_with("PATCH /_api/v1/cache-config/dev "));
    assert!(
        patch.ends_with(
            r#"body={"is_public": false, "retention_period": {"Period": 2592000}, "priority": 41}"#
        ),
        "{patch}"
    );
}

#[test]
fn a_different_retention_is_patched_and_nothing_else_is() {
    let fake = Fake::start();
    declared(&fake);
    fake.cache("ci", "ci.key", true, 7, 41);
    let o = Files::new(&list()).go(&fake.url, &[]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(
        o.out.contains(
            "celler-bootstrap: configured ci (public=True, retention 14 days, priority 41)"
        ),
        "{}",
        o.out
    );
    let log = fake.log();
    let writes: Vec<&String> = log.iter().filter(|l| !l.starts_with("GET ")).collect();
    assert_eq!(writes.len(), 1, "{log:?}");
    assert!(writes[0].ends_with(
        r#"body={"is_public": true, "retention_period": {"Period": 1209600}, "priority": 41}"#
    ));
}

#[test]
fn a_cache_that_signs_under_another_key_name_is_drift_for_that_instance_only() {
    let fake = Fake::start();
    declared(&fake);
    let f = Files::new(&list());
    let o = f.go(&fake.url, &["--instance", "two"]);
    assert_eq!(o.code, 1);
    assert!(
        o.err.contains(
            "celler-bootstrap: DRIFT: fleet signs as 'fleet' but two is declared 'fleet.two'"
        ),
        "{}",
        o.err
    );
    // an instance with no declared name, and none given, are not checked
    assert_eq!(f.go(&fake.url, &["--instance", "three"]).code, 0);
    assert_eq!(f.go(&fake.url, &[]).code, 0);
    assert_eq!(f.go(&fake.url, &["--instance=one"]).code, 0);
}

#[test]
fn a_500_on_read_fails_the_run_after_the_other_caches_are_done() {
    let fake = Fake::start();
    declared(&fake);
    fake.state.lock().unwrap().broken.push("GET fleet".into());
    let o = Files::new(&list()).go(&fake.url, &[]);
    assert_eq!(o.code, 1);
    assert!(
        o.err
            .contains("celler-bootstrap: read fleet failed: 500 boom"),
        "{}",
        o.err
    );
    assert!(o.out.contains("celler-bootstrap: dev is as declared"));
}

#[test]
fn a_500_on_create_fails_the_run() {
    let fake = Fake::start();
    fake.cache("ci", "ci.key", true, 14, 41);
    fake.cache("fleet", "fleet", true, 90, 30);
    fake.state.lock().unwrap().broken.push("POST dev".into());
    let o = Files::new(&list()).go(&fake.url, &[]);
    assert_eq!(o.code, 1);
    assert!(
        o.err
            .contains("celler-bootstrap: create dev failed: 500 boom"),
        "{}",
        o.err
    );
}

#[test]
fn a_server_that_does_not_answer_ends_after_the_wait() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let start = std::time::Instant::now();
    let o = Files::new(&list()).go(&format!("http://127.0.0.1:{port}"), &["--wait", "3"]);
    assert_eq!(o.code, 1);
    assert!(
        o.err
            .contains("celler-bootstrap: the server does not answer: "),
        "{}",
        o.err
    );
    let waited = start.elapsed().as_secs();
    assert!((3..=8).contains(&waited), "waited {waited} s");
}

#[test]
fn a_missing_ca_file_or_one_without_certificates_fails() {
    let fake = Fake::start();
    declared(&fake);
    let f = Files::new(&list());
    assert_eq!(
        f.go(&fake.url, &["--cafile", "/nonexistent/ca.pem"]).code,
        1
    );
    let empty = f.dir.path().join("empty.pem");
    fs::write(&empty, "not a certificate\n").unwrap();
    assert_eq!(
        f.go(&fake.url, &["--cafile", empty.to_str().unwrap()]).code,
        1
    );
}

#[test]
fn arguments_follow_argparse_a_missing_one_is_status_two() {
    let o = run(&["bootstrap", "--url", "http://x"], &[], None, "");
    assert_eq!(o.code, 2);
    assert!(
        o.err
            .contains("the following arguments are required: --token-file, --caches"),
        "{}",
        o.err
    );
    assert_eq!(run(&["bootstrap", "--wait", "x"], &[], None, "").code, 2);
    assert_eq!(run(&["bootstrap", "--nope"], &[], None, "").code, 2);
}
