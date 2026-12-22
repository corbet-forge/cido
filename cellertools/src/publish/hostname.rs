//! `foreign-hostname`: the runtime (publication) hostname of a foreign target, replacing
//! `nixdeploy_foreign_runtime_hostname` and `nixdeploy_foreign_legacy_hostname`
//! (`nixdeploy-publication.sh`:135-156 in its cdpl form).
//!
//!   cellertools foreign-hostname [--legacy] SELECTOR
//!
//! The map is the environment setting `NIXDEPLOY_FOREIGN_HOSTNAMES="<selector>=<key> ..."`
//! (the legacy one `NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES`). A selector that is not found prints
//! `nixdeploy: no runtime hostname registered for foreign target '<selector>'` on stderr and
//! exits 1; the legacy one prints nothing and exits 0 (no rename in flight).

const USAGE: &str = "usage: cellertools foreign-hostname [--legacy] SELECTOR";

/// The value of a setting like the shell's unquoted expansion in `for pair in ${VAR:-}`:
/// words split on spaces, tabs and newlines. Like the cdpl case pattern `"$1="?*)`, an entry
/// without `=` or with an empty value after it does not match.
fn lookup(setting: &str, selector: &str) -> Option<String> {
    for pair in setting.split([' ', '\t', '\n']) {
        if pair.is_empty() {
            continue;
        }
        if let Some((key, value)) = pair.split_once('=') {
            if key == selector && !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

pub fn run_foreign_hostname(args: &[String]) -> i32 {
    let mut legacy = false;
    let mut selector: Option<String> = None;
    for arg in args {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return 0;
        }
        if arg == "--legacy" {
            legacy = true;
        } else if selector.is_none() && !arg.starts_with('-') {
            selector = Some(arg.clone());
        } else {
            eprintln!("{USAGE}\ncellertools: error: unrecognized arguments: {arg}");
            return 2;
        }
    }
    let Some(selector) = selector else {
        eprintln!("{USAGE}\ncellertools: error: the following arguments are required: SELECTOR");
        return 2;
    };
    if legacy {
        let setting = std::env::var("NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES").unwrap_or_default();
        if let Some(value) = lookup(&setting, &selector) {
            println!("{value}");
        }
        0
    } else {
        let setting = std::env::var("NIXDEPLOY_FOREIGN_HOSTNAMES").unwrap_or_default();
        match lookup(&setting, &selector) {
            Some(value) => {
                println!("{value}");
                0
            }
            None => {
                eprintln!(
                    "nixdeploy: no runtime hostname registered for foreign target '{selector}'"
                );
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_matches_the_cdpl_form() {
        let setting = "laptop=host-laptop desk=desk";
        assert_eq!(lookup(setting, "laptop").as_deref(), Some("host-laptop"));
        assert_eq!(lookup(setting, "desk").as_deref(), Some("desk"));
        assert_eq!(lookup(setting, "unknown"), None);
        // an entry without a value does not match, as the shell pattern `"$1="?*` requires
        assert_eq!(lookup("a= b=x", "a"), None);
        assert_eq!(lookup("a= b=x", "b").as_deref(), Some("x"));
        // words split on tabs and newlines too
        assert_eq!(lookup("a=1\tb=2\nc=3", "c").as_deref(), Some("3"));
    }
}
