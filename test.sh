#!/usr/bin/env bash
# The test files share one Rust core, so run them one at a time against a
# throwaway data directory.
set -euo pipefail
cd "$(dirname "$0")"
NOOP_LOCAL_HOME="$(mktemp -d)" nsh test -j 1 "$@"
