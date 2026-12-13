use crate::db::query as sql;
use axum::Json;
use axum::extract::{
    Path, Query, State,
    rejection::{JsonRejection, QueryRejection},
};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::auth::{Merchant, api_key_hash};
use crate::api::state::ApiState;
use crate::api::v1error::V1Error;
use crate::config::AppEnv;

use super::auth::{SCOPES, random_token};
use super::db_error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateKey {
    name: String,
    scopes: Vec<String>,
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct KeyQuery {
    active: Option<bool>,
    starting_after: Option<String>,
    limit: Option<u16>,
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: String,
    prefix: String,
    name: String,
    scopes: crate::db::query::TextList,
    created_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl KeyRow {
    fn json(self) -> Value {
        json!({
            "id": self.id, "prefix": self.prefix, "name": self.name, "scopes": self.scopes,
            "created_at": self.created_at.timestamp(),
            "expires_at": self.expires_at.map(|value| value.timestamp()),
            "revoked_at": self.revoked_at.map(|value| value.timestamp())
        })
    }
}

pub(super) async fn create_key(
    State(state): State<ApiState>,
    merchant: Merchant,
    body: Result<Json<CreateKey>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), V1Error> {
    let Json(mut body) = body?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(V1Error::invalid_param(
            "invalid_name",
            "name",
            "enter a key name of 1 to 128 characters",
        ));
    }
    if body.scopes.is_empty()
        || body.scopes.len() > SCOPES.len()
        || body
            .scopes
            .iter()
            .any(|scope| !SCOPES.contains(&scope.as_str()))
    {
        return Err(V1Error::invalid_param(
            "invalid_scopes",
            "scopes",
            "select one or more supported scopes",
        ));
    }
    body.scopes.sort_unstable();
    body.scopes.dedup();
    let expiry = body
        .expires_at
        .map(|value| {
            DateTime::from_timestamp(value, 0)
                .filter(|at| *at > Utc::now())
                .ok_or_else(|| {
                    V1Error::invalid_param(
                        "invalid_expiry",
                        "expires_at",
                        "expiry must be a future Unix timestamp",
                    )
                })
        })
        .transpose()?;
    let environment = match state.app_env {
        AppEnv::Production => "live",
        AppEnv::Demo => "demo",
        _ => "test",
    };
    let raw = format!("sk_{environment}_{}", random_token());
    let row: KeyRow = sql::query_as(
        "INSERT INTO api_keys (id, merchant_id, prefix, name, key_hash, scopes, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id, prefix, name, scopes, created_at, expires_at, revoked_at",
    )
    .bind(format!("key_{}", ulid::Ulid::generate()))
    .bind(merchant.id.as_str())
    .bind(&raw[..16])
    .bind(name)
    .bind(api_key_hash(&raw))
    .bind(body.scopes)
    .bind(expiry)
    .fetch_one(&state.pool)
    .await
    .map_err(db_error)?;
    let mut response = row.json();
    response["key"] = json!(raw);
    Ok((StatusCode::CREATED, Json(response)))
}

pub(super) async fn list_keys(
    State(state): State<ApiState>,
    merchant: Merchant,
    query: Result<Query<KeyQuery>, QueryRejection>,
) -> Result<Json<Value>, V1Error> {
    let Query(query) = query?;
    let limit = usize::from(query.limit.unwrap_or(20).clamp(1, 100));
    let cursor: Option<(DateTime<Utc>, String)> = if let Some(after) = query.starting_after {
        Some(sql::query_as(
            "SELECT created_at, id FROM api_keys WHERE merchant_id = $1 AND id = $2
             AND ($3::boolean IS NULL OR (revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())) = $3)",
        )
             .sqlite("SELECT created_at, id FROM api_keys WHERE merchant_id = $1 AND id = $2
             AND ($3 IS NULL OR (revoked_at IS NULL AND (expires_at IS NULL OR expires_at > (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))) = $3)").bind(merchant.id.as_str()).bind(after).bind(query.active)
            .fetch_optional(&state.pool).await.map_err(db_error)?
            .ok_or_else(|| V1Error::invalid("invalid_cursor", "starting_after was not found"))?)
    } else {
        None
    };
    let (at, id) = cursor.unzip();
    let rows: Vec<KeyRow> = sql::query_as(
        "SELECT id, prefix, name, scopes, created_at, expires_at, revoked_at
         FROM api_keys WHERE merchant_id = $1
           AND ($2::boolean IS NULL OR (revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())) = $2)
           AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4))
         ORDER BY created_at DESC, id DESC LIMIT $5",
    )
                            .sqlite("SELECT id, prefix, name, scopes, created_at, expires_at, revoked_at
         FROM api_keys WHERE merchant_id = $1
           AND ($2 IS NULL OR (revoked_at IS NULL AND (expires_at IS NULL OR expires_at > (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))) = $2)
           AND ($3 IS NULL OR (created_at, id) < ($3, $4))
         ORDER BY created_at DESC, id DESC LIMIT $5").bind(merchant.id.as_str()).bind(query.active).bind(at).bind(id)
        .bind(i64::try_from(limit + 1).unwrap_or(101))
        .fetch_all(&state.pool).await.map_err(db_error)?;
    let has_more = rows.len() > limit;
    let data: Vec<_> = rows.into_iter().take(limit).map(KeyRow::json).collect();
    Ok(Json(
        json!({"object": "list", "data": data, "has_more": has_more}),
    ))
}

pub(super) async fn revoke_key(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    let row: KeyRow = sql::query_as(
        "UPDATE api_keys SET revoked_at = coalesce(revoked_at, now()) WHERE merchant_id = $1 AND id = $2
         RETURNING id, prefix, name, scopes, created_at, expires_at, revoked_at",
    )
                      .sqlite("UPDATE api_keys SET revoked_at = coalesce(revoked_at, (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')) WHERE merchant_id = $1 AND id = $2
         RETURNING id, prefix, name, scopes, created_at, expires_at, revoked_at").bind(merchant.id.as_str()).bind(id).fetch_optional(&state.pool).await.map_err(db_error)?
        .ok_or_else(|| V1Error::not_found("API key was not found"))?;
    Ok(Json(row.json()))
}
