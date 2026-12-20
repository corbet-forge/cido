//! `assert_owned`: the old `fleet_cache_lock_assert_owned` of fleet-cache-lock.sh.
//! The publication subcommands only assert the cache-writer lease; taking and
//! holding it stays with the caller (fleet-build.sh).

use std::fs;
use std::path::Path;

pub const DEFAULT_LOCK_DIR: &str = "/var/lib/nixdeploy/locks/fleet-lock";

/// The lock directory: `$FLEET_CACHE_LOCK`, or the default the old script used.
pub fn lock_dir() -> String {
    crate::util::env_nonempty("FLEET_CACHE_LOCK").unwrap_or_else(|| DEFAULT_LOCK_DIR.to_owned())
}

/// Assert that the lease in `lock_dir` is owned by `owner` (the old first message
/// when `owner` is empty or absent). On failure the old message goes to stderr and
/// the returned status is 1.
pub fn assert_owned(lock_dir: &Path, owner: Option<&str>) -> i32 {
    let owner = owner.unwrap_or("");
    if owner.is_empty() {
        eprintln!("fleet cache writer lease is not owned by this process");
        return 1;
    }
    let record = lock_dir.join("owner");
    // The old `[ -f "$asserted_lock/owner" ]`: a regular file (symlinks followed); a directory there is "absent".
    if !record.is_file() {
        eprintln!("fleet cache writer lease owner record is absent");
        return 1;
    }
    // The old `[ "$(cat ...)" = "$lock_owner" ]`: `$(...)` strips every
    // trailing newline from the command output, and nothing else (no spaces,
    // no `\r`). A record that exists but cannot be read reads as empty
    // through `$(cat ...)`, so it compares as empty: the third message.
    let held = match fs::read(record.as_path()) {
        Ok(bytes) => String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .to_owned(),
        Err(_) => String::new(),
    };
    if held != owner {
        eprintln!("fleet cache writer lease belongs to another process");
        return 1;
    }
    0
}
