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
use std::path::{Path, PathBuf};

use crate::publish::lease;
use crate::util::{env_nonempty, os_message, quoted_path};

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

enum EnsureError {
    Create {
        path: PathBuf,
        error: std::io::Error,
    },
    ChangeMode {
        error: std::io::Error,
    },
}

/// `install -m0750 -d`: create the directory (and any missing parents), then
/// set mode 0750 on the directory itself, also when it already exists. An
/// existing non-directory at the path (or under it) is a failure.
fn ensure_dir_0750(path: &str) -> Result<(), EnsureError> {
    let p = Path::new(path);
    create_dir_all_reporting(p).map_err(|(path, error)| EnsureError::Create { path, error })?;
    if !p.is_dir() {
        // `create_dir_all` above already failed on a non-directory, so this
        // is unreachable; kept as the guard the old code had.
        return Err(EnsureError::Create {
            path: p.to_path_buf(),
            error: std::io::Error::from_raw_os_error(17),
        });
    }
    fs::set_permissions(p, fs::Permissions::from_mode(0o750))
        .map_err(|error| EnsureError::ChangeMode { error })
}

/// `mkdir -p` / `install -d` semantics with the failing component reported:
/// GNU coreutils name the first path component they cannot create (or that
/// stands in the way), not necessarily the full target. Symlinks named by a
/// component are followed, as both tools follow them.
pub(crate) fn create_dir_all_reporting(path: &Path) -> Result<(), (PathBuf, std::io::Error)> {
    // Ancestors from the root (or `.`) down to the full path.
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut cur: Option<&Path> = Some(path);
    while let Some(c) = cur {
        chain.push(c.to_path_buf());
        cur = c.parent();
    }
    chain.reverse();
    for component in &chain {
        match fs::metadata(component) {
            Ok(meta) if meta.is_dir() => continue,
            Ok(_) => {
                // GNU mkdir -p and install -d name the non-directory
                // component, with ENOTDIR when it is an intermediate one;
                // EEXIST is only the answer when the target itself is the
                // non-directory.
                let errno = if component.as_path() == path { 17 } else { 20 };
                return Err((component.clone(), std::io::Error::from_raw_os_error(errno)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // `metadata` on a dangling symlink reports NotFound, but the
                // name exists; coreutils report EEXIST there (as `mkdir -p`).
                if component.symlink_metadata().is_ok() {
                    // A symlink to a non-directory: metadata would have
                    // succeeded above, so only a dangling symlink reaches
                    // here, and it stands in the way as EEXIST.
                    return Err((component.clone(), std::io::Error::from_raw_os_error(17)));
                }
                match fs::create_dir(component) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Lost a race, or a dangling symlink appeared: as
                        // coreutils, accept only a directory now.
                        if !component.is_dir() {
                            return Err((component.clone(), e));
                        }
                    }
                    Err(e) => return Err((component.clone(), e)),
                }
            }
            Err(e) => return Err((component.clone(), e)),
        }
    }
    Ok(())
}

/// The `mv -Tf` line for a failed rename, as GNU mv prints it in the C
/// locale: a destination that is a directory is named first, a missing
/// source is a `cannot stat` line, anything else is `cannot move`.
pub(crate) fn mv_error_line(source: &Path, dest: &Path, error: &std::io::Error) -> String {
    let src = source.to_string_lossy();
    let dst = dest.to_string_lossy();
    if dest.is_dir() {
        format!(
            "mv: cannot overwrite directory {} with non-directory {}",
            quoted_path(&dst),
            quoted_path(&src)
        )
    } else if error.kind() == std::io::ErrorKind::NotFound && !source.exists() {
        format!(
            "mv: cannot stat {}: {}",
            quoted_path(&src),
            os_message(error)
        )
    } else {
        format!(
            "mv: cannot move {} to {}: {}",
            quoted_path(&src),
            quoted_path(&dst),
            os_message(error)
        )
    }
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
    if let Err(err) = ensure_dir_0750(&pin_dir) {
        match err {
            EnsureError::Create { path, error } => {
                eprintln!(
                    "install: cannot create directory {}: {}",
                    quoted_path(&path.to_string_lossy()),
                    os_message(&error)
                );
            }
            EnsureError::ChangeMode { error } => {
                eprintln!(
                    "install: cannot change permissions of {}: {}",
                    quoted_path(&pin_dir),
                    os_message(&error)
                );
            }
        }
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
        Ok(())
    })();
    if let Err(error) = written {
        // The shell's own redirect error, with this program's name in place
        // of the shell's file-and-line prefix (the one differing line).
        eprintln!(
            "nixdeploy-build: {}: {}",
            temp.to_string_lossy(),
            os_message(&error)
        );
        let _ = fs::remove_file(&temp);
        return 1;
    }
    if let Err(error) = fs::set_permissions(&temp, fs::Permissions::from_mode(0o444)) {
        if error.kind() == std::io::ErrorKind::NotFound {
            eprintln!(
                "chmod: cannot access {}: {}",
                quoted_path(&temp.to_string_lossy()),
                os_message(&error)
            );
        } else {
            eprintln!(
                "chmod: changing permissions of {}: {}",
                quoted_path(&temp.to_string_lossy()),
                os_message(&error)
            );
        }
        let _ = fs::remove_file(&temp);
        return 1;
    }
    // `mv -T`: a file at the pin name is replaced; a directory there is a
    // failure (and the temp file is removed).
    if let Err(error) = fs::rename(&temp, &dest) {
        eprintln!("{}", mv_error_line(&temp, &dest, &error));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_in_an_intermediate_component_is_not_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "x").unwrap();
        let target = file.join("pins");
        let (reported, error) = create_dir_all_reporting(&target).unwrap_err();
        assert_eq!(reported, file);
        assert_eq!(os_message(&error), "Not a directory");
    }

    #[test]
    fn a_file_as_the_target_is_file_exists_under_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pins");
        fs::write(&file, "x").unwrap();
        let (reported, error) = create_dir_all_reporting(&file).unwrap_err();
        assert_eq!(reported, file);
        assert_eq!(os_message(&error), "File exists");
    }
}
