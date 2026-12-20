#!/bin/sh
# Regenerate the golden files of tests/publication.rs from the OLD shell helpers.
#
#   OLD_SCRIPTS=<dir of infra's nixdeploy-publication.sh> \
#   OLD_CDPL_SCRIPTS=<dir of cdpl's publisher/nixdeploy-publication.sh> \
#     sh cellertools/tests/publication/regen.sh
#
# Exits 2 without either variable. Everything comes from infra's copy except
# `foreign-hostname` (and its legacy form), which is taken from cdpl's copy: infra's helper
# hard-codes a map of real names and ignores the setting, while the new subcommand reads
# NIXDEPLOY_FOREIGN_HOSTNAMES (with an invented map, never the real names).
#
# The outputs land under golden/ next to this script; jq's version is recorded there.
# All names are invented. The store paths are fictional (`/nix/store/aaa...`): the old
# helpers only check the path prefix, never existence, so the goldens are byte-stable
# across runs and machines. A stub `nix` cats the fixture closure (fixed fictional paths).
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
if [ -z "${OLD_SCRIPTS:-}" ] || [ -z "${OLD_CDPL_SCRIPTS:-}" ]; then
  echo "regen.sh: OLD_SCRIPTS and OLD_CDPL_SCRIPTS must both be set" >&2
  exit 2
fi
[ -f "$OLD_SCRIPTS/nixdeploy-publication.sh" ] || {
  echo "regen.sh: no nixdeploy-publication.sh in OLD_SCRIPTS ($OLD_SCRIPTS)" >&2; exit 2; }
[ -f "$OLD_CDPL_SCRIPTS/nixdeploy-publication.sh" ] || {
  echo "regen.sh: no nixdeploy-publication.sh in OLD_CDPL_SCRIPTS ($OLD_CDPL_SCRIPTS)" >&2; exit 2; }

golden="$here/golden"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT HUP INT TERM
rm -rf -- "$golden"
mkdir -p "$golden"

jq --version > "$golden/jq-version.txt"

export NIXDEPLOY_SOURCE_REPOSITORY="https://example.invalid/infra"
export NIXDEPLOY_SOURCE_REVISION="0123456789abcdef0123456789abcdef01234567"
export NIXDEPLOY_SOURCE_LOCK_DIGEST="sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
export NIXDEPLOY_BUILDER_ID="builder/x86_64-linux"
export NIXDEPLOY_BUILDER_NIX_VERSION="nix (Determinate Nix rolling) 2.35.1"
export NIXDEPLOY_BUILDER_STORE_VERSION="2.35.1"
export NIXDEPLOY_ARTIFACT_SYSTEM="x86_64-linux"
export NIXDEPLOY_MINIMUM_STORE_VERSION="2.18.0"
# The invented hostname map (one entry that renames, one that keeps its name).
export NIXDEPLOY_FOREIGN_HOSTNAMES="laptop=host-laptop desk=desk"
unset NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES NIXDEPLOY_HOSTS NIXDEPLOY_PLANES NIXDEPLOY_EXCLUDE_TARGETS
export NIXDEPLOY_STORE_ROOT="/nix/store"

host_a="/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-host-a"
host_b="/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-host-b"
dep="/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-dep"

mkdir -p "$work/bin"
cat > "$work/closure.json" <<EOF
{"$host_a": {"deriver": "$host_a.drv", "narHash": "sha256-root=", "references": ["$dep", "$host_a"]}, "$host_b": {"deriver": "$host_b.drv", "narHash": "sha256-other=", "references": ["$host_b", "$dep"]}, "$dep": {"deriver": "$dep.drv", "narHash": "sha256-dep=", "references": []}}
EOF
cat > "$work/bin/nix" <<EOF
#!/bin/sh
exec cat -- "$work/closure.json"
EOF
chmod +x "$work/bin/nix"
PATH="$work/bin:$PATH"
export PATH

# An artifact record as `nixdeploy_artifact_json` would print it.
artifact=$(jq -cn \
  --arg target "$host_a" \
  --arg nar_hash "sha256-root=" \
  --arg closure_digest "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" \
  '{target: $target, narHash: $nar_hash, closureDigest: $closure_digest,
    provenance: {
      source: {repository: "https://example.invalid/infra", revision: "0123456789abcdef0123456789abcdef01234567", lockDigest: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
      builder: {id: "builder/x86_64-linux", nixVersion: "nix (Determinate Nix rolling) 2.35.1", storeVersion: "2.35.1"}
    },
    requirements: {system: "x86_64-linux", minimumStoreVersion: "2.18.0"}}')

# --- targets files (bytes) -----------------------------------------------------------------
(
  . "$OLD_SCRIPTS/nixdeploy-publication.sh"
  # The four calls of the old test's shape, with invented host and user names.
  targets="$work/targets-main.json"; printf '{}\n' > "$targets"
  nixdeploy_record_artifact "$targets" host-server nixos nixos "$artifact" "" managed "$artifact"
  nixdeploy_record_artifact "$targets" host-b system-manager system-manager "$artifact" "" managed "$artifact"
  nixdeploy_record_artifact "$targets" host-a system-manager system-manager "$artifact" "" none
  nixdeploy_record_artifact "$targets" host-b home-manager home-manager "$artifact" user-a
  cp "$targets" "$golden/targets-main.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-server nixos nixos "$artifact" "" managed
  cp "$t" "$golden/targets-managed-norescue.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-a system-manager system-manager "$artifact" "" none
  cp "$t" "$golden/targets-boot-none.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-b home-manager home-manager "$artifact" user-a
  cp "$t" "$golden/targets-identity.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-a nixos nixos "$artifact" "" managed "$artifact"
  nixdeploy_record_artifact "$t" host-b nixos nixos "$artifact" "" managed "$artifact"
  cp "$t" "$golden/targets-two-hosts.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-a system-manager system-manager "$artifact" "" none
  nixdeploy_record_artifact "$t" host-b system-manager system-manager "$artifact" "" none
  cp "$t" "$golden/targets-order-ab.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_artifact "$t" host-b system-manager system-manager "$artifact" "" none
  nixdeploy_record_artifact "$t" host-a system-manager system-manager "$artifact" "" none
  cp "$t" "$golden/targets-order-ba.json"

  t="$work/t.json"; printf '{}\n' > "$t"
  nixdeploy_record_target "$t" host-server nixos nixos "$host_a" "" managed "$host_a"
  cp "$t" "$golden/targets-via-target.json"
)

# --- request files (bytes and the printed id); mode 0444 -----------------------------------
built_at="2001-08-12T08:00:00Z"
targets_store_path="/nix/store/dddddddddddddddddddddddddddddddd-targets.json"
(
  . "$OLD_SCRIPTS/nixdeploy-publication.sh"
  main="$work/targets-main.json"

  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-full.json" "$targets_store_path" none "$built_at" "" "")" \
    > "$golden/request-full.id"

  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-partial-host.json" "$targets_store_path" none "$built_at" "host-b" "")" \
    > "$golden/request-partial-host.id"

  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-partial-plane.json" "$targets_store_path" none "$built_at" "" "nixos")" \
    > "$golden/request-partial-plane.id"

  hosts=$(nixdeploy_target_hosts "$main")
  planes=$(nixdeploy_target_planes "$main")
  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-partial-exclude.json" "$targets_store_path" none "$built_at" "$hosts" "$planes")" \
    > "$golden/request-partial-exclude.id"

  base="sha256:$(printf 'c%.0s' $(seq 64))"
  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-base.json" "$targets_store_path" "$base" "$built_at" "" "")" \
    > "$golden/request-base.id"

  # Newline-separated selector input (the queue_publication shape, review fix 1).
  multi_hosts=$(printf 'host-a\nhost-b\n')
  multi_planes=$(printf 'nixos\nsystem-manager\n')
  printf '%s\n' "$(nixdeploy_write_descriptor "$golden/request-multiline.json" "$targets_store_path" none "$built_at" "$multi_hosts" "$multi_planes")" \
    > "$golden/request-multiline.id"
  printf '%s' "$multi_hosts" > "$golden/request-multiline.hosts"
  printf '%s' "$multi_planes" > "$golden/request-multiline.planes"
)

# --- refusals (exit code and stderr text) --------------------------------------------------
# The six of the old test plus a short base and a malformed built-at.
# Each line: `<name> exit=<code> stderr=<one line>`. The old descriptor refusals are silent.
{
  (
    . "$OLD_SCRIPTS/nixdeploy-publication.sh"
    . "$OLD_CDPL_SCRIPTS/nixdeploy-publication.sh"
    targets="$work/targets-main.json"

    out=$(nixdeploy_foreign_runtime_hostname unknown 2>"$work/e") && code=0 || code=$?
    printf 'foreign-unknown exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_write_descriptor "$work/bad.json" relative none "$built_at" "" "" 2>"$work/e") && code=0 || code=$?
    printf 'descriptor-relative exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_record_artifact "$targets" missing nixos nixos "$artifact" 2>"$work/e") && code=0 || code=$?
    printf 'boot-missing exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_record_artifact "$targets" user home-manager home-manager "$artifact" user-a none 2>"$work/e") && code=0 || code=$?
    printf 'boot-foreign exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_record_artifact "$targets" unmanaged nixos nixos "$artifact" "" none "$artifact" 2>"$work/e") && code=0 || code=$?
    printf 'boot-unmanaged-rescue exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_write_descriptor "$work/bad2.json" "$targets_store_path" "sha256:abc" "$built_at" "" "" 2>"$work/e") && code=0 || code=$?
    printf 'descriptor-short-base exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"

    out=$(nixdeploy_write_descriptor "$work/bad3.json" "$targets_store_path" none "2001-08-12 08:00:00" "" "" 2>"$work/e") && code=0 || code=$?
    printf 'descriptor-bad-built-at exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"
  )
} > "$golden/refusals.txt"

# --- foreign-hostname (cdpl oracle, invented map) ------------------------------------------
{
  (
    . "$OLD_CDPL_SCRIPTS/nixdeploy-publication.sh"
    out=$(nixdeploy_foreign_runtime_hostname laptop 2>"$work/e") && code=0 || code=$?
    printf 'laptop exit=%s out=%s\n' "$code" "$out"
    out=$(nixdeploy_foreign_runtime_hostname desk 2>"$work/e") && code=0 || code=$?
    printf 'desk exit=%s out=%s\n' "$code" "$out"
    out=$(nixdeploy_foreign_runtime_hostname unknown 2>"$work/e") && code=0 || code=$?
    printf 'unknown exit=%s stderr=%s\n' "$code" "$(cat "$work/e")"
    out=$(NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES= nixdeploy_foreign_legacy_hostname laptop 2>"$work/e") && code=0 || code=$?
    printf 'legacy-laptop exit=%s out=%s\n' "$code" "$out"
    out=$(NIXDEPLOY_FOREIGN_LEGACY_HOSTNAMES="laptop=old-laptop" nixdeploy_foreign_legacy_hostname laptop 2>"$work/e") && code=0 || code=$?
    printf 'legacy-registered exit=%s out=%s\n' "$code" "$out"
  )
} > "$golden/foreign-hostname.txt"

echo "regen.sh: goldens written to $golden"
