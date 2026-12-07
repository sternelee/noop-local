#!/usr/bin/env bash
# The test files share one Rust core, so run them one at a time against a
# throwaway data directory.
set -euo pipefail
cd "$(dirname "$0")"

# `gh` is replaced for tests: the app reads this override before its normal
# PATH search, so the suite never touches GitHub or the owner's login.
GH_FAKE="$(mktemp)"
trap 'rm -f "$GH_FAKE"' EXIT
cat > "$GH_FAKE" <<'SH'
#!/bin/sh
case "$1 $2" in
  "search prs")
    printf '[{"isDraft":false,"number":42,"repository":{"nameWithOwner":"acme/app"},"title":"Fix the login test","updatedAt":"2026-01-02T03:04:05Z","url":"https://github.com/acme/app/pull/42"}]'
    ;;
  "pr view")
    printf '{"title":"Fix the login test","state":"OPEN","updatedAt":"2026-01-02T03:04:05Z","headRefOid":"abc123","reviewDecision":"REVIEW_REQUIRED","mergeStateStatus":"CLEAN"}'
    ;;
  "pr create")
    printf 'https://github.com/acme/app/pull/42\n'
    ;;
  *)
    printf 'fake gh: unsupported %s %s\n' "$1" "$2" >&2
    exit 1
    ;;
esac
SH
chmod +x "$GH_FAKE"
NOOP_LOCAL_HOME="$(mktemp -d)" NOOP_LOCAL_GH_BIN="$GH_FAKE" nsh test -j 1 "$@"
