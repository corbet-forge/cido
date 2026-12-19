//! `bootstrap`: make a Celler server hold exactly the caches of a declared list, with the declared visibility, retention and
//! priority. Idempotent: a cache that exists is only reconfigured when it differs, a cache that is missing is created (with a
//! server-side keypair), a cache that is not in the list is left alone (never deleted here). Replaces the script
//! `celler-bootstrap`.
//!
//!   cellertools bootstrap --url URL --token-file FILE --caches FILE [--cafile PEM] [--instance NAME] [--wait SECONDS]
//!
//! The list is JSON: `{"caches": [{"name", "public", "retentionDays", "priority", "keyName": {"<instance>": "<key name>"}}]}`;
//! `keyName` is optional. The token needs the permissions create-cache, configure-cache and configure-cache-retention.
//! A cache that signs under another key name than the one declared for `--instance` is reported as DRIFT and fails the run.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

const PROG: &str = "celler-bootstrap";
const USAGE: &str = "usage: cellertools bootstrap --url URL --token-file TOKEN_FILE --caches CACHES [--cafile CAFILE] [--instance INSTANCE] [--wait WAIT]";

struct Args {
    url: String,
    token_file: String,
    caches: String,
    cafile: Option<String>,
    instance: Option<String>,
    wait: i64,
}

/// What the server answered: JSON when the body starts with `{` or `[`, else text.
enum Body {
    Json(Value),
    Text(String),
}

impl Body {
    fn show(&self) -> String {
        match self {
            Body::Json(v) => v.to_string(),
            Body::Text(t) => t.clone(),
        }
    }
}

fn parse_args(args: &[String]) -> Result<Args, i32> {
    let (mut url, mut token_file, mut caches, mut cafile, mut instance, mut wait) =
        (None, None, None, None, None, 60i64);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return Err(0);
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let slot = match flag.as_str() {
            "--url" | "--token-file" | "--caches" | "--cafile" | "--instance" | "--wait" => {
                flag.as_str()
            }
            _ => {
                eprintln!("{USAGE}\n{PROG}: error: unrecognized arguments: {arg}");
                return Err(2);
            }
        };
        let Some(value) = inline.or_else(|| it.next().cloned()) else {
            eprintln!("{USAGE}\n{PROG}: error: argument {slot}: expected one argument");
            return Err(2);
        };
        match slot {
            "--url" => url = Some(value),
            "--token-file" => token_file = Some(value),
            "--caches" => caches = Some(value),
            "--cafile" => cafile = Some(value),
            "--instance" => instance = Some(value),
            _ => match value.trim().parse() {
                Ok(n) => wait = n,
                Err(_) => {
                    eprintln!(
                        "{USAGE}\n{PROG}: error: argument --wait: invalid int value: '{value}'"
                    );
                    return Err(2);
                }
            },
        }
    }
    let mut missing = Vec::new();
    for (name, v) in [
        ("--url", url.is_none()),
        ("--token-file", token_file.is_none()),
        ("--caches", caches.is_none()),
    ] {
        if v {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        eprintln!(
            "{USAGE}\n{PROG}: error: the following arguments are required: {}",
            missing.join(", ")
        );
        return Err(2);
    }
    Ok(Args {
        url: url.unwrap_or_default(),
        token_file: token_file.unwrap_or_default(),
        caches: caches.unwrap_or_default(),
        cafile,
        instance,
        wait,
    })
}

/// Python's `json.loads` accepts what serde_json accepts; Python's `bool(x)` of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python's `int(x)` of a JSON number or numeric string.
fn to_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Python's `==` between the server's number and ours (5 == 5.0).
fn same_number(have: Option<&Value>, want: i64) -> bool {
    have.and_then(Value::as_f64)
        .is_some_and(|f| f == want as f64)
}

fn agent(cafile: &Option<String>) -> Result<ureq::Agent, String> {
    let mut tls = TlsConfig::builder();
    if let Some(path) = cafile {
        // like Python's create_default_context(cafile=...): this file alone is trusted
        let pem = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let certs: Vec<Certificate<'static>> = ureq::tls::parse_pem(&pem)
            .filter_map(Result::ok)
            .filter_map(|item| match item {
                ureq::tls::PemItem::Certificate(c) => Some(c.to_owned()),
                _ => None,
            })
            .collect();
        if certs.is_empty() {
            return Err(format!("{path}: no certificate in the file"));
        }
        tls = tls.root_certs(RootCerts::Specific(Arc::new(certs)));
    }
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(tls.build())
        .build();
    Ok(config.into())
}

struct Server {
    agent: ureq::Agent,
    base: String,
    token: String,
}

impl Server {
    /// One request; `Err` is a failure to talk to the server at all (connection, TLS, timeout).
    fn call(&self, method: &str, name: &str, body: Option<String>) -> Result<(u16, Body), String> {
        let url = format!("{}{name}", self.base);
        let builder = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", format!("Bearer {}", self.token));
        let request = match body {
            Some(b) => builder
                .header("Content-Type", "application/json")
                .body(b.into_bytes()),
            None => builder.body(Vec::new()),
        }
        .map_err(|e| e.to_string())?;
        let response = self.agent.run(request).map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let raw = response
            .into_body()
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        if (200..300).contains(&status) {
            if matches!(raw.first(), Some(b'{' | b'[')) {
                return serde_json::from_slice(&raw)
                    .map(|v| (status, Body::Json(v)))
                    .map_err(|e| format!("invalid JSON from the server: {e}"));
            }
            return Ok((
                status,
                Body::Text(String::from_utf8_lossy(&raw).into_owned()),
            ));
        }
        let text: String = String::from_utf8_lossy(&raw).chars().take(300).collect();
        Ok((status, Body::Text(text)))
    }
}

pub fn run_bootstrap(args: &[String]) -> i32 {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(code) => return code,
    };
    match bootstrap(&a) {
        Ok(failed) => i32::from(failed != 0),
        Err(code) => code,
    }
}

fn bootstrap(a: &Args) -> Result<usize, i32> {
    let die = |msg: String| {
        eprintln!("{PROG}: {msg}");
        1
    };
    let token = std::fs::read_to_string(&a.token_file)
        .map_err(|e| die(format!("{}: {e}", a.token_file)))?
        .trim()
        .to_owned();
    let list: Value = serde_json::from_slice(
        &std::fs::read(&a.caches).map_err(|e| die(format!("{}: {e}", a.caches)))?,
    )
    .map_err(|e| die(format!("{}: {e}", a.caches)))?;
    let caches = list
        .get("caches")
        .and_then(Value::as_array)
        .ok_or_else(|| die(format!("{}: no \"caches\" list", a.caches)))?;
    let first = caches
        .first()
        .ok_or_else(|| die("the list holds no cache".to_owned()))?;
    let server = Server {
        agent: agent(&a.cafile).map_err(die)?,
        base: format!("{}/_api/v1/cache-config/", a.url.trim_end_matches('/')),
        token,
    };
    let field = |c: &Value, key: &str| -> Result<Value, i32> {
        c.get(key)
            .cloned()
            .ok_or_else(|| die(format!("a cache of the list has no \"{key}\"")))
    };

    let first_name = field(first, "name")?;
    let first_name = first_name
        .as_str()
        .ok_or_else(|| die("a cache name is not a string".to_owned()))?;
    let deadline = Instant::now() + Duration::from_secs(a.wait.max(0) as u64);
    loop {
        match server.call("GET", first_name, None) {
            Ok(_) => break,
            Err(e) => {
                if Instant::now() > deadline {
                    eprintln!("{PROG}: the server does not answer: {e}");
                    return Err(1);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }

    let mut failed = 0usize;
    for c in caches {
        let name_v = field(c, "name")?;
        let name = name_v
            .as_str()
            .ok_or_else(|| die("a cache name is not a string".to_owned()))?;
        let is_public = truthy(&field(c, "public")?);
        let days = to_int(&field(c, "retentionDays")?)
            .ok_or_else(|| die(format!("{name}: retentionDays is not a number")))?;
        let priority = to_int(&field(c, "priority")?)
            .ok_or_else(|| die(format!("{name}: priority is not a number")))?;
        let period = days * 86400;
        let py_bool = if is_public { "true" } else { "false" };

        let (mut status, mut cur) = server.call("GET", name, None).map_err(die)?;
        if status == 404 {
            // the body bytes are those of Python's json.dumps: ", " and ": " as separators, this key order
            let body = format!(
                "{{\"keypair\": \"Generate\", \"is_public\": {py_bool}, \"priority\": {priority}, \"store_dir\": \"/nix/store\", \"upstream_cache_key_names\": [\"cache.nixos.org-1\"]}}"
            );
            let (st, msg) = server.call("POST", name, Some(body)).map_err(die)?;
            if st != 200 {
                eprintln!("{PROG}: create {name} failed: {st} {}", msg.show());
                failed += 1;
                continue;
            }
            println!("{PROG}: created {name}");
            (status, cur) = server.call("GET", name, None).map_err(die)?;
        }
        if status != 200 {
            eprintln!("{PROG}: read {name} failed: {status} {}", cur.show());
            failed += 1;
            continue;
        }
        let Body::Json(Value::Object(cur)) = cur else {
            return Err(die(format!("read {name}: the answer is not a JSON object")));
        };
        // Drift gate: the key NAME is the prefix of every signature and Nix keys trusted-public-keys by name, so a restore from
        // an old dump that brings back another name makes every host reject this cache without a word. The name cannot be
        // set from here (the secret half never leaves the server).
        let declared = c
            .get("keyName")
            .and_then(|k| k.get(a.instance.as_deref().unwrap_or("")))
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty());
        if let Some(declared) = declared {
            let key = match cur.get("public_key") {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
            };
            let have = key.split(':').next().unwrap_or("");
            if have != declared {
                eprintln!(
                    "{PROG}: DRIFT: {name} signs as '{have}' but {} is declared '{declared}'",
                    a.instance.as_deref().unwrap_or("")
                );
                failed += 1;
            }
        }
        let as_declared = cur
            .get("is_public")
            .is_some_and(|v| v == &Value::Bool(is_public))
            && cur
                .get("retention_period")
                .and_then(|r| r.as_object())
                .is_some_and(|r| r.len() == 1 && same_number(r.get("Period"), period))
            && same_number(cur.get("priority"), priority);
        if as_declared {
            println!("{PROG}: {name} is as declared");
            continue;
        }
        let body = format!("{{\"is_public\": {py_bool}, \"retention_period\": {{\"Period\": {period}}}, \"priority\": {priority}}}");
        let (st, msg) = server.call("PATCH", name, Some(body)).map_err(die)?;
        if st != 200 {
            eprintln!("{PROG}: configure {name} failed: {st} {}", msg.show());
            failed += 1;
        } else {
            let shown = if is_public { "True" } else { "False" };
            println!("{PROG}: configured {name} (public={shown}, retention {days} days, priority {priority})");
        }
    }
    Ok(failed)
}
