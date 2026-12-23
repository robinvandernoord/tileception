#!/usr/bin/env bash
# Relock the independent crates on the workspace version. A crate outside the
# root workspace that depends on a workspace crate by path records that
# crate's version in its own Cargo.lock, and a release bumps the version, so
# `cargo build --locked` (as the handoff-web Docker image runs it) fails until
# the lockfile follows. `cargo update -p` changes only that package's entry.
# The result is left in the working tree, to commit with the changelog entry.
set -euo pipefail
cd "$(dirname "$0")/.."

# Each independent crate with the workspace crates it depends on.
relock=(
    "crates/tileception-handoff-web tileception-handoff"
)

for entry in "${relock[@]}"; do
    read -r crate packages <<<"$entry"
    for package in $packages; do
        (cd "$crate" && cargo update --quiet -p "$package")
    done
done
git status --short -- "${relock[@]%% *}"
