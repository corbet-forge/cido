#!/usr/bin/env bash
# The files of a kache release, made by the release run (`cidr release build`, product `kache`): the third-party source
# pinned in kache/upstream.toml (one exact commit), the patches of kache/patches applied in file name order, and the two
# programs the fleet runs (`kache`, the client, and `kache-engine`), named <program>-v<version>-<target>, one pair per
# target of .ci/release-targets.sh (x86_64 and AArch64 Linux, AArch64 FreeBSD, x86_64 and AArch64 macOS). The version and
# the output directory come from the release run; promotion adds SHA256SUMS. The whole test suite
# with the patches ran on the commit itself (.ci/test-kache.sh, check kache-suite); the fleet's consumer checks the binary it deploys.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
root=$(git rev-parse --show-toplevel)

# shellcheck source=kache-source.sh
. "$root/.ci/kache-source.sh"
[ "$package_version" = "$CIDR_RELEASE_VERSION" ] || { echo "kache/pyproject.toml says $package_version, the release run says $CIDR_RELEASE_VERSION" >&2; exit 1; }
# The release number is upstream's major.minor plus our patch counter (2.5.2 = upstream 2.5.1, the pinned tag, with patches);
# upstream publishes third digits of its own (v2.3.1, v2.5.1), so the number alone does not say which
# base it is on; the marker in --version names the base and the patch count.
upstream_base=${tag#v}
[ "${package_version%.*}" = "${upstream_base%.*}" ] || { echo "the release number $package_version does not extend the pinned upstream tag $tag" >&2; exit 1; }
patch_count=$(ls "$root"/kache/patches/*.patch | wc -l)
expected_marker="kache $CIDR_RELEASE_VERSION (corbet build, upstream $upstream_base + $patch_count patches)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

src="$work/src"
kache_source "$src"
cd "$src"
export CARGO_TARGET_DIR="$work/target"

sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# Build paths end up in panic messages: map every local prefix to a neutral one, so the binaries name no machine.
remap=(--remap-path-prefix="$work=/src" --remap-path-prefix="$sysroot=/rustc")
for dir in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$dir" ] && remap+=(--remap-path-prefix="${dir%/}=/cargo")
done
# shellcheck source=release-targets.sh
. "$root/.ci/release-targets.sh"
# The files of a pair that this machine cannot run are read instead: the engine names the release and its patches, the
# client (which holds no patch line) the release number.
check_target_release() { # triple
  grep -a -q -F -e "(corbet build, upstream $upstream_base + $patch_count patches)" "$CIDR_RELEASE_DIR/kache-engine-v${CIDR_RELEASE_VERSION}-$1" || { echo "the $1 engine does not name this release's patches" >&2; exit 1; }
  grep -a -q -F -e "$CIDR_RELEASE_VERSION" "$CIDR_RELEASE_DIR/kache-v${CIDR_RELEASE_VERSION}-$1" || { echo "the $1 client does not name this release" >&2; exit 1; }
}

# Thin LTO instead of upstream's fat, for every target: 200 cache hits each took 31.8 ms with either, processor time +1.5 %, and one build 9 minutes instead of about 20.
export CARGO_PROFILE_RELEASE_LTO=thin
fetch_foreign
fetch_mac
for target in "${targets[@]}"; do
  setup_target "$target"
  cargo build --locked --release --target "$target" --bin kache --bin kache-engine

  for bin in kache kache-engine; do
    out="$CIDR_RELEASE_DIR/$bin-v${CIDR_RELEASE_VERSION}-$target"
    install -m 0755 "$CARGO_TARGET_DIR/$target/release/$bin" "$out"
    check_target_file "$out" "$target"
    if grep -a -q -E "$work|$cargo_home|$sysroot" "$out"; then echo "a build path is left in $bin" >&2; exit 1; fi
  done
  # A file this machine can run must answer with the released version: the client finds the engine beside itself under
  # the plain name, so it is run from a staged copy of the pair.
  if [ "$target" = x86_64-unknown-linux-musl ]; then
    mkdir -p "$work/stage/bin"
    install -m 0755 "$CIDR_RELEASE_DIR/kache-v${CIDR_RELEASE_VERSION}-$target" "$work/stage/bin/kache"
    install -m 0755 "$CIDR_RELEASE_DIR/kache-engine-v${CIDR_RELEASE_VERSION}-$target" "$work/stage/bin/kache-engine"
    actual_version=$(env -i "$work/stage/bin/kache" --version | head -n 1)
    [ "$actual_version" = "$expected_marker" ] || { echo "kache --version is '$actual_version', expected '$expected_marker'" >&2; exit 1; }
  else
    check_target_release "$target"
  fi
done

# macOS, Intel and Apple silicon: both programs in one mac-cross run; .ci/mac-check-kache.sh runs the Intel files on a Mac.
printf 'schema = 1\nuniversal = false\n\n[[artifact]]\nname = "kache"\nbin = "kache"\n\n[[artifact]]\nname = "kache-engine"\nbin = "kache-engine"\n' >"$work/mac-cross.toml"
mac_cross_build "$work/mac-cross.toml" "$work/mac"
for target in "${apple_targets[@]}"; do
  for bin in kache kache-engine; do
    out="$CIDR_RELEASE_DIR/$bin-v${CIDR_RELEASE_VERSION}-$target"
    install -m 0755 "$work/mac/$bin/$target/$bin" "$out"
    check_target_file "$out" "$target"
    if grep -a -q -E "$work|$cargo_home|$sysroot" "$out"; then echo "a build path is left in $bin" >&2; exit 1; fi
  done
  check_target_release "$target"
done

# Every patch must be in the programs that key and upload: one string each patch adds, read from the binary itself
# (0001 .. 0010 and 0012 .. 0020 in file name order; 0011 only sets the release number, 0021 and 0022 add no string; the fleet's own check of the deployed binary looks for the first three).
markers=(
  "rust-lld/rustc"
  "linux-crt-placements-v3"
  "idx_blobs_size"
  "nix_ldflags.v1"
  "reading unsigned, remote writes will be skipped"
  "anonymous here and on the daemon"
  "upload skipped in-process:"
  "file changed size while it was copied"
  "version query: running the compiler directly"
  "size pressure ranks by rebuild time saved per byte"
  "to v3 pack (dense, no hole query)"
  "cgroup not at its own path under"
  "prestage: states looked at under their lock"
  "periodic GC: swept not long ago"
  "gc: nothing may be removed, the index is not read through"
  "cannot be loaded from this environment"
  "host.v1:"
  "cross_shared.v1:"
  "more uploads wanted than intents written"
)
# Linux files carry every mark; the FreeBSD and macOS builds leave Linux-only code out, so they are held by the version line above.
for target in "${targets[@]}"; do
  case $target in *-linux-*) ;; *) continue ;; esac
  engine="$CIDR_RELEASE_DIR/kache-engine-v${CIDR_RELEASE_VERSION}-$target"
  client="$CIDR_RELEASE_DIR/kache-v${CIDR_RELEASE_VERSION}-$target"
  for marker in "${markers[@]}"; do
    grep -a -q -F -e "$marker" "$engine" "$client" || { echo "no $target file carries the patch marker: $marker" >&2; exit 1; }
  done
done
