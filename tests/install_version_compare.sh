#!/usr/bin/env bash
# shellcheck disable=SC2034
# Exercise the pure version helpers from install.sh without running the installer.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
for function_name in installed_version validate_semver_version version_is_newer validate_web_port validate_admin_web_url loopback_web_port; do
    definition="$(sed -n "/^function ${function_name}()/,/^}/p" "${ROOT}/install.sh")"
    if [ -z "$definition" ]; then
        echo "ERROR: function ${function_name} not found in install.sh" >&2
        exit 1
    fi
    eval "$definition"
done

checks=0
failures=0

function pass() {
    checks=$((checks + 1))
}

function fail() {
    checks=$((checks + 1))
    failures=$((failures + 1))
    echo "FAIL: $*" >&2
}

function assert_newer() {
    if version_is_newer "$1" "$2"; then
        pass
    else
        fail "expected ${2} to be newer than ${1}"
    fi
}

function assert_not_newer() {
    if version_is_newer "$1" "$2"; then
        fail "expected ${2} not to be newer than ${1}"
    else
        pass
    fi
}

function assert_valid_version() {
    if validate_semver_version "$1"; then
        pass
    else
        fail "expected ${1} to be a valid comparison version"
    fi
}

function assert_invalid_version() {
    if validate_semver_version "$1"; then
        fail "expected ${1} to be rejected as a comparison version"
    else
        pass
    fi
}

function assert_valid_web_port() {
    if validate_web_port "$1"; then
        pass
    else
        fail "expected ${1} to be a valid web port"
    fi
}

function assert_invalid_web_port() {
    if validate_web_port "$1"; then
        fail "expected ${1} to be rejected as a web port"
    else
        pass
    fi
}

function assert_valid_admin_web_url() {
    if validate_admin_web_url "$1"; then
        pass
    else
        fail "expected ${1} to be a valid Admin Web URL"
    fi
}

function assert_invalid_admin_web_url() {
    if validate_admin_web_url "$1"; then
        fail "expected ${1} to be rejected as an Admin Web URL"
    else
        pass
    fi
}

assert_newer "0.1.0" "v0.1.1"
assert_newer "0.1.1" "v0.2.0"
assert_newer "0.1.1" "v1.0.0"
assert_newer "0.1.9" "v0.2.0"
assert_newer "0.1.2-rc.1" "v0.1.2"
assert_newer "0.1.2-beta.1" "v0.1.2-rc.1"
assert_newer "0.1.2-rc.2" "v0.1.2-rc.10"
assert_newer "0.1.2-1" "v0.1.2-alpha"
assert_newer "0.1.2-alpha.1" "v0.1.2-alpha.2"
assert_newer "0.1.2-alpha" "v0.1.2-alpha.1"

assert_not_newer "0.1.1" "v0.1.1"
assert_not_newer "0.2.0" "v0.1.9"
assert_not_newer "0.1.2" "v0.1.2-rc.1"
assert_not_newer "0.1.2-rc.2" "v0.1.2-rc.1"
assert_not_newer "0.1.2-alpha" "v0.1.2-1"
assert_not_newer "0.1.2-alpha.2" "v0.1.2-alpha.1"

assert_valid_version "0.1.1"
assert_valid_version "v0.1.2-rc.1"
assert_invalid_version "0.1"
assert_invalid_version "0.1.2.3"
assert_invalid_version "0.1.2-"
assert_invalid_version "version-zero"

assert_valid_web_port "1024"
assert_valid_web_port "8080"
assert_valid_web_port "18080"
assert_valid_web_port "65535"
assert_invalid_web_port "80"
assert_invalid_web_port "1023"
assert_invalid_web_port "65536"
assert_invalid_web_port "0"
assert_invalid_web_port "08080"
assert_invalid_web_port "port"
assert_invalid_web_port ""

if [ "$(loopback_web_port "127.0.0.1:18080")" = "18080" ]; then
    pass
else
    fail "loopback_web_port did not parse 127.0.0.1:18080"
fi
if [ "$(loopback_web_port "localhost:9000")" = "9000" ]; then
    pass
else
    fail "loopback_web_port did not parse localhost:9000"
fi
if loopback_web_port "0.0.0.0:8080" >/dev/null 2>&1; then
    fail "loopback_web_port accepted a non-loopback bind address"
else
    pass
fi

assert_valid_admin_web_url "https://admin.example.com"
assert_valid_admin_web_url "https://admin.example.com/"
assert_valid_admin_web_url "http://127.0.0.1:8081"
assert_valid_admin_web_url "http://localhost:8081"
assert_valid_admin_web_url "http://[::1]:8081"
assert_invalid_admin_web_url "http://admin.example.com"
assert_invalid_admin_web_url "https://admin.example.com/base"
assert_invalid_admin_web_url "https://user:pass@admin.example.com"
assert_invalid_admin_web_url "https://admin.example.com?x=1"
assert_invalid_admin_web_url "javascript:alert(1)"

tmp_dir="$(mktemp -d)"
trap 'rm -rf -- "$tmp_dir"' EXIT
cat > "${tmp_dir}/tgmo" <<'EOF'
#!/usr/bin/env bash
printf 'tgmo 0.1.1\n'
EOF
chmod 0755 "${tmp_dir}/tgmo"
INSTALL_BIN="${tmp_dir}/tgmo"
if [ "$(installed_version)" = "0.1.1" ]; then
    pass
else
    fail "installed_version did not parse 'tgmo 0.1.1'"
fi

help_output="$("${ROOT}/install.sh" --help)"
if grep -q -- '--upgrade' <<< "$help_output"; then
    pass
else
    fail "install.sh --help does not document --upgrade"
fi
if grep -q -- '--web-port' <<< "$help_output"; then
    pass
else
    fail "install.sh --help does not document --web-port"
fi
for flag in --with-admin-web --admin-web-port --admin-web-url; do
    if grep -q -- "$flag" <<< "$help_output"; then
        pass
    else
        fail "install.sh --help does not document ${flag}"
    fi
done

if [ "$failures" -ne 0 ]; then
    echo "${failures} of ${checks} checks failed" >&2
    exit 1
fi
echo "install version checks passed (${checks} checks)"
