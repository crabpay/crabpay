-- Probes use the existing unique (network, address) index.
DROP INDEX payment_addresses_watched;
CREATE INDEX payment_addresses_watched ON payment_addresses (network)
    WHERE state IN ('reserved', 'used');

DROP INDEX payments_open;
CREATE INDEX payments_pending_expiry ON payments (network, expires_at, id)
    WHERE status = 'PENDING';

DROP INDEX webhook_deliveries_pending;
CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (created_at, id)
    WHERE delivered_at IS NULL AND (next_attempt_at IS NOT NULL OR attempts_in_cycle = 0);
