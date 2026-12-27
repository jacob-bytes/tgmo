-- M2: channel destinations, channel bindings, and a durable administrator
-- alert outbox. Existing user-DM rows and subscriptions remain unchanged.

CREATE TABLE channels (
    telegram_chat_id BIGINT PRIMARY KEY CHECK (telegram_chat_id < 0),
    title TEXT NOT NULL CHECK (btrim(title) <> ''),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    permission_ok BOOLEAN NOT NULL DEFAULT TRUE,
    last_verified_at TIMESTAMPTZ,
    last_error_kind TEXT,
    last_error_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE channel_subscriptions (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    channel_chat_id BIGINT NOT NULL REFERENCES channels(telegram_chat_id) ON DELETE CASCADE,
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

CREATE UNIQUE INDEX channel_subscriptions_channel_merchant_uq
    ON channel_subscriptions (channel_chat_id, merchant_id) WHERE merchant_id IS NOT NULL;
CREATE UNIQUE INDEX channel_subscriptions_channel_source_uq
    ON channel_subscriptions (channel_chat_id, source_id) WHERE source_id IS NOT NULL;
CREATE UNIQUE INDEX channel_subscriptions_channel_offer_uq
    ON channel_subscriptions (channel_chat_id, offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX channel_subscriptions_source_idx
    ON channel_subscriptions (source_id) WHERE source_id IS NOT NULL AND enabled;
CREATE INDEX channel_subscriptions_offer_idx
    ON channel_subscriptions (offer_id) WHERE offer_id IS NOT NULL AND enabled;

-- Deliveries can now target either a user private chat or a channel.
DO $$
DECLARE constraint_row record;
BEGIN
    FOR constraint_row IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'deliveries'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%destination_kind%'
    LOOP
        EXECUTE format(
            'ALTER TABLE deliveries DROP CONSTRAINT %I',
            constraint_row.conname
        );
    END LOOP;
END
$$;

ALTER TABLE deliveries
    ADD CONSTRAINT deliveries_destination_kind_check
    CHECK (destination_kind IN ('user_dm', 'channel'));

CREATE TABLE admin_alerts (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    recipient_chat_id BIGINT NOT NULL,
    kind TEXT NOT NULL CHECK (kind <> ''),
    dedupe_key TEXT,
    message TEXT NOT NULL CHECK (message <> ''),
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
    CHECK ((status = 'sending') = (locked_until IS NOT NULL)),
    CHECK (
        status <> 'sent'
        OR (sent_at IS NOT NULL AND telegram_message_id IS NOT NULL)
    )
);

CREATE INDEX admin_alerts_due_idx
    ON admin_alerts (status, next_attempt_at)
    WHERE status IN ('pending', 'sending');
CREATE INDEX admin_alerts_dedupe_idx
    ON admin_alerts (recipient_chat_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL;
