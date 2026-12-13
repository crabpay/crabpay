ALTER TABLE payments DROP CONSTRAINT payments_asset_check;
ALTER TABLE payments ADD CONSTRAINT payments_asset_check CHECK (
    (network IN ('tron-mainnet','tron-nile') AND asset IN ('USDT','TRX'))
    OR (network = 'base' AND asset IN ('USDC','USDT'))
);

CREATE TABLE merchant_receiving_options (
    merchant_id TEXT NOT NULL REFERENCES merchants(id),
    network chain_network NOT NULL,
    asset TEXT NOT NULL,
    enabled BOOLEAN NOT NULL,
    PRIMARY KEY (merchant_id, network, asset)
);
