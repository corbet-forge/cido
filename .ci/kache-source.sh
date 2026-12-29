# shellcheck shell=bash
# Sourced by .ci/release-build-kache.sh and .ci/test-kache.sh, so that what is tested is what is released: the third-party
# source pinned in kache/upstream.toml (one exact commit) with the patches of kache/patches applied in file name order.
# The caller sets `root`, the checkout of this repository.
: "${root:?set by the caller}"

# The pins: plain `key = "value"` lines.
pin() { sed -n "s/^$2 = \"\\(.*\\)\"\$/\\1/p" "$root/kache/$1" | head -n 1; }
repository=$(pin upstream.toml repository)
commit=$(pin upstream.toml commit)
tag=$(pin upstream.toml tag)
package_version=$(pin pyproject.toml version)
[ -n "$repository" ] && [ -n "$commit" ] && [ -n "$tag" ] && [ -n "$package_version" ] || { echo "kache/upstream.toml or kache/pyproject.toml is incomplete" >&2; exit 1; }

kache_source() { # directory: fetch, check and patch the source there
  local src=$1 upstream_version patch
  # Upstream at exactly the pinned commit: a fetch by commit, then the commit is read back (a branch or a tag is never trusted).
  git init -q "$src"
  git -C "$src" fetch -q --depth 1 "$repository" "$commit"
  git -C "$src" checkout -q --detach FETCH_HEAD
  [ "$(git -C "$src" rev-parse HEAD)" = "$commit" ] || { echo "the fetched source is not $commit" >&2; exit 1; }
  upstream_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$src/Cargo.toml" | head -n 1)
  [ "v$upstream_version" = "$tag" ] || { echo "the pinned source says $upstream_version, kache/upstream.toml pins $tag" >&2; exit 1; }

  # Our patches, in order; each one must apply to the tree the previous ones left.
  local patches=("$root"/kache/patches/*.patch)
  [ -e "${patches[0]}" ] || { echo "kache/patches holds no patch" >&2; exit 1; }
  for patch in "${patches[@]}"; do
    git -C "$src" apply --whitespace=nowarn "$patch" || { echo "cannot apply $(basename "$patch")" >&2; exit 1; }
  done

  # Upstream pins one exact compiler for its own CI; we use the toolchain of the run (any stable at or above the
  # crate's rust-version), and upstream's `warnings = "deny"` must not turn a newer compiler's new lint into a failure.
  rm -f "$src/rust-toolchain.toml"
}
