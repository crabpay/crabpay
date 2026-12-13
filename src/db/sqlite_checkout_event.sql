WITH checkout_event AS (
    SELECT s.*, CASE WHEN s.status = 'complete' THEN 'checkout.session.completed'
                    ELSE 'checkout.session.expired' END AS kind
    FROM checkout_sessions s WHERE s.id = $1
)
INSERT INTO outbox_events (id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at)
SELECT $2, s.merchant_id, 'checkout_session', s.id, s.kind,
       json_object(
           'id', $2, 'object', 'event', 'type', s.kind,
           'created', CAST(strftime('%s', $3) AS INTEGER),
           'livemode', json(CASE WHEN s.livemode THEN 'true' ELSE 'false' END),
           'data', json_object('object', json_object(
               'id', s.id, 'object', 'checkout.session', 'mode', 'payment',
               'url', $4 || '/checkout/' || s.public_token, 'status', s.status,
               'payment_status', CASE WHEN s.status = 'complete' THEN 'paid' ELSE 'unpaid' END,
               'settlement_status', p.status, 'payment_id', s.payment_id,
               'created', CAST(strftime('%s', s.created_at) AS INTEGER),
               'expires_at', CAST(strftime('%s', s.expires_at) AS INTEGER),
               'livemode', json(CASE WHEN s.livemode THEN 'true' ELSE 'false' END),
               'client_reference_id', s.client_reference_id,
               'amount_subtotal', s.amount_subtotal, 'amount_total', s.amount_total,
               'currency', s.currency, 'minor_units', s.minor_units, 'metadata', json(s.metadata),
               'quote', json(CASE WHEN s.quote_id IS NOT NULL THEN json_object(
                   'id', s.quote_id, 'network', p.network, 'asset', p.asset,
                   'contract_address', s.quote_contract_address, 'decimals', s.quote_decimals,
                   'rate', s.quote_rate, 'rate_source', s.quote_rate_source,
                   'amount_base_units', p.amount_base_units,
                   'amount', CASE WHEN s.quote_decimals = 0 THEN p.amount_base_units
                       ELSE coalesce(nullif(substr(p.amount_base_units, 1, max(length(p.amount_base_units) - s.quote_decimals, 0)), ''), '0')
                           || '.' || substr(printf('%0*d', s.quote_decimals, 0) || p.amount_base_units, -s.quote_decimals)
                       END,
                   'address', p.receiving_address,
                   'expires_at', substr(p.expires_at, 1, 19) || 'Z',
                   'rate_as_of', CAST(strftime('%s', s.quote_rate_as_of) AS INTEGER),
                   'explorer_url', CASE WHEN NOT EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'demo')
                       THEN CASE p.network
                           WHEN 'tron-mainnet' THEN 'https://tronscan.org/#/transaction/' || t.tx_hash
                           WHEN 'tron-nile' THEN 'https://nile.tronscan.org/#/transaction/' || t.tx_hash
                           WHEN 'base' THEN 'https://basescan.org/tx/0x' || t.tx_hash
                       END END
               ) END)
           ))
       ), $3
FROM checkout_event s
LEFT JOIN payments p ON p.id = s.payment_id
LEFT JOIN chain_transfers t ON t.payment_id = s.payment_id
WHERE NOT EXISTS (
    SELECT 1 FROM outbox_events WHERE aggregate_id = s.id AND event_type = s.kind
)
