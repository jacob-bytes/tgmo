-- M1 schema: merchants, shared monitoring, authenticated inventory state,
-- subscription rules, restock events, and durable Telegram DM deliveries.

CREATE TABLE merchants (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    name TEXT NOT NULL CHECK (btrim(name) <> ''),
    adapter_key TEXT NOT NULL CHECK (adapter_key <> ''),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    config JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sources (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    merchant_id BIGINT NOT NULL REFERENCES merchants(id) ON DELETE CASCADE,
    kind TEXT NOT NULL DEFAULT 'listing' CHECK (kind IN ('listing', 'offer_page')),
    url TEXT NOT NULL CHECK (url ~ '^https?://'),
    label TEXT NOT NULL CHECK (btrim(label) <> ''),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    interval_seconds INTEGER NOT NULL DEFAULT 60 CHECK (interval_seconds >= 1),
    jitter_seconds INTEGER NOT NULL DEFAULT 30 CHECK (jitter_seconds >= 0),
    confirmations_required SMALLINT NOT NULL DEFAULT 1
        CHECK (confirmations_required BETWEEN 1 AND 5),
    restock_cooldown_seconds INTEGER NOT NULL DEFAULT 300
        CHECK (restock_cooldown_seconds >= 0),
    next_check_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    health TEXT NOT NULL DEFAULT 'unknown'
        CHECK (health IN ('unknown', 'healthy', 'degraded', 'blocked')),
    last_attempt_at TIMESTAMPTZ,
    last_success_at TIMESTAMPTZ,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    last_error_kind TEXT,
    last_error_at TIMESTAMPTZ,
    last_check_summary TEXT,
    locked_until TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (id, merchant_id),
    UNIQUE (merchant_id, url),
    CHECK (jitter_seconds <= interval_seconds)
);

CREATE TABLE offers (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    merchant_id BIGINT NOT NULL REFERENCES merchants(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL CHECK (external_id <> ''),
    authoritative_source_id BIGINT NOT NULL,
    canonical_url TEXT NOT NULL CHECK (canonical_url ~ '^https?://'),
    name TEXT NOT NULL CHECK (btrim(name) <> ''),
    attributes JSONB NOT NULL DEFAULT '{}'::jsonb,
    active BOOLEAN NOT NULL DEFAULT TRUE,
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (merchant_id, external_id),
    UNIQUE (id, merchant_id),
    FOREIGN KEY (authoritative_source_id, merchant_id)
        REFERENCES sources (id, merchant_id) ON DELETE CASCADE
);

CREATE TABLE source_offers (
    source_id BIGINT NOT NULL,
    offer_id BIGINT NOT NULL,
    merchant_id BIGINT NOT NULL,
    visible BOOLEAN NOT NULL DEFAULT TRUE,
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (source_id, offer_id),
    FOREIGN KEY (source_id, merchant_id)
        REFERENCES sources (id, merchant_id) ON DELETE CASCADE,
    FOREIGN KEY (offer_id, merchant_id)
        REFERENCES offers (id, merchant_id) ON DELETE CASCADE
);

CREATE INDEX source_offers_offer_idx ON source_offers (offer_id);

CREATE TABLE offer_state (
    offer_id BIGINT PRIMARY KEY REFERENCES offers(id) ON DELETE CASCADE,
    stock_state TEXT NOT NULL DEFAULT 'unknown'
        CHECK (stock_state IN ('unknown', 'in_stock', 'out_of_stock')),
    stock_quantity INTEGER CHECK (stock_quantity IS NULL OR stock_quantity >= 0),
    last_observed_at TIMESTAMPTZ,
    last_verified_at TIMESTAMPTZ,
    state_changed_at TIMESTAMPTZ,
    state_version BIGINT NOT NULL DEFAULT 0 CHECK (state_version >= 0),
    pending_confirmation_state TEXT
        CHECK (pending_confirmation_state IN ('in_stock', 'out_of_stock')),
    pending_confirmation_count INTEGER NOT NULL DEFAULT 0
        CHECK (pending_confirmation_count >= 0),
    last_restock_event_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (pending_confirmation_state IS NOT NULL OR pending_confirmation_count = 0),
    CHECK (pending_confirmation_state IS NULL OR pending_confirmation_state <> stock_state)
);

CREATE TABLE users (
    telegram_user_id BIGINT PRIMARY KEY CHECK (telegram_user_id > 0),
    dm_chat_id BIGINT NOT NULL UNIQUE CHECK (dm_chat_id > 0),
    username TEXT,
    language_code TEXT,
    dm_reachable BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE subscriptions (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(telegram_user_id) ON DELETE CASCADE,
    merchant_id BIGINT REFERENCES merchants(id) ON DELETE CASCADE,
    source_id BIGINT REFERENCES sources(id) ON DELETE CASCADE,
    offer_id BIGINT REFERENCES offers(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (
        (merchant_id IS NOT NULL)::integer
        + (source_id IS NOT NULL)::integer
        + (offer_id IS NOT NULL)::integer = 1
    )
);

CREATE UNIQUE INDEX subscriptions_user_merchant_uq
    ON subscriptions (user_id, merchant_id) WHERE merchant_id IS NOT NULL;
CREATE UNIQUE INDEX subscriptions_user_source_uq
    ON subscriptions (user_id, source_id) WHERE source_id IS NOT NULL;
CREATE UNIQUE INDEX subscriptions_user_offer_uq
    ON subscriptions (user_id, offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX subscriptions_source_idx
    ON subscriptions (source_id) WHERE source_id IS NOT NULL AND enabled;
CREATE INDEX subscriptions_offer_idx
    ON subscriptions (offer_id) WHERE offer_id IS NOT NULL AND enabled;

CREATE TABLE events (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    offer_id BIGINT NOT NULL REFERENCES offers(id) ON DELETE CASCADE,
    kind TEXT NOT NULL DEFAULT 'restock' CHECK (kind = 'restock'),
    from_state TEXT NOT NULL CHECK (from_state = 'out_of_stock'),
    to_state TEXT NOT NULL CHECK (to_state = 'in_stock'),
    transition_version BIGINT NOT NULL CHECK (transition_version > 0),
    occurred_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (offer_id, kind, transition_version)
);

CREATE TABLE deliveries (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    event_id BIGINT NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    destination_kind TEXT NOT NULL DEFAULT 'user_dm' CHECK (destination_kind = 'user_dm'),
    destination_chat_id BIGINT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sending', 'sent', 'canceled', 'dead')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    locked_until TIMESTAMPTZ,
    last_error_kind TEXT,
    last_error_at TIMESTAMPTZ,
    telegram_message_id BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at TIMESTAMPTZ,
    UNIQUE (event_id, destination_kind, destination_chat_id),
    CHECK ((status = 'sending') = (locked_until IS NOT NULL)),
    CHECK (
        status <> 'sent'
        OR (sent_at IS NOT NULL AND telegram_message_id IS NOT NULL)
    )
);

CREATE INDEX deliveries_due_idx
    ON deliveries (status, next_attempt_at)
    WHERE status IN ('pending', 'sending');
CREATE INDEX deliveries_chat_pending_idx
    ON deliveries (destination_chat_id)
    WHERE status = 'pending';

CREATE TABLE admin_audit (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    admin_user_id BIGINT NOT NULL,
    action TEXT NOT NULL,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
