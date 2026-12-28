#!/usr/bin/env bash
# TGMO installer for Linux hosts managed by systemd.
set -euo pipefail

REPO="${TGMO_REPO:-jacob-bytes/tgmo}"
INSTALL_BIN="/usr/local/bin/tgmo"
CONF_DIR="/etc/tgmo"
ENV_FILE="${CONF_DIR}/tgmo.env"
UNIT_DIR="/etc/systemd/system"
SERVICE_USER="tgmo"
SERVICE_GROUP="tgmo"
BACKUP_PARENT="/var/backups/tgmo"

WITH_WEB=0
WITH_ADMIN_WEB=0
WITH_PRUNE=0
UPGRADE=0
VERSION=""
WEB_PORT=""
ADMIN_WEB_PORT=""
ADMIN_WEB_URL=""
EXISTING_ADMIN_WEB_URL=""
WORK_DIR=""
STAGED_ENV=""
PKG_DIR=""
PKG_VERSION=""
CURRENT_VERSION=""
WEB_BIND=""
PREVIOUS_WEB_BIND="127.0.0.1:8080"
ADMIN_WEB_BIND=""
PREVIOUS_ADMIN_WEB_BIND="127.0.0.1:8081"
NEW_BIN=""
BACKUP_PATH=""
bot_enabled=0
bot_active=0
worker_enabled=0
worker_active=0

function usage() {
    cat <<'EOF'
TGMO one-click installer for Linux + systemd

Usage:
  install.sh [options]
  sudo bash install.sh [options]

Options:
  --version <tag>  Install or upgrade to a specific GitHub release tag;
                   default is the latest stable release.
  --upgrade        Upgrade an existing installation. The target defaults to
                   the latest stable release and can be selected with
                   --version <tag>; it must be strictly newer than the
                   installed version. Downgrades and same-version reinstalls
                   are rejected.
  --web-port <port> Set the Mini App port on TGMO_WEB_BIND (default 8080;
                   allowed 1024-65535). The bind address remains 127.0.0.1.
                   On a fresh interactive install with --with-web, the port
                   is prompted for when this option is omitted.
  --with-web       Enable and start tgmo-web.service. The Mini App HTML, JS,
                   and CSS are embedded in the tgmo binary; --with-web only
                   enables the service. HTTPS reverse proxy and BotFather
                   configuration are still required.
  --admin-web-port <port> Set the Admin Web port on TGMO_ADMIN_WEB_BIND
                   (default 8081; allowed 1024-65535). The bind address
                   remains 127.0.0.1.
  --admin-web-url <url> Set the browser-facing TGMO_ADMIN_WEB_URL. Use an
                   https:// URL for a public host, or a loopback URL for
                   local-only use. The value must not include a path, query,
                   or fragment.
  --with-admin-web Enable and start tgmo-admin-web.service. An Admin Web URL
                   is required; if omitted on a fresh interactive install it
                   is prompted for. The Bot's /admin web command uses the same
                   TGMO_ADMIN_WEB_URL to issue one-time login links.
  --with-prune     Enable and start the daily retention prune timer.
  -h, --help       Show this help.

The installer downloads the selected release unless it is run from an
extracted release package. It verifies SHA256SUMS, creates the tgmo service
user, installs the binary and systemd units, asks for required settings when
/etc/tgmo/tgmo.env does not exist, runs the migration service, and starts the
Bot and Worker. PostgreSQL is not installed by this script.

The Mini App is served by `tgmo web` from the installed binary; no separate
web assets or Node build are installed. tgmo-web.service listens on
TGMO_WEB_BIND (default 127.0.0.1:8080) and is not exposed to the internet by
this script. TGMO_ADMIN_IDS may be left empty, but /admin commands require at
least one configured administrator.

The optional desktop Admin Web is served by `tgmo admin-web` and listens on
TGMO_ADMIN_WEB_BIND (default 127.0.0.1:8081), separate from the Mini App.
Set TGMO_ADMIN_WEB_URL to the exact browser-facing base URL; it is also needed
for the Bot's /admin web command. Use HTTPS behind a reverse proxy before
exposing it outside the host.

With --upgrade, the installer first verifies pg_dump/pg_restore, backs up the
database, current binary, systemd units, and env file under
/var/backups/tgmo, and restores them if the database migration fails.
EOF
}

function log() {
    printf '==> %s\n' "$*"
}

function warn() {
    printf 'WARNING: %s\n' "$*" >&2
}

function die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

function validate_web_port() {
    local port="$1"
    [[ "$port" =~ ^[1-9][0-9]*$ ]] || return 1
    [ "${#port}" -le 5 ] || return 1
    [ "$port" -ge 1024 ] && [ "$port" -le 65535 ]
}

function validate_admin_web_url() {
    local url="$1"
    [[ "$url" =~ ^https://[A-Za-z0-9.-]+(:[0-9]+)?/?$ ]] && return 0
    [[ "$url" =~ ^http://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]+)?/?$ ]] && return 0
    return 1
}

function prompt_admin_web_url() {
    local input
    while :; do
        printf 'Admin Web public base URL (for example https://admin.example.com): ' >&2
        IFS= read -r input < /dev/tty || die "failed to read Admin Web URL"
        input="${input%/}"
        if validate_admin_web_url "$input"; then
            ADMIN_WEB_URL="$input"
            return 0
        fi
        warn "enter https://<host> (or http://127.0.0.1:<port> for local-only use) without a path"
    done
}

function loopback_web_port() {
    local bind="$1"
    case "$bind" in
        127.0.0.1:*) printf '%s\n' "${bind#127.0.0.1:}" ;;
        localhost:*) printf '%s\n' "${bind#localhost:}" ;;
        *) return 1 ;;
    esac
}

function port_is_listening() {
    local port="$1"
    (exec 3<>"/dev/tcp/127.0.0.1/${port}") >/dev/null 2>&1
}

function cleanup() {
    if [ -n "${WORK_DIR:-}" ] && [ -d "$WORK_DIR" ]; then
        rm -rf -- "$WORK_DIR"
    fi
    if [ -n "${STAGED_ENV:-}" ] && [ -f "$STAGED_ENV" ]; then
        rm -f -- "$STAGED_ENV"
    fi
    if [ -n "${NEW_BIN:-}" ] && [ -f "$NEW_BIN" ]; then
        rm -f -- "$NEW_BIN"
    fi
}
trap cleanup EXIT

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || die "--version requires a release tag"
            VERSION="$2"
            shift 2
            ;;
        --web-port)
            [ "$#" -ge 2 ] || die "--web-port requires a port number"
            WEB_PORT="$2"
            shift 2
            ;;
        --admin-web-port)
            [ "$#" -ge 2 ] || die "--admin-web-port requires a port number"
            ADMIN_WEB_PORT="$2"
            shift 2
            ;;
        --admin-web-url)
            [ "$#" -ge 2 ] || die "--admin-web-url requires a URL"
            ADMIN_WEB_URL="${2%/}"
            shift 2
            ;;
        --upgrade)
            UPGRADE=1
            shift
            ;;
        --with-web)
            WITH_WEB=1
            shift
            ;;
        --with-admin-web)
            WITH_ADMIN_WEB=1
            shift
            ;;
        --with-prune)
            WITH_PRUNE=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "unknown option: $1"
            ;;
    esac
done

if [ -n "$WEB_PORT" ]; then
    validate_web_port "$WEB_PORT" \
        || die "--web-port must be an integer between 1024 and 65535"
fi
if [ -n "$ADMIN_WEB_PORT" ]; then
    validate_web_port "$ADMIN_WEB_PORT" \
        || die "--admin-web-port must be an integer between 1024 and 65535"
fi
if [ -n "$ADMIN_WEB_URL" ]; then
    validate_admin_web_url "$ADMIN_WEB_URL" \
        || die "--admin-web-url must be an https:// host URL (or a loopback http:// URL) without a path, query, or fragment"
fi

if [ "$(id -u)" -ne 0 ]; then
    die "run as root (for example with sudo)"
fi
[ "$(uname -s)" = "Linux" ] || die "this installer supports Linux only"
[ -d /run/systemd/system ] || die "systemd is not running on this host"
for cmd in systemctl install tar awk getent groupadd useradd mktemp id; do
    command -v "$cmd" >/dev/null 2>&1 || die "required command not found: $cmd"
done
if [ "$UPGRADE" = "1" ]; then
    for cmd in pg_dump pg_restore; do
        command -v "$cmd" >/dev/null 2>&1 \
            || die "--upgrade requires ${cmd} (install the PostgreSQL client tools first)"
    done
fi

case "$(uname -m)" in
    x86_64|amd64)
        ARCH="x86_64"
        ;;
    aarch64|arm64)
        ARCH="aarch64"
        ;;
    *)
        die "unsupported architecture: $(uname -m) (supported: x86_64, aarch64)"
        ;;
esac

if [ -n "$VERSION" ] && [ "$VERSION" != "latest" ]; then
    case "$VERSION" in
        v*) ;;
        *) VERSION="v$VERSION" ;;
    esac
    [[ "$VERSION" =~ ^v[0-9A-Za-z._-]+$ ]] || die "invalid release tag: $VERSION"
fi

function fetch() {
    local url="$1" output="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --retry-delay 2 "$url" -o "$output" \
            || die "download failed: $url"
    elif command -v wget >/dev/null 2>&1; then
        wget -q --tries=3 --timeout=30 -O "$output" "$url" \
            || die "download failed: $url"
    else
        die "curl or wget is required for a network install"
    fi
}

function read_env_value() {
    local key="$1" file="$2" line value
    line="$(grep -m1 -E "^[[:space:]]*${key}=" "$file" 2>/dev/null || true)"
    if [ -z "$line" ]; then
        printf ''
        return 0
    fi
    value="${line#*=}"
    if [ "${#value}" -ge 2 ]; then
        case "$value" in
            \"*\")
                value="${value#\"}"
                value="${value%\"}"
                ;;
            \'*\')
                value="${value#\'}"
                value="${value%\'}"
                ;;
        esac
    fi
    printf '%s' "$value"
}

function set_env_value() {
    local key="$1" value="$2" file="$3" tmp
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    tmp="$(mktemp "${file%/*}/.tgmo.env.XXXXXX")"
    chmod 0600 "$tmp"
    KEY="$key" VALUE="\"$value\"" awk '
        BEGIN { key = ENVIRON["KEY"]; val = ENVIRON["VALUE"] }
        {
            p = index($0, "=")
            if (p > 0 && substr($0, 1, p - 1) == key) {
                if (!done) {
                    print key "=" val
                    done = 1
                }
                next
            }
            print
        }
        END {
            if (!done) {
                print key "=" val
            }
        }
    ' "$file" > "$tmp"
    mv -- "$tmp" "$file"
}

function validate_env_file() {
    local token admin_ids database_url
    token="$(read_env_value TELEGRAM_BOT_TOKEN "$ENV_FILE")"
    admin_ids="$(read_env_value TGMO_ADMIN_IDS "$ENV_FILE" | tr -d '[:space:]')"
    database_url="$(read_env_value DATABASE_URL "$ENV_FILE")"

    case "$token" in
        ""|*replace-with*)
            die "TELEGRAM_BOT_TOKEN is not configured in ${ENV_FILE}"
            ;;
    esac
    [[ "$token" =~ ^[0-9]+:[A-Za-z0-9_-]+$ ]] \
        || die "TELEGRAM_BOT_TOKEN in ${ENV_FILE} does not look like a Bot API token"

    if [ -z "$admin_ids" ]; then
        warn "TGMO_ADMIN_IDS is empty; /admin commands and administrator alerts will be unavailable"
    else
        [[ "$admin_ids" =~ ^[1-9][0-9]*(,[1-9][0-9]*)*$ ]] \
            || die "TGMO_ADMIN_IDS in ${ENV_FILE} must be empty or a comma-separated list of positive numeric Telegram user IDs"
        case ",${admin_ids}," in
            *",123456789,"*)
                warn "TGMO_ADMIN_IDS contains 123456789; make sure this is a real administrator ID"
                ;;
        esac
    fi

    case "$database_url" in
        postgres://*|postgresql://*) ;;
        *)
            die "DATABASE_URL in ${ENV_FILE} must start with postgres:// or postgresql://"
            ;;
    esac
    case "$database_url" in
        *change-me-please*|*replace-with*)
            die "DATABASE_URL in ${ENV_FILE} still contains a placeholder"
            ;;
    esac
    if [[ "$database_url" =~ [[:space:]] ]]; then
        die "DATABASE_URL in ${ENV_FILE} must not contain whitespace"
    fi
}

function installed_version() {
    [ -x "$INSTALL_BIN" ] || return 1
    local output
    output="$("$INSTALL_BIN" --version 2>/dev/null)" || return 1
    output="${output##* }"
    [ -n "$output" ] || return 1
    printf '%s\n' "$output"
}

function validate_semver_version() {
    local version="$1"
    version="${version#v}"
    local core="${version%%-*}"
    [[ "$core" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
    if [ "$core" = "$version" ]; then
        return 0
    fi
    local pre="${version#*-}"
    [ -n "$pre" ] || return 1
    local IFS=.
    local -a identifiers
    read -r -a identifiers <<< "$pre"
    local identifier
    for identifier in "${identifiers[@]}"; do
        [[ "$identifier" =~ ^[0-9A-Za-z-]+$ ]] || return 1
    done
    return 0
}

function version_is_newer() {
    local LC_ALL=C
    local current="$1" target="$2"
    current="${current#v}"
    target="${target#v}"
    local current_core="${current%%-*}"
    local target_core="${target%%-*}"
    local current_pre="" target_pre=""
    if [ "$current_core" != "$current" ]; then
        current_pre="${current#*-}"
    fi
    if [ "$target_core" != "$target" ]; then
        target_pre="${target#*-}"
    fi

    local IFS=.
    local -a current_parts target_parts
    read -r -a current_parts <<< "$current_core"
    read -r -a target_parts <<< "$target_core"
    local i current_number target_number
    for i in 0 1 2; do
        current_number=$((10#${current_parts[$i]:-0}))
        target_number=$((10#${target_parts[$i]:-0}))
        if [ "$target_number" -gt "$current_number" ]; then
            return 0
        fi
        if [ "$target_number" -lt "$current_number" ]; then
            return 1
        fi
    done

    if [ -z "$current_pre" ] && [ -z "$target_pre" ]; then
        return 1
    fi
    if [ -z "$current_pre" ]; then
        return 1
    fi
    if [ -z "$target_pre" ]; then
        return 0
    fi

    local -a current_ids target_ids
    IFS=. read -r -a current_ids <<< "$current_pre"
    IFS=. read -r -a target_ids <<< "$target_pre"
    local count="${#current_ids[@]}"
    if [ "${#target_ids[@]}" -gt "$count" ]; then
        count="${#target_ids[@]}"
    fi
    local current_id target_id current_num target_num
    for ((i = 0; i < count; i++)); do
        current_id="${current_ids[$i]:-}"
        target_id="${target_ids[$i]:-}"
        if [ -z "$current_id" ]; then
            return 0
        fi
        if [ -z "$target_id" ]; then
            return 1
        fi
        if [[ "$current_id" =~ ^[0-9]+$ && "$target_id" =~ ^[0-9]+$ ]]; then
            current_num=$((10#$current_id))
            target_num=$((10#$target_id))
            if [ "$target_num" -gt "$current_num" ]; then
                return 0
            fi
            if [ "$target_num" -lt "$current_num" ]; then
                return 1
            fi
        elif [[ "$current_id" =~ ^[0-9]+$ ]]; then
            # Numeric identifiers have lower precedence than non-numeric ones.
            return 0
        elif [[ "$target_id" =~ ^[0-9]+$ ]]; then
            return 1
        else
            if [[ "$target_id" > "$current_id" ]]; then
                return 0
            fi
            if [[ "$target_id" < "$current_id" ]]; then
                return 1
            fi
        fi
    done
    return 1
}

function backup_upgrade_state() {
    local database_url="$1" timestamp unit name units=0
    install -d -m 0700 "$BACKUP_PARENT"
    timestamp="$(date -u '+%Y%m%dT%H%M%SZ')"
    BACKUP_PATH="$(mktemp -d "${BACKUP_PARENT}/upgrade-${timestamp}-XXXXXX")"
    chmod 0700 "$BACKUP_PATH"
    install -m 0755 "$INSTALL_BIN" "${BACKUP_PATH}/tgmo"
    install -m 0600 "$ENV_FILE" "${BACKUP_PATH}/tgmo.env"
    printf '%s\n' "$CURRENT_VERSION" > "${BACKUP_PATH}/VERSION"
    install -d -m 0700 "${BACKUP_PATH}/systemd"
    for unit in "$UNIT_DIR"/tgmo-*.service "$UNIT_DIR"/tgmo-*.timer; do
        [ -f "$unit" ] || continue
        name="${unit##*/}"
        install -m 0644 "$unit" "${BACKUP_PATH}/systemd/${name}"
        units=$((units + 1))
    done
    [ "$units" -gt 0 ] || die "no existing TGMO systemd units found to back up"
    pg_dump --no-password --format=custom --dbname="$database_url" \
        --file="${BACKUP_PATH}/database.dump" \
        || die "database backup failed; no system files were changed"
    log "Upgrade backup created in ${BACKUP_PATH}"
}

function restore_service_state() {
    local unit="$1" was_enabled="$2" was_active="$3"
    if [ "$was_enabled" = "1" ]; then
        systemctl enable "$unit" >/dev/null 2>&1 || true
    else
        systemctl disable "$unit" >/dev/null 2>&1 || true
    fi
    if [ "$was_active" = "1" ]; then
        systemctl start "$unit" >/dev/null 2>&1 || true
    else
        systemctl stop "$unit" >/dev/null 2>&1 || true
    fi
}

function restore_upgrade_state() {
    local database_url="$1" failed=0 unit name
    log "Restoring the pre-upgrade backup from ${BACKUP_PATH}"
    systemctl stop tgmo-bot.service tgmo-worker.service tgmo-web.service tgmo-admin-web.service \
        tgmo-prune.timer tgmo-prune.service 2>/dev/null || true

    if [ -f "${BACKUP_PATH}/tgmo" ]; then
        install -m 0755 "${BACKUP_PATH}/tgmo" "$INSTALL_BIN" \
            || { warn "could not restore the previous binary"; failed=1; }
    else
        warn "backup is missing the previous binary"
        failed=1
    fi
    if [ -f "${BACKUP_PATH}/tgmo.env" ]; then
        install -m 0600 "${BACKUP_PATH}/tgmo.env" "$ENV_FILE" \
            || { warn "could not restore the previous env file"; failed=1; }
    else
        warn "backup is missing the previous env file"
        failed=1
    fi
    if [ -d "${BACKUP_PATH}/systemd" ]; then
        for unit in "${BACKUP_PATH}"/systemd/tgmo-*.service \
            "${BACKUP_PATH}"/systemd/tgmo-*.timer; do
            [ -f "$unit" ] || continue
            name="${unit##*/}"
            install -m 0644 "$unit" "${UNIT_DIR}/${name}" \
                || { warn "could not restore ${name}"; failed=1; }
        done
    else
        warn "backup is missing the previous systemd units"
        failed=1
    fi
    systemctl daemon-reload || failed=1

    if ! pg_restore --no-password --single-transaction --clean --if-exists \
        --no-owner --no-privileges --exit-on-error --dbname="$database_url" \
        "${BACKUP_PATH}/database.dump"; then
        warn "database restore failed; backup remains at ${BACKUP_PATH}"
        failed=1
    fi
    if [ "$failed" = "0" ]; then
        systemctl reset-failed tgmo-migrate.service 2>/dev/null || true
        systemctl enable tgmo-migrate.service >/dev/null 2>&1 || true
        if ! systemctl restart tgmo-migrate.service; then
            warn "old migration service could not restart after rollback"
            failed=1
        fi
    fi
    if [ "$failed" = "0" ]; then
        restore_service_state tgmo-bot.service "$bot_enabled" "$bot_active"
        restore_service_state tgmo-worker.service "$worker_enabled" "$worker_active"
        restore_service_state tgmo-web.service "$web_enabled" "$web_active"
        restore_service_state tgmo-admin-web.service "$admin_web_enabled" "$admin_web_active"
        restore_service_state tgmo-prune.timer "$prune_enabled" "$prune_active"
    fi
    return "$failed"
}

CURRENT_VERSION=""
if [ "$UPGRADE" = "1" ]; then
    [ -x "$INSTALL_BIN" ] \
        || die "--upgrade requires an existing installation at ${INSTALL_BIN}; omit --upgrade for a fresh install"
    CURRENT_VERSION="$(installed_version)" \
        || die "cannot determine the installed TGMO version from ${INSTALL_BIN} --version"
    validate_semver_version "$CURRENT_VERSION" \
        || die "cannot compare installed TGMO version '${CURRENT_VERSION}' (expected X.Y.Z or X.Y.Z-prerelease)"
fi

log "Checking the TGMO release package"

SCRIPT_DIR=""
if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
    SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd)"
fi

if [ -n "$SCRIPT_DIR" ] && [ -x "$SCRIPT_DIR/tgmo" ] && [ -d "$SCRIPT_DIR/systemd" ]; then
    PKG_DIR="$SCRIPT_DIR"
    log "Using local release package ${PKG_DIR}"
else
    if [ -z "$VERSION" ] || [ "$VERSION" = "latest" ]; then
        RELEASE_BASE="https://github.com/${REPO}/releases/latest/download"
        REQUESTED="latest"
    else
        RELEASE_BASE="https://github.com/${REPO}/releases/download/${VERSION}"
        REQUESTED="$VERSION"
    fi
    ASSET="tgmo-linux-${ARCH}.tar.gz"
    WORK_DIR="$(mktemp -d)"
    log "Downloading TGMO ${REQUESTED} for ${ARCH}"
    fetch "${RELEASE_BASE}/${ASSET}" "${WORK_DIR}/${ASSET}"
    fetch "${RELEASE_BASE}/SHA256SUMS" "${WORK_DIR}/SHA256SUMS"

    expected="$(awk -v name="$ASSET" '$2 == name { print $1; exit }' "${WORK_DIR}/SHA256SUMS")"
    [ -n "$expected" ] || die "SHA256SUMS does not list ${ASSET}"
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "${WORK_DIR}/${ASSET}" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "${WORK_DIR}/${ASSET}" | awk '{print $1}')"
    else
        die "sha256sum or shasum is required for a network install"
    fi
    [ "$actual" = "$expected" ] || die "checksum verification failed for ${ASSET}"
    log "Checksum verified for ${ASSET}"

    tar -xzf "${WORK_DIR}/${ASSET}" -C "$WORK_DIR" --no-same-owner
    PKG_DIR="${WORK_DIR}/tgmo-linux-${ARCH}"
fi

[ -x "${PKG_DIR}/tgmo" ] || die "release package is missing the tgmo binary"
[ -d "${PKG_DIR}/systemd" ] || die "release package is missing systemd units"
[ -f "${PKG_DIR}/.env.example" ] || die "release package is missing .env.example"

if [ -f "${PKG_DIR}/VERSION" ]; then
    PKG_VERSION="$(tr -d '[:space:]' < "${PKG_DIR}/VERSION")"
fi
if [ -n "$VERSION" ] && [ "$VERSION" != "latest" ] && [ -n "$PKG_VERSION" ] && [ "$VERSION" != "$PKG_VERSION" ]; then
    die "release package is ${PKG_VERSION}, but --version requested ${VERSION}"
fi

if [ "$UPGRADE" = "1" ]; then
    [ -n "$PKG_VERSION" ] || die "the release package has no VERSION file; cannot verify the upgrade target"
    validate_semver_version "$PKG_VERSION" \
        || die "cannot compare target TGMO version '${PKG_VERSION}' (expected X.Y.Z or X.Y.Z-prerelease)"
    if ! version_is_newer "$CURRENT_VERSION" "$PKG_VERSION"; then
        die "upgrade target ${PKG_VERSION} must be strictly newer than the installed version ${CURRENT_VERSION}; downgrades and same-version reinstalls are rejected with --upgrade"
    fi
    log "Upgrading TGMO ${CURRENT_VERSION} -> ${PKG_VERSION}"
fi

log "Using TGMO ${PKG_VERSION:-release package} for ${ARCH}"

install -d -m 0755 "$(dirname "$INSTALL_BIN")"
NEW_BIN="$(mktemp /usr/local/bin/.tgmo.new.XXXXXX)"
install -m 0755 "${PKG_DIR}/tgmo" "$NEW_BIN"
if ! "$NEW_BIN" --version >/dev/null 2>&1; then
    die "release binary cannot run on this host; check the architecture and glibc version (2.35+ required)"
fi

if [ ! -f "$ENV_FILE" ]; then
    if ! (exec </dev/tty) 2>/dev/null; then
        die "no terminal is available to collect configuration; create ${ENV_FILE} from .env.example and rerun"
    fi

    install -d -m 0750 "$CONF_DIR"
    STAGED_ENV="$(mktemp "${CONF_DIR}/.tgmo.env.XXXXXX")"
    install -m 0600 "${PKG_DIR}/.env.example" "$STAGED_ENV"
    log "No ${ENV_FILE} found; collecting required configuration"
    printf 'Get a Bot Token from @BotFather. Use numeric Telegram user IDs, not usernames.\n' >&2

    while :; do
        printf 'Telegram Bot Token (input hidden): ' >&2
        IFS= read -r -s bot_token < /dev/tty || die "failed to read Bot Token"
        printf '\n' >&2
        case "$bot_token" in
            ""|*replace-with*)
                warn "Bot Token is empty or still a placeholder"
                continue
                ;;
        esac
        [[ "$bot_token" =~ ^[0-9]+:[A-Za-z0-9_-]+$ ]] \
            || { warn "expected a Bot Token such as 123456789:ABC..."; continue; }
        break
    done

    while :; do
        printf 'Numeric Telegram admin user IDs (comma-separated; leave empty for none): ' >&2
        IFS= read -r admin_ids < /dev/tty || die "failed to read admin IDs"
        admin_ids="${admin_ids//[[:space:]]/}"
        if [ -z "$admin_ids" ]; then
            warn "No administrators configured; /admin commands will be unavailable until TGMO_ADMIN_IDS is updated"
            break
        fi
        [[ "$admin_ids" =~ ^[1-9][0-9]*(,[1-9][0-9]*)*$ ]] \
            || { warn "enter positive numeric IDs separated by commas, or leave empty"; continue; }
        break
    done

    while :; do
        printf 'PostgreSQL DATABASE_URL (input hidden): ' >&2
        IFS= read -r -s database_url < /dev/tty || die "failed to read DATABASE_URL"
        printf '\n' >&2
        case "$database_url" in
            postgres://*|postgresql://*) ;;
            *)
                warn "DATABASE_URL must start with postgres:// or postgresql://"
                continue
                ;;
        esac
        case "$database_url" in
            *change-me-please*|*replace-with*)
                warn "DATABASE_URL still contains a placeholder"
                continue
                ;;
        esac
        if [[ "$database_url" =~ [[:space:]] ]]; then
            warn "DATABASE_URL must not contain whitespace"
            continue
        fi
        break
    done

    if [ "$WITH_WEB" = "1" ] && [ -z "$WEB_PORT" ]; then
        while :; do
            printf 'Mini App local port (1024-65535) [8080]: ' >&2
            IFS= read -r web_port_input < /dev/tty || die "failed to read Mini App port"
            web_port_input="${web_port_input//[[:space:]]/}"
            [ -n "$web_port_input" ] || web_port_input="8080"
            if validate_web_port "$web_port_input"; then
                WEB_PORT="$web_port_input"
                break
            fi
            warn "enter a port between 1024 and 65535"
        done
    fi

    if [ "$WITH_ADMIN_WEB" = "1" ] && [ -z "$ADMIN_WEB_URL" ]; then
        prompt_admin_web_url
    fi

    set_env_value TELEGRAM_BOT_TOKEN "$bot_token" "$STAGED_ENV"
    set_env_value TGMO_ADMIN_IDS "$admin_ids" "$STAGED_ENV"
    set_env_value DATABASE_URL "$database_url" "$STAGED_ENV"
    if [ -n "$WEB_PORT" ]; then
        set_env_value TGMO_WEB_BIND "127.0.0.1:${WEB_PORT}" "$STAGED_ENV"
    fi
    if [ "$WITH_ADMIN_WEB" = "1" ] || [ -n "$ADMIN_WEB_PORT" ]; then
        set_env_value TGMO_ADMIN_WEB_BIND "127.0.0.1:${ADMIN_WEB_PORT:-8081}" "$STAGED_ENV"
    fi
    if [ -n "$ADMIN_WEB_URL" ]; then
        set_env_value TGMO_ADMIN_WEB_URL "$ADMIN_WEB_URL" "$STAGED_ENV"
    fi
    mv -- "$STAGED_ENV" "$ENV_FILE"
    STAGED_ENV=""
    log "Wrote ${ENV_FILE} (mode 0600)"
else
    log "Using existing ${ENV_FILE}"
    if [ "$(stat -c '%u:%g:%a' "$ENV_FILE" 2>/dev/null || true)" != "0:0:600" ]; then
        warn "Tightening permissions on existing ${ENV_FILE} to root:root 0600"
        chown root:root "$ENV_FILE"
        chmod 0600 "$ENV_FILE"
    fi
    PREVIOUS_WEB_BIND="$(read_env_value TGMO_WEB_BIND "$ENV_FILE" | tr -d '[:space:]')"
    [ -n "$PREVIOUS_WEB_BIND" ] || PREVIOUS_WEB_BIND="127.0.0.1:8080"
    if [ -n "$WEB_PORT" ]; then
        set_env_value TGMO_WEB_BIND "127.0.0.1:${WEB_PORT}" "$ENV_FILE"
        log "Set TGMO_WEB_BIND=127.0.0.1:${WEB_PORT} in ${ENV_FILE}"
    fi
    PREVIOUS_ADMIN_WEB_BIND="$(read_env_value TGMO_ADMIN_WEB_BIND "$ENV_FILE" | tr -d '[:space:]')"
    [ -n "$PREVIOUS_ADMIN_WEB_BIND" ] || PREVIOUS_ADMIN_WEB_BIND="127.0.0.1:8081"
    if [ -n "$ADMIN_WEB_PORT" ]; then
        set_env_value TGMO_ADMIN_WEB_BIND "127.0.0.1:${ADMIN_WEB_PORT}" "$ENV_FILE"
        log "Set TGMO_ADMIN_WEB_BIND=127.0.0.1:${ADMIN_WEB_PORT} in ${ENV_FILE}"
    fi
fi

WEB_BIND="$(read_env_value TGMO_WEB_BIND "$ENV_FILE" | tr -d '[:space:]')"
[ -n "$WEB_BIND" ] || WEB_BIND="127.0.0.1:8080"
ADMIN_WEB_BIND="$(read_env_value TGMO_ADMIN_WEB_BIND "$ENV_FILE" | tr -d '[:space:]')"
[ -n "$ADMIN_WEB_BIND" ] || ADMIN_WEB_BIND="127.0.0.1:8081"
EXISTING_ADMIN_WEB_URL="$(read_env_value TGMO_ADMIN_WEB_URL "$ENV_FILE" | tr -d '[:space:]')"
[ -n "$ADMIN_WEB_URL" ] || ADMIN_WEB_URL="$EXISTING_ADMIN_WEB_URL"
validate_env_file

bot_enabled=0
systemctl is-enabled --quiet tgmo-bot.service 2>/dev/null && bot_enabled=1 || true
bot_active=0
systemctl is-active --quiet tgmo-bot.service 2>/dev/null && bot_active=1 || true
worker_enabled=0
systemctl is-enabled --quiet tgmo-worker.service 2>/dev/null && worker_enabled=1 || true
worker_active=0
systemctl is-active --quiet tgmo-worker.service 2>/dev/null && worker_active=1 || true
web_enabled=0
systemctl is-enabled --quiet tgmo-web.service 2>/dev/null && web_enabled=1 || true
web_active=0
systemctl is-active --quiet tgmo-web.service 2>/dev/null && web_active=1 || true
admin_web_enabled=0
systemctl is-enabled --quiet tgmo-admin-web.service 2>/dev/null && admin_web_enabled=1 || true
admin_web_active=0
systemctl is-active --quiet tgmo-admin-web.service 2>/dev/null && admin_web_active=1 || true
prune_enabled=0
systemctl is-enabled --quiet tgmo-prune.timer 2>/dev/null && prune_enabled=1 || true
prune_active=0
systemctl is-active --quiet tgmo-prune.timer 2>/dev/null && prune_active=1 || true

ENABLE_WEB=0
if [ "$WITH_WEB" = "1" ] || [ "$web_enabled" = "1" ] || [ "$web_active" = "1" ]; then
    ENABLE_WEB=1
fi
ENABLE_ADMIN_WEB=0
if [ "$WITH_ADMIN_WEB" = "1" ] || [ "$admin_web_enabled" = "1" ] || [ "$admin_web_active" = "1" ]; then
    ENABLE_ADMIN_WEB=1
fi
ENABLE_PRUNE=0
if [ "$WITH_PRUNE" = "1" ] || [ "$prune_enabled" = "1" ] || [ "$prune_active" = "1" ]; then
    ENABLE_PRUNE=1
fi

if [ "$ENABLE_WEB" = "1" ]; then
    web_port="$(loopback_web_port "$WEB_BIND" || true)"
    if [ -n "$web_port" ] && validate_web_port "$web_port"; then
        if [ "$web_active" = "1" ] && [ "$PREVIOUS_WEB_BIND" = "$WEB_BIND" ]; then
            : # The running tgmo-web.service already owns this loopback port.
        elif port_is_listening "$web_port"; then
            die "Mini App port ${web_port} on 127.0.0.1 is already in use; choose another with --web-port <port> or change TGMO_WEB_BIND in ${ENV_FILE}"
        fi
    fi
fi

if [ "$ENABLE_ADMIN_WEB" = "1" ] && [ -z "$ADMIN_WEB_URL" ]; then
    prompt_admin_web_url
fi
if [ -n "$ADMIN_WEB_URL" ] && [ "$ADMIN_WEB_URL" != "$EXISTING_ADMIN_WEB_URL" ]; then
    set_env_value TGMO_ADMIN_WEB_URL "$ADMIN_WEB_URL" "$ENV_FILE"
    log "Set TGMO_ADMIN_WEB_URL=${ADMIN_WEB_URL} in ${ENV_FILE}"
fi
if [ "$ENABLE_ADMIN_WEB" = "1" ]; then
    [ -n "$ADMIN_WEB_URL" ] || die "TGMO_ADMIN_WEB_URL is required to enable tgmo-admin-web.service"
    admin_web_port="$(loopback_web_port "$ADMIN_WEB_BIND" || true)"
    if [ -n "$admin_web_port" ] && validate_web_port "$admin_web_port"; then
        if [ "$admin_web_active" = "1" ] && [ "$PREVIOUS_ADMIN_WEB_BIND" = "$ADMIN_WEB_BIND" ]; then
            : # The running tgmo-admin-web.service already owns this loopback port.
        elif port_is_listening "$admin_web_port"; then
            die "Admin Web port ${admin_web_port} on 127.0.0.1 is already in use; choose another with --admin-web-port <port> or change TGMO_ADMIN_WEB_BIND in ${ENV_FILE}"
        fi
    fi
fi

if [ "$UPGRADE" = "1" ]; then
    backup_database_url="$(read_env_value DATABASE_URL "$ENV_FILE")"
    [ -n "$backup_database_url" ] \
        || die "DATABASE_URL is missing from ${ENV_FILE}; cannot back up before upgrade"
    backup_upgrade_state "$backup_database_url"
fi

log "Creating service user and installing files"
if ! getent group "$SERVICE_GROUP" >/dev/null 2>&1; then
    groupadd --system "$SERVICE_GROUP"
fi
if ! id -u "$SERVICE_USER" >/dev/null 2>&1; then
    nologin="/usr/sbin/nologin"
    [ -x "$nologin" ] || nologin="/sbin/nologin"
    [ -x "$nologin" ] || nologin="/bin/false"
    useradd --system --gid "$SERVICE_GROUP" --home-dir /var/lib/tgmo --shell "$nologin" "$SERVICE_USER"
fi

install -d -m 0750 "$CONF_DIR"
install -m 0644 "${PKG_DIR}"/systemd/*.service "${PKG_DIR}"/systemd/*.timer "$UNIT_DIR/"
systemctl daemon-reload

log "Stopping existing TGMO services"
systemctl stop tgmo-bot.service tgmo-worker.service tgmo-web.service tgmo-admin-web.service \
    tgmo-prune.timer tgmo-prune.service

mv -f -- "$NEW_BIN" "$INSTALL_BIN"
NEW_BIN=""

log "Applying database migrations"
systemctl enable tgmo-migrate.service >/dev/null
if ! systemctl restart tgmo-migrate.service; then
    journalctl -u tgmo-migrate.service -n 50 --no-pager >&2 || true
    if [ "$UPGRADE" = "1" ] && [ -n "$BACKUP_PATH" ]; then
        restore_database_url="$(read_env_value DATABASE_URL "${BACKUP_PATH}/tgmo.env")"
        [ -n "$restore_database_url" ] \
            || restore_database_url="$(read_env_value DATABASE_URL "$ENV_FILE")"
        if restore_upgrade_state "$restore_database_url"; then
            die "database migration failed; restored the previous installation from ${BACKUP_PATH}"
        else
            die "database migration failed and automatic rollback was incomplete; inspect ${BACKUP_PATH} and service logs"
        fi
    fi
    die "database migration failed; fix ${ENV_FILE} or PostgreSQL, then rerun the installer"
fi

log "Starting TGMO services"
systemctl enable --now tgmo-bot.service tgmo-worker.service
if [ "$ENABLE_WEB" = "1" ]; then
    systemctl enable --now tgmo-web.service
fi
if [ "$ENABLE_ADMIN_WEB" = "1" ]; then
    systemctl enable --now tgmo-admin-web.service
fi
if [ "$ENABLE_PRUNE" = "1" ]; then
    systemctl enable --now tgmo-prune.timer
fi

sleep 2
for unit in tgmo-bot.service tgmo-worker.service; do
    if ! systemctl is-active --quiet "$unit"; then
        warn "${unit} is not active; inspect: journalctl -u ${unit}"
    fi
done
if [ "$ENABLE_WEB" = "1" ] && ! systemctl is-active --quiet tgmo-web.service; then
    warn "tgmo-web.service is not active; inspect: journalctl -u tgmo-web.service"
fi
if [ "$ENABLE_ADMIN_WEB" = "1" ] && ! systemctl is-active --quiet tgmo-admin-web.service; then
    warn "tgmo-admin-web.service is not active; inspect: journalctl -u tgmo-admin-web.service"
fi

log "TGMO ${PKG_VERSION:-} installed"
printf '\n'
printf 'Configuration: %s\n' "$ENV_FILE"
if [ -n "$BACKUP_PATH" ]; then
    printf 'Upgrade backup: %s\n' "$BACKUP_PATH"
fi
printf 'Status:  systemctl status tgmo-bot.service tgmo-worker.service\n'
printf 'Logs:    journalctl -u tgmo-worker.service -f\n'
if [ "$ENABLE_WEB" = "1" ]; then
    printf 'Mini App web service is enabled; TGMO_WEB_BIND=%s. Set up HTTPS reverse proxy and BotFather before use (docs/operations-m3.md).\n' "$WEB_BIND"
else
    printf 'Optional Mini App: sudo systemctl enable --now tgmo-web.service\n'
fi
if [ "$ENABLE_ADMIN_WEB" = "1" ]; then
    printf 'Admin Web service is enabled; TGMO_ADMIN_WEB_BIND=%s and TGMO_ADMIN_WEB_URL=%s. Set up its HTTPS reverse proxy; send /admin web in the Bot to get a login link (docs/operations-admin.md).\n' "$ADMIN_WEB_BIND" "$ADMIN_WEB_URL"
else
    printf 'Optional Admin Web: sudo systemctl enable --now tgmo-admin-web.service (requires TGMO_ADMIN_WEB_URL)\n'
fi
if [ "$ENABLE_PRUNE" = "1" ]; then
    printf 'Daily retention prune timer is enabled.\n'
else
    printf 'Optional daily prune: sudo systemctl enable --now tgmo-prune.timer\n'
fi
printf 'Next: send /start to the Bot from your administrator Telegram account.\n'
