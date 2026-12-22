#!/bin/sh
set -eu

script_directory=${0%/*}
CDPATH= cd -- "$script_directory/.."

for tool in cargo python3; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'Required tool not found: %s\n' "$tool" >&2
        exit 127
    fi
done

# Use the same exclusions as the RC, distribution and live drivers. Only
# shell variable names cross this boundary, never their values.
overrides=$(python3 -B -c '
import os
import sys
sys.path.insert(0, "scripts")
from rc_support import cargo_overrides
for name in cargo_overrides(os.environ):
    if name.isascii() and name.isidentifier():
        print(name)
')
for name in $overrides; do
    unset "$name"
done
export CARGO_NET_OFFLINE=true

printf '\n[1/3] Formatting\n'
cargo fmt --all -- --check
printf '\n[2/3] Clippy (offline, locked)\n'
cargo clippy --offline --locked --workspace --all-targets -- -D warnings
printf '\n[3/3] Workspace tests and doctests (offline, locked)\n'
cargo test --offline --locked --workspace
printf '\nRelease checks passed. Live model tests remain opt-in.\n'
