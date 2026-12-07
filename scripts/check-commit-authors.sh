#!/usr/bin/env bash
# check-commit-authors.sh — D12 forward-only commit identity gate.
#
# Preserves public repository history prior to the unfrozen-main baseline
# (76d8cc073634806090e112315e42b528dd2658a9) untouched while blocking any new
# commit authored or committed with a personal email address.
#
# Allowed forward identities:
#   - *@kaydence.local            (e.g. Kaydence Mission Control <mission@kaydence.local>)
#   - *@users.noreply.github.com  (GitHub privacy-masked web/merge identity)
#   - noreply@github.com          (GitHub web-flow committer)
#   - actions@github.com          (GitHub Actions bot)
#
# Portable to bash 3.2 (macOS default). Never embeds personal email literals.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BASELINE_SHA="${KAYDENCE_AUTHOR_GATE_BASE:-76d8cc073634806090e112315e42b528dd2658a9}"

echo "== Kaydence commit author gate (D12) =="
echo "baseline: $BASELINE_SHA"

is_allowed_email() {
  _email="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  case "$_email" in
    *@kaydence.local) return 0 ;;
    *@users.noreply.github.com) return 0 ;;
    noreply@github.com) return 0 ;;
    actions@github.com) return 0 ;;
    *) return 1 ;;
  esac
}

if git -C "$ROOT" cat-file -e "${BASELINE_SHA}^{commit}" 2>/dev/null; then
  if git -C "$ROOT" merge-base --is-ancestor "$BASELINE_SHA" HEAD 2>/dev/null; then
    RANGE="${BASELINE_SHA}..HEAD"
  else
    MB="$(git -C "$ROOT" merge-base "$BASELINE_SHA" HEAD 2>/dev/null || true)"
    if [ -n "$MB" ]; then
      RANGE="${MB}..HEAD"
    else
      RANGE="HEAD -n 1"
    fi
  fi
else
  # Shallow CI checkout where baseline commit was not fetched: inspect HEAD.
  RANGE="-n 1 HEAD"
fi

# shellcheck disable=SC2086
commits="$(git -C "$ROOT" log $RANGE --format='%H|%ae|%ce' || true)"

if [ -z "$commits" ]; then
  echo "RESULT: PASS (0 commits after baseline $BASELINE_SHA)"
  exit 0
fi

violations=0
checked=0
while IFS='|' read -r sha author_email committer_email; do
  [ -z "$sha" ] && continue
  checked=$((checked + 1))
  short_sha="${sha:0:12}"
  if ! is_allowed_email "$author_email"; then
    domain="${author_email#*@}"
    echo "  FAIL: commit $short_sha uses disallowed author email domain (@${domain})" >&2
    violations=$((violations + 1))
  fi
  if ! is_allowed_email "$committer_email"; then
    domain="${committer_email#*@}"
    echo "  FAIL: commit $short_sha uses disallowed committer email domain (@${domain})" >&2
    violations=$((violations + 1))
  fi
done <<EOF
$commits
EOF

if [ "$violations" -gt 0 ]; then
  echo "RESULT: FAIL ($violations disallowed author/committer identity field(s) across $checked commit(s))" >&2
  echo "Configure: git config user.name 'Kaydence Mission Control' && git config user.email 'mission@kaydence.local'" >&2
  exit 1
fi

echo "RESULT: PASS ($checked commit(s) after baseline use approved role/noreply identities)"
exit 0
