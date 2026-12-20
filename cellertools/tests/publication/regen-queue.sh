#!/bin/sh
# Record the OLD shell queue run (fleet-build.sh queue_publication, with
# fleet_add_rooted_targets and nixdeploy_read_expected_base) against stub
# nix, nix-store, curl and date. Usage:
#   OLD_SCRIPTS=<dir of the old scripts> sh regen-queue.sh
# The recordings under golden-queue/ are the oracle for the Rust `queue`
# subcommand. Each scenario file records exit, stdout, stderr, the stub argv
# lines and the resulting queue tree (names, bytes, modes, link targets;
# temp prefixes replaced by <STORE>, <QUEUE>, <WORK>). The Rust tests run
# the real binary with the same stubs and compare the same shape.
#
# The stub nix-build copies the targets file to a content-derived store
# path <STORE>/<32 chars>-nixdeploy-targets.json and makes the out-link.
# The stub nix-store makes the root link and records argv. The stub curl
# records argv, copies a scripted body to the -o file and prints a scripted
# code (or fails when STUB_CURL_FAIL is set). The stub date prints a fixed
# time; the new binary gets it by --built-at.
set -eu

if [ -z "${OLD_SCRIPTS:-}" ]; then
  echo "regen-queue.sh: OLD_SCRIPTS is not set" >&2
  exit 2
fi
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
golden="$here/golden-queue"
mkdir -p "$golden"

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT HUP INT TERM

bin="$work/bin"
store="$work/store"
mkdir -p "$bin" "$store"
export NIXDEPLOY_STORE_ROOT="$store"
export TMPDIR="$work/tmpdir"
mkdir -p "$TMPDIR"
log="$work/calls.log"
export QUEUE_STUB_LOG="$log"

# --- stubs ------------------------------------------------------------------
cat > "$bin/date" <<'EOF'
#!/bin/sh
printf '2026-08-12T08:00:00Z\n'
EOF

cat > "$bin/nix" <<'EOF'
#!/bin/sh
{
  printf 'nix'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
  printf 'nix-env: NIXDEPLOY_TARGETS_FILE=%s\n' "${NIXDEPLOY_TARGETS_FILE:-}"
} >> "$QUEUE_STUB_LOG"
out_link=
prev=
for a in "$@"; do
  if [ "$prev" = "--out-link" ]; then out_link=$a; fi
  prev=$a
done
hash=$(sha256sum -- "$NIXDEPLOY_TARGETS_FILE" | awk '{print substr($1,1,32)}')
dest="$NIXDEPLOY_STORE_ROOT/$hash-nixdeploy-targets.json"
[ -e "$dest" ] || cp -- "$NIXDEPLOY_TARGETS_FILE" "$dest"
chmod 0444 "$dest" 2>/dev/null || true
ln -s "$dest" "$out_link"
exit 0
EOF

cat > "$bin/nix-store" <<'EOF'
#!/bin/sh
{
  printf 'nix-store'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
root=
target=
prev=
for a in "$@"; do
  if [ "$prev" = "--add-root" ]; then root=$a; fi
  if [ "$prev" = "-r" ]; then target=$a; fi
  prev=$a
done
if [ "${STUB_NIXSTORE_RC:-0}" != "0" ]; then
  exit "$STUB_NIXSTORE_RC"
fi
ln -sf "$target" "$root"
exit 0
EOF

cat > "$bin/curl" <<'EOF'
#!/bin/sh
{
  printf 'curl'
  for a in "$@"; do printf ' %s' "$a"; done
  printf '\n'
} >> "$QUEUE_STUB_LOG"
if [ -n "${STUB_CURL_FAIL:-}" ]; then
  printf 'curl: (6) stub resolve failure\n' >&2
  exit 6
fi
out=
prev=
for a in "$@"; do
  if [ "$prev" = "-o" ]; then out=$a; fi
  prev=$a
done
cp -- "$STUB_CURL_BODY" "$out"
printf '%s' "${STUB_CURL_CODE:-404}"
exit 0
EOF
chmod +x "$bin/date" "$bin/nix" "$bin/nix-store" "$bin/curl"
export PATH="$bin:$PATH"

# --- old functions under test -----------------------------------------------
# queue_publication lives in fleet-build.sh (the driver): extract it by name
# (from `queue_publication() (` to the closing `)` at column 0). Never run
# the whole build script. fleet_add_rooted_targets is extracted the same way
# from fleet-build-phases.sh; the other helpers are sourced whole.
. "$OLD_SCRIPTS/fleet-cache-lock.sh"
. "$OLD_SCRIPTS/nixdeploy-publication.sh"
eval "$(sed -n '/^fleet_add_rooted_targets()/,/^)/p' "$OLD_SCRIPTS/fleet-build-phases.sh")"
eval "$(sed -n '/^queue_publication()/,/^)/p' "$OLD_SCRIPTS/fleet-build.sh")"

lock_owner=lock-owner-1
PLANE_SELECTED=7
export NIXDEPLOY_STABLE_URL='https://rollout.invalid/stable.json'

# --- recording helpers --------------------------------------------------------
record() {
  name=$1
  shift
  : > "$log"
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
    printf '%s\n' '--- tree'
    if [ -d "$PUBLISH_QUEUE_DIR" ]; then
      ( cd "$PUBLISH_QUEUE_DIR" && find . -mindepth 1 | LC_ALL=C sort | while IFS= read -r p; do
        mode=$(stat -c %a -- "$p")
        if [ -L "$p" ]; then
          printf '%s mode=%s link=%s\n' "$p" "$mode" "$(readlink -- "$p")"
        elif [ -d "$p" ]; then
          printf '%s mode=%s dir\n' "$p" "$mode"
        else
          printf '%s mode=%s\n' "$p" "$mode"
          case $p in
            *.json)
              printf '%s\n' '--- file begin'
              cat -- "$p"
              printf '%s\n' '--- file end'
              ;;
          esac
        fi
      done )
    fi
    printf '%s\n' '--- queue-mode'
    if [ -e "$PUBLISH_QUEUE_DIR" ]; then stat -c %a -- "$PUBLISH_QUEUE_DIR"; else printf 'absent\n'; fi
  } > "$golden/$name.txt"
  sed -i "s|$work|<WORK>|g; s|nixdeploy-stable\.[0-9]*\.json|nixdeploy-stable.<PID>.json|g; s|\.request\.[0-9]*\.tmp|.request.<PID>.tmp|g; s|request-[0-9a-f]\{64\}|request-<ID>|g" "$golden/$name.txt"
}

# Fresh per-scenario directory with its own queue, targets, run dir and lease.
fresh_scenario() {
  sdir="$work/$1"
  rm -rf -- "$sdir"
  mkdir -p "$sdir/run"
  PUBLISH_QUEUE_DIR="$sdir/queue"
  TARGETS_FILE="$sdir/targets.json"
  REALIZATION_RUN_DIR="$sdir/run"
  export PUBLISH_QUEUE_DIR TARGETS_FILE REALIZATION_RUN_DIR
  lock_dir="$sdir/lock"
  mkdir -p "$lock_dir"
  printf 'lock-owner-1\n' > "$lock_dir/owner"
  export FLEET_CACHE_LOCK="$lock_dir"
  unset NIXDEPLOY_HOSTS NIXDEPLOY_PLANES NIXDEPLOY_EXCLUDE_TARGETS
  lock_owner=lock-owner-1
}

main_targets() {
  printf '{"host-a":{"planes":{"nixos":{"backend":"nixos","artifact":{"target":"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a"}}}},"host-b":{"planes":{"system-manager":{"backend":"system-manager","artifact":{"target":"/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b"}}}}}\n' > "$TARGETS_FILE"
}
small_targets() {
  printf '{"host-a":{"planes":{"system-manager":{"backend":"system-manager","artifact":{"target":"/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a"}}}}}\n' > "$TARGETS_FILE"
}

run_q() {
  queue_publication
}

# curl fixtures
printf '{"error":"not found"}\n' > "$work/curl-404.json"
printf '{"payload":"eyJkZXBsb3ltZW50U2V0SWQiOiJzaGEyNTY6Y2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjYyJ9"}\n' > "$work/curl-200.json"
printf '{"error":"server error"}\n' > "$work/curl-500.json"
printf '{"other":1}\n' > "$work/curl-nopayload.json"
printf '{"payload":"eyJkZXBsb3ltZW50U2V0SWQiOiJzaGEyNTY6bm90LXZhbGlkIn0="}\n' > "$work/curl-badid.json"

# 1. full request, base none (404)
fresh_scenario full-404; main_targets
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404 STUB_CURL_FAIL=
record full-404 run_q

# 2. full with a 200 base
fresh_scenario full-200; main_targets
export STUB_CURL_BODY="$work/curl-200.json" STUB_CURL_CODE=200
record full-200 run_q

# 3. partial by host
fresh_scenario partial-host; small_targets
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404
export NIXDEPLOY_HOSTS=host-a
record partial-host run_q
unset NIXDEPLOY_HOSTS

# 4. partial by exclusion (hosts and planes taken from the targets file)
fresh_scenario partial-exclude; main_targets
export NIXDEPLOY_EXCLUDE_TARGETS=host-b
record partial-exclude run_q
unset NIXDEPLOY_EXCLUDE_TARGETS

# 5. second identical run into the same queue (equal bytes, exit 0)
# Re-run in full-404's directory; the out-link of the first run must be
# removed first because fleet_add_rooted_targets refuses an existing one
# (a real caller uses a fresh run dir). The store copy is content-derived,
# so the request id is the same. The stub logs are cleared by record(), so
# this recording shows only the second run's argv.
TARGETS_FILE="$work/full-404/targets.json"
REALIZATION_RUN_DIR="$work/full-404/run"
PUBLISH_QUEUE_DIR="$work/full-404/queue"
export PUBLISH_QUEUE_DIR TARGETS_FILE REALIZATION_RUN_DIR
export FLEET_CACHE_LOCK="$work/full-404/lock"
lock_owner=lock-owner-1
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404 STUB_CURL_FAIL=
rm -f -- "$REALIZATION_RUN_DIR/result-targets"
record second-identical run_q

# 6. collision: different bytes at the id's path, exit 1. The id of the
# full-404 request is known from its file name; plant different bytes at
# that path in a fresh queue and run again (same targets content, same
# built-at, same base) so the computed id collides.
fresh_scenario collision; main_targets
req_name=$(basename -- "$work/full-404/queue"/request-*.json)
mkdir -p "$PUBLISH_QUEUE_DIR"
printf '{"different":1}\n' > "$PUBLISH_QUEUE_DIR/$req_name"
chmod 0444 "$PUBLISH_QUEUE_DIR/$req_name"
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404 STUB_CURL_FAIL=
record collision run_q

# 7. curl fails
fresh_scenario curl-fails; main_targets
export STUB_CURL_FAIL=1
record curl-fails run_q
export STUB_CURL_FAIL=

# 8. HTTP 500
fresh_scenario http-500; main_targets
export STUB_CURL_BODY="$work/curl-500.json" STUB_CURL_CODE=500
record http-500 run_q

# 9. 200 without payload (jq texts differ from the new line; recorded here as
# the old oracle, the Rust test accepts the new line for this case only)
fresh_scenario nopayload-200; main_targets
export STUB_CURL_BODY="$work/curl-nopayload.json" STUB_CURL_CODE=200
record nopayload-200 run_q

# 10. 200 with a non-matching id
fresh_scenario badid-200; main_targets
export STUB_CURL_BODY="$work/curl-badid.json" STUB_CURL_CODE=200
record badid-200 run_q

# 11. out-link already present
fresh_scenario outlink-present; main_targets
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404
: > "$REALIZATION_RUN_DIR/result-targets"
record outlink-present run_q

# 12. the three lease refusals
fresh_scenario lease-owner-absent; main_targets
lock_owner=
record lease-owner-absent run_q

fresh_scenario lease-record-absent; main_targets
lock_owner=lock-owner-1
rm -f -- "$lock_dir/owner"
record lease-record-absent run_q

fresh_scenario lease-other-owner; main_targets
lock_owner=lock-owner-1
printf 'another-owner\n' > "$lock_dir/owner"
record lease-other-owner run_q

# 13. an existing queue dir with mode 0755 (install -m0770 -d chmods it)
fresh_scenario existing-queue-mode; main_targets
mkdir -p "$PUBLISH_QUEUE_DIR"
chmod 0755 "$PUBLISH_QUEUE_DIR"
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404
record existing-queue-mode run_q

# 14. the queue dir cannot be created: a regular file holds its name
# (install -m0770 -d exits 1 with its own message; root cannot get past it)
fresh_scenario queue-is-file; main_targets
printf 'not a directory\n' > "$PUBLISH_QUEUE_DIR"
chmod 0644 "$PUBLISH_QUEUE_DIR"
export STUB_CURL_BODY="$work/curl-404.json" STUB_CURL_CODE=404
record queue-is-file run_q

rm -rf -- "$work"
trap - EXIT HUP INT TERM
echo "regen-queue.sh: goldens written to $golden"
