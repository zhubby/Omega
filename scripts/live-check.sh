#!/bin/sh
set -eu
script_directory=${0%/*}
exec python3 -B "$script_directory/live_check.py" "$@"
