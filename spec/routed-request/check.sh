#!/bin/sh
# Run from any directory. Each expectations.tsv row is:
# config<TAB>expected_exit<TAB>required_output
set -eu
cd "$(dirname "$0")"
state_root=$(mktemp -d)
trap 'rm -rf "$state_root"' EXIT HUP INT TERM
export TLC_STATE_ROOT="$state_root"
python3 check.py "$@"
