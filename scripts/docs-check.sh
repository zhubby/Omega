#!/bin/sh
set -eu

script_directory=${0%/*}
CDPATH= cd -- "$script_directory/.."

if ! command -v mdbook >/dev/null 2>&1; then
    printf '%s\n' 'mdbook is required. Install it with: cargo install mdbook --locked' >&2
    exit 127
fi

exec mdbook build "$@"
