CREATE TABLE market_refresh (
    currency TEXT PRIMARY KEY,
    status TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'missing_key')),
    checked_at TIMESTAMPTZ NOT NULL
);
