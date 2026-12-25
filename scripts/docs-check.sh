#!/bin/sh
set -eu

script_directory=${0%/*}
CDPATH= cd -- "$script_directory/.."

if ! command -v mdbook >/dev/null 2>&1; then
    printf '%s\n' 'Install mdBook with `cargo install mdbook --version 0.4.52 --locked`.' >&2
    exit 127
fi

mdbook build "$@"
case "${1-}" in -h|--help|-V|--version) exit 0 ;; esac
exec python3 -B scripts/docs_check.py "$@"
