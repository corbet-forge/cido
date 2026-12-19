//! `push`: `celler push SERVER:CACHE PATH...` that retries a failed push and, for a result cache, does not fail the job
//! over it. Replaces the script `celler-push-retry`.
//!
//! Environment: CELLER (the client, default `celler`), PUSH_ATTEMPTS (default 4), PUSH_BACKOFF (seconds before the second
//! try, default 20; three times as long before each later one), PUSH_FAIL_STATUS (exit status after the last failed try,
//! default 0).

use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use crate::util::{env_nonempty, run};

const PROG: &str = "celler-push-retry";

fn number(name: &str, default: i64) -> Result<i64, i32> {
    match env_nonempty(name) {
        None => Ok(default),
        Some(v) => v.trim().parse().map_err(|_| {
            eprintln!("{PROG}: {name}: integer expression expected");
            2
        }),
    }
}

pub fn run_push(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("usage: celler-push-retry SERVER:CACHE PATH...");
        return 2;
    }
    let celler = env_nonempty("CELLER").unwrap_or_else(|| "celler".to_owned());
    let (attempts, backoff, fail_status) = match (
        number("PUSH_ATTEMPTS", 4),
        number("PUSH_BACKOFF", 20),
        number("PUSH_FAIL_STATUS", 0),
    ) {
        (Ok(a), Ok(b), Ok(f)) => (a, b, f),
        (Err(c), _, _) | (_, Err(c), _) | (_, _, Err(c)) => return c,
    };
    let mut n = 1;
    let mut delay = backoff;
    loop {
        if run(Command::new(&celler).arg("push").args(args)) == 0 {
            return 0;
        }
        if n >= attempts {
            eprintln!(
                "{PROG}: push to {} failed {attempts} times; paths not cached: {}",
                args[0],
                args[1..].join(" ")
            );
            return (fail_status & 0xff) as i32;
        }
        eprintln!(
            "{PROG}: push to {} failed (try {n} of {attempts}); retrying in {delay}s",
            args[0]
        );
        sleep(Duration::from_secs(delay.max(0) as u64));
        n += 1;
        delay = delay.saturating_mul(3);
    }
}
