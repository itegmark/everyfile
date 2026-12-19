#!/bin/sh
# Runs the case-folding test (TRD OPS-16) on a case-insensitive tmpfs mounted in a private
# user and mount namespace: no root needed, and nothing outside the namespace sees it.
#
#   scripts/test-casefold.sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cargo test --manifest-path "$root/Cargo.toml" -p everyfile-fs --test ops --no-run
mnt=$(mktemp -d)
trap 'rmdir "$mnt"' EXIT
unshare --user --map-root-user --mount sh -c "
  mount -t tmpfs -o casefold none '$mnt' &&
  EVERYFILE_TEST_CASEFOLD_DIR='$mnt' cargo test --offline --manifest-path '$root/Cargo.toml' \
    -p everyfile-fs --test ops case_only -- --nocapture"
