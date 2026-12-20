#!/usr/bin/env bash
# The files of a cellertools release, made by the release run (`cidr release build`, program `cellertools`): the program of this
# repository (crate `cellertools`) compiled as a static x86_64 Linux executable (musl, linked by the toolchain's own rust-lld),
# named cellertools-v<version>-x86_64-unknown-linux-musl. The version and the output directory come from the release run;
# promotion adds SHA256SUMS. The consumer checks the binary it deploys. Modelled on release-build-celler.sh (same toolchain
# settings, same checks); only the source differs: this commit instead of a pinned upstream one.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
: "${CIDR_RELEASE_PROGRAM:?run by cidr release build}"
[ "$CIDR_RELEASE_PROGRAM" = "cellertools" ] || { echo "CIDR_RELEASE_PROGRAM=$CIDR_RELEASE_PROGRAM names no released program" >&2; exit 1; }
target=x86_64-unknown-linux-musl
root=$(git rev-parse --show-toplevel)

package_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/cellertools/Cargo.toml" | head -n 1)
[ "$package_version" = "$CIDR_RELEASE_VERSION" ] || { echo "cellertools/Cargo.toml says $package_version, the release run says $CIDR_RELEASE_VERSION" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$root"
export CARGO_TARGET_DIR="$work/target"
# No compiler cache, wrapper or incremental setting of the job's environment may touch the release's bytes: the same commit must
# give the same file on any machine (a rebuild by a reviewer compares the checksum).
export RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=''
# The runner slot's cache profile sets CARGO_INCREMENTAL=1, which lays the code out differently: the release is never incremental.
export CARGO_INCREMENTAL=0

sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
# The dependencies are fetched first, so their registry and git directories exist when the remap list below is built: on a
# cold cargo home they would be missing from it, and the build-path check would refuse the binary.
cargo fetch --locked --target "$target"
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# Build paths end up in panic messages: map every local prefix to a neutral one, so the binaries name no machine.
remap=(--remap-path-prefix="$work=/work" --remap-path-prefix="$root=/src" --remap-path-prefix="$sysroot=/rustc")
for dir in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$dir" ] && remap+=(--remap-path-prefix="${dir%/}=/cargo")
done
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$sysroot/lib/rustlib/$host/bin/rust-lld"
# aws-lc (the TLS library under rustls) defines _GNU_SOURCE, and then the host's glibc headers (2.38 and newer) send
# strtol and sscanf to the C23 variants `__isoc23_*`, which musl does not have, whatever -std says. A small object
# beside the link supplies exactly those names on top of musl's own functions (the C23 additions, a 0b prefix, are not
# used by the library on any path that matters here).
cat > "$work/isoc23.c" <<'SHIM'
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
long __isoc23_strtol(const char *s, char **e, int b) { return strtol(s, e, b); }
unsigned long __isoc23_strtoul(const char *s, char **e, int b) { return strtoul(s, e, b); }
long long __isoc23_strtoll(const char *s, char **e, int b) { return strtoll(s, e, b); }
unsigned long long __isoc23_strtoull(const char *s, char **e, int b) { return strtoull(s, e, b); }
int __isoc23_sscanf(const char *s, const char *f, ...) { va_list a; va_start(a, f); int r = vsscanf(s, f, a); va_end(a); return r; }
SHIM
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static -C strip=symbols --cap-lints=warn ${remap[*]} -C link-arg=$work/isoc23.o"
# C parts of the dependencies (ring, zstd, xz, sqlite) are compiled by the host's C compiler, with the host's glibc
# headers, into objects that link against musl. So the glibc headers must not ask for anything only glibc has: no
# hardening that needs its runtime (fortify checks, stack protector), the C standard before C23, and no large-file
# renaming (sqlite3 defines _FILE_OFFSET_BITS=64 and the headers then turn `open` into `open64`, which musl lacks;
# off_t is 64 bits wide on x86_64 anyway).
export CC_x86_64_unknown_linux_musl=${CC_x86_64_unknown_linux_musl:-cc}
export NIX_HARDENING_ENABLE= # a Nix compiler wrapper adds the same hardening on its own
export CFLAGS_x86_64_unknown_linux_musl="-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -fno-stack-protector -std=gnu17 -D_FILE_OFFSET_BITS=32 ${CFLAGS_x86_64_unknown_linux_musl:-}"
# The shim is compiled against musl's own function names: its source includes no glibc redirect (no _GNU_SOURCE here).
"${CC_x86_64_unknown_linux_musl}" ${CFLAGS_x86_64_unknown_linux_musl} -O2 -c "$work/isoc23.c" -o "$work/isoc23.o"
cargo build --locked --release --target "$target" -p cellertools --bin cellertools

for bin in cellertools; do
  out="$CIDR_RELEASE_DIR/$bin-v${CIDR_RELEASE_VERSION}-$target"
  install -m 0755 "$CARGO_TARGET_DIR/$target/release/$bin" "$out"
  # Each release file must be a static binary that runs anywhere.
  file -b "$out" | grep -q 'static' || { echo "$bin is not statically linked: $(file -b "$out")" >&2; exit 1; }
  if grep -a -q -E "$work|$root|$cargo_home|$sysroot" "$out"; then echo "a build path is left in $bin" >&2; exit 1; fi
  # The program must start (a musl or linker fault shows here, not on the host).
  env -i "$out" --help >/dev/null || { echo "$bin does not start" >&2; exit 1; }
done
