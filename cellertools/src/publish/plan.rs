//! `apply-plan`: the old `fleet_apply_publication_plan` with
//! `fleet_realized_path` (fleet-build-phases.sh). Reads the publication plan
//! line by line under the writer lease: a `plane` line looks its target (and
//! rescue, when one is named) up in the realization results and records it in
//! the targets file (slice 1's `record` code); a `package` line pins its
//! target by name (`pin`). Every line is tried; the exit is 1 when any line
//! failed, else 0. A last plan line without a final newline is not read, and
//! the last field of a line is the rest of the line after the seventh `|`.
//! Unlike the old shell, a plan or results file that cannot be read, or the targets
//! file of a plan that names a plane, ends the run with exit 1 and a line naming
//! it, before anything is done.

use std::fs;
use std::path::Path;

use crate::publish::json::parse;
use crate::publish::lease;
use crate::publish::pin::pin_artifact;
use crate::publish::record::{record, Args as RecordArgs};
use crate::util::{options, os_message, terminated_lines};

const PROG: &str = "nixdeploy-build";
const USAGE: &str =
    "usage: cellertools apply-plan --plan FILE --results FILE --targets FILE --lock-owner VALUE";

/// The text of one input file of `apply-plan`. A file that cannot be read is never taken for an empty one.
fn input(path: &str) -> Result<String, i32> {
    fs::read_to_string(path).map_err(|error| {
        eprintln!("{PROG}: {path}: {}", os_message(&error));
        1
    })
}

/// The path of the first results line whose id matches `wanted_id` (the old
/// `fleet_realized_path`): on no match, the old message to stderr.
fn realized_path<'a>(entries: &'a [(String, String)], wanted_id: &str) -> Option<&'a str> {
    for (id, path) in entries {
        if id == wanted_id {
            return Some(path.as_str());
        }
    }
    eprintln!("{PROG}: no realized target for {wanted_id}");
    None
}

/// The old `fleet_apply_publication_plan` body, lease check included. The
/// build facts come from the environment exactly as slice 1's `record` reads
/// them.
pub(crate) fn apply_publication_plan(
    plan_file: &str,
    results_file: &str,
    targets_file: &str,
    lock_owner: Option<&str>,
) -> i32 {
    let rc = lease::assert_owned(Path::new(&lease::lock_dir()), lock_owner);
    if rc != 0 {
        return rc;
    }
    let (Ok(results_text), Ok(plan_text)) = (input(results_file), input(plan_file)) else {
        return 1;
    };
    // Only a plane is recorded in the targets file: a build of packages alone has none.
    let planes = terminated_lines(&plan_text)
        .iter()
        .any(|line| line.split('|').next() == Some("plane"));
    if planes {
        let Ok(targets_text) = input(targets_file) else {
            return 1;
        };
        if !parse(&targets_text).is_ok_and(|t| t.as_object().is_some()) {
            eprintln!("{PROG}: {targets_file}: not a JSON object");
            return 1;
        }
    }
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in terminated_lines(&results_text) {
        let mut fields = line.splitn(3, '|');
        let id = fields.next().unwrap_or("");
        fields.next();
        let target = fields.next().unwrap_or("");
        entries.push((id.to_owned(), target.to_owned()));
    }
    let mut failed = false;
    for line in terminated_lines(&plan_text) {
        let mut fields = line.splitn(8, '|');
        let field = |it: &mut std::str::SplitN<'_, char>| it.next().unwrap_or("").to_owned();
        let kind = field(&mut fields);
        let field1 = field(&mut fields);
        let plane = field(&mut fields);
        let backend = field(&mut fields);
        let identity = field(&mut fields);
        let boot_mode = field(&mut fields);
        let target_id = field(&mut fields);
        let rescue_id = field(&mut fields);
        let Some(target) = realized_path(&entries, &target_id) else {
            failed = true;
            continue;
        };
        let target = target.to_owned();
        match kind.as_str() {
            "plane" => {
                let identity = if identity == "-" {
                    String::new()
                } else {
                    identity
                };
                let boot_mode = if boot_mode == "-" {
                    String::new()
                } else {
                    boot_mode
                };
                let mut rescue_target: Option<String> = None;
                if rescue_id != "-" {
                    match realized_path(&entries, &rescue_id) {
                        Some(path) => rescue_target = Some(path.to_owned()),
                        None => {
                            failed = true;
                            continue;
                        }
                    }
                }
                let args = RecordArgs::new(
                    targets_file,
                    &field1,
                    &plane,
                    &backend,
                    &identity,
                    Some(boot_mode.as_str()),
                    &target,
                    rescue_target.as_deref(),
                );
                if record(&args).is_err() {
                    failed = true;
                }
            }
            "package" => {
                if pin_artifact(&field1, &target, lock_owner) != 0 {
                    failed = true;
                }
            }
            _ => {
                eprintln!("{PROG}: unknown publication plan kind: {kind}");
                failed = true;
            }
        }
    }
    if failed {
        1
    } else {
        0
    }
}

pub fn run_apply_plan(args: &[String]) -> i32 {
    let names = ["--plan", "--results", "--targets", "--lock-owner"];
    let Some([Some(plan), Some(results), Some(targets), lock_owner]) = options(args, names) else {
        eprintln!("{USAGE}");
        return 2;
    };
    if plan.is_empty() || results.is_empty() || targets.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    apply_publication_plan(&plan, &results, &targets, lock_owner.as_deref())
}
