#!/usr/bin/env bash
# room.sh DIR COMMAND...: runs COMMAND, in the directory it is called from, with an ordinary /usr/bin and /bin (links to every tool on
# PATH) and an empty /tmp in memory (TMPDIR too) in which only DIR is there. All of it lives in a mount namespace that ends with the
# command, which runs as the same user and without any right the namespace needed to be set up. No service or root is involved.
# In such a namespace the user root is unknown, so root's /tmp would look like a stranger's: that is why the command gets its own.
set -euo pipefail
work=$1
shift
if [ "${ROOM:-}" != ready ]; then
  mkdir "$work/bin" "$work/room"
  # `ln` refuses a second program of the same name, so the first one on the path wins, as it does for a shell.
  while IFS= read -r -d : dir; do ln -s -t "$work/bin" "$dir"/* 2>/dev/null || true; done <<<"$PATH:"
  ROOM=ready exec unshare --map-current-user --keep-caps --mount "$BASH" "$0" "$work" "$@"
fi
unset ROOM
here=$PWD
mount --bind "$work/bin" /usr/bin
mount --bind "$work/bin" /bin
case "$work" in
  /tmp/*)
    mount -t tmpfs -o mode=1777 room "$work/room"
    mkdir -p "$work/room/${work#/tmp/}"
    mount --bind "$work" "$work/room/${work#/tmp/}"
    mount --move "$work/room" /tmp
    export TMPDIR=/tmp
    cd "$here"
    ;;
esac
exec setpriv --inh-caps=-all --ambient-caps=-all "$@"
