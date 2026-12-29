#!/usr/bin/env bash
# kache's whole test suite, upstream's tests and those our patches bring, on the source a release would be built from.
# Once per release, before it: while kache/pyproject.toml names a version that is not released yet. After the release every
# further commit of this repository (a lock file, another package) has nothing to test here; a changed patch needs a new
# version anyway, or no machine ever gets it.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=kache-source.sh
. "$root/.ci/kache-source.sh"

# Only a clear "the tag is there" skips the suite: an answer that does not come counts as not released.
if git ls-remote --exit-code --tags https://forge.corbet.ch/corbet-forge/cido.git "refs/tags/kache-v$package_version" >/dev/null 2>&1; then
  echo "kache $package_version is released: nothing to test"
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
kache_source "$work/src"
cd "$work/src"
export CARGO_TARGET_DIR="$work/target"
cargo test --locked --workspace --no-run
# The build above may use the machine's own kache. The tests start kache themselves and must see none of its settings.
unset RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WRAPPER
for name in $(compgen -e | grep '^KACHE_' || true); do unset "$name"; done
./scripts/with-test-resources.sh cargo test --locked --workspace --no-fail-fast
