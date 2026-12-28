-- Offer history: record confirmed stock-state and price changes for the
-- Mini App timeline. The latest state remains in offers/offer_state; this
-- table is an append-only change log.

CREATE TABLE offer_history (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    offer_id BIGINT NOT NULL REFERENCES offers(id) ON DELETE CASCADE,
    observed_at TIMESTAMPTZ NOT NULL,
    stock_state TEXT NOT NULL
        CHECK (stock_state IN ('unknown', 'in_stock', 'out_of_stock')),
    stock_quantity INTEGER
        CHECK (stock_quantity IS NULL OR stock_quantity >= 0),
    price_text TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX offer_history_offer_idx
    ON offer_history (offer_id, observed_at DESC, id DESC);

-- Backfill one baseline row for already tracked offers. New observations add
-- rows only when the confirmed state or price text changes.
INSERT INTO offer_history (
    offer_id, observed_at, stock_state, stock_quantity, price_text
)
SELECT
    o.id,
    COALESCE(os.last_verified_at, os.last_observed_at, o.updated_at),
    os.stock_state,
    os.stock_quantity,
    o.attributes->>'price_text'
FROM offers o
JOIN offer_state os ON os.offer_id = o.id;
