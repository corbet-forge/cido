# cido

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The outputs letter of the forge family `cid`: the stores that build outputs wait in, and the software that feeds and
keeps them. This letter holds the packages below.

| Package | Kind | What |
|---|---|---|
| [`cellertools`](cellertools/) | program | `cellertools`, one binary with the operational tools around a Celler cache: the cache operations `bootstrap`, `push`, `mirrorpush`, `fleetsync`, `fleetmirror` and the fleet publication subcommands `record`, `foreign-hostname`, `descriptor`, `targets-hosts`, `targets-planes`, `partial`, `push-realized`, `seed`, `pin`, `mirror-request`, `apply-plan`, `queue` (see below) |
| [`ccch/`](ccch/) | program | `ccch`, the cache edge: an S3 endpoint for build tools that keeps hot copies of one store on local disk, with its wrapper scripts in [`ccch/contrib/`](ccch/contrib/); released as one static program (workflow `release-ccch`, tag `ccch-v<version>`) |
| [`kache/`](kache/) | third-party release | [kache](https://github.com/kunobi-ninja/kache), the compiler cache, with our patches, released as two static programs (workflow `release-kache`, tag `kache-v<version>`); see [`ccch/README.md`](ccch/README.md#kache-the-compiler-cache-with-our-patches) |
| [`celler/`](celler/) | third-party release | [Celler](https://github.com/celler-cache/celler) (Apache-2.0), the Nix binary cache server and client, compiled from one pinned upstream commit with our patches and released as two static programs |

## cellertools: operating a Celler cache

One binary, 17 subcommands: five cache-operation subcommands and 12 fleet-publication subcommands. Every setting is a
flag or an environment variable; nothing names a machine, a cache or a publisher of ours. The tools call `celler`,
`nix-store`, `nix` and `curl` from `PATH`, as the shell scripts they replace did.

| Command | What it does |
|---|---|
| `cellertools bootstrap --url URL --token-file FILE --caches FILE [--cafile PEM] [--instance NAME] [--wait SECONDS]` | Makes a Celler server hold exactly the caches of a JSON list (`{"caches": [{"name", "public", "retentionDays", "priority", "keyName": {"<instance>": "<key name>"}}]}`): creates a missing cache with a server-side keypair, reconfigures visibility, retention and priority only when they differ, never deletes, waits for the API, and fails with `DRIFT` when a cache signs under another key name than the one declared for `--instance`. The token needs the permissions create-cache, configure-cache and configure-cache-retention. |
| `cellertools push SERVER:CACHE PATH...` | `celler push` that retries a transient failure: `PUSH_ATTEMPTS` tries (4), `PUSH_BACKOFF` seconds before the second (20, then three times as long before each later one). After the last failure it exits with `PUSH_FAIL_STATUS` (default 0: a result cache is an accelerator, a warning names the paths). `CELLER` names the client. |
| `cellertools mirrorpush SERVER:CACHE < roots` | Pushes the closures of the store paths on stdin over a slow, lossy line our own first and the public ones (those the local store holds a `cache.nixos.org-1` signature for; `NIX` names the program that reads them) after them, everything either way. With `MIRROR_PART=own`, only our own part is pushed (unset pushes both; any other value is refused with status 2). With `MIRROR_REQUEST` and `MIRROR_REQUEST_SHA`, a changed request file puts the public paths off (status 3). Each of the two parts goes in two tiers: small paths (up to `MIRROR_SMALL_MAX_MIB`, 64) in one batch with up to `MIRROR_SMALL_ATTEMPTS` (3) attempts of `MIRROR_SMALL_TIMEOUT` (3600 s); the others one `celler push` each, smallest first, `MIRROR_BIG_JOBS` (2) at once, `MIRROR_BIG_ATTEMPTS` (2) attempts of `MIRROR_BIG_TIMEOUT` (7200 s) each. `CELLER` and `NIX_STORE` name the programs. Exit: 0 all requested paths landed, 1 something did not, 2 usage error or no roots, 3 public paths put off. |
| `cellertools fleetsync` | Realizes and pushes the retained roots of a signed deployment set (the stable set's targets, the sets promoted before it up to `RETAIN_SETS`, the pins) when they changed or once a day, then fails unless the cache serves every path of every closure. Environment: `STATE`, `CELLER_URL`, `CELLER_NAME`, `CACHE`, `ORIGIN` (the publisher's origin: `channels/stable.json`, `promotions/`, `releases/`), `PINS`, `RETAIN_SETS`, `CREDENTIALS_DIRECTORY` (holds `push-token`). |
| `cellertools fleetmirror` | Pushes the stable set's targets for `MIRROR_HOSTS` (a JSON array) and the last publication's request (`SPOOL/request`) to a second cache (while a push is in flight a newer request gets an own-only `MIRROR_PART=own` push beside the running uploads without killing them, every pass puts remaining public paths off on status 3 without counting towards the three-pass limit, and a request arriving after a finished push or during the check gets another pass up to three), then fails unless that cache serves every path of their closures. Environment: `STATE`, `MIRROR_URL`, `MIRROR_NAME`, `MIRROR_HOSTS`, `CACHE`, `ORIGIN`, `SPOOL`, `CREDENTIALS_DIRECTORY`; `CELLERTOOLS_MIRROR_PUSH` names another program for the push (default: this binary's `mirrorpush`). |

### Publication subcommands

| Command | What it does |
|---|---|
| `cellertools record --targets-file FILE --host H --plane P --backend B [--identity I] [--boot-mode managed\|none] (--target STOREPATH \| --artifact-json JSON) [--rescue-target STOREPATH \| --rescue-artifact-json JSON]` | Describes one built bundle in the targets file (publication records). |
| `cellertools foreign-hostname [--legacy] SELECTOR` | Prints the runtime hostname of a foreign target (settings in the environment). |
| `cellertools descriptor --output FILE --targets STOREPATH --expected-base none\|sha256:<64hex> --built-at YYYY-MM-DDTHH:MM:SSZ [--hosts "a b"] [--planes "x y"]` | Writes one immutable schema-v2 queue request and prints its id. |
| `cellertools targets-hosts FILE` | Prints the sorted host names of a targets file. |
| `cellertools targets-planes FILE` | Prints the sorted unique plane names of a targets file. |
| `cellertools partial` | Exits 0 when a publication is partial (settings in the environment). |
| `cellertools push-realized --results FILE --url URL --cache SERVER:CACHE --token-file PATH --client PATH [--lock-owner VALUE]` | Pushes the realized closures of a results file into the fleet cache and verifies them. |
| `cellertools seed --flake REF --url URL --cache SERVER:CACHE --token-file PATH [--client PATH \| --client-installable INSTALLABLE]` | Archives the flake inputs of a commit into the fleet cache. |
| `cellertools pin --name NAME --target PATH --lock-owner VALUE` | Pins a built artifact by name into the cache pin directory. |
| `cellertools mirror-request --results FILE --spool DIR --revision HEX --lock-owner VALUE [--] [HOST...]` | Requests the mirror for the realized closures of some hosts. |
| `cellertools apply-plan --plan FILE --results FILE --targets FILE --lock-owner VALUE` | Applies a publication plan: records planes and pins packages. |
| `cellertools queue --targets FILE --out-link PATH --queue-dir DIR --stable-url URL --lock-owner VALUE --selected N [--built-at TIME]` | Writes the queue request of a publication. |

Exit statuses follow the shell scripts these replace: 127 for a missing required setting, the status of the failing program
when `celler`, `nix-store` or `curl` fails, 2 for usage.
A command refuses an argument it does not know (`push` hands its arguments to `celler`), and a file that is there
but cannot be read ends the run with exit 1 and its name; it is never taken for an empty one.

```sh
cargo test -p cellertools
```

One difference from the shell scripts: the retained lists and the ids derived from them are sorted bytewise (the C locale), where the scripts used the locale of the unit.

A release is the product `cellertools` (`program = "cellertools"` in `.ci/release.toml`): dispatch the workflow `release-cellertools` on `main`. It builds one static x86_64 Linux program (musl) from the commit, `cellertools-v<version>-x86_64-unknown-linux-musl`, beside `SHA256SUMS`, in the release tagged `cellertools-v<version>`; the version is the one in `cellertools/Cargo.toml`.

The tests run the real binary against stub programs and a fake server; none of them touches a real cache.

## celler: the Nix cache server

Upstream publishes no binaries, so this repository compiles its exact source and publishes the result as a release.
Celler runs here with the patches of `celler/patches` (they carry Celler's licence, Apache-2.0). Nothing is compiled on a commit; a deployment takes the released files by version
and checksum.

| File | What it holds |
|---|---|
| `celler/patches/` | Our changes, applied in file name order. `0001`: with `max-stored-size` in `[garbage-collection]` the collection goes by size, not by age (only above the limit, `0` = no limit; what cache.nixos.org has first, then the longest unused), and a narinfo request counts as use. |
| `celler/upstream.toml` | The upstream repository and one exact commit. The release build fetches that commit and refuses anything else (a branch or a tag is never trusted). |
| `celler/pyproject.toml` | The release number. This is not a Python project: it is the one file a release table can read a version from. Upstream's own version stays at 0.1.0, so the number is ours and rises by one step in the commit that moves the pin. |
| `.ci/release-build-celler.sh` | The release build: fetch the pinned commit, compile, check the result. |

### How a release is cut

A release is the product `celler` (`program = "celler"` in `.ci/release.toml`). Dispatch the workflow `release-celler` on
`main`. It builds two static x86_64 Linux programs (musl, linked by the toolchain's own `rust-lld`), `cellerd` (the
server) and `celler` (the client), checks that each is static, holds no build path and starts, and publishes them as
`cellerd-v<version>-x86_64-unknown-linux-musl` and `celler-v<version>-x86_64-unknown-linux-musl` beside `SHA256SUMS`,
in the release tagged `celler-v<version>`.

The release build needs a Rust toolchain with the `x86_64-unknown-linux-musl` target, a C compiler, `git` and `file`.

### How to move the pin

Change `commit` in `celler/upstream.toml` and `version` in `celler/pyproject.toml` together in one commit (the version
rises by one step: a release number is used once), then dispatch the release. The build stops if the version in
`celler/pyproject.toml` is not the version the release run asks for.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception (see `LICENSE` and `LICENSES/`).
