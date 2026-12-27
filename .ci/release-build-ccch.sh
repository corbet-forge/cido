#!/usr/bin/env bash
# The file of a ccch release, made by the release run (`cidr release build`, product `ccch`): the crate `ccch` of this
# repository (edge, play, sweep), compiled from the checked-out source, one file per target of .ci/release-targets.sh
# (x86_64 and AArch64 Linux static, AArch64 FreeBSD), named ccch-v<version>-<target>. The version and the output
# directory come from the release run; promotion adds SHA256SUMS. The consumer checks the binary it deploys.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
root=$(git rev-parse --show-toplevel)

package_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/ccch/Cargo.toml" | head -n 1)
[ -n "$package_version" ] || { echo "ccch/Cargo.toml holds no version" >&2; exit 1; }
[ "$package_version" = "$CIDR_RELEASE_VERSION" ] || { echo "ccch/Cargo.toml says $package_version, the release run says $CIDR_RELEASE_VERSION" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$root"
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
fetch_foreign
for target in "${targets[@]}"; do
  setup_target "$target"
  cargo build --locked --release --target "$target" -p ccch --bin ccch
  out="$CIDR_RELEASE_DIR/ccch-v${CIDR_RELEASE_VERSION}-$target"
  install -m 0755 "$CARGO_TARGET_DIR/$target/release/ccch" "$out"
  check_target_file "$out" "$target"
  if grep -a -q -E "$work|$cargo_home|$sysroot" "$out"; then echo "a build path is left in ccch" >&2; exit 1; fi
done
# The one file this machine can run must answer with the released version.
[ "$(env -i "$CIDR_RELEASE_DIR/ccch-v${CIDR_RELEASE_VERSION}-x86_64-unknown-linux-musl" --version)" = "ccch $CIDR_RELEASE_VERSION" ] || { echo "ccch --version does not name $CIDR_RELEASE_VERSION" >&2; exit 1; }
