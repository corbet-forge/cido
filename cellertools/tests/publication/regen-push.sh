#!/bin/sh
# Record the argv lines, config texts, stdout, stderr and exit codes of the OLD shell
# publication functions (fleet_celler_realized, fleet_celler_client, fleet_celler_seed)
# against stub celler and nix programs. Usage: OLD_SCRIPTS=<dir of the old scripts> sh regen-push.sh
# The recordings are the oracle for the Rust tests in ../publish.rs.
#
# Declared substitution (the only one): the old shell hard-codes the fleet
# Celler cache (one fixed server and cache name, in the push argument and in
# the `[servers.<server>]` config line). The Rust subcommands take it as the
# required `--cache SERVER:CACHE` option, and the tests pass the invented
# value `cache-a:fleet`. To record the same behaviour under that invented
# name, the copies of the old functions below get ONE textual substitution,
# applied only to this recorder's copies: the old hard-coded push argument
# becomes `cache-a:fleet` and the old hard-coded config server becomes
# `cache-a` (the sed programs below find both old values by their shape). The reason: the
# recordings must name no server of ours, while everything else (argv shape,
# config text shape, exit codes) is recorded unchanged.
set -eu

if [ "${OLD_SCRIPTS:-}" = "" ]; then
  echo "regen-push.sh: OLD_SCRIPTS is not set" >&2
  exit 2
fi
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
golden="$here/golden-push"
mkdir -p "$golden"

. "$OLD_SCRIPTS/fleet-cache-lock.sh"
# The declared substitution (see the header): a substituted copy of the old
# phases file, so `fleet_celler_realized` records `cache-a:fleet`.
phases_copy=$(mktemp)
trap 'rm -f -- "$phases_copy"' EXIT HUP INT TERM
sed 's/[A-Za-z0-9_-]*:fleet\b/cache-a:fleet/g; s/\[servers\.[^]]*\]/[servers.cache-a]/g' \
  "$OLD_SCRIPTS/fleet-build-phases.sh" > "$phases_copy"
. "$phases_copy"
rm -f -- "$phases_copy"
trap - EXIT HUP INT TERM
# fleet_celler_client and fleet_celler_seed live in fleet-build.sh, the driver
# script (only its functions are sourced here; the script itself is not run).
# fleet_celler_client derives the client installable from this repository and
# the source revision; the recording stands in for it. The same declared
# substitution is applied to this recorder's copy of the two functions.
fleet_celler_installable() { printf '%s\n' 'git+https://example.invalid/nixcache?rev=0123456789abcdef0123456789abcdef01234567#packages.x86_64-linux.celler'; }
eval "$(sed -n '/^fleet_celler_client()/,/^}/p; /^fleet_celler_seed()/,/^}/p' "$OLD_SCRIPTS/fleet-build.sh" | sed 's/[A-Za-z0-9_-]*:fleet\b/cache-a:fleet/g; s/\[servers\.[^]]*\]/[servers.cache-a]/g')"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
bin="$work/bin"
mkdir "$bin"
log="$work/calls.log"
config_copy="$work/config.copy"
: > "$log"

# Stub celler: one line per call (argv space-joined, the config dir replaced by
# <CONFIG>), the copied config text, and the names (never the values) of the
# environment variables it was started with.
cat > "$bin/celler" <<'EOF'
#!/bin/sh
{
  printf 'celler'
  for a in "$@"; do printf ' %s' "$a"; done
  printf ' xdg=%s\n' "$(printf '%s' "$XDG_CONFIG_HOME" | sed "s|$XDG_CONFIG_HOME|<CONFIG>|")"
  printf 'env:'
  env | while IFS='=' read -r n _v; do
    case "$n" in
      CALL_LOG|CONFIG_COPY|STUB_*|XDG_CONFIG_HOME|PATH) printf ' %s' "$n" ;;
    esac
  done | tr '\n' ' ' | sed 's/ $//'
  printf '\n'
} >> "$CALL_LOG"
if [ -n "${XDG_CONFIG_HOME:-}" ]; then
  mkdir -p "$(dirname "$CONFIG_COPY")"
  printf '%s\n' "--- config begin" >> "$CONFIG_COPY"
  cat "$XDG_CONFIG_HOME/celler/config.toml" >> "$CONFIG_COPY"
  printf '%s\n' "--- config end" >> "$CONFIG_COPY"
fi
exit "${STUB_CELLER_RC:-0}"
EOF
# Stub nix: flake archive prints a fixed JSON (nested path values, one duplicate);
# build prints a fixed out path; path-info is the consumer verification.
cat > "$bin/nix" <<'EOF'
#!/bin/sh
{
  printf 'nix'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$CALL_LOG"
case "$1 ${2:-}" in
  "flake archive")
    printf '%s\n' "$STUB_ARCHIVE_JSON"
    ;;
  "build --no-link")
    printf '%s\n' "$STUB_BUILD_OUT"
    ;;
  "path-info --store")
    case " $* " in
      *"${STUB_VERIFY_FAIL:-__never__}"*) exit 1 ;;
    esac
    ;;
esac
exit "${STUB_NIX_RC:-0}"
EOF
chmod +x "$bin/celler" "$bin/nix"
# The installable build lands the client at <out>/bin/celler.
mkdir -p "$work/out/bin"
cp "$bin/celler" "$work/out/bin/celler"

run_case() {
  # $1 = name, $2... = the command to run; records stdout, stderr, exit code, the
  # argv lines and the copied config text of this run.
  name=$1
  shift
  : > "$log"
  rm -f "$config_copy"
  set +e
  "$@" > "$work/$name.stdout" 2> "$work/$name.stderr"
  rc=$?
  set -e
  {
    printf 'exit=%s\n' "$rc"
    printf '%s\n' '--- stdout'
    cat "$work/$name.stdout"
    printf '%s\n' '--- stderr'
    cat "$work/$name.stderr"
    printf '%s\n' '--- calls'
    cat "$log"
    if [ -f "$config_copy" ]; then
      cat "$config_copy"
    fi
  } > "$golden/$name.txt"
}

# Fixtures shared by the scenarios.
lock_dir="$work/lock"
mkdir "$lock_dir"
owner_record="$lock_dir/owner"
printf 'lock-owner-1\n' > "$owner_record"
token_file="$work/celler.token"
printf 'secret-token-value\n' > "$token_file"
results="$work/results"
printf 'id-a|label a|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a\n' > "$results"
printf 'id-b|label b|/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b\n' >> "$results"
printf 'id-c|label c|/nix/store/cccccccccccccccccccccccccccccccc-pkg-c\n' >> "$results"
empty_results="$work/empty-results"
: > "$empty_results"
url='http://cache.invalid:8080'
export CALL_LOG="$log"
export CONFIG_COPY="$config_copy"

export FLEET_CACHE_LOCK="$lock_dir"
export STUB_BUILD_OUT="$work/out"
export STUB_ARCHIVE_JSON='{"version":1,"nodes":{"root":{"path":"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a"},"nixpkgs":{"locked":{"path":"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b"},"inputs":["/nix/store/cccccccccccccccccccccccccccccccc-pkg-c"]},"duplicate":{"path":"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b"}}}'

# push-realized: success with three paths. The stub nix is on PATH for the
# consumer verification (path-info); the recordings name it as plain `nix`.
export PATH="$bin:$PATH"
export STUB_CONFIG_PATHS="$token_file $results"
export STUB_VERIFY_FAIL=''
lock_owner=lock-owner-1
export STUB_CELLER_RC=0
run_case push-success fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"

# push-realized: the celler push fails.
export STUB_CELLER_RC=7
run_case push-failure fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"
export STUB_CELLER_RC=0

# push-realized: the consumer verification fails.
export STUB_VERIFY_FAIL='pkg-b'
run_case verify-failure fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"
export STUB_VERIFY_FAIL=''

# push-realized: the four rc-2 refusals.
run_case refuse-relative-token fleet_celler_realized "$results" "$url" "relative.token" "$bin/celler"
run_case refuse-unreadable-token fleet_celler_realized "$results" "$url" "$work/absent.token" "$bin/celler"
run_case refuse-empty-results fleet_celler_realized "$empty_results" "$url" "$token_file" "$bin/celler"
run_case refuse-absent-client fleet_celler_realized "$results" "$url" "$token_file" "$bin/absent"

# push-realized: the three lease refusals (the lease check comes first).
lock_owner=
run_case lease-owner-absent fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"
lock_owner=lock-owner-1
rm -f "$owner_record"
run_case lease-record-absent fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"
printf 'another-owner\n' > "$owner_record"
run_case lease-other-owner fleet_celler_realized "$results" "$url" "$token_file" "$bin/celler"
printf 'lock-owner-1\n' > "$owner_record"

# seed: without a token it is a note and exit 0. CELLER_URL is the caller's
# setting throughout (the recording host sets it like fleet-build.sh does).
export CELLER_URL="$url"
export CI_CREDENTIALS_DIR="$work/no-credentials"
run_case seed-no-token fleet_celler_seed

# seed: success with nested path values and a duplicate. fleet_celler_seed takes
# the client from PATH (the stub), the flake reference from $FLAKE_FLEET.
export CI_CREDENTIALS_DIR="$work/credentials"
mkdir "$CI_CREDENTIALS_DIR"
printf 'secret-token-value\n' > "$CI_CREDENTIALS_DIR/celler.token"
FLAKE_FLEET='git+file:///some/repo?rev=0123456789abcdef0123456789abcdef01234567&shallow=1'
export FLAKE_FLEET
run_case seed-success fleet_celler_seed

# seed: no paths in the archive output.
export STUB_ARCHIVE_JSON='{"version":1,"nodes":{}}'
run_case seed-no-paths fleet_celler_seed
export STUB_ARCHIVE_JSON='{"version":1,"nodes":{"root":{"path":"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a"},"nixpkgs":{"locked":{"path":"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b"},"inputs":["/nix/store/cccccccccccccccccccccccccccccccc-pkg-c"]},"duplicate":{"path":"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b"}}}'

# seed: the client is built from the installable when celler is not on PATH,
# and a failing client leaves its exit code behind.
seed_fallback() {
  # `nix` stays reachable; `celler` alone must be missing from PATH.
  mkdir -p "$work/nix-only-path"
  ln -sf "$bin/nix" "$work/nix-only-path/nix"
  PATH="$work/nix-only-path:/usr/bin:/bin" fleet_celler_seed
}
run_case seed-client-built seed_fallback
export STUB_CELLER_RC=5
run_case seed-push-failure fleet_celler_seed
export STUB_CELLER_RC=0

# push-realized: a last results line without a final newline is not read
# (the old `read` loop drops it), and an empty client is refused as rc 2.
# The token argument is $work/celler.token here, as the Rust test passes it.
printf 'id-a|label a|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-pkg-a\n' > "$work/results-nonl"
printf 'id-b|label b|/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-pkg-b' >> "$work/results-nonl"
run_case refuse-missing-final-newline fleet_celler_realized "$work/results-nonl" "$url" "$work/celler.token" "$bin/celler"
run_case refuse-empty-client fleet_celler_realized "$results" "$url" "$work/celler.token" ""

# seed: a path list that xargs splits into two batches, a failing first
# batch and a succeeding second one (exit 123, both batches run). The stub
# nix reads the archive JSON from a file and the stub celler keeps a marker
# file so only its first call fails.
seed_two_batches() {
  # `nix` must read the big JSON from the file the stub honours.
  STUB_ARCHIVE_FILE="$work/archive-two.json" fleet_celler_seed
}
{
  printf '{"nodes":{'
  i=0
  while [ "$i" -lt 2600 ]; do
    if [ "$i" -gt 0 ]; then printf ','; fi
    printf '"n%05d":{"path":"/nix/store/%s%05d"}' "$i" "$(printf 'a%.0s' $(seq 1 45))" "$i"
    i=$((i + 1))
  done
  printf '}}'
} > "$work/archive-two.json"
# The stub nix gains the same STUB_ARCHIVE_FILE reading the Rust test uses.
nix_two="$bin/nix"
sed -i 's|printf '\''%s\\n'\'' "\$STUB_ARCHIVE_JSON"|if [ -n "${STUB_ARCHIVE_FILE:-}" ]; then cat "$STUB_ARCHIVE_FILE"; else printf '\''%s\\n'\'' "$STUB_ARCHIVE_JSON"; fi|' "$nix_two"
# The stub celler fails only its first call.
celler_two="$bin/celler"
sed -i 's|exit "${STUB_CELLER_RC:-0}"|if [ -n "${STUB_CELLER_FAIL_FIRST:-}" ]; then if [ -f "$CALL_LOG.fail-first-done" ]; then :; else : > "$CALL_LOG.fail-first-done"; exit "$STUB_CELLER_FAIL_FIRST"; fi; fi\nexit "${STUB_CELLER_RC:-0}"|' "$celler_two"
rm -f "$log.fail-first-done"
export STUB_CELLER_FAIL_FIRST=5
run_case seed-two-batch-failure seed_two_batches
export STUB_CELLER_FAIL_FIRST=''

# normalize the recordings: the work directory and the PATH prefix of the stub
# programs differ between the recording run and the Rust tests, so both numbers
# are replaced by fixed words (the Rust tests do the same to their own output).
for f in "$golden"/*.txt; do
  sed -i "s|$work|<WORK>|g; s| $bin/celler| celler|g; s| $work/out/bin/celler| celler|g; s| $bin/nix| nix|g" "$f"
done

rm -rf "$work"
trap - EXIT HUP INT TERM
