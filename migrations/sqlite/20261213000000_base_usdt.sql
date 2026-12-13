-- Replace the column check inside the migration transaction. Keep the parent
-- table and all indexes in place, restoring every referenced id before commit.
PRAGMA defer_foreign_keys = ON;
CREATE TEMP TABLE saved_payments AS SELECT * FROM payments;
DELETE FROM payments;
ALTER TABLE payments DROP COLUMN asset;
ALTER TABLE payments ADD COLUMN asset TEXT NOT NULL CHECK (
    (network IN ('tron-mainnet','tron-nile') AND asset IN ('USDT','TRX'))
    OR (network = 'base' AND asset IN ('USDC','USDT'))
);
INSERT INTO payments (
    id, merchant_id, external_id, idempotency_key, request_hash, network, asset,
    amount_base_units, status, receiving_address, checkout_token, expires_at,
    success_url, review_resolution_reason, created_at, updated_at
) SELECT * FROM saved_payments;
DROP TABLE saved_payments;

CREATE TABLE merchant_receiving_options (
    merchant_id TEXT NOT NULL REFERENCES merchants(id),
    network TEXT NOT NULL,
    asset TEXT NOT NULL,
    enabled INTEGER CHECK (enabled IN (0,1)) NOT NULL,
    PRIMARY KEY (merchant_id, network, asset)
) STRICT;
