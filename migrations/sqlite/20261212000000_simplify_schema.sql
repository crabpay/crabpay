-- Refuse to discard local asset definitions or nonstandard default rates.
CREATE TEMP TABLE require_stock_asset_defaults (ok INTEGER NOT NULL CHECK (ok = 1));
INSERT INTO require_stock_asset_defaults
SELECT CASE WHEN NOT EXISTS (SELECT 1 FROM assets)
    AND (SELECT count(*) FROM asset_rates) = 3
    AND NOT EXISTS (
        SELECT 1 FROM asset_rates WHERE rate_num <> 1 OR rate_den <> 1
        OR (network, asset) NOT IN (('tron-mainnet','USDT'), ('tron-nile','USDT'), ('base','USDC'))
    ) THEN 1 ELSE 0 END;
DROP TABLE require_stock_asset_defaults;
DROP TABLE assets;
DROP TABLE asset_rates;

ALTER TABLE receiving_addresses RENAME TO payment_addresses;
ALTER TABLE reconciliation_cases RENAME TO payment_reviews;
ALTER TABLE checkout_line_items RENAME TO checkout_items;
ALTER TABLE merchant_quote_rates RENAME TO merchant_rates;
ALTER TABLE market_quote_rates RENAME TO market_rates;
ALTER TABLE block_scan_cursors RENAME TO scan_cursors;
ALTER TABLE rpc_node_health RENAME TO rpc_health;
ALTER TABLE dashboard_sessions RENAME TO user_sessions;
DROP INDEX receiving_addresses_available;
CREATE INDEX payment_addresses_available
    ON payment_addresses (merchant_id, network, created_at, id)
    WHERE state = 'available';
DROP INDEX receiving_addresses_watched;
CREATE INDEX payment_addresses_watched
    ON payment_addresses (network, id, address)
    WHERE state IN ('reserved', 'used');
DROP INDEX dashboard_sessions_expiry;
CREATE INDEX user_sessions_expiry ON user_sessions (expires_at);
