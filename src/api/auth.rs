use crate::db::Pool;
use crate::db::query as sql;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use sha2::{Digest, Sha256};

use crate::config::AppEnv;
use crate::payment::MerchantId;

use super::error::ApiError;
use super::state::ApiState;

/// Merchant authenticated by `Authorization: Bearer`.
#[derive(Clone)]
pub struct Merchant {
    pub id: MerchantId,
    scopes: Vec<String>,
}

impl Merchant {
    pub(crate) fn from_dashboard(id: &str) -> Result<Self, ApiError> {
        Ok(Self {
            id: MerchantId::parse(id).map_err(|_| ApiError::Unavailable)?,
            scopes: vec!["*".to_owned()],
        })
    }

    /// # Errors
    ///
    /// Returns forbidden when the key does not include `scope` or `*`.
    pub fn require(&self, scope: &str) -> Result<(), ApiError> {
        if self.scopes.iter().any(|held| held == scope || held == "*") {
            Ok(())
        } else {
            Err(ApiError::Forbidden)
        }
    }
}

impl FromRequestParts<ApiState> for Merchant {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(merchant) = parts.extensions.get::<Self>() {
            return Ok(merchant.clone());
        }
        merchant_from_headers(state, &parts.headers).await
    }
}

/// SHA-256 hex of an API key. The raw key is not stored.
#[must_use]
pub fn api_key_hash(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Inserts a local merchant and API key when `APP_ENV` is not production.
///
/// The raw key is taken from configuration and is not written to the log.
/// A second start with the same key does nothing. Production ignores the value.
///
/// # Errors
///
/// Returns an error when a non-production key is too short or the insert fails.
pub async fn provision_dev_api_key(
    pool: &Pool,
    env: AppEnv,
    raw_key: Option<&str>,
) -> Result<(), ProvisionError> {
    let Some(raw_key) = raw_key else {
        return Ok(());
    };
    if env == AppEnv::Production {
        tracing::warn!("BOOTSTRAP_API_KEY is ignored when APP_ENV is production");
        return Ok(());
    }
    if raw_key.len() < 16
        || raw_key.len() > 128
        || !raw_key.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(ProvisionError::InvalidKey);
    }
    let hash = api_key_hash(raw_key);
    let existing: Option<i32> = sql::query_scalar("SELECT 1 FROM api_keys WHERE key_hash = $1")
        .bind(&hash)
        .fetch_optional(pool)
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "bootstrap api key lookup failed");
            ProvisionError::Database
        })?;
    if existing.is_some() {
        return Ok(());
    }

    let merchant_id = format!("mch_{}", ulid::Ulid::generate());
    let key_id = format!("key_{}", ulid::Ulid::generate());
    let prefix: String = raw_key.chars().take(12).collect();
    let mut tx = pool.begin().await.map_err(|err| {
        tracing::warn!(error = %err, "bootstrap api key transaction failed");
        ProvisionError::Database
    })?;
    sql::query("INSERT INTO merchants (id, name) VALUES ($1, 'Local')")
        .bind(&merchant_id)
        .execute(&mut tx)
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "bootstrap merchant insert failed");
            ProvisionError::Database
        })?;
    sql::query(
        "INSERT INTO api_keys (id, merchant_id, prefix, key_hash, scopes)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&key_id)
    .bind(&merchant_id)
    .bind(prefix)
    .bind(hash)
    .bind(vec![
        "payments:read".to_owned(),
        "payments:write".to_owned(),
        "webhooks:read".to_owned(),
        "webhooks:write".to_owned(),
    ])
    .execute(&mut tx)
    .await
    .map_err(|err| {
        tracing::warn!(error = %err, "bootstrap api key insert failed");
        ProvisionError::Database
    })?;
    tx.commit().await.map_err(|err| {
        tracing::warn!(error = %err, "bootstrap api key commit failed");
        ProvisionError::Database
    })?;
    tracing::info!("development api key is ready");
    Ok(())
}

/// Why a development API key was not stored.
#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    #[error("BOOTSTRAP_API_KEY must be 16 to 128 printable ASCII characters")]
    InvalidKey,
    #[error("could not store the development api key")]
    Database,
}

pub(crate) async fn merchant_from_headers(
    state: &super::state::ApiState,
    headers: &axum::http::HeaderMap,
) -> Result<Merchant, ApiError> {
    let header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let Some(token) = bearer_token(header) else {
        return Err(ApiError::Unauthorized);
    };
    lookup_merchant(&state.pool, token).await
}

fn bearer_token(header: Option<&str>) -> Option<&str> {
    let header = header?;
    let (scheme, token) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || token.contains(' ') {
        return None;
    }
    Some(token)
}

async fn lookup_merchant(pool: &Pool, token: &str) -> Result<Merchant, ApiError> {
    let row: Option<KeyRow> = sql::query_as(
        "SELECT merchant_id, scopes,
                (revoked_at IS NOT NULL OR (expires_at IS NOT NULL AND expires_at <= now())) AS revoked
         FROM api_keys
         WHERE key_hash = $1",
    )
                              .sqlite("SELECT merchant_id, scopes,
                (revoked_at IS NOT NULL OR (expires_at IS NOT NULL AND expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))) AS revoked
         FROM api_keys
         WHERE key_hash = $1")
    .bind(api_key_hash(token))
    .fetch_optional(pool)
    .await
    .map_err(|err| {
        tracing::warn!(error = %err, "api key lookup failed");
        ApiError::Unavailable
    })?;
    let Some(row) = row else {
        return Err(ApiError::Unauthorized);
    };
    if row.revoked {
        return Err(ApiError::Unauthorized);
    }
    let id = MerchantId::parse(&row.merchant_id).map_err(|_| {
        tracing::error!("stored api key merchant id is not canonical");
        ApiError::Unavailable
    })?;
    Ok(Merchant {
        id,
        scopes: row.scopes.0,
    })
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    merchant_id: String,
    scopes: crate::db::query::TextList,
    revoked: bool,
}
