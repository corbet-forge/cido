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
scratch=$work/tmp
mkdir -m 700 "$scratch"
# Tests leave write-protected folders behind; `rm` cannot empty those, and its failure would be the result of a green suite.
trap 'chmod -R u+w "$work" "$scratch" 2>/dev/null || true; rm -rf "$work" "$scratch"' EXIT
# Many tests write a file and ask at once how much room it takes. ZFS says so seconds later, so there they would pass or fail by
# chance: on ZFS the files of the tests live in memory.
if [ "$(stat -f -c %T "$work")" = zfs ]; then scratch=$(mktemp -d -p /dev/shm kache-suite.XXXXXX); fi
mkdir -m 700 "$work/home"
kache_source "$work/src"
cd "$work/src"

# A job's `cc` is an alias of ccid, a program kache does not know; ccid leaves such directories out for its own nested checks too.
path=
while IFS= read -r -d : dir; do case "$dir" in */ccid-compiler-*) ;; *) path+=${path:+:}$dir ;; esac; done <<<"$PATH:"
export PATH=$path
# The build may use the machine's kache (RUSTC_WRAPPER), but none of the settings a job adds to what it builds. It stands in the
# source's own `target`, where one of the tests looks for it.
unset CARGO_TARGET_DIR CARGO_INCREMENTAL CC CXX
cargo test --locked --workspace --no-run

# The tests start kache themselves. They see none of the job's settings and none of the runner's home, and no CI, which would make
# clang mandatory (without it the tests that need clang do nothing where there is none). A test that needs a running program copies
# `sleep` with the `cp` beside it, by default from /bin.
clean=(env -i HOME="$work/home" PATH="$PATH" TMPDIR="$scratch" USER="$(id -un)" LANG=C.UTF-8
  CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" ${RUSTUP_TOOLCHAIN:+RUSTUP_TOOLCHAIN="$RUSTUP_TOOLCHAIN"}
  KACHE_TEST_SLEEP="$(command -v sleep)")
suite=(./scripts/with-test-resources.sh cargo test --locked --workspace --no-fail-fast --)

# Tests that start /usr/bin/cc, /bin/cp or /bin/cat by that name (NixOS has only `env` and `sh` there). They run apart, in room.sh.
apart=()
[ -x /usr/bin/wc ] || apart+=(
  a_frontend_installed_as_its_own_engine_fails_without_recursing
  a_header_created_after_preprocessing_cannot_publish_an_incomplete_read_set
  absolute_angle_header_probe_follows_its_optional_header
  blaze_keeps_the_target_cleanup_lease_for_its_whole_command
  cc_forwarded_header_probes_cache_and_follow_optional_header_changes
  cc_forwarded_header_probes_with_cpp_standard_headers
  cc_header_availability_creation_uses_current_compiler_output
  cc_header_probe_keys_a_header_appearing_in_a_user_include_dir
  cc_header_probe_outside_user_include_dirs_keys_the_unit
  cc_opaque_header_probe_macros_remain_uncached
  cc_quoted_header_probe_macro_expands_in_the_callers_directory
  installing_blaze_after_setup_is_detected_and_returning_cargo_never_loops
  jobserver_mapping_keeps_endpoint_order_when_daemon_fd_numbers_are_reversed
  quoted_header_probe_outside_user_dirs_follows_its_local_header
  renamed_engine_is_used_without_a_legacy_alias_and_preferred_when_both_exist
  same_release_copy_keeps_the_running_daemon)

# Tests that ask for something this machine does not have. Each is left out only where that is so, and the log says it.
skip=()
leave_out() { echo "left out here, $1: ${*:2}"; for name in "${@:2}"; do skip+=(--skip "$name"); done; }
[ -z "$("${clean[@]}" bash -i -c : 2>/dev/null)" ] || leave_out "an interactive bash prints a greeting" \
  init_completions::tests::the_bash_block_parses_in_posix_sh_and_sources_only_under_bash
case "$(stat -f -c %T "$scratch")" in tmpfs | zfs) leave_out "this filesystem's pages cannot be dropped" index_residency::tests::evicted_pages_are_read_back ;; esac
# Red on upstream's own v2.6.1 too, without any patch of ours (2026-12-30, side by side on archlxc). The first two belong to
# `trust_daemon_execution` (they were red on v2.5.1 as well), the third to KACHE_DAEMON_PUBLISH; none of our machines turns on
# either. With another pin they run again.
[ "$tag" != v2.6.1 ] || leave_out "red in the original $tag as well" \
  trusted_linux_frontend_keeps_native_children_and_reports_execution_separately \
  killing_a_client_stops_its_native_compiler \
  deferred_cc_reuses_setup_and_still_invalidates_changed_headers

# One test holds that two links of the same proc macro give the same bytes on Linux. That is a property of the machine's linker,
# not of kache, so it is asked here; where it does not hold the log says what differs.
relinks_alike() {
  local d=$work/relink n
  mkdir "$d"
  printf 'extern crate proc_macro;\n#[proc_macro]\npub fn answer(_: proc_macro::TokenStream) -> proc_macro::TokenStream { "42".parse().unwrap() }\n' >"$d/pm.rs"
  for n in 1 2 3; do
    (cd "$d" && "${clean[@]}" rustc --crate-type=proc-macro --crate-name=pm --edition=2021 -Cdebuginfo=2 --out-dir "$d/out" "$d/pm.rs") || return 0
    cp "$d/out/libpm.so" "$d/$n.so"
  done
  if cmp -s "$d/1.so" "$d/2.so" && cmp -s "$d/2.so" "$d/3.so"; then return 0; fi
  echo "two links of one proc macro differ here, in $(cmp -l "$d/1.so" "$d/2.so" 2>/dev/null | wc -l) bytes (1 to 2) and $(cmp -l "$d/2.so" "$d/3.so" 2>/dev/null | wc -l) (2 to 3):"
  diff <(strings -a "$d/1.so") <(strings -a "$d/2.so") | head -n 20 || true
  return 1
}
relinks_alike || leave_out "this machine's linker does not give the same bytes twice" \
  cache_key::tests::a_proc_macro_relinked_by_rustc_keeps_the_dependent_key

# Several of the tests hold kache to a time limit of its own (how long it asks the service manager, say), and srv, where this
# runs, has no idle hardware thread. So a test that fails beside all others runs once more, by itself; what fails twice is red.
# The log names each of them: one that is there again and again is not the machine. Nothing is run again when the names do not
# add up with what the test programs counted, as when one of them died: then the suite is red.
again() {
  local log=$1 names count dead
  mapfile -t names < <(sed -nE 's/^test (.+) \.\.\. FAILED$/\1/; T; s/ - should panic$//; p' "$log" | sort -u)
  count=$(sed -nE 's/^test result: FAILED\. [0-9]+ passed; ([0-9]+) failed;.*/\1/p' "$log" | awk '{ n += $1 } END { print n + 0 }')
  dead=$(sed -nE 's/^error: ([0-9]+) targets? failed:$/\1/p' "$log")
  [ "${#names[@]}" -gt 0 ] && [ "${#names[@]}" = "$count" ] && [ "$dead" = "$(grep -c '^test result: FAILED' "$log")" ] || return 1
  echo "red beside the others, once more by themselves: ${names[*]}"
  "${clean[@]}" "${suite[@]}" --test-threads=1 --exact "${names[@]}" 2>&1 | tee "$log.again" || return 1
  # a name that fits no test would be green too
  [ "$(grep -cE '^test .+ \.\.\. ok$' "$log.again")" -ge "${#names[@]}" ]
}

failed=0
for name in "${apart[@]}"; do skip+=(--skip "$name"); done
"${clean[@]}" "${suite[@]}" "${skip[@]}" 2>&1 | tee "$work/suite.log" || again "$work/suite.log" || failed=1
if [ "${#apart[@]}" -gt 0 ]; then
  echo "apart, with an ordinary /usr/bin: ${#apart[@]} tests"
  "${clean[@]}" "$BASH" "$root/.ci/room.sh" "$work" "${suite[@]}" "${apart[@]}" || failed=1
fi
exit "$failed"
