//! Operational tools around a Celler Nix binary cache, one binary with subcommands:
//! `bootstrap`, `push`, `push-realized`, `seed`, `mirrorpush`, `fleetsync`,
//! `fleetmirror`, `record`, `foreign-hostname`, `descriptor`, `targets-hosts`,
//! `targets-planes`, `partial`, `pin`, `mirror-request`, `apply-plan` and `queue`.

pub mod bootstrap;
pub mod fleet;
pub mod mirrorpush;
pub mod publish;
pub mod push;
pub mod setfile;
pub mod util;

const USAGE: &str = "usage: cellertools <command> [arguments]

commands:
  bootstrap        make a Celler server hold exactly the declared caches
  push             celler push with retries
  mirrorpush       push the closures of store paths given on stdin over a slow line, in two tiers
  fleetsync        keep a cache complete for the signed deployment set (settings in the environment)
  fleetmirror      push the closures of some hosts to a second cache (settings in the environment)
  record           describe one built bundle in the targets file (publication records)
  foreign-hostname the runtime hostname of a foreign target (settings in the environment)
  descriptor       write one immutable schema-v2 queue request and print its id
  targets-hosts    the sorted host names of a targets file
  targets-planes   the sorted unique plane names of a targets file
  partial          exit 0 when a publication is partial (settings in the environment)
  push-realized    push the realized closures of a results file into the fleet cache and verify them
  seed             archive the flake inputs of a commit into the fleet cache
  pin              pin a built artifact by name into the cache pin directory
  mirror-request   request the Frankfurt mirror for the realized closures of some hosts
  apply-plan       apply a publication plan: record planes, pin packages
  queue            write the queue request of a publication (--built-at TIME is for the recordings and tests only; without it the value is the UTC clock at that point, taken right before the stable base is read)";

/// The whole program: `args` are the arguments after the program name; the result is the exit status.
pub fn run_cli(args: &[String]) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    match command.as_str() {
        "bootstrap" => bootstrap::run_bootstrap(rest),
        "push-realized" => publish::realized::run_push_realized(rest),
        "seed" => publish::seed::run_seed(rest),
        "pin" => publish::run_pin(rest),
        "mirror-request" => publish::run_mirror_request(rest),
        "apply-plan" => publish::run_apply_plan(rest),
        "queue" => publish::run_queue(rest),
        "push" => push::run_push(rest),
        "mirrorpush" => mirrorpush::run_mirrorpush(rest),
        "fleetsync" if rest.is_empty() => fleet::run_fleetsync(),
        "fleetmirror" if rest.is_empty() => fleet::run_fleetmirror(),
        "fleetsync" | "fleetmirror" => {
            eprintln!("usage: cellertools {command} (no arguments; settings in the environment)");
            2
        }
        "record" => publish::run_record(rest),
        "foreign-hostname" => publish::run_foreign_hostname(rest),
        "descriptor" => publish::run_descriptor(rest),
        "targets-hosts" => publish::run_targets_hosts(rest),
        "targets-planes" => publish::run_targets_planes(rest),
        "partial" => publish::run_partial(rest),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            0
        }
        other => {
            eprintln!("cellertools: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}
