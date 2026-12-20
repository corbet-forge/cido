//! `push-realized`: the old `fleet_celler_realized` (fleet-build-phases.sh) with
//! the reader of `fleet_realized_path`. Pushes every realized closure into the
//! fleet Celler cache named by `--cache` under the writer lease, then reads them back the way
//! a consumer does. The push token is named by file in a private client
//! configuration and never appears on a command line. The `celler` client is run
//! directly: no retry, and a failed push is a failure (unlike the `push`
//! subcommand's default).

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::publish::lease;
use crate::util::{run, run_quiet, terminated_lines};

const PROG: &str = "nixdeploy-build";

/// How creating the private configuration failed: the temp directory itself
/// (the old `mktemp -d ... || return 1`: exit 1 with no message), or the
/// config inside it — the `celler` subdirectory or `config.toml` (the old
/// script counts a failing mkdir or write as a failed push).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFailure {
    TempDir,
    Config,
}

/// A private configuration directory (`celler-config.XXXXXX` under TMPDIR or
/// /tmp, mode 0700) holding `celler/config.toml` with exactly the two lines the
/// old script wrote. Removed on drop, on success and on failure alike.
pub struct PushConfig {
    dir: PathBuf,
}

/// Split a `--cache SERVER:CACHE` value into its two parts, or `None` when it
/// is malformed: no colon, an empty part, or a character outside
/// `[A-Za-z0-9._-]` in either part (a third colon fails this rule too).
pub fn parse_cache(value: &str) -> Option<(&str, &str)> {
    let (server, cache) = value.split_once(':')?;
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    };
    if valid(server) && valid(cache) {
        Some((server, cache))
    } else {
        None
    }
}

impl PushConfig {
    pub fn new(server: &str, url: &str, token_file: &str) -> Result<PushConfig, ConfigFailure> {
        let base = std::env::var("TMPDIR")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/tmp".to_owned());
        let base = Path::new(&base);
        for attempt in 0..100u32 {
            let dir = base.join(format!("celler-config.{}-{}", std::process::id(), attempt));
            // Created 0700 in one step (as `mktemp -d` does): never open, not even for a moment, in a shared /tmp.
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    let celler_dir = dir.join("celler");
                    if fs::create_dir(&celler_dir).is_err() {
                        let _ = fs::remove_dir(&dir);
                        return Err(ConfigFailure::Config);
                    }
                    let text = format!(
                        "[servers.{server}]\nendpoint = \"{url}\"\ntoken-file = \"{token_file}\"\n"
                    );
                    let file = celler_dir.join("config.toml");
                    if fs::write(&file, text).is_err() {
                        let _ = fs::remove_file(&file);
                        let _ = fs::remove_dir(&celler_dir);
                        let _ = fs::remove_dir(&dir);
                        return Err(ConfigFailure::Config);
                    }
                    return Ok(PushConfig { dir });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(ConfigFailure::TempDir),
            }
        }
        Err(ConfigFailure::TempDir)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for PushConfig {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("celler").join("config.toml"));
        let _ = fs::remove_dir(self.dir.join("celler"));
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Append one argument batch to a push call's argv total (the fixed prefix plus
/// the paths), so the total stays within `limit` bytes (`xargs` fills its
/// command-line buffer up to and including the limit); split only when a batch
/// would not fit. Returns the paths of the first batch.
pub fn take_batch<'a>(paths: &'a [&'a str], base: usize, limit: usize) -> &'a [&'a str] {
    let mut used = base;
    let mut n = 0;
    for p in paths {
        let cost = p.len() + 1;
        if n > 0 && used + cost > limit {
            break;
        }
        used += cost;
        n += 1;
    }
    &paths[..n]
}

/// The third `|` field of each terminated line of the results file, in file
/// order, no dedupe (the old `while IFS='|' read -r _id _label target`).
/// A last line without a newline ends the loop before it, as `read` does.
pub fn realized_paths(text: &str) -> Vec<String> {
    terminated_lines(text)
        .iter()
        .map(|line| {
            let mut fields = line.splitn(3, '|');
            fields.next();
            fields.next();
            fields.next().unwrap_or("").to_owned()
        })
        .collect()
}

/// `[ -r file ]`, tested the way the old shell tests it: open for reading
/// and close again, never reading any content (and never `access(2)`). A
/// directory opens for reading too, so the old test passes for one.
pub(crate) fn is_readable(path: &str) -> bool {
    fs::File::open(path).is_ok()
}

fn is_nonempty_file(path: &str) -> bool {
    // `[ -s file ]`: exists and has a size greater than zero.
    fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false)
}

fn is_executable(path: &str) -> bool {
    // `[ -x file ]`.
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path)
        .map(|m| m.mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

pub fn run_push_realized(args: &[String]) -> i32 {
    let results = option(args, "--results");
    let url = option(args, "--url");
    let token_file = option(args, "--token-file");
    let client = option(args, "--client");
    let lock_owner = option(args, "--lock-owner");
    let cache = option(args, "--cache");
    let (Some(results), Some(url), Some(token_file), Some(client), Some(cache)) =
        (results, url, token_file, client, cache)
    else {
        eprintln!("usage: cellertools push-realized --results FILE --url URL --cache SERVER:CACHE --token-file PATH --client PATH [--lock-owner VALUE]");
        return 2;
    };
    let Some((server, cache_name)) = parse_cache(cache) else {
        eprintln!("usage: cellertools push-realized --results FILE --url URL --cache SERVER:CACHE --token-file PATH --client PATH [--lock-owner VALUE]");
        return 2;
    };

    // The order and exit codes are the old function's: lease (1), token path not
    // absolute (2), token unreadable (2), results empty or absent (2), client
    // not executable (2).
    let rc = lease::assert_owned(Path::new(&lease::lock_dir()), lock_owner);
    if rc != 0 {
        return rc;
    }
    if !token_file.starts_with('/') {
        eprintln!("{PROG}: the Celler token path must be absolute");
        return 2;
    }
    if !is_readable(token_file) {
        eprintln!("{PROG}: no Celler push token: {token_file}");
        return 2;
    }
    if !is_nonempty_file(results) {
        eprintln!("{PROG}: no realization results to cache");
        return 2;
    }
    if !is_executable(client) {
        eprintln!("{PROG}: no celler client: {client}");
        return 2;
    }

    let text = match fs::read_to_string(results) {
        Ok(t) => t,
        Err(_) => {
            eprintln!("{PROG}: no realization results to cache");
            return 2;
        }
    };
    let paths = realized_paths(&text);

    // Creating the private configuration: a failure to write it counts as a
    // failed push; a failure to create the temp directory itself is exit 1
    // with no message (the old `mktemp -d ... || return 1`).
    let config = match PushConfig::new(server, url, token_file) {
        Ok(c) => c,
        Err(ConfigFailure::Config) => {
            eprintln!("{PROG}: the Celler push failed");
            return 1;
        }
        Err(ConfigFailure::TempDir) => return 1,
    };
    let mut cmd = Command::new(client);
    cmd.arg("push")
        .arg("-j")
        .arg("3")
        .arg("--ignore-upstream-cache-filter")
        .arg(cache)
        .args(&paths)
        .env("XDG_CONFIG_HOME", config.dir());
    let push_rc = run(&mut cmd);
    drop(config);
    if push_rc != 0 {
        eprintln!("{PROG}: the Celler push failed");
        return 1;
    }

    let mut verify = Command::new("nix");
    verify
        .arg("path-info")
        .arg("--store")
        .arg(format!("{url}/{cache_name}"))
        .arg("-r")
        .args(&paths);
    if run_quiet(&mut verify) != 0 {
        eprintln!("{PROG}: Celler consumer verification failed");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn cache_option_shape() {
        assert_eq!(parse_cache("cache-a:fleet"), Some(("cache-a", "fleet")));
        assert_eq!(
            parse_cache("a.b_c-d:E.F_g-h9"),
            Some(("a.b_c-d", "E.F_g-h9"))
        );
        assert_eq!(parse_cache("fleet"), None);
        assert_eq!(parse_cache(":fleet"), None);
        assert_eq!(parse_cache("cache-a:"), None);
        assert_eq!(parse_cache(":"), None);
        assert_eq!(parse_cache(""), None);
        assert_eq!(parse_cache("a:b:c"), None);
        assert_eq!(parse_cache("a b:c"), None);
        assert_eq!(parse_cache("a:c/d"), None);
        assert_eq!(parse_cache("a:b@c"), None);
    }

    #[test]
    fn the_private_config_directory_is_0700_from_its_creation() {
        let config = PushConfig::new("cache-a", "http://cache.invalid:8080", "/nonexistent/token")
            .expect("config");
        let mode = fs::metadata(config.dir())
            .expect("metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, 0o700, "mode {mode:o}");
        let text =
            fs::read_to_string(config.dir().join("celler").join("config.toml")).expect("config");
        assert!(
            text.starts_with("[servers.cache-a]\n"),
            "config names the cache server:\n{text}"
        );
    }
}
