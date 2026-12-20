//! `pin`: the old `pin_cache_artifact` (fleet-build.sh). Pin a built artifact
//! by its stable logical name into the cache pin directory, under the writer
//! lease: the pin file `<dir>/<name>` holds the store path and a newline with
//! mode 0444, written to a temp file and renamed over the old pin. The pin
//! directory (`$NIXDEPLOY_CACHE_PIN_DIR`, default
//! `/var/lib/nixdeploy/cache-pins`) is created with mode 0750 as
//! `install -m0750 -d` does. A bad name, a non-store target or a relative pin
//! directory is exit 2 with no message, as the old function.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::publish::lease;
use crate::util::env_nonempty;

pub const DEFAULT_PIN_DIR: &str = "/var/lib/nixdeploy/cache-pins";

const USAGE: &str = "usage: cellertools pin --name NAME --target PATH --lock-owner VALUE";

fn option(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == name {
            return args.get(i + 1).cloned();
        }
        if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
            return Some(value.to_owned());
        }
        i += 1;
    }
    None
}

/// `install -m0750 -d`: create the directory (and any missing parents), then
/// set mode 0750 on the directory itself, also when it already exists. An
/// existing non-directory at the path (or under it) is a failure.
fn ensure_dir_0750(path: &str) -> Result<(), ()> {
    let p = Path::new(path);
    fs::create_dir_all(p).map_err(|_| ())?;
    if !p.is_dir() {
        return Err(());
    }
    fs::set_permissions(p, fs::Permissions::from_mode(0o750)).map_err(|_| ())
}

/// Pin `target` under `name`: the old `pin_cache_artifact` body, lease check
/// included. Exit 0 prints the `NIXDEPLOY_CACHE_PIN` line; 1 is the lease or
/// a write failure (the temp file is removed); 2 is a bad name, target or pin
/// directory, with no message.
pub(crate) fn pin_artifact(name: &str, target: &str, lock_owner: Option<&str>) -> i32 {
    let rc = lease::assert_owned(Path::new(&lease::lock_dir()), lock_owner);
    if rc != 0 {
        return rc;
    }
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return 2;
    }
    if !target.starts_with("/nix/store/") {
        return 2;
    }
    let pin_dir =
        env_nonempty("NIXDEPLOY_CACHE_PIN_DIR").unwrap_or_else(|| DEFAULT_PIN_DIR.to_owned());
    if !pin_dir.starts_with('/') {
        return 2;
    }
    if ensure_dir_0750(&pin_dir).is_err() {
        return 1;
    }
    let dir = Path::new(&pin_dir);
    let temp = dir.join(format!(".{name}.{}.next", std::process::id()));
    let dest = dir.join(name);
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o444)
            .open(&temp)?;
        file.write_all(target.as_bytes())?;
        file.write_all(b"\n")?;
        drop(file);
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o444))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return 1;
    }
    // `mv -T`: a file at the pin name is replaced; a directory there is a
    // failure (and the temp file is removed).
    if fs::rename(&temp, &dest).is_err() {
        let _ = fs::remove_file(&temp);
        return 1;
    }
    println!("NIXDEPLOY_CACHE_PIN name={name} target={target}");
    0
}

pub fn run_pin(args: &[String]) -> i32 {
    let name = option(args, "--name").unwrap_or_default();
    let target = option(args, "--target").unwrap_or_default();
    let lock_owner = option(args, "--lock-owner");
    // Any other flag is a usage error; the known flags and their values are
    // consumed pairwise by `option` above.
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let flag = arg.split('=').next().unwrap_or(arg.as_str());
        match flag {
            "--name" | "--target" | "--lock-owner" => {
                i += if arg.contains('=') { 1 } else { 2 };
            }
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    pin_artifact(&name, &target, lock_owner.as_deref())
}
