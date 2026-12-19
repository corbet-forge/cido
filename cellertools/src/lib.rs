//! Operational tools around a Celler Nix binary cache, one binary with subcommands:
//! `bootstrap`, `push`, `mirrorpush`, `fleetsync` and `fleetmirror`.

pub mod bootstrap;
pub mod fleet;
pub mod mirrorpush;
pub mod push;
pub mod setfile;
pub mod util;

const USAGE: &str = "usage: cellertools <command> [arguments]

commands:
  bootstrap     make a Celler server hold exactly the declared caches
  push          celler push with retries
  mirrorpush    push the closures of store paths given on stdin over a slow line, in two tiers
  fleetsync     keep a cache complete for the signed deployment set (settings in the environment)
  fleetmirror   push the closures of some hosts to a second cache (settings in the environment)";

/// The whole program: `args` are the arguments after the program name; the result is the exit status.
pub fn run_cli(args: &[String]) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    match command.as_str() {
        "bootstrap" => bootstrap::run_bootstrap(rest),
        "push" => push::run_push(rest),
        "mirrorpush" => mirrorpush::run_mirrorpush(rest),
        "fleetsync" => fleet::run_fleetsync(),
        "fleetmirror" => fleet::run_fleetmirror(),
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
