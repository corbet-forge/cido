#!/bin/sh
# The macOS test of a kache release, on the runner with the label `macos` (an Intel Mac): the x86_64 files of the release
# start, name the release, and serve a second build of a small crate from an empty local store. The AArch64 files are
# cross-built only and are not run anywhere. No shared store or remote is used; everything is in a throwaway directory.
#   sh .ci/mac-check-kache.sh <directory with the two x86_64-apple-darwin files> <version>
set -eu
in=${1:?the directory with the release files}
in=$(cd "$in" && pwd)
version=${2:?the version of the release}
# a short path: the daemon's socket lies below it, and a socket path holds about 100 bytes
work=$(mktemp -d /tmp/kl.XXXXXX)
cleanup() { "$work/bin/kache" daemon stop >/dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT
mkdir -p "$work/bin" "$work/conf" "$work/app/src"
for name in kache kache-engine; do
  cp "$in/$name-v$version-x86_64-apple-darwin" "$work/bin/$name"
  chmod 0755 "$work/bin/$name"
  codesign -v "$work/bin/$name"
done
said=$("$work/bin/kache" --version | head -n 1)
echo "$said"
case $said in "kache $version (corbet build, "*) ;; *) echo "not the release $version" >&2; exit 1 ;; esac

printf '[package]\nname = "legcheck"\nversion = "0.0.0"\nedition = "2021"\n\n[dependencies]\n' >"$work/app/Cargo.toml"
printf 'pub fn answer() -> u32 {\n    42\n}\n' >"$work/app/src/lib.rs"
: >"$work/conf/none.toml"
unset CARGO_BUILD_TARGET CARGO_ENCODED_RUSTFLAGS RUSTFLAGS CARGO_TARGET_DIR KACHE_S3_BUCKET AWS_SHARED_CREDENTIALS_FILE
export KACHE_HOST_CONFIG= KACHE_CONFIG="$work/conf/none.toml" XDG_CONFIG_HOME="$work/conf" KACHE_LOCAL_ONLY=1
export KACHE_CACHE_DIR="$work/store" KACHE_RUNTIME_DIR="$work/run" CARGO_INCREMENTAL=0
export RUSTC_WRAPPER="$work/bin/kache" CARGO_BUILD_RUSTC_WRAPPER="$work/bin/kache"
cd "$work/app"
results() { sed -nE 's/.*"crate_name":"legcheck".*"result":"([^"]*)".*/\1/p' "$work/run/events.jsonl" | tr '\n' ' '; }
cargo build --offline --lib --target-dir "$work/first"
cargo build --offline --lib --target-dir "$work/second"
got=$(results)
echo "legcheck: $got"
[ "$got" = "miss local_hit " ] || { echo "expected one miss and then one local hit" >&2; exit 1; }
