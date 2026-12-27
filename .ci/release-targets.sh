# Sourced by the release scripts of the two programs that run on every build machine (kache, ccch): the three targets
# their files are made for, and what compiles each. The caller sets $work, $sysroot, $host, $cargo_home and remap.
# x86_64 and AArch64 Linux are static (musl, linked by the toolchain's own rust-lld); AArch64 FreeBSD links that system's
# own libraries. The foreign files are cross-built and never run here.
targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-unknown-freebsd)

# The compilers of the foreign targets: one nixpkgs revision, checked by its NAR hash before anything is built from it.
pinned_nixpkgs="github:NixOS/nixpkgs/b7c2ada94fe99c15b0dbcf4d11fd7850b957a436?narHash=sha256-IItrdb7Puk05RqOBWZYFC5X6Wl1sJmCfh5MWVHw5iMM="
pinned() { nix --extra-experimental-features 'nix-command flakes' build --no-link --print-out-paths "$pinned_nixpkgs#$1" || { echo "the pinned $1 could not be obtained" >&2; exit 1; }; }
# FreeBSD headers and libraries: the base set of one release, checked by its digest.
freebsd_release=15.2
freebsd_base_sha256=3728bedd87e5eb2d5c8c9c050603d4b1c1ba2407412f65c2a3334415f0a022c5

# macOS, both processors: cross-built by the house tool mac-cross (corbet-forge/cidb) at one commit, with the tools of the
# pinned nixpkgs and Apple's public SDK, whose hash is held by mac-cross/sdk.json.
mac_cross_repository=https://git.corbet.ch/corbet-forge/cidb.git
mac_cross_commit=ea8c066803f0738d0d7775c21f709d3540ac6c82
apple_targets=(x86_64-apple-darwin aarch64-apple-darwin)

# Build the programs a mac-cross data file names, from the current directory, into <out>/<name>/<target>/.
mac_cross_build() { # data-file out
  local tool="$work/mac-cross-repo" zig zigbuild rcodesign llvm python sdk target upper
  git init -q "$tool"
  git -C "$tool" fetch -q --depth 1 "$mac_cross_repository" "$mac_cross_commit"
  git -C "$tool" checkout -q --detach FETCH_HEAD
  [ "$(git -C "$tool" rev-parse HEAD)" = "$mac_cross_commit" ] || { echo "the fetched mac-cross is not $mac_cross_commit" >&2; exit 1; }
  zig=$(pinned zig^out)
  zigbuild=$(pinned cargo-zigbuild^out)
  rcodesign=$(pinned rcodesign^out)
  llvm=$(pinned llvmPackages.llvm^out)
  python=$(pinned python3^out)
  sdk=$(pinned legacyPackages.aarch64-darwin.apple-sdk.src)
  [ "$(nix --extra-experimental-features nix-command hash path "$sdk")" = "$(sed -n 's/.*"hash": "\([^"]*\)".*/\1/p' "$tool/mac-cross/sdk.json")" ] \
    || { echo "the macOS SDK is not the one mac-cross pins" >&2; exit 1; }
  install -m 0755 "$tool/mac-cross/zig-shim.sh" "$work/zig-shim"
  for target in "${apple_targets[@]}"; do
    upper=${target//-/_}
    upper=${upper^^}
    export "CARGO_TARGET_${upper}_RUSTFLAGS=-C strip=symbols --cap-lints=warn ${remap[*]}"
    export "CFLAGS_${target//-/_}=-ffile-prefix-map=$work=/src -ffile-prefix-map=$cargo_home=/cargo"
  done
  PATH="$zigbuild/bin:$rcodesign/bin:$llvm/bin:$zig/bin:$PATH" MAC_CROSS_SDK="$sdk" MAC_CROSS_SHIM="$work/zig-shim" \
    MAC_CROSS_ZIG="$zig/bin/zig" MAC_CROSS_SDK_PIN="$tool/mac-cross/sdk.json" \
    "$python/bin/python3" "$tool/mac-cross/mac-cross" build --config "$1" --out "$2"
}

setup_x86_64_unknown_linux_musl() {
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$sysroot/lib/rustlib/$host/bin/rust-lld"
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static -C strip=symbols --cap-lints=warn ${remap[*]}"
  # C parts of the dependencies (ring, zstd, sqlite, blake3) are compiled by the host's C compiler, with the host's glibc
  # headers, into objects that link against musl. So the glibc headers must not ask for anything only glibc has: no
  # hardening that needs its runtime (fortify checks, stack protector), the C standard before C23 (whose headers rename
  # string-conversion functions), and no large-file renaming (sqlite3 defines _FILE_OFFSET_BITS=64 unless it is already
  # set, and the headers then turn `open` into `open64`, `fstat` into `fstat64` and so on: musl has none of those symbols,
  # and off_t is 64 bits wide on x86_64 anyway).
  export CC_x86_64_unknown_linux_musl=${CC_x86_64_unknown_linux_musl:-cc}
  export NIX_HARDENING_ENABLE= # a Nix compiler wrapper adds the same hardening on its own
  export CFLAGS_x86_64_unknown_linux_musl="-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -fno-stack-protector -std=gnu17 -D_FILE_OFFSET_BITS=32 ${CFLAGS_x86_64_unknown_linux_musl:-}"
}

setup_aarch64_unknown_linux_musl() {
  local cc
  cc=$(pinned pkgsCross.aarch64-multiplatform-musl.stdenv.cc^out)
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$sysroot/lib/rustlib/$host/bin/rust-lld"
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static -C strip=symbols --cap-lints=warn ${remap[*]}"
  export CC_aarch64_unknown_linux_musl="$cc/bin/aarch64-unknown-linux-musl-gcc"
  export AR_aarch64_unknown_linux_musl="$cc/bin/aarch64-unknown-linux-musl-ar"
  export NIX_HARDENING_ENABLE=
  # no calls into libgcc's atomics helpers: rust-lld links no libgcc
  export CFLAGS_aarch64_unknown_linux_musl="-mno-outline-atomics -ffile-prefix-map=$work=/src -ffile-prefix-map=$cargo_home=/cargo"
}

setup_aarch64_unknown_freebsd() {
  local clang lld llvm
  clang=$(pinned llvmPackages.clang-unwrapped^out)
  lld=$(pinned llvmPackages.lld^out)
  llvm=$(pinned llvmPackages.llvm^out)
  curl -fsSL --retry 3 -o "$work/freebsd-base.txz" "https://download.freebsd.org/releases/arm64/aarch64/$freebsd_release-RELEASE/base.txz"
  echo "$freebsd_base_sha256  $work/freebsd-base.txz" | sha256sum -c --quiet - || { echo "the FreeBSD base set is not the pinned one" >&2; exit 1; }
  mkdir -p "$work/freebsd"
  tar -xJf "$work/freebsd-base.txz" -C "$work/freebsd" ./lib ./usr/lib ./usr/include ./usr/libdata
  printf '#!/bin/sh\nexec %s/bin/clang --target=aarch64-unknown-freebsd%s --sysroot=%s --ld-path=%s/bin/ld.lld -Wno-unused-command-line-argument "$@"\n' \
    "$clang" "$freebsd_release" "$work/freebsd" "$lld" >"$work/freebsd-cc"
  chmod 0755 "$work/freebsd-cc"
  export CARGO_TARGET_AARCH64_UNKNOWN_FREEBSD_LINKER="$work/freebsd-cc"
  export CARGO_TARGET_AARCH64_UNKNOWN_FREEBSD_RUSTFLAGS="-C strip=symbols --cap-lints=warn ${remap[*]}"
  export CC_aarch64_unknown_freebsd="$work/freebsd-cc"
  export AR_aarch64_unknown_freebsd="$llvm/bin/llvm-ar"
  export CFLAGS_aarch64_unknown_freebsd="-ffile-prefix-map=$work=/src -ffile-prefix-map=$cargo_home=/cargo"
}

# The environment of one target's build. The first target comes first, so that nothing a foreign one needs reaches its bytes.
setup_target() { # triple
  [ -d "$sysroot/lib/rustlib/$1/lib" ] || rustup target add "$1"
  "setup_${1//-/_}"
}

# A release file is what its name says: the machine, and for Linux static.
check_target_file() { # file triple
  local kind
  kind=$(file -b "$1")
  case "$2:$kind" in
  x86_64-*-linux-*:*x86-64*static*) ;;
  aarch64-*-linux-*:*aarch64*static*) ;;
  aarch64-*-freebsd:*aarch64*FreeBSD*) ;;
  x86_64-apple-darwin:Mach-O*x86_64*) ;;
  aarch64-apple-darwin:Mach-O*arm64*) ;;
  *) echo "$1 is not a program for $2: $kind" >&2; exit 1 ;;
  esac
}
