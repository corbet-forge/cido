#!/bin/sh
# Record the goldens of the Rust tests in ../plan.rs (`pin`, `mirror-request`,
# `apply-plan`) from the OLD shell functions.
#
#   OLD_SCRIPTS=<dir of the old scripts> sh cellertools/tests/publication/regen-plan.sh
#
# Exits 2 without OLD_SCRIPTS. The old
# `pin_cache_artifact` is extracted from fleet-build.sh by name (the driver
# script itself is not run); `fleet_apply_publication_plan`,
# `fleet_realized_path` and `fleet_celler_mirror_request` come from
# fleet-build-phases.sh, `nixdeploy_record_target` from
# nixdeploy-publication.sh and `fleet_cache_lock_assert_owned` from
# fleet-cache-lock.sh.
#
# Each scenario stores, under golden-plan/<name>/, the stdout, stderr and exit
# code of the run and a tree listing of the targets file, the pin directory
# and the spool (names, modes, bytes; temp prefixes and the work directory
# replaced by placeholders). All names are invented and the store paths are
# fictional (`/nix/store/aaa...`), as in slice 1's regen: a stub `nix` cats a
# fixed fictional closure. The recordings are byte-stable across runs and
# machines (`umask 022` below pins the modes the old `mkdir`/`printf`
# creations get; the Rust tests run the binary under the same umask).
#
# The old shell runs under `LC_ALL=C`; the diagnostics of the external
# coreutils the old functions call (`install:`, `mkdir:`, `mv:`, `chmod:`,
# `mktemp:`) are recorded byte for byte (ASCII quotes). Only the shell's own
# redirect-error prefix (the script name and line number) is normalised, to
# `nixdeploy-build: `, the prefix the Rust code prints for that one line.
set -eu
umask 022
export LC_ALL=C

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
if [ -z "${OLD_SCRIPTS:-}" ]; then
  echo "regen-plan.sh: OLD_SCRIPTS is not set" >&2
  exit 2
fi
for f in nixdeploy-publication.sh fleet-build-phases.sh fleet-build.sh fleet-cache-lock.sh; do
  [ -f "$OLD_SCRIPTS/$f" ] || {
    echo "regen-plan.sh: no $f in OLD_SCRIPTS ($OLD_SCRIPTS)" >&2; exit 2; }
done

golden="$here/golden-plan"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT HUP INT TERM
rm -rf -- "$golden"
mkdir -p "$golden"
printf '%s\n' "$(jq --version)" > "$golden/jq-version.txt"

# Deterministic temp names in the old shell outputs: the pin temp carries the
# shell PID (`.$$.next`). The `$$` of a subshell here is the script's, so the
# recordings can replace it exactly.
pid=$$

# --- stub nix and build facts (the shape of slice 1's regen.sh) ---------------------------
export NIXDEPLOY_SOURCE_REPOSITORY="https://example.invalid/infra"
export NIXDEPLOY_SOURCE_REVISION="0123456789abcdef0123456789abcdef01234567"
export NIXDEPLOY_SOURCE_LOCK_DIGEST="sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
export NIXDEPLOY_BUILDER_ID="builder/x86_64-linux"
export NIXDEPLOY_BUILDER_NIX_VERSION="nix (Determinate Nix rolling) 2.35.1"
export NIXDEPLOY_BUILDER_STORE_VERSION="2.35.1"
export NIXDEPLOY_ARTIFACT_SYSTEM="x86_64-linux"
export NIXDEPLOY_MINIMUM_STORE_VERSION="2.18.0"
export NIXDEPLOY_STORE_ROOT="/nix/store"

host_a="/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a"
host_b="/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b"
dep="/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-dep"
rescue="/nix/store/ffffffffffffffffffffffffffffffff-rescue"

mkdir -p "$work/bin"
jq -cn \
  --arg host_a "$host_a" --arg host_b "$host_b" --arg rescue "$rescue" --arg dep "$dep" \
  --arg pkg_a "/nix/store/11111111111111111111111111111111-pkg-a" \
  --arg pkg_b "/nix/store/22222222222222222222222222222222-pkg-b" \
  --arg host_c "/nix/store/33333333333333333333333333333333-host-c" \
  --arg host_d "/nix/store/44444444444444444444444444444444-host-d" \
  --arg sysman "/nix/store/55555555555555555555555555555555-sysman" \
  --arg hm "/nix/store/66666666666666666666666666666666-hm" \
  --arg node1 "/nix/store/77777777777777777777777777777777-node-1" \
  --arg node2 "/nix/store/88888888888888888888888888888888-node-2" \
  --arg pkg_c "/nix/store/99999999999999999999999999999999-pkg-c" \
  --arg pkg_d "/nix/store/12121212121212121212121212121212-pkg-d" \
  'def e($nar; $refs): {deriver: "x.drv", narHash: $nar, references: $refs};
   {($host_a): e("sha256-root="; [$dep, $host_a]),
    ($host_b): e("sha256-other="; [$host_b, $dep]),
    ($rescue): e("sha256-rescue="; [$dep]),
    ($dep): e("sha256-dep="; []),
    ($pkg_a): e("sha256-pkg="; [$dep]), ($pkg_b): e("sha256-pkg="; [$dep]),
    ($host_c): e("sha256-pkg="; [$dep]), ($host_d): e("sha256-pkg="; [$dep]),
    ($sysman): e("sha256-pkg="; [$dep]), ($hm): e("sha256-pkg="; [$dep]),
    ($node1): e("sha256-pkg="; [$dep]), ($node2): e("sha256-pkg="; [$dep]),
    ($pkg_c): e("sha256-pkg="; [$dep]), ($pkg_d): e("sha256-pkg="; [$dep])}' \
  > "$work/closure.json"
cat > "$work/bin/nix" <<EOF
#!/bin/sh
exec cat -- "$work/closure.json"
EOF
chmod +x "$work/bin/nix"
PATH="$work/bin:$PATH"
export PATH

# --- the old functions ---------------------------------------------------------------------
(
  . "$OLD_SCRIPTS/fleet-cache-lock.sh"
  . "$OLD_SCRIPTS/nixdeploy-publication.sh"
  . "$OLD_SCRIPTS/fleet-build-phases.sh"
  eval "$(sed -n '/^pin_cache_artifact()/,/^}/p' "$OLD_SCRIPTS/fleet-build.sh")"

  # Fictional store paths of the scenarios.
  host_c="/nix/store/33333333333333333333333333333333-host-c"
  host_d="/nix/store/44444444444444444444444444444444-host-d"
  sysman="/nix/store/55555555555555555555555555555555-sysman"
  hm="/nix/store/66666666666666666666666666666666-hm"
  pkg_a="/nix/store/11111111111111111111111111111111-pkg-a"
  pkg_b="/nix/store/22222222222222222222222222222222-pkg-b"
  pkg_c="/nix/store/99999999999999999999999999999999-pkg-c"
  pkg_d="/nix/store/12121212121212121212121212121212-pkg-d"
  node_1="/nix/store/77777777777777777777777777777777-node-1"
  node_2="/nix/store/88888888888888888888888888888888-node-2"

  # tree <dir>: a sorted listing of one tree (names, modes, bytes; a directory
  # at a pin name is recorded as one). Temp names become placeholders.
  tree() {
    _t=$1
    if [ ! -e "$_t" ] && [ ! -L "$_t" ]; then
      echo "absent $_t"
      return 0
    fi
    stat -c '%a %F %n' "$_t"
    if [ -d "$_t" ]; then
      find "$_t" | sort | while IFS= read -r _p; do
        [ "$_p" = "$_t" ] && continue
        stat -c '%a %F %n' "$_p"
        if [ -f "$_p" ]; then
          echo "--- $_p"
          cat "$_p"
        fi
      done
    elif [ -f "$_t" ]; then
      cat "$_t"
    fi
  }

  # Each scenario runs in its own subshell directory under $work/cases/<name>/,
  # with its own lock, pins and spool; the recording captures stdout, stderr,
  # the exit code and the trees, normalized ($work, $pid, spool dirs).
  run_case() {
    _name=$1
    shift
    _case="$work/cases/$_name"
    outdir="$golden/$_name"
    mkdir -p "$_case" "$outdir"
    lock_owner=lock-owner-1
    export FLEET_CACHE_LOCK="$_case/lock"
    export NIXDEPLOY_CACHE_PIN_DIR="$_case/pins"
    mkdir -p "$_case/lock"
    printf 'lock-owner-1\n' > "$_case/lock/owner"
    set +e
    "$@" > "$_case/stdout" 2> "$_case/stderr"
    _rc=$?
    set -e
    printf 'exit=%s\n' "$_rc" > "$outdir/status.txt"
    sed "s|$_case|<CASE>|g; s|$work|<WORK>|g; s|\.\([A-Za-z0-9._-]*\)\.$pid\.next|.\1.<PIN>.next|g; s|\.request\.[A-Za-z0-9]*|.request.<RANDOM>|g" \
      "$_case/stdout" > "$outdir/stdout.txt"
    sed "s|$_case|<CASE>|g; s|$work|<WORK>|g; s|\.\([A-Za-z0-9._-]*\)\.$pid\.next|.\1.<PIN>.next|g; s|\.request\.[A-Za-z0-9]*|.request.<RANDOM>|g; s|^regen-plan\.sh: line [0-9]*: |nixdeploy-build: |; s|^[^ ]*\.sh: line [0-9]*: |nixdeploy-build: |; s|^[A-Za-z0-9_+./-]*: line [0-9]*: |nixdeploy-build: |; /^rm:/d" \
      "$_case/stderr" > "$outdir/stderr.txt"
    # Pin and spool trees (each variable bound by the scenario before the call
    # is listed when it exists).
    {
      if [ -n "${tree_targets:-}" ]; then
        echo "== targets"
        tree "$tree_targets"
      fi
      if [ -n "${tree_pins:-}" ]; then
        echo "== pins"
        tree "$tree_pins"
      fi
      if [ -n "${tree_spool:-}" ]; then
        echo "== spool"
        tree "$tree_spool"
      fi
    } | sed "s|$_case|<CASE>|g; s|$work|<WORK>|g; s|\.\([A-Za-z0-9._-]*\)\.$pid\.next|.\1.<PIN>.next|g; s|\.request\.[A-Za-z0-9]*|.request.<RANDOM>|g" \
      > "$outdir/tree.txt"
    tree_targets=
    tree_pins=
    tree_spool=
  }

  results_std() {
    cat > "$1" <<'EOF'
nixos-host-a|host-a/nixos|/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a
nixos-host-b|host-b/nixos|/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b
host-a-rescue|host-a/nixrescue|/nix/store/ffffffffffffffffffffffffffffffff-rescue
pkg-a-old|pkg a|/nix/store/11111111111111111111111111111111-pkg-a
EOF
  }

  # --- the three plan shapes of fleet-build-phases.test.sh:60-88, with invented names -------
  # host-server: the managed nixos plane whose rescue is a separate role,
  # and host-b: an unmanaged nixos plane.
  sc_plan_boot() {
    _c="$work/cases/plan-boot"
    results_std "$_c/results"
    cat > "$_c/plan" <<'EOF'
plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue
plane|host-b|nixos|nixos|-|none|nixos-host-b|-
EOF
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-boot sc_plan_boot

  # --- a full fleet shape: several hosts, all four planes, a managed boot with rescue,
  #     two package lines ---------------------------------------------------------------
  sc_plan_full() {
    _c="$work/cases/plan-full"
    cat > "$_c/results" <<EOF
nixos-host-a|host-a/nixos|$host_a
host-a-rescue|host-a/nixrescue|$rescue
nixos-host-b|host-b/nixos|$host_b
nixos-host-c|host-c/nixos|$host_c
host-c-sysman|host-c/system-manager|$sysman
host-d-hm|host-d/home-manager|$hm
pkg-a|pkg a|$pkg_a
pkg-b|pkg b|$pkg_b
EOF
    cat > "$_c/plan" <<'EOF'
plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue
plane|host-b|nixos|nixos|-|none|nixos-host-b|-
plane|host-c|nixos|nixos|-|none|nixos-host-c|-
plane|host-c|system-manager|system-manager|-|none|host-c-sysman|-
plane|host-d|home-manager|home-manager|user-a|-|host-d-hm|-
plane|host-d|nix-darwin|nix-darwin|-|-|nixos-host-c|-
package|pkg-a|-|-|-|-|pkg-a|-
package|pkg-b|-|-|-|-|pkg-b|-
EOF
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    tree_pins="$_c/pins"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-full sc_plan_full

  # --- a missing target id: the line fails, the next line is still tried --------------------
  sc_plan_missing_target() {
    _c="$work/cases/plan-missing-target"
    results_std "$_c/results"
    cat > "$_c/plan" <<'EOF'
plane|host-a|system-manager|system-manager|-|none|no-such-id|-
plane|host-b|nixos|nixos|-|none|nixos-host-b|-
EOF
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-missing-target sc_plan_missing_target

  # --- a missing rescue id ------------------------------------------------------------------
  sc_plan_missing_rescue() {
    _c="$work/cases/plan-missing-rescue"
    results_std "$_c/results"
    cat > "$_c/plan" <<'EOF'
plane|host-server|nixos|nixos|-|managed|nixos-host-a|no-such-rescue
EOF
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-missing-rescue sc_plan_missing_rescue

  # --- an unknown kind ----------------------------------------------------------------------
  sc_plan_unknown_kind() {
    _c="$work/cases/plan-unknown-kind"
    results_std "$_c/results"
    cat > "$_c/plan" <<'EOF'
frobnicate|host-a|nixos|nixos|-|none|nixos-host-a|-
EOF
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-unknown-kind sc_plan_unknown_kind

  # --- a plan whose last line has no final newline: that line is not read -------------------
  sc_plan_no_final_newline() {
    _c="$work/cases/plan-no-final-newline"
    results_std "$_c/results"
    printf 'plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n' > "$_c/plan"
    printf 'plane|host-server|nixos|nixos|-|managed|nixos-host-a|host-a-rescue' >> "$_c/plan"
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-no-final-newline sc_plan_no_final_newline

  # --- pin: a bad name, a relative target, a relative pin dir (all exit 2, no message) -------
  sc_pin_bad_name() {
    _c="$work/cases/pin-bad-name"
    tree_pins="$_c/pins"
    pin_cache_artifact 'bad/name' "$host_a"
  }
  run_case pin-bad-name sc_pin_bad_name

  sc_pin_relative_target() {
    _c="$work/cases/pin-relative-target"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a relative/path
  }
  run_case pin-relative-target sc_pin_relative_target

  sc_pin_relative_dir() {
    _c="$work/cases/pin-relative-dir"
    NIXDEPLOY_CACHE_PIN_DIR=relative-pins pin_cache_artifact pkg-a "$host_a"
  }
  run_case pin-relative-dir sc_pin_relative_dir

  # --- pin over an existing pin: the pin file is replaced, mode 0444, pin dir mode 0750 ------
  sc_pin_over_existing() {
    _c="$work/cases/pin-over-existing"
    mkdir -p "$_c/pins"
    printf '%s\n' "$host_b" > "$_c/pins/pkg-a"
    chmod 0644 "$_c/pins/pkg-a"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case pin-over-existing sc_pin_over_existing

  # --- pin: a directory at the pin name is a failure (mv -T), and no temp stays ---------------
  sc_pin_over_directory() {
    _c="$work/cases/pin-over-directory"
    mkdir -p "$_c/pins/pkg-a"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case pin-over-directory sc_pin_over_directory

  # --- pin: the pin dir cannot be created (parent without write permission) -------------------
  # The install line names the failing component; the mode of the parent is
  # restored after the call so the tree can be listed and removed.
  sc_pin_dir_uncreatable() {
    _c="$work/cases/pin-dir-uncreatable"
    mkdir -p "$_c/ro"
    chmod 0500 "$_c/ro"
    tree_pins="$_c/ro/pins"
    export NIXDEPLOY_CACHE_PIN_DIR="$_c/ro/pins"
    pin_cache_artifact pkg-a "$host_a"
    _rc=$?
    chmod 0700 "$_c/ro"
    return "$_rc"
  }
  run_case pin-dir-uncreatable sc_pin_dir_uncreatable

  # --- pin: the temp write fails (a directory at the temp name) -------------------------------
  # The shell's redirect prefix is normalised by `run_case`; the Rust code
  # prints `nixdeploy-build: <path>: <message>` for this line. The old
  # trap's `rm:` line for the unremovable temp is dropped by `run_case`.
  # This scenario is recorded from the old shell only: the Rust binary's
  # temp name carries its own pid, so a directory planted at the shell's
  # temp name cannot be staged for it (no Rust test uses this golden).
  sc_pin_temp_is_directory() {
    _c="$work/cases/pin-temp-is-directory"
    mkdir -p "$_c/pins"
    mkdir -p "$_c/pins/.pkg-a.$$.next"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case pin-temp-is-directory sc_pin_temp_is_directory
  printf '%s\n' "This golden is a record of the OLD shell only (regen-plan.sh). No Rust test reads it; the temp name of the Rust pin carries its own pid, so the scenario cannot be staged for the binary." > "$golden/pin-temp-is-directory/OLD-SHELL-ONLY.txt"

  # --- apply-plan: a package line fails that way; the other lines still applied ---------------
  sc_plan_package_pin_fails() {
    _c="$work/cases/plan-package-pin-fails"
    results_std "$_c/results"
    cat > "$_c/plan" <<'EOF'
package|pkg-a|-|-|-|-|pkg-a-old|-
plane|host-b|nixos|nixos|-|none|nixos-host-b|-
EOF
    mkdir -p "$_c/pins/pkg-a"
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    tree_pins="$_c/pins"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case plan-package-pin-fails sc_plan_package_pin_fails

  # --- mirror fixtures ----------------------------------------------------------------------
  mirror_rev=0123456789abcdef0123456789abcdef01234567
  mirror_std() {
    cat > "$1" <<EOF
nixos-host-a|host-a/nixos|$host_a
nixos-host-b|host-b/nixos|$host_b
nixos-host-c|host-c/nixos|$host_c
fra-node-1|node-1/fra|$node_1
fra-node-2|node-2/fra|$node_2
pkg-a|pkg a|$pkg_a
EOF
  }

  # two matching hosts and one not matching
  sc_mirror_two_match() {
    _c="$work/cases/mirror-two-match"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a host-c host-missing
  }
  run_case mirror-two-match sc_mirror_two_match

  # fra- ids
  sc_mirror_fra() {
    _c="$work/cases/mirror-fra"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" node-1 node-2
  }
  run_case mirror-fra sc_mirror_fra

  # no match: skipped, nothing written
  sc_mirror_no_match() {
    _c="$work/cases/mirror-no-match"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-missing
  }
  run_case mirror-no-match sc_mirror_no_match

  # relative spool
  sc_mirror_relative_spool() {
    _c="$work/cases/mirror-relative-spool"
    mirror_std "$_c/results"
    tree_spool="relative-spool"
    fleet_celler_mirror_request "$_c/results" relative-spool "$mirror_rev" host-a
  }
  run_case mirror-relative-spool sc_mirror_relative_spool

  # empty revision
  sc_mirror_empty_revision() {
    _c="$work/cases/mirror-empty-revision"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" '' host-a
  }
  run_case mirror-empty-revision sc_mirror_empty_revision

  # non-hex revision
  sc_mirror_bad_revision() {
    _c="$work/cases/mirror-bad-revision"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" 'not-a-revision' host-a
  }
  run_case mirror-bad-revision sc_mirror_bad_revision

  # absent results
  sc_mirror_absent_results() {
    _c="$work/cases/mirror-absent-results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a
  }
  run_case mirror-absent-results sc_mirror_absent_results

  # unwritable spool: a regular file where the spool directory should be
  sc_mirror_unwritable_spool() {
    _c="$work/cases/mirror-unwritable-spool"
    mirror_std "$_c/results"
    : > "$_c/spool"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a
  }
  run_case mirror-unwritable-spool sc_mirror_unwritable_spool

  # spool that cannot be created (parent without write permission): the
  # mkdir line, then the note; the mode is restored after the call.
  sc_mirror_spool_uncreatable() {
    _c="$work/cases/mirror-spool-uncreatable"
    mirror_std "$_c/results"
    mkdir -p "$_c/ro"
    chmod 0500 "$_c/ro"
    tree_spool="$_c/ro/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/ro/spool" "$mirror_rev" host-a
    _rc=$?
    chmod 0700 "$_c/ro"
    return "$_rc"
  }
  run_case mirror-spool-uncreatable sc_mirror_spool_uncreatable

  # --- the three lease refusals for each subcommand ------------------------------------------
  # matching owner (the lease-owner-1 record) is the success path above; here
  # the absent owner value, the absent record and a mismatched owner.
  sc_lease_pin_owner_empty() {
    _c="$work/cases/lease-pin-owner-empty"
    tree_pins="$_c/pins"
    lock_owner=
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case lease-pin-owner-empty sc_lease_pin_owner_empty

  sc_lease_pin_record_absent() {
    _c="$work/cases/lease-pin-record-absent"
    rm -f "$work/cases/lease-pin-record-absent/lock/owner"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case lease-pin-record-absent sc_lease_pin_record_absent

  sc_lease_pin_other_owner() {
    _c="$work/cases/lease-pin-other-owner"
    printf 'another-owner\n' > "$_c/lock/owner"
    tree_pins="$_c/pins"
    pin_cache_artifact pkg-a "$host_a"
  }
  run_case lease-pin-other-owner sc_lease_pin_other_owner

  sc_lease_mirror_owner_empty() {
    _c="$work/cases/lease-mirror-owner-empty"
    mirror_std "$_c/results"
    lock_owner=
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a
  }
  run_case lease-mirror-owner-empty sc_lease_mirror_owner_empty

  sc_lease_mirror_record_absent() {
    _c="$work/cases/lease-mirror-record-absent"
    rm -f "$work/cases/lease-mirror-record-absent/lock/owner"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a
  }
  run_case lease-mirror-record-absent sc_lease_mirror_record_absent

  sc_lease_mirror_other_owner() {
    _c="$work/cases/lease-mirror-other-owner"
    printf 'another-owner\n' > "$_c/lock/owner"
    mirror_std "$_c/results"
    tree_spool="$_c/spool"
    fleet_celler_mirror_request "$_c/results" "$_c/spool" "$mirror_rev" host-a
  }
  run_case lease-mirror-other-owner sc_lease_mirror_other_owner

  sc_lease_plan_owner_empty() {
    _c="$work/cases/lease-plan-owner-empty"
    results_std "$_c/results"
    printf 'plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n' > "$_c/plan"
    printf '{}\n' > "$_c/targets.json"
    lock_owner=
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case lease-plan-owner-empty sc_lease_plan_owner_empty

  sc_lease_plan_record_absent() {
    _c="$work/cases/lease-plan-record-absent"
    rm -f "$work/cases/lease-plan-record-absent/lock/owner"
    results_std "$_c/results"
    printf 'plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n' > "$_c/plan"
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case lease-plan-record-absent sc_lease_plan_record_absent

  sc_lease_plan_other_owner() {
    _c="$work/cases/lease-plan-other-owner"
    printf 'another-owner\n' > "$_c/lock/owner"
    results_std "$_c/results"
    printf 'plane|host-b|nixos|nixos|-|none|nixos-host-b|-\n' > "$_c/plan"
    printf '{}\n' > "$_c/targets.json"
    tree_targets="$_c/targets.json"
    fleet_apply_publication_plan "$_c/plan" "$_c/results" "$_c/targets.json"
  }
  run_case lease-plan-other-owner sc_lease_plan_other_owner
)

echo "regen-plan.sh: goldens written to $golden"
