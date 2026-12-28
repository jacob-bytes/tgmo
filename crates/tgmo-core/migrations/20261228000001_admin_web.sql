-- Admin Web authentication state. Raw login/session tokens are never stored;
-- only their SHA-256 hashes are persisted. Admin identity remains the numeric
-- Telegram user ID from deployment configuration, not a local user account.

CREATE TABLE admin_login_tokens (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    admin_user_id BIGINT NOT NULL CHECK (admin_user_id > 0),
    token_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at TIMESTAMPTZ,
    CHECK (expires_at > created_at),
    CHECK (used_at IS NULL OR used_at >= created_at)
);

CREATE INDEX admin_login_tokens_expires_at_idx
    ON admin_login_tokens (expires_at);
CREATE INDEX admin_login_tokens_admin_user_idx
    ON admin_login_tokens (admin_user_id, created_at);

CREATE TABLE admin_sessions (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    admin_user_id BIGINT NOT NULL CHECK (admin_user_id > 0),
    session_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(session_hash) = 32),
    csrf_token TEXT NOT NULL CHECK (btrim(csrf_token) <> ''),
    created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    CHECK (expires_at > created_at)
);

CREATE INDEX admin_sessions_expires_at_idx
    ON admin_sessions (expires_at);
CREATE INDEX admin_sessions_admin_user_idx
    ON admin_sessions (admin_user_id, created_at);
