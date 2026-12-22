//! `descriptor`, `targets-hosts`, `targets-planes` and `partial`, replacing
//! `nixdeploy_write_descriptor` and the selector readers of `nixdeploy-publication.sh`
//! (:127-174, :202-236).
//!
//!   cellertools descriptor --output FILE --targets STOREPATH
//!     --expected-base none|sha256:<64 hex> --built-at YYYY-MM-DDTHH:MM:SSZ
//!     [--hosts "a b"] [--planes "x y"]
//!   cellertools targets-hosts FILE
//!   cellertools targets-planes FILE
//!   cellertools partial
//!
//! The descriptor writer does not sort or deduplicate the selectors and does not invent a
//! `builtAt` (it is given by the caller); the worker refuses an unsorted list and a request
//! file with any write bit. Refusals are silent (a bare `return 1` in the old code) except
//! for the non-ASCII refusal below. Strings are single-line without NUL (a token with a
//! newline in it would split, like the shell's word splitting).

use std::fs;
use std::os::unix::fs::PermissionsExt;

use crate::publish::json::{parse, Json};
use crate::util::{env_nonempty, os_message, sha256_hex};

const DESCRIPTOR_USAGE: &str = "usage: cellertools descriptor --output FILE --targets STOREPATH --expected-base none|sha256:<64hex> --built-at YYYY-MM-DDTHH:MM:SSZ [--hosts \"a b\"] [--planes \"x y\"]";
const HOSTS_USAGE: &str = "usage: cellertools targets-hosts FILE";
const PLANES_USAGE: &str = "usage: cellertools targets-planes FILE";
const PARTIAL_USAGE: &str = "usage: cellertools partial";

/// Split a selector list as the old `nixdeploy_selector_json` does (`set -f; for v in $selected`):
/// on spaces, tabs and newlines, empty items dropped, order kept, no deduplication.
/// `queue_publication` passes newline-separated `nixdeploy_target_hosts` output, so newlines
/// must split exactly like spaces (review fix 1).
pub fn split_selectors(selected: &str) -> Vec<String> {
    selected
        .split([' ', '\t', '\n'])
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `${NIXDEPLOY_STORE_ROOT:-/nix/store}`, as the shell reads it.
fn store_root() -> String {
    match std::env::var("NIXDEPLOY_STORE_ROOT") {
        Ok(v) if !v.is_empty() => v,
        _ => "/nix/store".to_owned(),
    }
}

/// The `sha256:<64 hex>` shape, length 71. Deliberately stricter than the old `case` arm
/// (`sha256:[0-9a-f][0-9a-f]*` plus the length test), whose glob `*` lets anything follow the first
/// hex digit: the old writer accepted `sha256:ab` + 62 non-hex characters, which the worker then
/// refused (`nixdeploy-publisher.py:175`). Here every one of the 64 characters must be lowercase hex.
pub(crate) fn is_sha256_id(value: &str) -> bool {
    value.len() == 71
        && value.starts_with("sha256:")
        && value[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// `????-??-??T??:??:??Z` as the shell's case pattern reads it: position 4 and 7 are `-`,
/// 10 is `T`, 13 and 16 are `:`, 19 is `Z`; every other position takes any single character.
fn has_built_at_shape(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'Z'
}

/// A field with a non-ASCII byte. The canonical bytes of jq (`-cS`, raw) and of the Python
/// worker (`sort_keys`, escaped) agree only on ASCII, so the writer refuses the rest
/// (cut, section 3.2 notes).
fn refuse_non_ascii(fields: &[&str]) -> bool {
    fields.iter().any(|f| !f.is_ascii())
}

struct DescriptorArgs {
    output: String,
    targets: String,
    expected_base: String,
    built_at: String,
    hosts: String,
    planes: String,
}

fn parse_descriptor_args(args: &[String]) -> Result<DescriptorArgs, i32> {
    let (mut output, mut targets, mut expected_base, mut built_at) = (None, None, None, None);
    let (mut hosts, mut planes) = (String::new(), String::new());
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            println!("{DESCRIPTOR_USAGE}");
            return Err(0);
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let slot = match flag.as_str() {
            "--output" | "--targets" | "--expected-base" | "--built-at" | "--hosts"
            | "--planes" => flag.as_str(),
            _ => {
                eprintln!("{DESCRIPTOR_USAGE}\ncellertools: error: unrecognized arguments: {arg}");
                return Err(2);
            }
        };
        let Some(value) = inline.or_else(|| it.next().cloned()) else {
            eprintln!(
                "{DESCRIPTOR_USAGE}\ncellertools: error: argument {slot}: expected one argument"
            );
            return Err(2);
        };
        match slot {
            "--output" => output = Some(value),
            "--targets" => targets = Some(value),
            "--expected-base" => expected_base = Some(value),
            "--built-at" => built_at = Some(value),
            "--hosts" => hosts = value,
            _ => planes = value,
        }
    }
    let mut missing = Vec::new();
    for (name, v) in [
        ("--output", output.is_none()),
        ("--targets", targets.is_none()),
        ("--expected-base", expected_base.is_none()),
        ("--built-at", built_at.is_none()),
    ] {
        if v {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        eprintln!(
            "{DESCRIPTOR_USAGE}\ncellertools: error: the following arguments are required: {}",
            missing.join(", ")
        );
        return Err(2);
    }
    Ok(DescriptorArgs {
        output: output.unwrap_or_default(),
        targets: targets.unwrap_or_default(),
        expected_base: expected_base.unwrap_or_default(),
        built_at: built_at.unwrap_or_default(),
        hosts,
        planes,
    })
}

pub fn run_descriptor(args: &[String]) -> i32 {
    let a = match parse_descriptor_args(args) {
        Ok(a) => a,
        Err(code) => return code,
    };
    match write_descriptor(
        &a.output,
        &a.targets,
        &a.expected_base,
        &a.built_at,
        &a.hosts,
        &a.planes,
    ) {
        Some(request_id) => {
            println!("{request_id}");
            0
        }
        None => 1,
    }
}

/// The old `nixdeploy_write_descriptor` without its stdout line: writes the request (mode 0444) and returns its id.
/// `None` is the old bare `return 1` (nothing on stderr, except the non-ASCII refusal). `descriptor` calls it.
pub(crate) fn write_descriptor(
    output: &str,
    targets: &str,
    expected_base: &str,
    built_at: &str,
    hosts: &str,
    planes: &str,
) -> Option<String> {
    let (request_id, text) =
        descriptor_text(output, targets, expected_base, built_at, hosts, planes)?;
    if !write_request_file(output, &text) {
        return None;
    }
    Some(request_id)
}

/// Writes the request text to `output` and sets mode 0444; `false` when the
/// file cannot be written (nothing else is done then).
pub(crate) fn write_request_file(output: &str, text: &str) -> bool {
    if fs::write(output, text).is_err() {
        return false;
    }
    let _ = fs::set_permissions(output, fs::Permissions::from_mode(0o444));
    true
}

/// The request's id and its full text (the sorted body with `requestId`
/// added, one trailing newline), computed without touching the disk. The
/// id depends on the body alone, so `queue` can name its GC root before the
/// file exists. `None` for the same refusals as [`write_descriptor`].
pub(crate) fn descriptor_text(
    output: &str,
    targets: &str,
    expected_base: &str,
    built_at: &str,
    hosts: &str,
    planes: &str,
) -> Option<(String, String)> {
    // The old checks, each a bare `return 1` with nothing on stderr (review fix 3).
    let prefix = format!("{}/", store_root());
    if !targets.starts_with(&prefix) {
        return None;
    }
    let expected: Json = if expected_base == "none" {
        Json::Null
    } else if is_sha256_id(expected_base) {
        Json::Str(expected_base.to_owned())
    } else {
        return None;
    };
    if !has_built_at_shape(built_at) {
        return None;
    }
    let host_tokens = split_selectors(hosts);
    let plane_tokens = split_selectors(planes);
    // Non-ASCII in any field is refused; the value is named on stderr so the caller can see it.
    let mut fields: Vec<&str> = vec![output, targets, expected_base, built_at];
    fields.extend(host_tokens.iter().map(String::as_str));
    fields.extend(plane_tokens.iter().map(String::as_str));
    if refuse_non_ascii(&fields) {
        let bad = fields.iter().find(|f| !f.is_ascii()).unwrap_or(&"");
        eprintln!("nixdeploy: refusing non-ASCII value: {bad}");
        return None;
    }
    if targets.contains('\0') || built_at.contains('\0') {
        return None;
    }
    let body = Json::Object(vec![
        ("schemaVersion".to_owned(), Json::int(2)),
        ("targetsFile".to_owned(), Json::Str(targets.to_owned())),
        ("expectedBase".to_owned(), expected),
        ("builtAt".to_owned(), Json::Str(built_at.to_owned())),
        (
            "hosts".to_owned(),
            Json::Array(host_tokens.into_iter().map(Json::Str).collect()),
        ),
        (
            "planes".to_owned(),
            Json::Array(plane_tokens.into_iter().map(Json::Str).collect()),
        ),
    ]);
    let request_id = format!("request-{}", sha256_hex(body.compact_sorted().as_bytes()));
    let mut full = body;
    full.set("requestId", Json::Str(request_id.clone()));
    let text = format!("{}\n", full.pretty_sorted());
    Some((request_id, text))
}

pub(crate) fn read_targets(path: &str) -> Result<Json, i32> {
    let text = fs::read_to_string(path).map_err(|error| {
        eprintln!("nixdeploy: {path}: {}", os_message(&error));
        1
    })?;
    let value = parse(&text)
        .ok()
        .filter(|v| v.as_object().is_some())
        .ok_or_else(|| {
            eprintln!("nixdeploy: {path}: not a JSON object");
            1
        })?;
    Ok(value)
}

pub fn run_targets_hosts(args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("{HOSTS_USAGE}\ncellertools: error: the following arguments are required: FILE");
        return 2;
    };
    if args.len() > 1 {
        eprintln!(
            "{HOSTS_USAGE}\ncellertools: error: unrecognized arguments: {}",
            args[1]
        );
        return 2;
    }
    let Ok(root) = read_targets(path) else {
        return 1;
    };
    for h in target_hosts(&root) {
        println!("{h}");
    }
    0
}

pub fn run_targets_planes(args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("{PLANES_USAGE}\ncellertools: error: the following arguments are required: FILE");
        return 2;
    };
    if args.len() > 1 {
        eprintln!(
            "{PLANES_USAGE}\ncellertools: error: unrecognized arguments: {}",
            args[1]
        );
        return 2;
    }
    let Ok(root) = read_targets(path) else {
        return 1;
    };
    for p in target_planes(&root) {
        println!("{p}");
    }
    0
}

pub fn run_partial(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!(
            "{PARTIAL_USAGE}\ncellertools: error: unrecognized arguments: {}",
            args[0]
        );
        return 2;
    }
    if is_partial() {
        0
    } else {
        1
    }
}

/// The old `nixdeploy_publication_is_partial`: any selector set makes a partial request.
pub(crate) fn is_partial() -> bool {
    env_nonempty("NIXDEPLOY_HOSTS").is_some()
        || env_nonempty("NIXDEPLOY_PLANES").is_some()
        || env_nonempty("NIXDEPLOY_EXCLUDE_TARGETS").is_some()
}

/// The old `nixdeploy_target_hosts`: the targets file's host keys, sorted.
pub(crate) fn target_hosts(root: &Json) -> Vec<String> {
    let mut hosts: Vec<String> = root
        .as_object()
        .map(|pairs| pairs.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    hosts.sort();
    hosts
}

/// The old `nixdeploy_target_planes`: every plane name of every host, sorted, unique.
pub(crate) fn target_planes(root: &Json) -> Vec<String> {
    let mut planes: Vec<String> = Vec::new();
    if let Some(hosts) = root.as_object() {
        for (_, host) in hosts {
            if let Some(plane_obj) = host.get("planes").and_then(Json::as_object) {
                for (name, _) in plane_obj {
                    planes.push(name.clone());
                }
            }
        }
    }
    planes.sort();
    planes.dedup();
    planes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_split_on_space_tab_newline() {
        assert_eq!(split_selectors("a b\tc\nd  e\n"), ["a", "b", "c", "d", "e"]);
        assert!(split_selectors("").is_empty());
        assert!(split_selectors("  \t\n ").is_empty());
        // order kept, no deduplication
        assert_eq!(split_selectors("b a b"), ["b", "a", "b"]);
    }

    #[test]
    fn built_at_shape() {
        assert!(has_built_at_shape("2001-08-12T08:00:00Z"));
        assert!(!has_built_at_shape("2001-08-12 08:00:00Z"));
        assert!(!has_built_at_shape("2001-08-12T08:00:00"));
        assert!(!has_built_at_shape("2001-08-12T08:00:00+01:00"));
        assert!(!has_built_at_shape(""));
    }

    #[test]
    fn sha256_id_shape() {
        assert!(is_sha256_id(&format!("sha256:{}", "c".repeat(64))));
        assert!(!is_sha256_id("sha256:abc"));
        assert!(!is_sha256_id(&format!("sha256:{}", "C".repeat(64))));
        assert!(!is_sha256_id("none"));
    }
}
