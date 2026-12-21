#!/bin/sh
set -eu

script_directory=${0%/*}
CDPATH= cd -- "$script_directory/.."
exec python3 -B scripts/dist_check.py "$@"
