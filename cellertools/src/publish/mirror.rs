//! `mirror-request`: the old `fleet_celler_mirror_request`
//! (fleet-build-phases.sh). Request the Frankfurt mirror under the writer
//! lease by writing `<spool>/request` (mode 0644, atomically renamed):
//! `revision <hex>` and one store path per line — the `nixos-<host>` and
//! `fra-<host>` realizations whose host is one of the HOST arguments, in file
//! order, no dedupe. The request is only ever a note: a failed write prints
//! the old `NIXDEPLOY_MIRROR_FAILED` line to stderr and exits 0, and no
//! matching host prints `NIXDEPLOY_MIRROR_SKIPPED`.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::publish::lease;
use crate::util::terminated_lines;

const PROG: &str = "nixdeploy-build";
const USAGE: &str =
    "usage: cellertools mirror-request --results FILE --spool DIR --revision HEX --lock-owner VALUE [--] [HOST...]";

struct Args {
    results: String,
    spool: String,
    revision: String,
    lock_owner: Option<String>,
    hosts: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Args, i32> {
    let mut results = String::new();
    let mut spool = String::new();
    let mut revision = String::new();
    let mut lock_owner = None;
    let mut hosts = Vec::new();
    let mut positional = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if positional {
            hosts.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            positional = true;
            i += 1;
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        let slot = match flag {
            "--results" | "--spool" | "--revision" | "--lock-owner" => flag,
            _ if flag.starts_with("--") => {
                eprintln!("{USAGE}");
                return Err(2);
            }
            _ => {
                hosts.push(arg.clone());
                i += 1;
                continue;
            }
        };
        let value = match inline {
            Some(v) => {
                i += 1;
                v
            }
            None => {
                let v = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
                v
            }
        };
        match slot {
            "--results" => results = value,
            "--spool" => spool = value,
            "--revision" => revision = value,
            _ => lock_owner = Some(value),
        }
    }
    Ok(Args {
        results,
        spool,
        revision,
        lock_owner,
        hosts,
    })
}

/// Six random alphanumerics, the `mktemp` suffix of the old write.
fn random_suffix() -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0u8; 6];
    let read = fs::File::open("/dev/urandom")
        .map(|mut f| f.read_exact(&mut bytes).is_ok())
        .unwrap_or(false);
    if !read {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ ((std::process::id() as u64) << 32);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((nanos >> (i * 8)) & 0xff) as u8 ^ (nanos >> 29) as u8;
        }
    }
    bytes
        .iter()
        .map(|b| CHARS[usize::from(*b % 62)] as char)
        .collect()
}

/// The temp name of the mirror write, in the spool directory: it starts with
/// `.request.` and so never matches a request a reader would pick up.
pub fn mirror_temp_name() -> String {
    format!(".request.{}", random_suffix())
}

fn failed_note(spool: &str) -> i32 {
    eprintln!(
        "note: NIXDEPLOY_MIRROR_FAILED the mirror request could not be written to {spool}; \
         the next publication or the 30-minute celler-fleet-mirror run completes the Frankfurt mirror"
    );
    0
}

/// The old `fleet_celler_mirror_request` body, lease check included. Exit 1
/// only without writer ownership, 2 for bad arguments, 0 otherwise.
pub(crate) fn mirror_request(
    results: &str,
    spool: &str,
    revision: &str,
    hosts: &[String],
    lock_owner: Option<&str>,
) -> i32 {
    let rc = lease::assert_owned(Path::new(&lease::lock_dir()), lock_owner);
    if rc != 0 {
        return rc;
    }
    if !spool.starts_with('/') {
        eprintln!("{PROG}: the mirror spool path must be absolute");
        return 2;
    }
    if revision.is_empty()
        || !revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        eprintln!("{PROG}: the mirror request needs a revision");
        return 2;
    }
    let nonempty = fs::metadata(results).map(|m| m.len() > 0).unwrap_or(false);
    if !nonempty {
        eprintln!("{PROG}: no realization results to mirror");
        return 2;
    }
    let text = match fs::read_to_string(results) {
        Ok(t) => t,
        Err(_) => {
            eprintln!("{PROG}: no realization results to mirror");
            return 2;
        }
    };
    // The ids whose host is named, in file order, no dedupe: `nixos-<h>` and
    // `fra-<h>` are taken when `<h>` is one of the HOST arguments (the old
    // exact word match in `" $hosts "`). The path is the rest of the line
    // after the second `|`, untrimmed; a last line without a final newline
    // is not read.
    let mut targets: Vec<String> = Vec::new();
    for line in terminated_lines(&text) {
        let mut fields = line.splitn(3, '|');
        let id = fields.next().unwrap_or("");
        fields.next();
        let target = fields.next().unwrap_or("");
        let host = id
            .strip_prefix("nixos-")
            .or_else(|| id.strip_prefix("fra-"));
        if let Some(host) = host {
            if hosts.iter().any(|h| h == host) {
                targets.push(target.to_owned());
            }
        }
    }
    if targets.is_empty() {
        println!("NIXDEPLOY_MIRROR_SKIPPED no mirrored host in this publication");
        return 0;
    }
    let spool_path = Path::new(spool);
    if fs::create_dir_all(spool_path).is_err() {
        return failed_note(spool);
    }
    let mut body = format!("revision {revision}\n");
    for target in &targets {
        body.push_str(target);
        body.push('\n');
    }
    let mut temp_path = None;
    for _ in 0..100u32 {
        let candidate = spool_path.join(mirror_temp_name());
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return failed_note(spool),
        };
        let written = file.write_all(body.as_bytes()).and_then(|()| file.flush());
        drop(file);
        if written.is_err() {
            let _ = fs::remove_file(&candidate);
            return failed_note(spool);
        }
        if fs::set_permissions(&candidate, fs::Permissions::from_mode(0o644)).is_err() {
            let _ = fs::remove_file(&candidate);
            return failed_note(spool);
        }
        temp_path = Some(candidate);
        break;
    }
    let Some(temp) = temp_path else {
        return failed_note(spool);
    };
    if fs::rename(&temp, spool_path.join("request")).is_err() {
        let _ = fs::remove_file(&temp);
        return failed_note(spool);
    }
    println!(
        "NIXDEPLOY_MIRROR_QUEUED targets={} revision={revision} request={spool}/request",
        targets.len()
    );
    0
}

pub fn run_mirror_request(args: &[String]) -> i32 {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(code) => return code,
    };
    mirror_request(
        &args.results,
        &args.spool,
        &args.revision,
        &args.hosts,
        args.lock_owner.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::mirror_temp_name;

    #[test]
    fn temp_name_starts_with_request_prefix() {
        for _ in 0..20 {
            let name = mirror_temp_name();
            assert!(name.starts_with(".request."), "{name}");
            assert_eq!(name.len(), ".request.".len() + 6, "{name}");
            assert!(
                name[".request.".len()..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric()),
                "{name}"
            );
        }
    }
}
