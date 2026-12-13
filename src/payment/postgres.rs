use crate::address::ReceivingAddress;
use crate::db::Pool;
use crate::db::query as sql;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use super::model::{
    Asset, BaseUnits, CheckoutToken, ExternalId, IdempotencyKey, MerchantId, Network, Payment,
    PaymentEvent, PaymentId, PaymentStatus,
};
use super::service::{CreatePaymentOutcome, NewPayment};
use super::store::{PaymentStore, StoreError};

/// Postgres address pool and payments.
///
/// Reservation is one transaction: lock an available address, insert the payment,
/// then mark the address reserved. A unique-constraint race rolls back and reads
/// the committed row, so a conflict does not keep an address.
#[derive(Clone, Debug)]
pub struct PostgresStore {
    pool: Pool,
    scanner_requirement: ScannerRequirement,
}

impl PostgresStore {
    #[must_use]
    pub fn new(pool: impl Into<Pool>) -> Self {
        Self {
            pool: pool.into(),
            scanner_requirement: ScannerRequirement::None,
        }
    }

    pub(crate) fn with_scanner_requirement(mut self, requirement: ScannerRequirement) -> Self {
        self.scanner_requirement = requirement;
        self
    }

    /// Loads one payment owned by `merchant_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Database`] when the query fails and
    /// [`StoreError::Inconsistent`] when a stored row cannot be parsed.
    pub async fn fetch_payment(
        &self,
        merchant_id: &MerchantId,
        payment_id: &PaymentId,
    ) -> Result<Option<Payment>, StoreError> {
        let mut conn = self.pool.acquire().await.map_err(db_err)?;
        load_payment(&mut conn, merchant_id.as_str(), payment_id.as_str()).await
    }

    /// Lists one merchant's payments, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`ListError::UnknownCursor`] when `starting_after` is not one of
    /// this merchant's payments, and [`ListError::Database`] when the query fails.
    pub async fn list_payments(
        &self,
        merchant_id: &MerchantId,
        starting_after: Option<&PaymentId>,
        limit: u32,
        filters: PaymentFilters,
    ) -> Result<PaymentPage, ListError> {
        let limit = limit.clamp(1, 100);
        let network = filters.network.map(Network::as_str);
        let asset = filters.asset.map(Asset::symbol);
        let status = filters.status.map(PaymentStatus::as_str);
        let cursor: Option<(DateTime<Utc>, String)> = if let Some(id) = starting_after {
            let found = sql::query_as(
                "SELECT created_at, id FROM payments WHERE merchant_id = $1 AND id = $2
                   AND ($3::text IS NULL OR network = $3)
                   AND ($4::text IS NULL OR asset = $4)
                   AND ($5::text IS NULL OR status = $5)",
            )
            .sqlite(
                "SELECT created_at, id FROM payments WHERE merchant_id = $1 AND id = $2
                   AND ($3 IS NULL OR network = $3)
                   AND ($4 IS NULL OR asset = $4)
                   AND ($5 IS NULL OR status = $5)",
            )
            .bind(merchant_id.as_str())
            .bind(id.as_str())
            .bind(network)
            .bind(asset)
            .bind(status)
            .fetch_optional(&self.pool)
            .await
            .map_err(list_db)?
            .ok_or(ListError::UnknownCursor)?;
            Some(found)
        } else {
            None
        };
        let rows: Vec<PaymentRow> = sql::query_as(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units::text AS amount_base_units, status,
                    receiving_address::text AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE merchant_id = $1
               AND ($2::text IS NULL OR network = $2)
               AND ($3::text IS NULL OR asset = $3)
               AND ($4::text IS NULL OR status = $4)
               AND ($5::timestamptz IS NULL OR (created_at, id) < ($5, $6))
             ORDER BY created_at DESC, id DESC
             LIMIT $7",
        )
        .sqlite(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units AS amount_base_units, status,
                    receiving_address AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE merchant_id = $1
               AND ($2 IS NULL OR network = $2)
               AND ($3 IS NULL OR asset = $3)
               AND ($4 IS NULL OR status = $4)
               AND ($5 IS NULL OR (created_at, id) < ($5, $6))
             ORDER BY created_at DESC, id DESC
             LIMIT $7",
        )
        .bind(merchant_id.as_str())
        .bind(network)
        .bind(asset)
        .bind(status)
        .bind(cursor.as_ref().map(|(created_at, _)| *created_at))
        .bind(cursor.as_ref().map(|(_, id)| id.as_str()))
        .bind(i64::from(limit) + 1)
        .fetch_all(&self.pool)
        .await
        .map_err(list_db)?;
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let payments = rows
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(parse_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ListError::Database)?;
        Ok(PaymentPage { payments, has_more })
    }

    /// Loads the public checkout view by its unguessable token.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Database`] when the query fails and
    /// [`StoreError::Inconsistent`] when the row cannot be parsed.
    pub async fn fetch_checkout(
        &self,
        token: &CheckoutToken,
    ) -> Result<Option<Payment>, StoreError> {
        let row: Option<PaymentRow> = sql::query_as(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units::text AS amount_base_units, status,
                    receiving_address::text AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE checkout_token = $1",
        )
        .sqlite(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units AS amount_base_units, status,
                    receiving_address AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE checkout_token = $1",
        )
        .bind(token.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        row.map(parse_row).transpose()
    }

    /// Lists this merchant's receiving addresses, oldest import first.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Database`] when the query fails.
    pub async fn list_addresses(
        &self,
        merchant_id: &MerchantId,
        network: Option<Network>,
        state: Option<&str>,
    ) -> Result<Vec<AddressRecord>, StoreError> {
        let rows: Vec<AddressRecord> = sql::query_as(
            "SELECT network, address::text AS address, state
             FROM payment_addresses
             WHERE merchant_id = $1
               AND ($2::text IS NULL OR network = $2)
               AND ($3::text IS NULL OR state = $3)
             ORDER BY created_at, id",
        )
        .sqlite(
            "SELECT network, address AS address, state
             FROM payment_addresses
             WHERE merchant_id = $1
               AND ($2 IS NULL OR network = $2)
               AND ($3 IS NULL OR state = $3)
             ORDER BY created_at, id",
        )
        .bind(merchant_id.as_str())
        .bind(network.map(Network::as_str))
        .bind(state)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows)
    }

    /// Imports one batch atomically. Returns true for a replay of the same batch.
    pub(crate) async fn bulk_import_addresses(
        &self,
        merchant_id: &MerchantId,
        key: &IdempotencyKey,
        network: Network,
        addresses: &[ReceivingAddress],
    ) -> Result<bool, BulkImportError> {
        let normalized: Vec<_> = addresses.iter().map(ReceivingAddress::as_str).collect();
        let request = serde_json::json!([network.as_str(), normalized]);
        let fingerprint = format!("{:x}", Sha256::digest(request.to_string()));
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        let recorded = sql::query(
            "INSERT INTO idempotency_records
                (merchant_id, scope, idempotency_key, request_hash, status_code, response)
             VALUES ($1, 'addresses.bulk_import', $2, $3, 201, to_jsonb($4::text[]))
             ON CONFLICT (merchant_id, scope, idempotency_key) DO NOTHING",
        )
        .sqlite(
            "INSERT INTO idempotency_records
                (merchant_id, scope, idempotency_key, request_hash, status_code, response)
             VALUES ($1, 'addresses.bulk_import', $2, $3, 201, $4)
             ON CONFLICT (merchant_id, scope, idempotency_key) DO NOTHING",
        )
        .bind(merchant_id.as_str())
        .bind(key.as_str())
        .bind(&fingerprint)
        .bind(&normalized)
        .execute(&mut tx)
        .await
        .map_err(db_err)?;
        if recorded.rows_affected() == 0 {
            let previous: String = sql::query_scalar(
                "SELECT request_hash FROM idempotency_records
                 WHERE merchant_id = $1 AND scope = 'addresses.bulk_import' AND idempotency_key = $2",
            )
            .bind(merchant_id.as_str())
            .bind(key.as_str())
            .fetch_one(&mut tx)
            .await
            .map_err(db_err)?;
            return if previous == fingerprint {
                Ok(true)
            } else {
                Err(BulkImportError::IdempotencyConflict)
            };
        }

        // Lock overlapping imports in a consistent order. Keep original indices for errors.
        let mut entries: Vec<_> = normalized.into_iter().enumerate().collect();
        entries.sort_unstable_by_key(|&(_, address)| address);
        for (index, address) in entries {
            let inserted = sql::query(
                "INSERT INTO payment_addresses (id, merchant_id, network, address, state)
                 VALUES ($1, $2, $3, $4, 'available')
                 ON CONFLICT (network, address) DO NOTHING",
            )
            .bind(format!("adr_{}", ulid::Ulid::generate()))
            .bind(merchant_id.as_str())
            .bind(network.as_str())
            .bind(address)
            .execute(&mut tx)
            .await
            .map_err(db_err)?;
            if inserted.rows_affected() == 0 {
                return Err(BulkImportError::AddressExists(index));
            }
        }
        tx.commit().await.map_err(db_err)?;
        Ok(false)
    }

    /// Approves or closes a payment that is waiting for a person.
    ///
    /// The address stays out of the pool. Approval writes `payment.succeeded`.
    /// Closing writes `payment.closed`.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError::NotFound`] when the merchant does not own the
    /// payment, [`ResolveError::InvalidStatus`] when it is not
    /// `REVIEW_REQUIRED`, and [`ResolveError::Database`] when Postgres rejects
    /// the update.
    pub async fn resolve_review(
        &self,
        merchant_id: &MerchantId,
        payment_id: &PaymentId,
        action: ReviewAction,
        reason: Option<&str>,
        now: DateTime<Utc>,
        public_base_url: &str,
    ) -> Result<Payment, ResolveError> {
        let mut tx = self.pool.begin().await.map_err(resolve_db)?;
        let row: Option<PaymentRow> = sql::query_as(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units::text AS amount_base_units, status,
                    receiving_address::text AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE merchant_id = $1 AND id = $2
             FOR UPDATE",
        )
        .sqlite(
            "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                    amount_base_units AS amount_base_units, status,
                    receiving_address AS receiving_address, checkout_token,
                    expires_at, created_at, updated_at, success_url
             FROM payments
             WHERE merchant_id = $1 AND id = $2",
        )
        .bind(merchant_id.as_str())
        .bind(payment_id.as_str())
        .fetch_optional(&mut tx)
        .await
        .map_err(resolve_db)?;
        let Some(row) = row else {
            return Err(ResolveError::NotFound);
        };
        let status = PaymentStatus::parse(&row.status).ok_or(ResolveError::Database)?;
        let event = match action {
            ReviewAction::Approve => PaymentEvent::ReconciledApproval,
            ReviewAction::Close => PaymentEvent::ExplicitResolution,
        };
        let next = status
            .transition(event)
            .map_err(|_| ResolveError::InvalidStatus)?;
        let event_type = match action {
            ReviewAction::Approve => "payment.succeeded",
            ReviewAction::Close => "payment.closed",
        };
        let resolution = match action {
            ReviewAction::Approve => "approved",
            ReviewAction::Close => "closed",
        };
        sql::query(
            "UPDATE payments SET status = $2, updated_at = $3, review_resolution_reason = $5
             WHERE id = $1 AND status = $4",
        )
        .bind(&row.id)
        .bind(next.as_str())
        .bind(now)
        .bind(status.as_str())
        .bind(reason)
        .execute(&mut tx)
        .await
        .map_err(resolve_db)?;
        sql::query(
            "UPDATE payment_addresses SET state = 'used'
             WHERE state = 'reserved' AND (network, address) = (
                 SELECT network, receiving_address FROM payments WHERE id = $1
             )",
        )
        .bind(&row.id)
        .execute(&mut tx)
        .await
        .map_err(resolve_db)?;
        sql::query(
            "UPDATE payment_reviews
             SET resolution = $2, resolved_at = $3
             WHERE payment_id = $1 AND resolved_at IS NULL",
        )
        .bind(&row.id)
        .bind(resolution)
        .bind(now)
        .execute(&mut tx)
        .await
        .map_err(resolve_db)?;
        let payload = serde_json::json!({
            "id": format!("evt_{}", ulid::Ulid::generate()),
            "type": event_type,
            "created_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "data": {
                "id": row.id,
                "status": next.as_str(),
                "network": row.network,
                "asset": row.asset,
                "amount_base_units": row.amount_base_units,
                "address": row.receiving_address,
                "expires_at": row.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "checkout_url": format!(
                    "{}/checkout/{}",
                    public_base_url.trim_end_matches('/'),
                    row.checkout_token
                ),
            }
        });
        sql::query(
            "INSERT INTO outbox_events (
                id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at
             )
             SELECT $1, $2, 'payment', $3, $4, $5::jsonb, $6
             WHERE NOT EXISTS (
                SELECT 1 FROM outbox_events WHERE aggregate_id = $3 AND event_type = $4
             )",
        )
        .sqlite(
            "INSERT INTO outbox_events (
                id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at
             )
             SELECT $1, $2, 'payment', $3, $4, $5, $6
             WHERE NOT EXISTS (
                SELECT 1 FROM outbox_events WHERE aggregate_id = $3 AND event_type = $4
             )",
        )
        .bind(payload["id"].as_str().unwrap_or("evt_unknown"))
        .bind(merchant_id.as_str())
        .bind(&row.id)
        .bind(event_type)
        .bind(payload.to_string())
        .bind(now)
        .execute(&mut tx)
        .await
        .map_err(resolve_db)?;
        if next == PaymentStatus::Succeeded {
            crate::db::checkout::transition_payment_session(
                &mut tx,
                &row.id,
                "complete",
                now,
                public_base_url,
            )
            .await
            .map_err(resolve_db)?;
        }
        tx.commit().await.map_err(resolve_db)?;
        let mut conn = self.pool.acquire().await.map_err(resolve_db)?;
        load_payment(&mut conn, merchant_id.as_str(), payment_id.as_str())
            .await
            .map_err(|_| ResolveError::Database)?
            .ok_or(ResolveError::Database)
    }
}

/// Scanner availability required for a new direct payment.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ScannerRequirement {
    None,
    Checkpoint,
    Unavailable,
}

/// Optional restrictions for a merchant's payment list.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaymentFilters {
    pub network: Option<Network>,
    pub asset: Option<Asset>,
    pub status: Option<PaymentStatus>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum BulkImportError {
    #[error("an address was already imported")]
    AddressExists(usize),
    #[error("idempotency key was already used with a different payload")]
    IdempotencyConflict,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One page of merchant payments.
#[derive(Clone, Debug)]
pub struct PaymentPage {
    pub payments: Vec<Payment>,
    pub has_more: bool,
}

/// One imported receiving address.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct AddressRecord {
    pub network: String,
    pub address: String,
    pub state: String,
}

/// How an operator finishes a payment that is in review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewAction {
    /// Accept the payment and emit `payment.succeeded`.
    Approve,
    /// Close the payment without success and emit `payment.closed`.
    Close,
}

/// Why a review decision was not applied.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("payment was not found")]
    NotFound,
    #[error("payment is not waiting for review")]
    InvalidStatus,
    #[error("payment store query failed")]
    Database,
}

fn resolve_db(err: sqlx::Error) -> ResolveError {
    tracing::warn!(error = %err, "payment review update failed");
    ResolveError::Database
}

/// Why a payment list could not be returned.
#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("starting_after is not a payment for this merchant")]
    UnknownCursor,
    #[error("payment store query failed")]
    Database,
}

fn list_db(err: sqlx::Error) -> ListError {
    tracing::warn!(error = %err, "payment list query failed");
    ListError::Database
}

#[async_trait]
impl PaymentStore for PostgresStore {
    async fn import_address(
        &self,
        merchant_id: MerchantId,
        network: Network,
        address: ReceivingAddress,
    ) -> Result<(), StoreError> {
        let id = format!("adr_{}", ulid::Ulid::generate());
        let result = sql::query(
            "INSERT INTO payment_addresses (id, merchant_id, network, address, state)
             VALUES ($1, $2, $3, $4, 'available')",
        )
        .bind(&id)
        .bind(merchant_id.as_str())
        .bind(network.as_str())
        .bind(address.as_str())
        .execute(&self.pool)
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(err)
                if unique_constraint(&err).is_some_and(|name| {
                    name == "payment_addresses_network_address_key"
                        || name.ends_with("payment_addresses.network, payment_addresses.address")
                }) =>
            {
                Err(StoreError::AddressExists)
            }
            Err(err) => Err(db_err(err)),
        }
    }

    async fn create_payment(&self, draft: NewPayment) -> Result<CreatePaymentOutcome, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        // A concurrent replay must wait for the first request even when it took the last address.
        if let crate::db::Transaction::Postgres(tx) = &mut tx {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2, 0))")
                .bind(draft.merchant_id.as_str())
                .bind(draft.idempotency_key.as_str())
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
        }
        if let Some(outcome) = existing_outcome(&mut tx, &draft).await? {
            return Ok(outcome);
        }

        match self.scanner_requirement {
            ScannerRequirement::None => {}
            ScannerRequirement::Unavailable => return Err(StoreError::NetworkUnavailable),
            ScannerRequirement::Checkpoint => {
                let ready: bool = sql::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM scan_cursors WHERE network = $1)",
                )
                .bind(draft.network.as_str())
                .fetch_one(&mut tx)
                .await
                .map_err(db_err)?;
                if !ready {
                    return Err(StoreError::NetworkUnavailable);
                }
            }
        }

        let locked: Option<(String, String)> = sql::query_as(
            "SELECT id, address::text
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
        .bind(draft.merchant_id.as_str())
        .bind(draft.network.as_str())
        .fetch_optional(&mut tx)
        .await
        .map_err(db_err)?;
        let Some((address_id, address)) = locked else {
            return Err(StoreError::EmptyAddressPool);
        };
        let address = ReceivingAddress::parse(draft.network, &address).map_err(|_| {
            tracing::error!(address_id = %address_id, "stored receiving address is invalid");
            StoreError::Inconsistent
        })?;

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
        .bind(draft.id.as_str())
        .bind(draft.merchant_id.as_str())
        .bind(draft.external_id.as_str())
        .bind(draft.idempotency_key.as_str())
        .bind(&draft.fingerprint)
        .bind(draft.network.as_str())
        .bind(draft.asset.symbol())
        .bind(draft.amount.get().to_string())
        .bind(address.as_str())
        .bind(draft.checkout_token.as_str())
        .bind(draft.expires_at)
        .bind(draft.success_url.as_deref())
        .bind(draft.created_at)
        .execute(&mut tx)
        .await;

        if let Err(err) = inserted {
            drop(tx);
            if is_unique_violation(&err) {
                return resolve_unique(&self.pool, &draft).await;
            }
            return Err(db_err(err));
        }

        let reserved = sql::query(
            "UPDATE payment_addresses
             SET state = 'reserved'
             WHERE id = $1 AND state = 'available'",
        )
        .bind(&address_id)
        .execute(&mut tx)
        .await
        .map_err(db_err)?;
        if reserved.rows_affected() != 1 {
            return Err(StoreError::Inconsistent);
        }
        tx.commit().await.map_err(db_err)?;

        Ok(CreatePaymentOutcome::Created(Payment {
            id: draft.id,
            merchant_id: draft.merchant_id,
            external_id: draft.external_id,
            idempotency_key: draft.idempotency_key,
            network: draft.network,
            asset: draft.asset,
            amount: draft.amount,
            status: PaymentStatus::Pending,
            address,
            checkout_token: draft.checkout_token,
            expires_at: draft.expires_at,
            created_at: draft.created_at,
            updated_at: draft.created_at,
            success_url: draft.success_url,
        }))
    }
}

async fn existing_outcome(
    tx: &mut crate::db::Transaction<'_>,
    draft: &NewPayment,
) -> Result<Option<CreatePaymentOutcome>, StoreError> {
    let existing: Option<(String, String)> = sql::query_as(
        "SELECT id, request_hash
         FROM payments
         WHERE merchant_id = $1 AND idempotency_key = $2",
    )
    .bind(draft.merchant_id.as_str())
    .bind(draft.idempotency_key.as_str())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    if let Some((id, hash)) = existing {
        if hash != draft.fingerprint {
            return Err(StoreError::IdempotencyConflict);
        }
        let payment = load_payment(tx, draft.merchant_id.as_str(), &id)
            .await?
            .ok_or(StoreError::Inconsistent)?;
        return Ok(Some(CreatePaymentOutcome::Replay(payment)));
    }

    let external: Option<i32> =
        sql::query_scalar("SELECT 1 FROM payments WHERE merchant_id = $1 AND external_id = $2")
            .bind(draft.merchant_id.as_str())
            .bind(draft.external_id.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_err)?;
    if external.is_some() {
        return Err(StoreError::ExternalIdConflict);
    }
    Ok(None)
}

async fn resolve_unique(
    pool: &Pool,
    draft: &NewPayment,
) -> Result<CreatePaymentOutcome, StoreError> {
    let mut conn = pool.acquire().await.map_err(db_err)?;
    let existing: Option<(String, String)> = sql::query_as(
        "SELECT id, request_hash
         FROM payments
         WHERE merchant_id = $1 AND idempotency_key = $2",
    )
    .bind(draft.merchant_id.as_str())
    .bind(draft.idempotency_key.as_str())
    .fetch_optional(&mut conn)
    .await
    .map_err(db_err)?;
    if let Some((id, hash)) = existing {
        if hash != draft.fingerprint {
            return Err(StoreError::IdempotencyConflict);
        }
        let payment = load_payment(&mut conn, draft.merchant_id.as_str(), &id)
            .await?
            .ok_or(StoreError::Inconsistent)?;
        return Ok(CreatePaymentOutcome::Replay(payment));
    }

    let external: Option<i32> =
        sql::query_scalar("SELECT 1 FROM payments WHERE merchant_id = $1 AND external_id = $2")
            .bind(draft.merchant_id.as_str())
            .bind(draft.external_id.as_str())
            .fetch_optional(&mut conn)
            .await
            .map_err(db_err)?;
    if external.is_some() {
        return Err(StoreError::ExternalIdConflict);
    }
    tracing::error!("unique payment insert did not match idempotency or external id");
    Err(StoreError::Inconsistent)
}

async fn load_payment<'a>(
    conn: impl Into<crate::db::query::Executor<'a>>,
    merchant_id: &str,
    payment_id: &str,
) -> Result<Option<Payment>, StoreError> {
    let row: Option<PaymentRow> = sql::query_as(
        "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                amount_base_units::text AS amount_base_units, status,
                receiving_address::text AS receiving_address, checkout_token,
                expires_at, created_at, updated_at, success_url
         FROM payments
         WHERE merchant_id = $1 AND id = $2",
    )
    .sqlite(
        "SELECT id, merchant_id, external_id, idempotency_key, network, asset,
                amount_base_units AS amount_base_units, status,
                receiving_address AS receiving_address, checkout_token,
                expires_at, created_at, updated_at, success_url
         FROM payments
         WHERE merchant_id = $1 AND id = $2",
    )
    .bind(merchant_id)
    .bind(payment_id)
    .fetch_optional(conn)
    .await
    .map_err(db_err)?;
    row.map(parse_row).transpose()
}

#[derive(sqlx::FromRow)]
struct PaymentRow {
    id: String,
    merchant_id: String,
    external_id: String,
    idempotency_key: String,
    network: String,
    asset: String,
    amount_base_units: String,
    status: String,
    receiving_address: String,
    checkout_token: String,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    success_url: Option<String>,
}

fn parse_row(row: PaymentRow) -> Result<Payment, StoreError> {
    let amount = row
        .amount_base_units
        .parse::<u128>()
        .ok()
        .and_then(|units| BaseUnits::new(units).ok())
        .ok_or_else(|| {
            tracing::error!(payment_id = %row.id, "stored payment amount is invalid");
            StoreError::Inconsistent
        })?;
    let network = Network::from_wire(&row.network).map_err(|_| StoreError::Inconsistent)?;
    Ok(Payment {
        id: PaymentId::parse(&row.id).map_err(|_| StoreError::Inconsistent)?,
        merchant_id: MerchantId::parse(&row.merchant_id).map_err(|_| StoreError::Inconsistent)?,
        external_id: ExternalId::parse(&row.external_id).map_err(|_| StoreError::Inconsistent)?,
        idempotency_key: IdempotencyKey::parse(&row.idempotency_key)
            .map_err(|_| StoreError::Inconsistent)?,
        network,
        asset: Asset::parse(&row.asset).map_err(|_| StoreError::Inconsistent)?,
        amount,
        status: PaymentStatus::parse(&row.status).ok_or(StoreError::Inconsistent)?,
        address: ReceivingAddress::parse(network, &row.receiving_address)
            .map_err(|_| StoreError::Inconsistent)?,
        checkout_token: CheckoutToken::parse(&row.checkout_token)
            .map_err(|_| StoreError::Inconsistent)?,
        expires_at: row.expires_at,
        created_at: row.created_at,
        updated_at: row.updated_at,
        success_url: row.success_url,
    })
}

fn db_err(err: sqlx::Error) -> StoreError {
    tracing::warn!(error = %err, "payment store query failed");
    StoreError::Database
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    unique_constraint(err).is_some()
}

fn unique_constraint(err: &sqlx::Error) -> Option<&str> {
    let db = err.as_database_error()?;
    let code = db.code()?;
    if code == "23505" {
        db.constraint().or_else(|| Some(db.message()))
    } else {
        None
    }
}
