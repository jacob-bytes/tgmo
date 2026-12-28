#!/usr/bin/env bash
# Verify release-note generation and the feat:/fix:/perf: prefix rule.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
sandbox="$(mktemp -d)"
trap 'rm -rf -- "$sandbox"' EXIT

git -C "$sandbox" init -q
git -C "$sandbox" config user.email synthetic@example.invalid
git -C "$sandbox" config user.name "Synthetic Test"
git -C "$sandbox" config commit.gpgsign false
git -C "$sandbox" commit --allow-empty -q -m "feat: initial"
git -C "$sandbox" tag v0.1.0
git -C "$sandbox" commit --allow-empty -q -m "fix: correct delivery state"
git -C "$sandbox" commit --allow-empty -q -m "perf: reduce queue queries"

output="$(cd "$sandbox" && bash "${ROOT}/scripts/release-changes.sh" v0.1.0 HEAD)"
if ! grep -qx -- '- fix: correct delivery state' <<< "$output"; then
    echo "FAIL: fix entry was not rendered" >&2
    exit 1
fi
if ! grep -qx -- '- perf: reduce queue queries' <<< "$output"; then
    echo "FAIL: perf entry was not rendered" >&2
    exit 1
fi

git -C "$sandbox" commit --allow-empty -q -m "docs: not allowed in release notes"
if (cd "$sandbox" && bash "${ROOT}/scripts/release-changes.sh" v0.1.0 HEAD >/dev/null 2>&1); then
    echo "FAIL: non-conforming commit prefix was accepted" >&2
    exit 1
fi
echo "release change prefix checks passed"
