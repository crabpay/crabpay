-- SQLite baseline. The PostgreSQL migration history remains independent.
-- UTC timestamps use fixed-width text, and token amounts use decimal strings
-- to preserve all u128 base units without SQLite integer overflow or rounding.

CREATE TABLE merchants (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    name TEXT NOT NULL CHECK (length(name) > 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE TABLE users (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    email TEXT NOT NULL CHECK (length(email) > 0),
    password_hash TEXT NOT NULL CHECK (length(password_hash) > 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    UNIQUE (email)
) STRICT;

CREATE TABLE api_keys (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    prefix TEXT NOT NULL CHECK (length(prefix) > 0),
    key_hash TEXT NOT NULL UNIQUE CHECK (length(key_hash) > 0),
    scopes TEXT NOT NULL DEFAULT '[]' CHECK (json_type(scopes) = 'array'),
    name TEXT NOT NULL DEFAULT '',
    expires_at TEXT,
    revoked_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE TABLE assets (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    symbol TEXT NOT NULL CHECK ((network IN ('tron-mainnet','tron-nile') AND symbol IN ('USDT','TRX')) OR (network = 'base' AND symbol = 'USDC')),
    contract_address TEXT CHECK (
        (symbol = 'TRX' AND contract_address IS NULL)
        OR (symbol <> 'TRX' AND contract_address IS NOT NULL AND ((network IN ('tron-mainnet', 'tron-nile') AND length(contract_address) = 34
                AND substr(contract_address, 1, 1) = 'T'
                AND contract_address NOT GLOB '*[^1-9A-HJ-NP-Za-km-z]*')
            OR (network = 'base' AND length(contract_address) = 42
                AND substr(contract_address, 1, 2) = '0x'
                AND substr(contract_address, 3) NOT GLOB '*[^0-9a-f]*'
                AND contract_address <> '0x0000000000000000000000000000000000000000')))
    ),
    decimals INTEGER NOT NULL CHECK (decimals BETWEEN 0 AND 18),
    enabled INTEGER NOT NULL DEFAULT true CHECK (enabled IN (0, 1)),
    UNIQUE (network, contract_address)
) STRICT;

CREATE TABLE receiving_addresses (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    address TEXT NOT NULL CHECK (
        (network IN ('tron-mainnet','tron-nile') AND length(address) = 34
            AND substr(address, 1, 1) = 'T' AND address NOT GLOB '*[^1-9A-HJ-NP-Za-km-z]*')
        OR (network = 'base' AND length(address) = 42 AND substr(address, 1, 2) = '0x'
            AND substr(address, 3) NOT GLOB '*[^0-9a-f]*'
            AND address <> '0x0000000000000000000000000000000000000000')
    ),
    state TEXT NOT NULL CHECK (state IN ('available', 'disabled', 'reserved', 'used')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    UNIQUE (network, address),
    UNIQUE (merchant_id, network, address)
) STRICT;

CREATE TABLE payments (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    external_id TEXT NOT NULL CHECK (length(external_id) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL CHECK (length(request_hash) > 0),
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    asset TEXT NOT NULL CHECK ((network IN ('tron-mainnet','tron-nile') AND asset IN ('USDT','TRX')) OR (network = 'base' AND asset = 'USDC')),
    amount_base_units TEXT NOT NULL CHECK (length(amount_base_units) BETWEEN 1 AND 39 AND instr(amount_base_units, char(0)) = 0 AND amount_base_units NOT GLOB '*[^0-9]*' AND (amount_base_units = '0' OR substr(amount_base_units, 1, 1) <> '0') AND (length(amount_base_units) < 39 OR amount_base_units <= '340282366920938463463374607431768211455')),
    status TEXT NOT NULL CHECK (status IN ('PENDING','CONFIRMING','SUCCEEDED','EXPIRED','REVIEW_REQUIRED','CLOSED')),
    receiving_address TEXT NOT NULL,
    checkout_token TEXT NOT NULL UNIQUE CHECK (substr(checkout_token, 1, 3) = 'cs_' AND length(checkout_token) = 35 AND substr(checkout_token, 4) NOT GLOB '*[^0-9a-f]*'),
    expires_at TEXT NOT NULL,
    success_url TEXT,
    review_resolution_reason TEXT CHECK (length(review_resolution_reason) BETWEEN 1 AND 500),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    UNIQUE (merchant_id, idempotency_key),
    UNIQUE (merchant_id, external_id),
    CONSTRAINT payments_amount_positive CHECK (amount_base_units <> '0'),
    UNIQUE (network, receiving_address),
    CONSTRAINT payments_address_fk FOREIGN KEY (merchant_id, network, receiving_address)
        REFERENCES receiving_addresses (merchant_id, network, address)
) STRICT;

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
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    tx_hash TEXT NOT NULL CHECK (length(tx_hash) = 64 AND tx_hash NOT GLOB '*[^0-9a-f]*'),
    event_index INTEGER NOT NULL CHECK (event_index >= 0),
    block_number INTEGER NOT NULL CHECK (block_number >= 0),
    block_timestamp TEXT NOT NULL,
    token_contract TEXT CHECK (token_contract IS NULL OR ((network IN ('tron-mainnet', 'tron-nile') AND length(token_contract) = 34
                AND substr(token_contract, 1, 1) = 'T'
                AND token_contract NOT GLOB '*[^1-9A-HJ-NP-Za-km-z]*')
            OR (network = 'base' AND length(token_contract) = 42
                AND substr(token_contract, 1, 2) = '0x'
                AND substr(token_contract, 3) NOT GLOB '*[^0-9a-f]*'
                AND token_contract <> '0x0000000000000000000000000000000000000000'))),
    from_address TEXT NOT NULL CHECK ((network IN ('tron-mainnet', 'tron-nile') AND length(from_address) = 34
                AND substr(from_address, 1, 1) = 'T'
                AND from_address NOT GLOB '*[^1-9A-HJ-NP-Za-km-z]*')
            OR (network = 'base' AND length(from_address) = 42
                AND substr(from_address, 1, 2) = '0x'
                AND substr(from_address, 3) NOT GLOB '*[^0-9a-f]*')),
    to_address TEXT NOT NULL CHECK ((network IN ('tron-mainnet', 'tron-nile') AND length(to_address) = 34
                AND substr(to_address, 1, 1) = 'T'
                AND to_address NOT GLOB '*[^1-9A-HJ-NP-Za-km-z]*')
            OR (network = 'base' AND length(to_address) = 42
                AND substr(to_address, 1, 2) = '0x'
                AND substr(to_address, 3) NOT GLOB '*[^0-9a-f]*'
                AND to_address <> '0x0000000000000000000000000000000000000000')),
    amount_base_units TEXT NOT NULL CHECK (length(amount_base_units) BETWEEN 1 AND 39 AND instr(amount_base_units, char(0)) = 0 AND amount_base_units NOT GLOB '*[^0-9]*' AND (amount_base_units = '0' OR substr(amount_base_units, 1, 1) <> '0') AND (length(amount_base_units) < 39 OR amount_base_units <= '340282366920938463463374607431768211455')),
    success INTEGER NOT NULL CHECK (success IN (0, 1)),
    payment_id TEXT REFERENCES payments (id),
    observed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    position_kind TEXT NOT NULL DEFAULT 'indexed',
    CHECK ((position_kind IN ('indexed', 'log') AND token_contract IS NOT NULL)
        OR (position_kind = 'native' AND token_contract IS NULL AND network IN ('tron-mainnet', 'tron-nile'))),
    UNIQUE (network, tx_hash, position_kind, event_index)
) STRICT;

-- A payment is credited by at most one transfer. Other transfers stay unattributed
-- and can be attached to a reconciliation case.
CREATE UNIQUE INDEX chain_transfers_one_payment
    ON chain_transfers (payment_id)
    WHERE payment_id IS NOT NULL;

CREATE TABLE reconciliation_cases (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    payment_id TEXT REFERENCES payments (id),
    chain_transfer_id TEXT REFERENCES chain_transfers (id),
    reason TEXT NOT NULL CHECK (length(reason) > 0),
    resolution TEXT,
    resolved_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    CONSTRAINT reconciliation_resolution_pair CHECK (
        (resolved_at IS NULL AND resolution IS NULL)
        OR (resolved_at IS NOT NULL AND resolution IS NOT NULL)
    )
) STRICT;

CREATE TABLE webhook_endpoints (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    url TEXT NOT NULL CHECK (length(url) > 0),
    signing_secret TEXT NOT NULL CHECK (length(signing_secret) > 0),
    description TEXT NOT NULL DEFAULT '',
    enabled_events TEXT NOT NULL DEFAULT '[]' CHECK (json_type(enabled_events) = 'array'),
    enabled INTEGER NOT NULL DEFAULT true CHECK (enabled IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE TABLE outbox_events (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    aggregate_type TEXT NOT NULL CHECK (length(aggregate_type) > 0),
    aggregate_id TEXT NOT NULL CHECK (length(aggregate_id) > 0),
    event_type TEXT NOT NULL CHECK (length(event_type) > 0),
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    published_at TEXT
) STRICT;

CREATE INDEX outbox_events_merchant_created
    ON outbox_events (merchant_id, created_at DESC, id DESC);

CREATE INDEX outbox_events_pending
    ON outbox_events (created_at, id)
    WHERE published_at IS NULL;

CREATE TABLE webhook_deliveries (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    outbox_event_id TEXT NOT NULL REFERENCES outbox_events (id),
    endpoint_id TEXT NOT NULL REFERENCES webhook_endpoints (id),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at TEXT,
    last_status_code INTEGER,
    last_error TEXT,
    delivered_at TEXT,
    replay_idempotency_key TEXT,
    attempts_in_cycle INTEGER NOT NULL DEFAULT 0 CHECK (attempts_in_cycle >= 0),
    attempt_token TEXT,
    attempt_until TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    UNIQUE (outbox_event_id, endpoint_id),
    CHECK ((attempt_token IS NULL) = (attempt_until IS NULL))
) STRICT;

CREATE UNIQUE INDEX assets_one_native ON assets (network) WHERE contract_address IS NULL;

CREATE TABLE block_scan_cursors (
    network TEXT NOT NULL PRIMARY KEY CHECK (network IN ('tron-mainnet','tron-nile','base')),
    last_height INTEGER NOT NULL CHECK (last_height >= 0),
    last_hash TEXT NOT NULL CHECK (length(last_hash) = 64 AND last_hash NOT GLOB '*[^0-9a-f]*'),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE TABLE checkout_sessions (
    id TEXT NOT NULL PRIMARY KEY CHECK (substr(id, 1, 6) = 'csess_' AND length(id) = 32 AND substr(id, 7) NOT GLOB '*[^0-9A-HJKMNP-TV-Z]*'),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    public_token TEXT NOT NULL UNIQUE CHECK (substr(public_token, 1, 4) = 'chk_' AND length(public_token) = 36 AND substr(public_token, 5) NOT GLOB '*[^0-9a-f]*'),
    status TEXT NOT NULL CHECK (status IN ('open', 'complete', 'expired')),
    client_reference_id TEXT CHECK (
        client_reference_id IS NULL OR length(client_reference_id) BETWEEN 1 AND 128
    ),
    metadata TEXT NOT NULL DEFAULT '{}' CHECK (json_type(metadata) = 'object'),
    success_url TEXT NOT NULL CHECK (length(success_url) > 0),
    cancel_url TEXT,
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency GLOB '[a-z][a-z][a-z]'),
    minor_units INTEGER NOT NULL CHECK (minor_units BETWEEN 0 AND 3),
    amount_subtotal INTEGER NOT NULL CHECK (amount_subtotal > 0),
    amount_total INTEGER NOT NULL CHECK (amount_total > 0),
    expires_at TEXT NOT NULL,
    payment_id TEXT REFERENCES payments (id),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL CHECK (length(request_hash) > 0),
    select_idempotency_key TEXT,
    select_request_hash TEXT,
    quote_id TEXT UNIQUE CHECK (substr(quote_id, 1, 3) = 'qt_' AND length(quote_id) = 29 AND substr(quote_id, 4) NOT GLOB '*[^0-9A-HJKMNP-TV-Z]*'),
    quote_contract_address TEXT,
    quote_decimals INTEGER CHECK (quote_decimals BETWEEN 0 AND 18),
    quote_rate TEXT CHECK (length(quote_rate) > 0),
    quote_rate_source TEXT,
    quote_rate_as_of TEXT,
    receiving_options TEXT CHECK (receiving_options IS NULL OR json_type(receiving_options) = 'array'),
    livemode INTEGER NOT NULL DEFAULT false CHECK (livemode IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    UNIQUE (merchant_id, idempotency_key),
    CHECK (
        (payment_id IS NULL AND quote_id IS NULL AND quote_decimals IS NULL
            AND quote_rate IS NULL AND quote_rate_source IS NULL
            AND quote_contract_address IS NULL AND quote_rate_as_of IS NULL)
        OR (payment_id IS NOT NULL AND quote_id IS NOT NULL AND quote_decimals IS NOT NULL
            AND quote_rate IS NOT NULL AND quote_rate_source IS NOT NULL)
    )
) STRICT;

CREATE INDEX checkout_sessions_merchant_created
    ON checkout_sessions (merchant_id, created_at DESC, id DESC);

CREATE TABLE checkout_line_items (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    session_id TEXT NOT NULL REFERENCES checkout_sessions (id),
    position INTEGER NOT NULL CHECK (position >= 0),
    description TEXT NOT NULL CHECK (length(description) BETWEEN 1 AND 128),
    product_description TEXT CHECK (length(product_description) <= 500),
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency GLOB '[a-z][a-z][a-z]'),
    unit_amount INTEGER NOT NULL CHECK (unit_amount > 0),
    amount_subtotal INTEGER NOT NULL CHECK (amount_subtotal > 0),
    amount_total INTEGER NOT NULL CHECK (amount_total > 0),
    UNIQUE (session_id, position)
) STRICT;

CREATE TABLE asset_rates (
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    asset TEXT NOT NULL,
    rate_num INTEGER NOT NULL CHECK (rate_num > 0),
    rate_den INTEGER NOT NULL CHECK (rate_den > 0),
    quoted_at TEXT NOT NULL,
    PRIMARY KEY (network, asset)
) STRICT;

INSERT INTO asset_rates (network, asset, rate_num, rate_den, quoted_at) VALUES
    ('tron-mainnet', 'USDT', 1, 1, (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')),
    ('tron-nile', 'USDT', 1, 1, (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')),
    ('base', 'USDC', 1, 1, (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'));

CREATE TABLE idempotency_records (
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    scope TEXT NOT NULL CHECK (length(scope) > 0),
    idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 255),
    request_hash TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response)),
    PRIMARY KEY (merchant_id, scope, idempotency_key)
) STRICT;

CREATE TABLE dashboard_sessions (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    user_id TEXT NOT NULL REFERENCES users (id),
    token_hash TEXT NOT NULL UNIQUE,
    csrf_token TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE TABLE demo_simulations (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    merchant_id TEXT NOT NULL REFERENCES merchants (id),
    session_id TEXT NOT NULL REFERENCES checkout_sessions (id),
    idempotency_key TEXT,
    processed_at TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN ('exact', 'underpaid', 'overpaid', 'late')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;

CREATE UNIQUE INDEX checkout_sessions_payment
    ON checkout_sessions (payment_id)
    WHERE payment_id IS NOT NULL;

CREATE INDEX checkout_sessions_unselected_expiry
    ON checkout_sessions (expires_at)
    WHERE status = 'open' AND payment_id IS NULL;

CREATE TABLE deployment_mode (
    singleton INTEGER PRIMARY KEY DEFAULT 1 CHECK (singleton = 1),
    mode TEXT NOT NULL CHECK (mode IN ('live', 'demo'))
) STRICT;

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
    currency TEXT NOT NULL CHECK (currency = 'usdc' OR currency GLOB '[a-z][a-z][a-z]'),
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    asset TEXT NOT NULL CHECK (asset IN ('USDT', 'USDC', 'TRX')),
    mode TEXT NOT NULL,
    rate_num INTEGER,
    rate_den INTEGER,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    PRIMARY KEY (merchant_id, currency, network, asset),
    CHECK ((mode = 'fixed' AND rate_num IS NOT NULL AND rate_den IS NOT NULL
            AND rate_num > 0 AND rate_den > 0)
        OR (mode = 'automatic' AND rate_num IS NULL AND rate_den IS NULL))
) STRICT;

CREATE TABLE market_quote_rates (
    currency TEXT NOT NULL CHECK (currency GLOB '[a-z][a-z][a-z]'),
    asset TEXT NOT NULL CHECK (asset IN ('USDT', 'USDC', 'TRX')),
    rate_num INTEGER NOT NULL CHECK (rate_num > 0),
    rate_den INTEGER NOT NULL CHECK (rate_den > 0),
    as_of TEXT NOT NULL,
    PRIMARY KEY (currency, asset)
) STRICT;

CREATE TABLE checkout_tx_checks (
    session_id TEXT NOT NULL PRIMARY KEY REFERENCES checkout_sessions(id) ON DELETE CASCADE,
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    tx_hash TEXT NOT NULL CHECK (length(tx_hash) = 64 AND tx_hash NOT GLOB '*[^0-9a-f]*'),
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'verified', 'unverified')),
    submitted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    next_attempt TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    submissions INTEGER NOT NULL DEFAULT 1 CHECK (submissions BETWEEN 1 AND 5)
) STRICT;
CREATE INDEX checkout_tx_checks_pending ON checkout_tx_checks (network, next_attempt)
    WHERE state = 'pending';

CREATE TABLE telegram_settings (
    merchant_id TEXT NOT NULL PRIMARY KEY REFERENCES merchants(id),
    bot_token TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    enabled_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
) STRICT;
CREATE TABLE telegram_deliveries (
    event_id TEXT NOT NULL PRIMARY KEY REFERENCES outbox_events(id),
    merchant_id TEXT NOT NULL REFERENCES merchants(id),
    settings_version TEXT NOT NULL,
    text TEXT NOT NULL,
    next_attempt TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed', 'cancelled'))
) STRICT;
CREATE INDEX telegram_deliveries_pending ON telegram_deliveries (next_attempt) WHERE status = 'pending';

CREATE TABLE rpc_node_health (
    network TEXT NOT NULL CHECK (network IN ('tron-mainnet','tron-nile','base')),
    priority INTEGER NOT NULL CHECK (priority >= 0),
    status TEXT NOT NULL CHECK (status IN ('ready', 'unavailable', 'standby')),
    checked_at TEXT,
    PRIMARY KEY (network, priority)
) STRICT;

CREATE INDEX checkout_sessions_merchant_reference ON checkout_sessions (merchant_id, client_reference_id);
CREATE INDEX payments_receipt_trend ON payments (merchant_id, updated_at) WHERE status = 'SUCCEEDED';
CREATE INDEX outbox_events_telegram_success ON outbox_events (merchant_id, created_at, id)
    WHERE event_type = 'payment.succeeded';
