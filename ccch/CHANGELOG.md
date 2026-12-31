# Changelog

Releases are per product, tagged `<product>-v<version>`.

## ccch 0.1.4 (2026-12-31)

- The store sweeper keeps what saves the most compile time: fading uses x compile time / size, instead of the last use. Reports and the
  summary have a new format; the old ones are still read. **Update the sweeper before the edges:** an older sweeper cannot read the new reports.
- The edge reads a pack's compile time and target from its first member and reports them.
- A sweep of a full store no longer walks the whole list once per removed piece.
- Each sweep leaves the figure of the day before per edge: compile time saved, and lost because a removed piece was asked for again.

## ccch 0.1.1

- ccch edge: `TCP_NODELAY` on accepted connections. A small object on a kept connection was answered after about 41 ms (loopback; the body waited for the client's delayed acknowledgement), now in under a millisecond.

## Unreleased

- `ccch` `0.1.3`: `bucket.local` (its objects stay on this edge's disk) and `bucket.also_read` (a read this bucket cannot answer goes on to another one). Together
  a shelf on which builders that may only read the shared cache hand their results to each other. Without the two settings nothing changes.

- kache `2.6.3` (14 patches), patch 0023: the index repair no longer stops the builds. In a quiet minute the daemon corrected a few reference counts by reading every entry
  of the store under the write lock (696,317 entries, 6 to 10 minutes, six times on the morning of 31 December 2026), and builds got "database is locked". Counts alone are now
  set right from the index itself, in milliseconds. Keys and store are unchanged.
- kache `2.6.2`: upstream moves from 2.5.1 to 2.6.1, with 13 patches instead of 22 (nine are in upstream by now, see the README). The key version stays 35, but some
  units are compiled once more, because upstream keys more of what a build reads. The store's index gets a newer generation (19); a 2.5.x beside it leaves that alone.
  What changes for a build: values that `env!` compiles in no longer stand in a stored entry; `target-cpu=native` is keyed by the processor; a `.kache.toml` that belongs to
  somebody else is ignored; a crate with sqlx macros is not cached while `DATABASE_URL` is set, unless `SQLX_OFFLINE=true`.
- kache `2.5.7` (22 patches), patch 0022: below its free-space floor kache removes entries again. The five seconds a run may spend on removing were counted from before the store was read and ranked; on a large store that alone took 209 s and 252 s, so every run ended with 0 entries removed and the disk ran full (2026-12-29). The time now counts from the first removal, and removing may take as long as the ranking did.
  Keys and store are unchanged. kache's whole test suite now runs before each release (check `kache-suite`).
- kache `2.5.6` (21 patches), patches 0020 and 0021, both unchanged from upstream v2.6.0, against clean-ups that stopped every build (archlxc 2026-12-29: `gc.lock` held for 25 minutes, 0 entries removed, no compiler ran for 19 of them):
  0020: handing over an upload no longer waits for `gc.lock`; a sweep looks for a waiting upload right before it removes an entry instead.
  0021: a sweep counts only the time it really holds the index lock, so it no longer pauses after nearly every removal.
  Keys and store are unchanged: a 2.5.6 and an older 2.5.x may share one store. The older one still waits.
- kache `2.5.5` (19 patches), patch 0019: an AArch64 rlib built with `--target` from a registry crate with no build script or proc macro has one key on every host, so what an x86_64 machine cross-compiles is a hit on an AArch64 one. The target's `core` and `std` are part of that key.
- kache `2.5.5`: the release also holds the macOS files (`x86_64-apple-darwin` and `aarch64-apple-darwin`, cross-built with mac-cross) and the AArch64 FreeBSD files. The Apple-processor (`aarch64-apple-darwin`) files are built but have not been run. All kache files are built with thin LTO.
- `ccch` `0.1.2` and kache `2.5.4`: every release also holds the files for AArch64 Linux (static), those of `ccch` also for AArch64 FreeBSD, cross-built (`.ci/release-targets.sh`).
- kache `2.5.4` (18 patches), patches 0013 to 0017, against clean-ups and start-ups that made builds wait:
  0013: on cgroup v2 a client finds its cgroup without reading `/proc/self/mountinfo`, which holds the kernel's mount lock.
  0014: the daemon's clean-up takes a lock only for a publication state it is about to remove, not for every one it keeps.
  0015: one periodic sweep per store and interval (`gc.swept` in the store), not one per daemon that starts.
  0016: the reading part of a sweep runs before `gc.lock` is taken, and the index is read through for ranking only when something may be removed. Removing entries still happens under the lock.
  0017: no shared daemon is started by a client that cannot load the selected AWS profile (a daemon without the credentials file failed every upload); such a client still hands uploads to a running daemon, and warns once per build session when there is none.
- kache `2.5.4`, patch 0018, one store for several machine types: every host but `x86_64-unknown-linux-gnu` adds its host to its keys (rustc units the wrapped compiler's, C, C++ and nvcc units the program's platform). Without it a native build of the same registry crate on AArch64 Linux, AArch64 FreeBSD and x86_64 Linux could compute one key. x86_64 Linux keys are unchanged byte for byte, so the store stays warm there; other hosts start anew once.
- kache `2.5.4`, patch 0012: the pack written for an upload no longer asks the file system for holes (`lseek` with `SEEK_HOLE`/`SEEK_DATA`, the default of the `tar` crate). ZFS answers that for a freshly written file only once its transaction group is on disk, so the engine waited seconds at every object it stored. The pack of a file without holes is byte for byte as before; keys and stored objects stay valid.
- kache `2.5.3` (11 patches), patch 0010: when the store has to delete (size budget or free-space floor), entries are ranked by rebuild time saved per byte, not by use, age and size alone.
- kache moves from upstream 2.2.0 to 2.5.1; all patches are re-based, none was taken upstream. Release number `2.5.2` = upstream `2.5.1` with 10 patches. The cache key version is unchanged (35): with cargo 1.100, rlibs and build-script runs built before the move still hit (with cargo 1.99.1 every registry dependency is keyed anew once, because that cargo passes no `--force-warn`); linked units (binaries, proc macros, build scripts) linked through a wrapper such as `wild-cc` are keyed anew once. The index of a local store is upgraded in place (generation 18); an older kache can still open it, but upstream warns that the cleanup of a kache without checkout-bound entries can drop such entries from the index and leave their files on disk (space lost, no wrong object): a kache that old gets its own `KACHE_CACHE_DIR`.
- kache patch 0009: a version query (`rustc -vV`, `cc --version`) runs the compiler itself and never goes through the fallback wrapper. Through sccache it could sleep for ever (an sccache server that cannot see the compiler panics in its request task and never replies) while cargo held `~/.cargo/.package-cache`, which queued every cargo of the host (51 minutes in the worst case seen). The release-number patch is now 0010 (`2.2.2` = upstream `2.2.0` with 10 patches); the release build checks the new patch's marker.
- `contrib/sccache/sccache-corbet`: on the hot path a version query gets a deadline (`SCCACHE_CORBET_PROBE_TIMEOUT`, default 30 s) and any other call first asks the server once per five minutes whether it answers for the compiler; no answer gives one message on stderr and the compiler runs directly.
- `contrib/sccache/sccache-corbet`: a caller inside a sandbox (`CSANDBOX_ACTIVE=1`, or `SCCACHE_CORBET_SANDBOXED=1`) never starts the shared server. A server started inside csandbox sees only the paths csandbox binds and outlives it (bwrap's double fork leaves it under `systemd --user`), so every caller outside whose compiler it cannot see waited for ever (2026-12-20). With no server on the port the sandboxed caller compiles uncached and says so once per five minutes; a server that answers is used as before.
- `contrib/sccache/sccache-corbet`: the deadline is kept by the shell itself instead of coreutils `timeout` (absent on macOS: every version query would have exited 127), and without `XDG_RUNTIME_DIR` the stamps live in a private `${TMPDIR:-/tmp}/sccache-corbet-<uid>` created 0700 instead of predictable names in `/tmp`; a stamp directory that is a symlink or not the caller's is refused.
- `contrib/sccache/`: the compile-cache wrapper `sccache-corbet` and its offline test, moved here byte for byte from the deployment's tools directory.

## celler 0.1.0

- Celler (server `cellerd` and client `celler`), compiled from one pinned upstream commit, unpatched: static x86_64 Linux programs with `SHA256SUMS`.

## kache 2.2.1

- Patch 0008: clone across filesystems through `copy_file_range` when `FICLONE` gives `EXDEV` (ZFS datasets of one pool share blocks; see `kache/patches/UPSTREAM-0008.md`). The sharing is inferred per pair, not proven per file.
- Release number: upstream major.minor plus our patch counter (`2.2.1` = upstream `2.2.0` with 9 patches); `kache --version` prints `kache 2.2.1 (corbet build, upstream 2.2.0 + 9 patches)`.

## kache 2.2.0

- kache and `kache-engine` compiled from the pinned upstream source with our patches: static x86_64 Linux programs with `SHA256SUMS`.

## ccch 0.1.0

- First binary release: the static x86_64 Linux program `ccch` with `SHA256SUMS` (until then the version was a source tag only).

- The cache edge: `serve`, `play` and `sweep`.
- `contrib/celler`: the cache sync and mirror jobs.
