#!/usr/bin/env bash
# Render commit subjects for a release and enforce the changelog prefix rule.
set -euo pipefail

previous_tag="${1:-}"
target="${2:-HEAD}"
if [ -n "$previous_tag" ]; then
    revision_range="${previous_tag}..${target}"
else
    revision_range="${target}"
fi

subjects="$(git log --no-merges --format='%s' "$revision_range")"
if [ -z "$subjects" ]; then
    printf 'No feat/fix/perf changes.\n'
    exit 0
fi

invalid=0
while IFS= read -r subject; do
    case "$subject" in
        "feat: "*|"fix: "*|"perf: "*) ;;
        *)
            printf 'ERROR: release commits must start with feat:, fix:, or perf: %s\n' "$subject" >&2
            invalid=1
            ;;
    esac
done <<< "$subjects"
if [ "$invalid" -ne 0 ]; then
    exit 1
fi

while IFS= read -r subject; do
    printf -- '- %s\n' "$subject"
done <<< "$subjects"
