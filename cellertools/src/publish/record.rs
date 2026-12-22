//! `record`: describe one built bundle in the targets file, replacing
//! `nixdeploy_artifact_json`, `nixdeploy_record_artifact` and `nixdeploy_record_target`
//! (`nixdeploy-publication.sh`:4-125).
//!
//!   cellertools record --targets-file FILE --host H --plane P --backend B
//!     [--identity I] [--boot-mode managed|none] (--target STOREPATH | --artifact-json JSON)
//!     [--rescue-target STOREPATH | --rescue-artifact-json JSON]
//!
//! With `--target` the artifact is built as the old `nixdeploy_artifact_json` does: the path
//! must sit under `${NIXDEPLOY_STORE_ROOT:-/nix/store}`, the eight build-fact environment
//! variables must be set, `nix path-info --json-format 1 --json -r <target>` (the `nix` on
//! PATH) gives the closure, `narHash` is that of the target and `closureDigest` is
//! `sha256:` plus the sha256 of the compact key-sorted JSON of the entries sorted by path,
//! each `{path, narHash, references(sorted)}`.

use std::fs;
use std::process::Command;

use crate::publish::json::{parse, Json};
use crate::util::{capture, os_message, sha256_hex};

const USAGE: &str = "usage: cellertools record --targets-file FILE --host H --plane P --backend B [--identity I] [--boot-mode managed|none] (--target STOREPATH | --artifact-json JSON) [--rescue-target STOREPATH | --rescue-artifact-json JSON]";

pub(crate) struct Args {
    pub(crate) targets_file: String,
    pub(crate) host: String,
    pub(crate) plane: String,
    pub(crate) backend: String,
    pub(crate) identity: String,
    pub(crate) boot_mode: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) artifact_json: Option<String>,
    pub(crate) rescue_target: Option<String>,
    pub(crate) rescue_artifact_json: Option<String>,
}

impl Args {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        targets_file: &str,
        host: &str,
        plane: &str,
        backend: &str,
        identity: &str,
        boot_mode: Option<&str>,
        target: &str,
        rescue_target: Option<&str>,
    ) -> Args {
        Args {
            targets_file: targets_file.to_owned(),
            host: host.to_owned(),
            plane: plane.to_owned(),
            backend: backend.to_owned(),
            identity: identity.to_owned(),
            boot_mode: boot_mode.filter(|v| !v.is_empty()).map(str::to_owned),
            target: Some(target.to_owned()),
            artifact_json: None,
            rescue_target: rescue_target.filter(|v| !v.is_empty()).map(str::to_owned),
            rescue_artifact_json: None,
        }
    }
}

fn parse_args(args: &[String]) -> Result<Args, i32> {
    let (mut targets_file, mut host, mut plane, mut backend, mut identity) =
        (None, None, None, None, String::new());
    let (mut boot_mode, mut target, mut artifact_json) = (None, None, None);
    let (mut rescue_target, mut rescue_artifact_json) = (None, None);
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
            "--targets-file"
            | "--host"
            | "--plane"
            | "--backend"
            | "--identity"
            | "--boot-mode"
            | "--target"
            | "--artifact-json"
            | "--rescue-target"
            | "--rescue-artifact-json" => flag.as_str(),
            _ => {
                eprintln!("{USAGE}\ncellertools: error: unrecognized arguments: {arg}");
                return Err(2);
            }
        };
        let Some(value) = inline.or_else(|| it.next().cloned()) else {
            eprintln!("{USAGE}\ncellertools: error: argument {slot}: expected one argument");
            return Err(2);
        };
        match slot {
            "--targets-file" => targets_file = Some(value),
            "--host" => host = Some(value),
            "--plane" => plane = Some(value),
            "--backend" => backend = Some(value),
            "--identity" => identity = value,
            "--boot-mode" => boot_mode = Some(value),
            "--target" => target = Some(value),
            "--artifact-json" => artifact_json = Some(value),
            "--rescue-target" => rescue_target = Some(value),
            _ => rescue_artifact_json = Some(value),
        }
    }
    let mut missing = Vec::new();
    for (name, v) in [
        ("--targets-file", targets_file.is_none()),
        ("--host", host.is_none()),
        ("--plane", plane.is_none()),
        ("--backend", backend.is_none()),
    ] {
        if v {
            missing.push(name);
        }
    }
    if target.is_some() == artifact_json.is_some() {
        missing.push("--target|--artifact-json (exactly one)");
    }
    if rescue_target.is_some() && rescue_artifact_json.is_some() {
        eprintln!(
            "{USAGE}\ncellertools: error: --rescue-target and --rescue-artifact-json are exclusive"
        );
        return Err(2);
    }
    if !missing.is_empty() {
        eprintln!(
            "{USAGE}\ncellertools: error: the following arguments are required: {}",
            missing.join(", ")
        );
        return Err(2);
    }
    // shell positional parameters of the old functions: an empty string is "not given".
    if target.as_deref() == Some("") {
        target = None;
    }
    if artifact_json.as_deref() == Some("") {
        artifact_json = None;
    }
    Ok(Args {
        targets_file: targets_file.unwrap_or_default(),
        host: host.unwrap_or_default(),
        plane: plane.unwrap_or_default(),
        backend: backend.unwrap_or_default(),
        identity,
        boot_mode: boot_mode.filter(|v| !v.is_empty()),
        target,
        artifact_json,
        rescue_target: rescue_target.filter(|v| !v.is_empty()),
        rescue_artifact_json: rescue_artifact_json.filter(|v| !v.is_empty()),
    })
}

/// `${NIXDEPLOY_STORE_ROOT:-/nix/store}`, as the shell reads it.
fn store_root() -> String {
    match std::env::var("NIXDEPLOY_STORE_ROOT") {
        Ok(v) if !v.is_empty() => v,
        _ => "/nix/store".to_owned(),
    }
}

/// The eight build facts, in the old order, with the old messages after the colon. The old text
/// came from the shell's `${VAR:?msg}` and carries the shell's own prefix, so it cannot be
/// byte-equal; the Rust text is `nixdeploy: <VAR>: <message>` (review fix 2).
const BUILD_FACTS: [(&str, &str); 8] = [
    ("NIXDEPLOY_SOURCE_REPOSITORY", "missing source repository"),
    ("NIXDEPLOY_SOURCE_REVISION", "missing source revision"),
    ("NIXDEPLOY_SOURCE_LOCK_DIGEST", "missing source lock digest"),
    ("NIXDEPLOY_BUILDER_ID", "missing builder id"),
    (
        "NIXDEPLOY_BUILDER_NIX_VERSION",
        "missing builder Nix version",
    ),
    (
        "NIXDEPLOY_BUILDER_STORE_VERSION",
        "missing builder store version",
    ),
    ("NIXDEPLOY_ARTIFACT_SYSTEM", "missing artifact system"),
    (
        "NIXDEPLOY_MINIMUM_STORE_VERSION",
        "missing minimum store version",
    ),
];

fn required_env(name: &str, message: &str) -> Result<String, i32> {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => {
            eprintln!("nixdeploy: {name}: {message}");
            Err(1)
        }
    }
}

/// `nixdeploy_artifact_json`: the artifact record of one store path.
fn artifact_json(target: &str) -> Result<Json, i32> {
    let root = store_root();
    let prefix = format!("{root}/");
    if !target.starts_with(&prefix) {
        eprintln!("nixdeploy: refusing non-store artifact: {target}");
        return Err(1);
    }
    let mut facts = Vec::with_capacity(BUILD_FACTS.len());
    for (name, message) in BUILD_FACTS {
        facts.push(required_env(name, message)?);
    }
    let (status, out) = capture(Command::new("nix").args([
        "path-info",
        "--json-format",
        "1",
        "--json",
        "-r",
        target,
    ]));
    if status != 0 {
        return Err(1);
    }
    let closure = parse(&out).map_err(|_| 1)?;
    let Some(entries) = closure.as_object() else {
        return Err(1);
    };
    let nar_hash = closure
        .get(target)
        .and_then(|e| e.get("narHash"))
        .and_then(Json::as_str)
        .ok_or(1)?
        .to_owned();
    let mut canonical: Vec<Json> = Vec::with_capacity(entries.len());
    for (path, entry) in entries {
        let entry_nar = entry.get("narHash").and_then(Json::as_str).ok_or(1)?;
        let references = entry.get("references").and_then(Json::as_array).ok_or(1)?;
        let mut refs: Vec<String> = Vec::with_capacity(references.len());
        for r in references {
            refs.push(r.as_str().ok_or(1)?.to_owned());
        }
        refs.sort();
        canonical.push(Json::Object(vec![
            ("path".to_owned(), Json::Str(path.clone())),
            ("narHash".to_owned(), Json::Str(entry_nar.to_owned())),
            (
                "references".to_owned(),
                Json::Array(refs.into_iter().map(Json::Str).collect()),
            ),
        ]));
    }
    canonical.sort_by(|a, b| {
        let ka = a.get("path").and_then(Json::as_str).unwrap_or("");
        let kb = b.get("path").and_then(Json::as_str).unwrap_or("");
        ka.cmp(kb)
    });
    let canonical_text = Json::Array(canonical).compact_sorted();
    let closure_digest = format!("sha256:{}", sha256_hex(canonical_text.as_bytes()));
    let [repository, revision, lock_digest, builder_id, nix_version, store_version, system, minimum] =
        <[String; 8]>::try_from(facts).map_err(|_| 1)?;
    Ok(Json::Object(vec![
        ("target".to_owned(), Json::Str(target.to_owned())),
        ("narHash".to_owned(), Json::Str(nar_hash)),
        ("closureDigest".to_owned(), Json::Str(closure_digest)),
        (
            "provenance".to_owned(),
            Json::Object(vec![
                (
                    "source".to_owned(),
                    Json::Object(vec![
                        ("repository".to_owned(), Json::Str(repository)),
                        ("revision".to_owned(), Json::Str(revision)),
                        ("lockDigest".to_owned(), Json::Str(lock_digest)),
                    ]),
                ),
                (
                    "builder".to_owned(),
                    Json::Object(vec![
                        ("id".to_owned(), Json::Str(builder_id)),
                        ("nixVersion".to_owned(), Json::Str(nix_version)),
                        ("storeVersion".to_owned(), Json::Str(store_version)),
                    ]),
                ),
            ]),
        ),
        (
            "requirements".to_owned(),
            Json::Object(vec![
                ("system".to_owned(), Json::Str(system)),
                ("minimumStoreVersion".to_owned(), Json::Str(minimum)),
            ]),
        ),
    ]))
}

pub fn run_record(args: &[String]) -> i32 {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(code) => return code,
    };
    match record(&args) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

pub(crate) fn record(args: &Args) -> Result<(), i32> {
    let artifact = match (&args.target, &args.artifact_json) {
        (Some(t), _) => artifact_json(t)?,
        (_, Some(j)) => parse(j).map_err(|_| 1)?,
        (None, None) => return Err(2),
    };
    let rescue = match (&args.rescue_target, &args.rescue_artifact_json) {
        (Some(t), _) => Some(artifact_json(t)?),
        (_, Some(j)) => Some(parse(j).map_err(|_| 1)?),
        (None, None) => None,
    };
    // Boot rules and refusals exactly as the old `nixdeploy_record_artifact` (:61-97).
    // Note the old order: the boot checks run on the already-built artifacts, and a rescue
    // artifact is built before them (`nixdeploy_record_target`, :118-124).
    let boot: Option<Json> = match args.boot_mode.as_deref() {
        None => {
            if args.backend == "nixos" {
                eprintln!(
                    "nixdeploy: nixos artifact {}/{} must declare boot authority",
                    args.host, args.plane
                );
                return Err(1);
            }
            None
        }
        Some("none") => {
            match args.backend.as_str() {
                "nixos" | "system-manager" => {}
                other => {
                    eprintln!("nixdeploy: {other} cannot declare boot authority");
                    return Err(1);
                }
            }
            if rescue.is_some() {
                eprintln!(
                    "nixdeploy: unmanaged boot artifact {}/{} cannot carry nixrescue",
                    args.host, args.plane
                );
                return Err(1);
            }
            Some(Json::Object(vec![(
                "mode".to_owned(),
                Json::Str("none".to_owned()),
            )]))
        }
        Some("managed") => {
            match args.backend.as_str() {
                "nixos" | "system-manager" => {}
                other => {
                    eprintln!("nixdeploy: {other} cannot declare boot authority");
                    return Err(1);
                }
            }
            let mut roles = vec![(
                "primary".to_owned(),
                Json::Object(vec![("artifact".to_owned(), artifact.clone())]),
            )];
            if let Some(rescue) = rescue {
                roles.push((
                    "nixrescue".to_owned(),
                    Json::Object(vec![("artifact".to_owned(), rescue)]),
                ));
            }
            Some(Json::Object(vec![
                ("mode".to_owned(), Json::Str("managed".to_owned())),
                ("roles".to_owned(), Json::Object(roles)),
            ]))
        }
        Some(other) => {
            eprintln!(
                "nixdeploy: unknown boot mode for {}/{}: {other}",
                args.host, args.plane
            );
            return Err(1);
        }
    };
    let mut leaf_pairs = vec![
        ("backend".to_owned(), Json::Str(args.backend.clone())),
        ("artifact".to_owned(), artifact.clone()),
    ];
    if !args.identity.is_empty() {
        leaf_pairs.push(("identity".to_owned(), Json::Str(args.identity.clone())));
    }
    if let Some(boot) = boot {
        leaf_pairs.push(("boot".to_owned(), boot));
    }
    let leaf = Json::Object(leaf_pairs);
    let text = fs::read_to_string(&args.targets_file).map_err(|error| {
        eprintln!("nixdeploy: {}: {}", args.targets_file, os_message(&error));
        1
    })?;
    let mut root = parse(&text)
        .ok()
        .filter(|v| v.as_object().is_some())
        .ok_or_else(|| {
            eprintln!("nixdeploy: {}: not a JSON object", args.targets_file);
            1
        })?;
    // .[host].planes[plane] = leaf, creating the intermediate objects as jq does.
    // jq creates a missing (or null) host and planes, and fails (the old function returns 1) on any
    // other non-object value at either place.
    let mut host_obj = match root.get(&args.host) {
        None | Some(Json::Null) => {
            Json::Object(vec![("planes".to_owned(), Json::Object(Vec::new()))])
        }
        Some(existing) if existing.as_object().is_some() => existing.clone(),
        Some(_) => return Err(1),
    };
    match host_obj.get("planes") {
        None | Some(Json::Null) => host_obj.set("planes", Json::Object(Vec::new())),
        Some(existing) if existing.as_object().is_some() => {}
        Some(_) => return Err(1),
    }
    let mut planes = host_obj
        .get("planes")
        .cloned()
        .unwrap_or(Json::Object(Vec::new()));
    planes.set(&args.plane, leaf);
    host_obj.set("planes", planes);
    root.set(&args.host, host_obj);
    let next = format!("{}.next", args.targets_file);
    let body = format!("{}\n", root.pretty());
    fs::write(&next, body).map_err(|_| 1)?;
    fs::rename(&next, &args.targets_file).map_err(|_| 1)?;
    Ok(())
}
