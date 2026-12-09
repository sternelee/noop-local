#!/usr/bin/env bash
# The test files share one Rust core, so run them one at a time against a
# throwaway data directory.
set -euo pipefail
cd "$(dirname "$0")"

# `gh` is replaced for tests: the app reads this override before its normal
# PATH search, so the suite never touches GitHub or the owner's login.
#
# The fake also reads three variables, set here because the headless runner
# has no per-test environment (`open()` takes no `env`):
#   GH_FAKE_DIR   <data directory>/gh-fake, where the fake reads `checks.json`
#                 (statusCheckRollup) and `state` from. A test writes them
#                 through the app's own write_file tool, with the data
#                 directory as the workspace, and approves the write.
#   GH_FAKE_LOG   <data directory>/gh-fake.log, where every `pr merge`
#                 invocation is appended, one line per call, e.g.
#                 `pr merge 42 --repo acme/app --squash --match-head-commit abc123`.
#                 A test reads it back with the read_file tool.
#   GH_FAKE_CHECKS / GH_FAKE_STATE   the same two values as environment
#                 variables, for running one scenario by hand; they win.
# Unset and unwritten, `pr view` answers as it always did: OPEN, no checks.
GH_FAKE="$(mktemp)"
trap 'rm -f "$GH_FAKE"' EXIT
cat > "$GH_FAKE" <<'SH'
#!/bin/sh
dir="${GH_FAKE_DIR:-}"
checks="${GH_FAKE_CHECKS-}"
if [ -z "$checks" ] && [ -n "$dir" ] && [ -f "$dir/checks.json" ]; then
  checks="$(cat "$dir/checks.json")"
fi
: "${checks:=[]}"
state="${GH_FAKE_STATE-}"
if [ -z "$state" ] && [ -n "$dir" ] && [ -f "$dir/state" ]; then
  state="$(cat "$dir/state")"
fi
: "${state:=OPEN}"
case "$1 $2" in
  "search prs")
    printf '[{"isDraft":false,"number":42,"repository":{"nameWithOwner":"acme/app"},"title":"Fix the login test","updatedAt":"2026-01-02T03:04:05Z","url":"https://github.com/acme/app/pull/42"}]'
    ;;
  "pr view")
    printf '{"title":"Fix the login test","state":"%s","updatedAt":"2026-01-02T03:04:05Z","headRefOid":"abc123","reviewDecision":"REVIEW_REQUIRED","mergeStateStatus":"CLEAN","mergeable":"MERGEABLE","isDraft":false,"statusCheckRollup":%s}' "$state" "$checks"
    ;;
  "pr create")
    printf 'https://github.com/acme/app/pull/42\n'
    ;;
  "pr merge")
    if [ -n "${GH_FAKE_LOG:-}" ]; then
      printf '%s\n' "pr merge $*" >> "$GH_FAKE_LOG"
    fi
    printf '✓ Squash merge pull request #%s\n' "$3"
    ;;
  *)
    printf 'fake gh: unsupported %s %s\n' "$1" "$2" >&2
    exit 1
    ;;
esac
SH
chmod +x "$GH_FAKE"
NOOP_LOCAL_HOME="$(mktemp -d)"
# A plain assignment is not exported: without `export` the app would not see
# the directory and the suite would run against the owner's real store.
export NOOP_LOCAL_HOME
NOOP_LOCAL_GH_BIN="$GH_FAKE" GH_FAKE_DIR="$NOOP_LOCAL_HOME/gh-fake" GH_FAKE_LOG="$NOOP_LOCAL_HOME/gh-fake.log" nsh test -j 1 "$@"
