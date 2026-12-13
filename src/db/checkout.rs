use crate::address::ReceivingAddress;
use crate::db::query as sql;
use crate::db::{Pool, Transaction};
use crate::payment::{Asset, Network};
use chrono::{DateTime, Utc};

/// Values already checked by the checkout handler for one receiving-option lock.
pub(crate) struct QuoteAssignment<'a> {
    pub session_id: &'a str,
    pub merchant_id: &'a str,
    pub select_key: &'a str,
    pub request_hash: &'a str,
    pub network: Network,
    pub asset: Asset,
    pub amount_base_units: u128,
    pub expires_at: DateTime<Utc>,
    pub success_url: &'a str,
    pub contract_address: Option<&'a str>,
    pub decimals: i16,
    pub rate: &'a str,
    pub rate_source: &'a str,
    pub rate_as_of: Option<DateTime<Utc>>,
}

/// Why a locked checkout could not reserve an address and quote.
pub(crate) enum AssignError {
    Database(sqlx::Error),
    AddressPoolEmpty,
    ExternalIdConflict,
    InvalidAddress,
    Expired,
}

/// Reserves one address, inserts the payment, and stores the quote in the open transaction.
///
/// # Errors
///
/// Returns [`AssignError::AddressPoolEmpty`] when no address is available,
/// [`AssignError::Expired`] when the session deadline has passed,
/// [`AssignError::ExternalIdConflict`] when the session already has a payment,
/// and [`AssignError::InvalidAddress`] when the stored address fails validation.
pub(crate) async fn assign_receiving_option(
    tx: &mut Transaction<'_>,
    assignment: QuoteAssignment<'_>,
) -> Result<(), AssignError> {
    let locked: Option<(String, String)> = sql::query_as(
        "SELECT id, address
         FROM payment_addresses
         WHERE merchant_id = $1 AND network = $2 AND state = 'available'
         ORDER BY created_at, id
         LIMIT 1
         FOR UPDATE SKIP LOCKED",
    )
    .sqlite(
        "SELECT id, address
         FROM payment_addresses
         WHERE merchant_id = $1 AND network = $2 AND state = 'available'
         ORDER BY created_at, id
         LIMIT 1",
    )
    .bind(assignment.merchant_id)
    .bind(assignment.network.as_str())
    .fetch_optional(&mut *tx)
    .await
    .map_err(AssignError::Database)?;
    let Some((address_id, address)) = locked else {
        return Err(AssignError::AddressPoolEmpty);
    };
    let address = ReceivingAddress::parse(assignment.network, &address)
        .map_err(|_| AssignError::InvalidAddress)?;
    let now = Utc::now();
    if assignment.expires_at <= now {
        return Err(AssignError::Expired);
    }
    let payment_id = format!("pay_{}", ulid::Ulid::generate());
    let checkout_token = format!("cs_{}", uuid::Uuid::new_v4().simple());
    let quote_id = format!("qt_{}", ulid::Ulid::generate());
    let inserted = sql::query(
        "INSERT INTO payments (
            id, merchant_id, external_id, idempotency_key, request_hash,
            network, asset, amount_base_units, status, receiving_address,
            checkout_token, expires_at, success_url, created_at, updated_at
         ) VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8::numeric, 'PENDING', $9,
            $10, $11, $12, $13, $13
         )",
    )
    .sqlite(
        "INSERT INTO payments (
            id, merchant_id, external_id, idempotency_key, request_hash,
            network, asset, amount_base_units, status, receiving_address,
            checkout_token, expires_at, success_url, created_at, updated_at
         ) VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8, 'PENDING', $9,
            $10, $11, $12, $13, $13
         )",
    )
    .bind(&payment_id)
    .bind(assignment.merchant_id)
    .bind(assignment.session_id)
    .bind(format!("session-select:{}", assignment.session_id))
    .bind(assignment.request_hash)
    .bind(assignment.network.as_str())
    .bind(assignment.asset.symbol())
    .bind(assignment.amount_base_units.to_string())
    .bind(address.as_str())
    .bind(&checkout_token)
    .bind(assignment.expires_at)
    .bind(assignment.success_url)
    .bind(now)
    .execute(&mut *tx)
    .await;
    if let Err(err) = inserted {
        if external_id_conflict(&err) {
            return Err(AssignError::ExternalIdConflict);
        }
        return Err(AssignError::Database(err));
    }
    let reserved = sql::query(
        "UPDATE payment_addresses SET state = 'reserved'
         WHERE id = $1 AND state = 'available'",
    )
    .bind(&address_id)
    .execute(&mut *tx)
    .await
    .map_err(AssignError::Database)?;
    if reserved.rows_affected() != 1 {
        return Err(AssignError::Database(sqlx::Error::RowNotFound));
    }
    sql::query(
        "UPDATE checkout_sessions
         SET payment_id = $2, select_idempotency_key = $3, select_request_hash = $4,
             quote_id = $5, quote_contract_address = $6, quote_decimals = $7,
             quote_rate = $8, quote_rate_source = $9, quote_rate_as_of = $10
         WHERE id = $1",
    )
    .bind(assignment.session_id)
    .bind(&payment_id)
    .bind(assignment.select_key)
    .bind(assignment.request_hash)
    .bind(&quote_id)
    .bind(assignment.contract_address)
    .bind(assignment.decimals)
    .bind(assignment.rate)
    .bind(assignment.rate_source)
    .bind(assignment.rate_as_of)
    .execute(&mut *tx)
    .await
    .map_err(AssignError::Database)?;
    Ok(())
}

fn external_id_conflict(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .filter(|db| db.is_unique_violation())
        .is_some_and(|db| {
            db.constraint()
                .unwrap_or_else(|| db.message())
                .contains("external_id")
        })
}

/// Persists Checkout state and its event in the payment's transaction.
pub(crate) async fn transition_payment_session(
    tx: &mut Transaction<'_>,
    payment_id: &str,
    status: &str,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), sqlx::Error> {
    let ids: Vec<String> = sql::query_scalar(
        "UPDATE checkout_sessions SET status = $2
         WHERE payment_id = $1
           AND (status = 'open' OR (status = 'expired' AND $2 = 'complete'))
         RETURNING id",
    )
    .bind(payment_id)
    .bind(status)
    .fetch_all(&mut *tx)
    .await?;
    for id in ids {
        enqueue_session_event(tx, &id, now, public_base_url).await?;
    }
    Ok(())
}

/// Expires sessions with no payment. Selected sessions use the payment scanner's
/// deadline so a finalized transfer mined before expiry can still settle.
///
/// # Errors
///
/// Returns the database error if expiration or event creation fails.
pub async fn expire_unselected_sessions(
    pool: &Pool,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let ids: Vec<String> = sql::query_scalar(
        "UPDATE checkout_sessions SET status = 'expired'
         WHERE status = 'open' AND payment_id IS NULL AND id IN (
             SELECT id FROM checkout_sessions
             WHERE status = 'open' AND payment_id IS NULL AND expires_at <= $1
             ORDER BY expires_at, id LIMIT 100
         ) RETURNING id",
    )
    .bind(now)
    .fetch_all(&mut tx)
    .await?;
    for id in ids {
        enqueue_session_event(&mut tx, &id, now, public_base_url).await?;
    }
    tx.commit().await
}

pub(crate) async fn enqueue_session_event(
    tx: &mut Transaction<'_>,
    id: &str,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), sqlx::Error> {
    let event_id = format!("evt_{}", ulid::Ulid::generate());
    sql::query(
        "INSERT INTO outbox_events (
            id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at
         )
         SELECT $2, s.merchant_id, 'checkout_session', s.id, event.kind,
                jsonb_build_object(
                    'id', $2::text, 'object', 'event', 'type', event.kind,
                    'created', floor(extract(epoch from $3::timestamptz))::bigint,
                    'livemode', s.livemode,
                    'data', jsonb_build_object('object', jsonb_build_object(
                        'id', s.id, 'object', 'checkout.session', 'mode', 'payment',
                        'url', $4::text || '/checkout/' || s.public_token,
                        'status', s.status,
                        'payment_status', CASE WHEN s.status = 'complete' THEN 'paid' ELSE 'unpaid' END,
                        'settlement_status', p.status, 'payment_id', s.payment_id,
                        'created', floor(extract(epoch from s.created_at))::bigint,
                        'expires_at', floor(extract(epoch from s.expires_at))::bigint,
                        'livemode', s.livemode, 'client_reference_id', s.client_reference_id,
                        'amount_subtotal', s.amount_subtotal, 'amount_total', s.amount_total,
                        'currency', s.currency, 'minor_units', s.minor_units, 'metadata', s.metadata,
                        'quote', CASE WHEN s.quote_id IS NOT NULL THEN jsonb_build_object(
                                'id', s.quote_id, 'network', p.network, 'asset', p.asset,
                                'contract_address', s.quote_contract_address, 'decimals', s.quote_decimals,
                                'rate', s.quote_rate, 'rate_source', s.quote_rate_source,
                                'amount_base_units', p.amount_base_units::text,
                                'amount', CASE WHEN s.quote_decimals = 0 THEN p.amount_base_units::text
                                    ELSE coalesce(nullif(left(p.amount_base_units::text, -s.quote_decimals), ''), '0')
                                        || '.' || lpad(right(p.amount_base_units::text, s.quote_decimals), s.quote_decimals, '0')
                                    END,
                                'address', p.receiving_address,
                                'expires_at', to_char(p.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                                'rate_as_of', floor(extract(epoch FROM s.quote_rate_as_of))::bigint,
                                'explorer_url', CASE WHEN NOT EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'demo')
                                    THEN checkout_explorer_url(p.network, t.tx_hash) END)
                            END
                    ))
                ), $3
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         LEFT JOIN chain_transfers t ON t.payment_id = s.payment_id
         CROSS JOIN LATERAL (SELECT CASE WHEN s.status = 'complete'
            THEN 'checkout.session.completed' ELSE 'checkout.session.expired' END AS kind) event
         WHERE s.id = $1 AND NOT EXISTS (
            SELECT 1 FROM outbox_events WHERE aggregate_id = s.id AND event_type = event.kind
         )",
    )
    .sqlite(include_str!("sqlite_checkout_event.sql"))
    .bind(id)
    .bind(event_id)
    .bind(now)
    .bind(public_base_url.trim_end_matches('/'))
    .execute(&mut *tx)
    .await?;
    Ok(())
}
