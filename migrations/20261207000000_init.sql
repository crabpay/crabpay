-- CrabPay PostgreSQL baseline. Token amounts are integer base units.

CREATE DOMAIN chain_network AS TEXT
    CONSTRAINT chain_network_known CHECK (VALUE IN ('tron-mainnet', 'tron-nile', 'base'));

CREATE DOMAIN tx_hash AS TEXT
    CONSTRAINT tx_hash_hex CHECK (VALUE ~ '^[0-9a-f]{64}$');

CREATE DOMAIN payment_status AS TEXT
    CONSTRAINT payment_status_known CHECK (
        VALUE IN (
            'PENDING',
            'CONFIRMING',
            'SUCCEEDED',
            'EXPIRED',
            'REVIEW_REQUIRED',
            'CLOSED'
        )
    );

CREATE DOMAIN token_amount AS NUMERIC
    CONSTRAINT token_amount_u128 CHECK (
        scale(VALUE) = 0 AND VALUE >= 0 AND VALUE <= 340282366920938463463374607431768211455
    );

CREATE FUNCTION valid_chain_address(network TEXT, address TEXT)
RETURNS BOOLEAN LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE
        WHEN network IN ('tron-mainnet', 'tron-nile') THEN address ~ '^T[1-9A-HJ-NP-Za-km-z]{33}$'
        ELSE address ~ '^0x[0-9a-f]{40}$' AND address <> '0x0000000000000000000000000000000000000000'
    END
$$;

CREATE FUNCTION checkout_explorer_url(network chain_network, hash tx_hash)
RETURNS TEXT LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE network
        WHEN 'tron-mainnet' THEN 'https://tronscan.org/#/transaction/' || hash
        WHEN 'tron-nile' THEN 'https://nile.tronscan.org/#/transaction/' || hash
        WHEN 'base' THEN 'https://basescan.org/tx/0x' || hash
    END
$$;

CREATE TABLE merchants (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    name TEXT NOT NULL CHECK (char_length(name) > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    email TEXT NOT NULL CHECK (char_length(email) > 0),
    password_hash TEXT NOT NULL CHECK (char_length(password_hash) > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (email)
);

CREATE TABLE api_keys (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    prefix TEXT NOT NULL CHECK (char_length(prefix) > 0),
    key_hash TEXT NOT NULL UNIQUE CHECK (char_length(key_hash) > 0),
    scopes TEXT[] NOT NULL DEFAULT '{}',
    name TEXT NOT NULL DEFAULT '',
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE assets (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    network chain_network NOT NULL,
    symbol TEXT NOT NULL CHECK ((network IN ('tron-mainnet','tron-nile') AND symbol IN ('USDT','TRX')) OR (network = 'base' AND symbol = 'USDC')),
    contract_address TEXT CHECK ((symbol = 'TRX' AND contract_address IS NULL) OR (symbol <> 'TRX' AND contract_address IS NOT NULL AND valid_chain_address(network, contract_address))),
    decimals SMALLINT NOT NULL CHECK (decimals BETWEEN 0 AND 18),
    enabled BOOLEAN NOT NULL DEFAULT true,
    UNIQUE (network, contract_address)
);

CREATE TABLE receiving_addresses (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    network chain_network NOT NULL,
    address TEXT NOT NULL CHECK (valid_chain_address(network, address)),
    state TEXT NOT NULL CHECK (state IN ('available', 'disabled', 'reserved', 'used')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (network, address),
    UNIQUE (merchant_id, network, address)
);

CREATE TABLE payments (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    external_id TEXT NOT NULL CHECK (char_length(external_id) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL CHECK (char_length(request_hash) > 0),
    network chain_network NOT NULL,
    asset TEXT NOT NULL CHECK ((network IN ('tron-mainnet','tron-nile') AND asset IN ('USDT','TRX')) OR (network = 'base' AND asset = 'USDC')),
    amount_base_units token_amount NOT NULL,
    status payment_status NOT NULL,
    receiving_address TEXT NOT NULL,
    checkout_token TEXT NOT NULL UNIQUE CHECK (checkout_token ~ '^cs_[0-9a-f]{32}$'),
    expires_at TIMESTAMPTZ NOT NULL,
    success_url TEXT,
    review_resolution_reason TEXT CHECK (char_length(review_resolution_reason) BETWEEN 1 AND 500),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (merchant_id, idempotency_key),
    UNIQUE (merchant_id, external_id),
    CONSTRAINT payments_amount_positive CHECK (amount_base_units > 0),
    UNIQUE (network, receiving_address),
    CONSTRAINT payments_address_fk FOREIGN KEY (merchant_id, network, receiving_address)
        REFERENCES receiving_addresses (merchant_id, network, address)
);

CREATE INDEX receiving_addresses_available
    ON receiving_addresses (merchant_id, network, created_at, id)
    WHERE state = 'available';

CREATE INDEX payments_merchant_created
    ON payments (merchant_id, created_at DESC, id DESC);

CREATE INDEX receiving_addresses_watched
    ON receiving_addresses (network, id, address)
    WHERE state IN ('reserved', 'used');

CREATE INDEX payments_open
    ON payments (status, expires_at);

CREATE TABLE chain_transfers (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    network chain_network NOT NULL,
    tx_hash tx_hash NOT NULL,
    event_index BIGINT NOT NULL CHECK (event_index >= 0),
    block_number BIGINT NOT NULL CHECK (block_number >= 0),
    block_timestamp TIMESTAMPTZ NOT NULL,
    token_contract TEXT,
    from_address TEXT NOT NULL,
    to_address TEXT NOT NULL,
    amount_base_units token_amount NOT NULL,
    success BOOLEAN NOT NULL,
    CONSTRAINT chain_transfer_address_formats CHECK (
        (token_contract IS NULL OR valid_chain_address(network, token_contract))
        AND (valid_chain_address(network, from_address)
            OR (network = 'base' AND from_address = '0x0000000000000000000000000000000000000000'))
        AND valid_chain_address(network, to_address)
    ),
    payment_id TEXT REFERENCES payments (id),
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    position_kind TEXT NOT NULL DEFAULT 'indexed',
    CHECK ((position_kind IN ('indexed', 'log') AND token_contract IS NOT NULL)
        OR (position_kind = 'native' AND token_contract IS NULL AND network IN ('tron-mainnet', 'tron-nile'))),
    UNIQUE (network, tx_hash, position_kind, event_index)
);

-- A payment is credited by at most one transfer. Other transfers stay unattributed
-- and can be attached to a reconciliation case.
CREATE UNIQUE INDEX chain_transfers_one_payment
    ON chain_transfers (payment_id)
    WHERE payment_id IS NOT NULL;

CREATE TABLE reconciliation_cases (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    payment_id TEXT REFERENCES payments (id),
    chain_transfer_id TEXT REFERENCES chain_transfers (id),
    reason TEXT NOT NULL CHECK (char_length(reason) > 0),
    resolution TEXT,
    resolved_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT reconciliation_resolution_pair CHECK (
        (resolved_at IS NULL AND resolution IS NULL)
        OR (resolved_at IS NOT NULL AND resolution IS NOT NULL)
    )
);

CREATE TABLE webhook_endpoints (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    url TEXT NOT NULL CHECK (char_length(url) > 0),
    signing_secret TEXT NOT NULL CHECK (char_length(signing_secret) > 0),
    description TEXT NOT NULL DEFAULT '',
    enabled_events TEXT[] NOT NULL DEFAULT '{}',
    enabled BOOLEAN NOT NULL DEFAULT true,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE outbox_events (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    aggregate_type TEXT NOT NULL CHECK (char_length(aggregate_type) > 0),
    aggregate_id TEXT NOT NULL CHECK (char_length(aggregate_id) > 0),
    event_type TEXT NOT NULL CHECK (char_length(event_type) > 0),
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);

CREATE INDEX outbox_events_merchant_created
    ON outbox_events (merchant_id, created_at DESC, id DESC);

CREATE INDEX outbox_events_pending
    ON outbox_events (created_at, id)
    WHERE published_at IS NULL;

CREATE TABLE webhook_deliveries (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    outbox_event_id TEXT NOT NULL REFERENCES outbox_events (id),
    endpoint_id TEXT NOT NULL REFERENCES webhook_endpoints (id),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at TIMESTAMPTZ,
    last_status_code INTEGER,
    last_error TEXT,
    delivered_at TIMESTAMPTZ,
    replay_idempotency_key TEXT,
    attempts_in_cycle INTEGER NOT NULL DEFAULT 0 CHECK (attempts_in_cycle >= 0),
    attempt_token TEXT,
    attempt_until TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (outbox_event_id, endpoint_id),
    CHECK ((attempt_token IS NULL) = (attempt_until IS NULL))
);

CREATE UNIQUE INDEX assets_one_native ON assets (network) WHERE contract_address IS NULL;

CREATE TABLE block_scan_cursors (
    network TEXT PRIMARY KEY CHECK (network IN ('tron-mainnet','tron-nile','base')),
    last_height BIGINT NOT NULL CHECK (last_height >= 0),
    last_hash tx_hash NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE checkout_sessions (
    id TEXT PRIMARY KEY CHECK (id ~ '^csess_[0-9A-HJKMNP-TV-Z]{26}$'),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    public_token TEXT NOT NULL UNIQUE CHECK (public_token ~ '^chk_[0-9a-f]{32}$'),
    status TEXT NOT NULL CHECK (status IN ('open', 'complete', 'expired')),
    client_reference_id TEXT CHECK (
        client_reference_id IS NULL OR char_length(client_reference_id) BETWEEN 1 AND 128
    ),
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    success_url TEXT NOT NULL CHECK (char_length(success_url) > 0),
    cancel_url TEXT,
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency ~ '^[a-z]{3}$'),
    minor_units SMALLINT NOT NULL CHECK (minor_units BETWEEN 0 AND 3),
    amount_subtotal BIGINT NOT NULL CHECK (amount_subtotal > 0),
    amount_total BIGINT NOT NULL CHECK (amount_total > 0),
    expires_at TIMESTAMPTZ NOT NULL,
    payment_id TEXT REFERENCES payments (id),
    idempotency_key TEXT NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL CHECK (char_length(request_hash) > 0),
    select_idempotency_key TEXT,
    select_request_hash TEXT,
    quote_id TEXT UNIQUE CHECK (quote_id ~ '^qt_[0-9A-HJKMNP-TV-Z]{26}$'),
    quote_contract_address TEXT,
    quote_decimals SMALLINT CHECK (quote_decimals BETWEEN 0 AND 18),
    quote_rate TEXT CHECK (char_length(quote_rate) > 0),
    quote_rate_source TEXT,
    quote_rate_as_of TIMESTAMPTZ,
    receiving_options JSONB CHECK (receiving_options IS NULL OR jsonb_typeof(receiving_options) = 'array'),
    livemode BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (merchant_id, idempotency_key),
    CHECK (
        (payment_id IS NULL AND quote_id IS NULL AND quote_decimals IS NULL
            AND quote_rate IS NULL AND quote_rate_source IS NULL
            AND quote_contract_address IS NULL AND quote_rate_as_of IS NULL)
        OR (payment_id IS NOT NULL AND quote_id IS NOT NULL AND quote_decimals IS NOT NULL
            AND quote_rate IS NOT NULL AND quote_rate_source IS NOT NULL)
    )
);

CREATE INDEX checkout_sessions_merchant_created
    ON checkout_sessions (merchant_id, created_at DESC, id DESC);

CREATE TABLE checkout_line_items (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    session_id TEXT NOT NULL REFERENCES checkout_sessions (id),
    position INTEGER NOT NULL CHECK (position >= 0),
    description TEXT NOT NULL CHECK (char_length(description) BETWEEN 1 AND 128),
    product_description TEXT CHECK (char_length(product_description) <= 500),
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency ~ '^[a-z]{3}$'),
    unit_amount BIGINT NOT NULL CHECK (unit_amount > 0),
    amount_subtotal BIGINT NOT NULL CHECK (amount_subtotal > 0),
    amount_total BIGINT NOT NULL CHECK (amount_total > 0),
    UNIQUE (session_id, position)
);

CREATE TABLE asset_rates (
    network chain_network NOT NULL,
    asset TEXT NOT NULL,
    rate_num BIGINT NOT NULL CHECK (rate_num > 0),
    rate_den BIGINT NOT NULL CHECK (rate_den > 0),
    quoted_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (network, asset)
);

INSERT INTO asset_rates (network, asset, rate_num, rate_den, quoted_at) VALUES
    ('tron-mainnet', 'USDT', 1, 1, now()),
    ('tron-nile', 'USDT', 1, 1, now()),
    ('base', 'USDC', 1, 1, now());

CREATE TABLE idempotency_records (
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    scope TEXT NOT NULL CHECK (char_length(scope) > 0),
    idempotency_key TEXT NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    response JSONB NOT NULL,
    PRIMARY KEY (merchant_id, scope, idempotency_key)
);

CREATE TABLE dashboard_sessions (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    user_id TEXT NOT NULL REFERENCES users (id),
    token_hash TEXT NOT NULL UNIQUE,
    csrf_token TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE demo_simulations (
    id TEXT PRIMARY KEY CHECK (char_length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    session_id TEXT NOT NULL REFERENCES checkout_sessions (id),
    idempotency_key TEXT,
    processed_at TIMESTAMPTZ,
    outcome TEXT NOT NULL CHECK (outcome IN ('exact', 'underpaid', 'overpaid', 'late')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX checkout_sessions_payment
    ON checkout_sessions (payment_id)
    WHERE payment_id IS NOT NULL;

CREATE INDEX checkout_sessions_unselected_expiry
    ON checkout_sessions (expires_at)
    WHERE status = 'open' AND payment_id IS NULL;

CREATE TABLE deployment_mode (
    singleton BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
    mode TEXT NOT NULL CHECK (mode IN ('live', 'demo'))
);

CREATE INDEX dashboard_sessions_expiry ON dashboard_sessions (expires_at);
CREATE INDEX dashboard_api_keys_list ON api_keys (merchant_id, created_at DESC, id DESC);
CREATE INDEX dashboard_webhook_endpoints_list ON webhook_endpoints (merchant_id, created_at DESC, id DESC);

CREATE INDEX webhook_deliveries_endpoint ON webhook_deliveries (endpoint_id, created_at, id);

CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (created_at, id)
    WHERE delivered_at IS NULL;

CREATE UNIQUE INDEX demo_simulations_session ON demo_simulations (session_id);
CREATE UNIQUE INDEX demo_simulations_idempotency ON demo_simulations (merchant_id, idempotency_key);

CREATE TABLE merchant_quote_rates (
    merchant_id TEXT NOT NULL REFERENCES merchants(id),
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency ~ '^[a-z]{3}$'),
    network chain_network NOT NULL,
    asset TEXT NOT NULL CHECK (asset IN ('USDT', 'USDC', 'TRX')),
    mode TEXT NOT NULL,
    rate_num BIGINT,
    rate_den BIGINT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (merchant_id, currency, network, asset),
    CHECK ((mode = 'fixed' AND rate_num IS NOT NULL AND rate_den IS NOT NULL
            AND rate_num > 0 AND rate_den > 0)
        OR (mode = 'automatic' AND rate_num IS NULL AND rate_den IS NULL))
);

CREATE TABLE market_quote_rates (
    currency TEXT NOT NULL CHECK (currency ~ '^[a-z]{3}$'),
    asset TEXT NOT NULL CHECK (asset IN ('USDT', 'USDC', 'TRX')),
    rate_num BIGINT NOT NULL CHECK (rate_num > 0),
    rate_den BIGINT NOT NULL CHECK (rate_den > 0),
    as_of TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (currency, asset)
);

CREATE TABLE checkout_tx_checks (
    session_id TEXT PRIMARY KEY REFERENCES checkout_sessions(id) ON DELETE CASCADE,
    network chain_network NOT NULL,
    tx_hash tx_hash NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'verified', 'unverified')),
    submitted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    next_attempt TIMESTAMPTZ NOT NULL DEFAULT now(),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    submissions INTEGER NOT NULL DEFAULT 1 CHECK (submissions BETWEEN 1 AND 5)
);
CREATE INDEX checkout_tx_checks_pending ON checkout_tx_checks (network, next_attempt)
    WHERE state = 'pending';

CREATE TABLE telegram_settings (
    merchant_id TEXT PRIMARY KEY REFERENCES merchants(id),
    bot_token TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    enabled_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE telegram_deliveries (
    event_id TEXT PRIMARY KEY REFERENCES outbox_events(id),
    merchant_id TEXT NOT NULL REFERENCES merchants(id),
    settings_version TIMESTAMPTZ NOT NULL,
    text TEXT NOT NULL,
    next_attempt TIMESTAMPTZ NOT NULL DEFAULT now(),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed', 'cancelled'))
);
CREATE INDEX telegram_deliveries_pending ON telegram_deliveries (next_attempt) WHERE status = 'pending';

CREATE TABLE rpc_node_health (
    network chain_network NOT NULL,
    priority INTEGER NOT NULL CHECK (priority >= 0),
    status TEXT NOT NULL CHECK (status IN ('ready', 'unavailable', 'standby')),
    checked_at TIMESTAMPTZ,
    PRIMARY KEY (network, priority)
);

CREATE INDEX checkout_sessions_merchant_reference ON checkout_sessions (merchant_id, client_reference_id);
CREATE INDEX payments_receipt_trend ON payments (merchant_id, updated_at) WHERE status = 'SUCCEEDED';
CREATE INDEX outbox_events_telegram_success ON outbox_events (merchant_id, created_at, id)
    WHERE event_type = 'payment.succeeded';
