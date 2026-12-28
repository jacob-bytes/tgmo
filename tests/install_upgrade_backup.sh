#!/usr/bin/env bash
# shellcheck disable=SC2034
# Exercise upgrade backup/rollback file operations with fake PostgreSQL and systemd commands.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
for function_name in log warn die backup_upgrade_state restore_service_state restore_upgrade_state; do
    definition="$(sed -n "/^function ${function_name}()/,/^}/p" "${ROOT}/install.sh")"
    if [ -z "$definition" ]; then
        echo "ERROR: function ${function_name} not found in install.sh" >&2
        exit 1
    fi
    eval "$definition"
done

sandbox="$(mktemp -d)"
trap 'rm -rf -- "$sandbox"' EXIT
mkdir -p "${sandbox}/tools" "${sandbox}/unit"

cat > "${sandbox}/tools/pg_dump" <<'EOF'
#!/usr/bin/env bash
dump_file=""
for argument in "$@"; do
    case "$argument" in
        --file=*) dump_file="${argument#--file=}" ;;
    esac
done
[ -n "$dump_file" ] || exit 2
printf 'fake-database-dump\n' > "$dump_file"
EOF
cat > "${sandbox}/tools/pg_restore" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" >> "$PGRESTORE_LOG"
exit 0
EOF
cat > "${sandbox}/tools/systemctl" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$SYSTEMCTL_LOG"
exit 0
EOF
chmod 0755 "${sandbox}/tools/pg_dump" "${sandbox}/tools/pg_restore" "${sandbox}/tools/systemctl"

export PATH="${sandbox}/tools:${PATH}"
export SYSTEMCTL_LOG="${sandbox}/systemctl.log"
export PGRESTORE_LOG="${sandbox}/pg_restore.args"
: > "$SYSTEMCTL_LOG"
: > "$PGRESTORE_LOG"

INSTALL_BIN="${sandbox}/tgmo"
ENV_FILE="${sandbox}/tgmo.env"
UNIT_DIR="${sandbox}/unit"
BACKUP_PARENT="${sandbox}/backups"
CURRENT_VERSION="0.1.1"
BACKUP_PATH=""
printf 'old-binary\n' > "$INSTALL_BIN"
chmod 0755 "$INSTALL_BIN"
printf 'TELEGRAM_BOT_TOKEN=123456:TEST\nDATABASE_URL=postgres://example/test\n' > "$ENV_FILE"
printf 'old-bot-unit\n' > "${UNIT_DIR}/tgmo-bot.service"
printf 'old-worker-unit\n' > "${UNIT_DIR}/tgmo-worker.service"
printf 'old-admin-web-unit\n' > "${UNIT_DIR}/tgmo-admin-web.service"

backup_upgrade_state "postgres://example/test"
if [ -z "$BACKUP_PATH" ] || [ ! -d "$BACKUP_PATH" ]; then
    echo "FAIL: backup directory was not created" >&2
    exit 1
fi
for expected in tgmo tgmo.env database.dump VERSION systemd/tgmo-bot.service systemd/tgmo-worker.service systemd/tgmo-admin-web.service; do
    if [ ! -f "${BACKUP_PATH}/${expected}" ]; then
        echo "FAIL: backup is missing ${expected}" >&2
        exit 1
    fi
done

printf 'new-binary\n' > "$INSTALL_BIN"
printf 'new-env\n' > "$ENV_FILE"
printf 'new-bot-unit\n' > "${UNIT_DIR}/tgmo-bot.service"
bot_enabled=1
bot_active=1
worker_enabled=1
worker_active=1
web_enabled=0
web_active=0
admin_web_enabled=0
admin_web_active=0
prune_enabled=1
prune_active=0
restore_upgrade_state "postgres://example/test"

if ! grep -qx 'old-binary' "$INSTALL_BIN"; then
    echo "FAIL: old binary was not restored" >&2
    exit 1
fi
if ! grep -qx 'TELEGRAM_BOT_TOKEN=123456:TEST' "$ENV_FILE"; then
    echo "FAIL: old env file was not restored" >&2
    exit 1
fi
if ! grep -qx 'old-bot-unit' "${UNIT_DIR}/tgmo-bot.service"; then
    echo "FAIL: old systemd unit was not restored" >&2
    exit 1
fi
if ! grep -qx 'old-admin-web-unit' "${UNIT_DIR}/tgmo-admin-web.service"; then
    echo "FAIL: old Admin Web unit was not restored" >&2
    exit 1
fi
if ! grep -q -- '--single-transaction' "$PGRESTORE_LOG" \
    || ! grep -q -- '--clean' "$PGRESTORE_LOG"; then
    echo "FAIL: pg_restore was not called with transactional cleanup options" >&2
    exit 1
fi
for expected in \
    'daemon-reload' \
    'enable tgmo-bot.service' \
    'start tgmo-bot.service' \
    'disable tgmo-web.service' \
    'disable tgmo-admin-web.service' \
    'enable tgmo-prune.timer' \
    'stop tgmo-prune.timer'; do
    if ! grep -qF -- "$expected" "$SYSTEMCTL_LOG"; then
        echo "FAIL: systemctl command was not invoked: ${expected}" >&2
        exit 1
    fi
done

echo "install upgrade backup checks passed"
