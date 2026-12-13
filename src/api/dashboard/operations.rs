use crate::db::query as sql;
use alloy::primitives::U256;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::address::ReceivingAddress;
use crate::api::auth::Merchant;
use crate::api::sessions::auth_error;
use crate::api::state::ApiState;
use crate::api::v1error::V1Error;
use crate::asset::{Asset, Network, find_pair};
use crate::config::AppEnv;

use super::db_error;

#[derive(Deserialize)]
pub(super) struct OrderQuery {
    q: Option<String>,
    currency: Option<String>,
    reference: Option<String>,
    network: Option<String>,
    asset: Option<String>,
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
    page: Option<u32>,
    limit: Option<u32>,
}

#[derive(sqlx::FromRow, Serialize)]
struct Order {
    id: String,
    reference: String,
    status: String,
    network: Option<String>,
    asset: Option<String>,
    currency: Option<String>,
    amount_total: Option<i64>,
    minor_units: Option<i16>,
    amount_base_units: Option<String>,
    created_at: String,
    received_base_units: Option<String>,
    received_at: Option<String>,
    tx_hash: Option<String>,
}

async fn order_rows(
    state: &ApiState,
    merchant: &Merchant,
    query: OrderQuery,
    limit: i64,
    offset: i64,
) -> Result<Vec<Order>, V1Error> {
    merchant.require("payments:read").map_err(auth_error)?;
    let currency = query.currency.map(|code| code.to_ascii_lowercase());
    if currency
        .as_deref()
        .is_some_and(|code| crate::asset::fiat::pricing_minor_units(code).is_none())
    {
        return Err(V1Error::invalid(
            "invalid_currency",
            "unsupported order currency",
        ));
    }
    let network = query
        .network
        .as_deref()
        .map(Network::from_wire)
        .transpose()
        .map_err(|_| V1Error::invalid("invalid_network", "network is not supported"))?;
    let asset = query
        .asset
        .as_deref()
        .map(Asset::parse)
        .transpose()
        .map_err(|_| V1Error::invalid("invalid_asset", "asset is not supported"))?;
    if query.status.as_deref().is_some_and(|status| {
        !matches!(
            status,
            "OPEN"
                | "PENDING"
                | "CONFIRMING"
                | "SUCCEEDED"
                | "EXPIRED"
                | "REVIEW_REQUIRED"
                | "CLOSED"
        )
    }) {
        return Err(V1Error::invalid(
            "invalid_status",
            "payment status is not supported",
        ));
    }
    if query
        .reference
        .as_ref()
        .is_some_and(|value| value.len() > 128)
    {
        return Err(V1Error::invalid(
            "invalid_reference",
            "merchant order number is too long",
        ));
    }
    let search = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if search.is_some_and(|s| s.chars().count() > 128 || s.contains('\0')) {
        return Err(V1Error::invalid("invalid_search", "invalid order search"));
    }
    let hash = search
        .map(|s| {
            s.strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .unwrap_or(s)
        })
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    let start = filter_date(query.from.as_deref(), false)?;
    let end = filter_date(query.to.as_deref(), true)?;
    if start.zip(end).is_some_and(|(start, end)| start >= end) {
        return Err(V1Error::invalid(
            "invalid_date",
            "from must be on or before to",
        ));
    }
    sql::query_as(
        "SELECT orders.id, reference, status, orders.network::text, orders.asset, currency, amount_total, minor_units,
                t.amount_base_units::text AS received_base_units, t.tx_hash::text AS tx_hash,
                to_char(t.block_timestamp AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS received_at,
                orders.amount_base_units, to_char(placed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS created_at
         FROM (
             SELECT coalesce(s.id, p.id) AS id, coalesce(s.client_reference_id, CASE WHEN s.id IS NULL THEN p.external_id ELSE '' END) AS reference,
                    p.status::text, p.network, p.asset, s.currency, s.amount_total, s.minor_units,
                    p.amount_base_units::text, coalesce(s.created_at, p.created_at) AS placed_at,
                    p.id AS payment_id, p.receiving_address AS address
             FROM payments p LEFT JOIN checkout_sessions s ON s.payment_id = p.id AND s.merchant_id = p.merchant_id
             WHERE p.merchant_id = $1
             UNION ALL
             SELECT s.id, coalesce(s.client_reference_id, ''),
                    CASE WHEN s.status = 'expired' OR s.expires_at <= now() THEN 'EXPIRED' ELSE 'OPEN' END,
                    NULL, NULL, s.currency, s.amount_total, s.minor_units, NULL, s.created_at, NULL, NULL
             FROM checkout_sessions s WHERE s.merchant_id = $1 AND s.payment_id IS NULL
         ) orders LEFT JOIN chain_transfers t ON t.payment_id = orders.payment_id
         WHERE ($2::text IS NULL OR reference = $2)
           AND ($10::text IS NULL OR reference = $10 OR orders.id = $10 OR orders.payment_id = $10
                OR address = $10 OR (orders.network = 'base' AND lower(address) = lower($10))
                OR ($11::text IS NOT NULL AND EXISTS (
                    SELECT 1 FROM chain_transfers t WHERE t.payment_id = orders.payment_id AND t.tx_hash = $11
                )))
           AND ($3::chain_network IS NULL OR orders.network = $3)
           AND ($4::text IS NULL OR orders.asset = $4)
           AND ($12::text IS NULL OR orders.currency = $12)
           AND ($5::text IS NULL OR status = $5)
           AND ($6::timestamptz IS NULL OR placed_at >= $6)
           AND ($7::timestamptz IS NULL OR placed_at < $7)
         ORDER BY placed_at DESC, orders.id DESC LIMIT $8 OFFSET $9",
    )
    .sqlite("SELECT orders.id, reference, status, orders.network, orders.asset, currency, amount_total, minor_units,
                t.amount_base_units AS received_base_units, t.tx_hash,
                (substr(t.block_timestamp, 1, 19) || 'Z') AS received_at,
                orders.amount_base_units, (substr(placed_at, 1, 19) || 'Z') AS created_at
         FROM (
             SELECT coalesce(s.id, p.id) AS id, coalesce(s.client_reference_id, CASE WHEN s.id IS NULL THEN p.external_id ELSE '' END) AS reference,
                    p.status, p.network, p.asset, s.currency, s.amount_total, s.minor_units,
                    p.amount_base_units, coalesce(s.created_at, p.created_at) AS placed_at,
                    p.id AS payment_id, p.receiving_address AS address
             FROM payments p LEFT JOIN checkout_sessions s ON s.payment_id = p.id AND s.merchant_id = p.merchant_id
             WHERE p.merchant_id = $1
             UNION ALL
             SELECT s.id, coalesce(s.client_reference_id, ''),
                    CASE WHEN s.status = 'expired' OR s.expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00') THEN 'EXPIRED' ELSE 'OPEN' END,
                    NULL, NULL, s.currency, s.amount_total, s.minor_units, NULL, s.created_at, NULL, NULL
             FROM checkout_sessions s WHERE s.merchant_id = $1 AND s.payment_id IS NULL
         ) orders LEFT JOIN chain_transfers t ON t.payment_id = orders.payment_id
         WHERE ($2 IS NULL OR reference = $2)
           AND ($10 IS NULL OR reference = $10 OR orders.id = $10 OR orders.payment_id = $10
                OR address = $10 OR (orders.network = 'base' AND lower(address) = lower($10))
                OR ($11 IS NOT NULL AND EXISTS (
                    SELECT 1 FROM chain_transfers t WHERE t.payment_id = orders.payment_id AND t.tx_hash = $11
                )))
           AND ($3 IS NULL OR orders.network = $3)
           AND ($4 IS NULL OR orders.asset = $4)
           AND ($12 IS NULL OR orders.currency = $12)
           AND ($5 IS NULL OR status = $5)
           AND ($6 IS NULL OR placed_at >= $6)
           AND ($7 IS NULL OR placed_at < $7)
         ORDER BY placed_at DESC, orders.id DESC LIMIT $8 OFFSET $9")
    .bind(merchant.id.as_str())
    .bind(query.reference.as_deref().map(str::trim).filter(|value| !value.is_empty()))
    .bind(network.map(Network::as_str))
    .bind(asset.map(Asset::symbol))
    .bind(query.status)
    .bind(start)
    .bind(end)
    .bind(limit)
    .bind(offset)
    .bind(search)
    .bind(hash)
    .bind(currency)
    .fetch_all(&state.pool)
    .await.map_err(db_error)
}

fn filter_date(value: Option<&str>, end: bool) -> Result<Option<DateTime<Utc>>, V1Error> {
    value
        .map(|value| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .ok()
                .and_then(|date| if end { date.succ_opt() } else { Some(date) })
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .map(|date| date.and_utc())
                .ok_or_else(|| V1Error::invalid("invalid_date", "use a date in YYYY-MM-DD format"))
        })
        .transpose()
}

pub(super) async fn orders(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<OrderQuery>,
) -> Result<Json<Value>, V1Error> {
    let page = query.page.unwrap_or(1).clamp(1, 2000);
    let limit = query.limit.unwrap_or(50).clamp(1, 50);
    let mut rows = order_rows(
        &state,
        &merchant,
        query,
        i64::from(limit + 1),
        i64::from(page - 1) * i64::from(limit),
    )
    .await?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(Json(json!({"data": rows, "has_more": has_more})))
}

pub(super) async fn orders_csv(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<OrderQuery>,
) -> Result<Response, V1Error> {
    let rows = order_rows(&state, &merchant, query, 10_001, 0).await?;
    if rows.len() > 10_000 {
        return Err(V1Error::invalid(
            "export_limit",
            "narrow the filters to export up to 10,000 orders",
        ));
    }
    let mut csv = String::from(
        "\u{feff}id,merchant_order_number,status,network,asset,currency,amount_hundredths,amount_base_units,created_at_utc,amount_minor_units,minor_units,received_base_units,received_at_utc,tx_hash\r\n",
    );
    for order in rows {
        let total = order
            .amount_total
            .map(|value| value.to_string())
            .unwrap_or_default();
        let precision = order
            .minor_units
            .map(|value| value.to_string())
            .unwrap_or_default();
        let cells: [&str; 14] = [
            &order.id,
            &order.reference,
            &order.status,
            order.network.as_deref().unwrap_or_default(),
            order.asset.as_deref().unwrap_or_default(),
            order.currency.as_deref().unwrap_or_default(),
            if order.minor_units == Some(2) {
                total.as_str()
            } else {
                ""
            },
            order.amount_base_units.as_deref().unwrap_or_default(),
            &order.created_at,
            &total,
            &precision,
            order.received_base_units.as_deref().unwrap_or_default(),
            order.received_at.as_deref().unwrap_or_default(),
            order.tx_hash.as_deref().unwrap_or_default(),
        ];
        csv.push_str(&cells.map(csv_cell).join(","));
        csv.push_str("\r\n");
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=crabpay-orders.csv",
            ),
        ],
        csv,
    )
        .into_response())
}

fn csv_cell(value: &str) -> String {
    let prefix = if value.trim_start().starts_with(['=', '+', '-', '@'])
        || value.starts_with(['\t', '\r', '\n'])
    {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

#[derive(sqlx::FromRow, Serialize)]
struct Receipt {
    day: String,
    network: String,
    asset: String,
    count: i64,
    amount_base_units: String,
}

#[derive(Deserialize)]
pub(super) struct Period {
    range: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

pub(super) async fn trend(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(period): Query<Period>,
) -> Result<Json<Value>, V1Error> {
    merchant.require("payments:read").map_err(auth_error)?;
    let now = Utc::now();
    let today = now.date_naive();
    let midnight = today.and_time(chrono::NaiveTime::MIN).and_utc();
    let tomorrow = midnight + chrono::TimeDelta::days(1);
    let (start, end) = match period.range.as_deref() {
        Some("today") => (midnight, tomorrow),
        Some("yesterday") => (midnight - chrono::TimeDelta::days(1), midnight),
        Some("month") => (
            midnight - chrono::TimeDelta::days(i64::from(chrono::Datelike::day0(&today))),
            tomorrow,
        ),
        Some("7") => (tomorrow - chrono::TimeDelta::days(7), tomorrow),
        Some("30") => (tomorrow - chrono::TimeDelta::days(30), tomorrow),
        None => {
            let end = filter_date(period.to.as_deref(), true)?.unwrap_or(tomorrow);
            (
                filter_date(period.from.as_deref(), false)?
                    .unwrap_or(end - chrono::TimeDelta::days(30)),
                end,
            )
        }
        _ => return Err(V1Error::invalid("invalid_period", "Unsupported period")),
    };
    if start >= end
        || end - start > chrono::TimeDelta::days(366)
        || (end - chrono::TimeDelta::days(1)).date_naive() > today
    {
        return Err(V1Error::invalid(
            "invalid_period",
            "Choose up to 366 days ending no later than today.",
        ));
    }
    let stats: (i64,i64,i64,i64) = sql::query_as(
        "SELECT count(*),count(CASE WHEN status='SUCCEEDED' THEN 1 END),
         count(CASE WHEN status IN ('OPEN','PENDING','CONFIRMING') THEN 1 END),
         count(CASE WHEN status='EXPIRED' THEN 1 END)
         FROM (
            SELECT CAST(p.status AS TEXT) AS status FROM payments p
            LEFT JOIN checkout_sessions s ON s.payment_id=p.id AND s.merchant_id=p.merchant_id
            WHERE p.merchant_id=$1 AND coalesce(s.created_at,p.created_at)>=$2 AND coalesce(s.created_at,p.created_at)<$3
            UNION ALL
            SELECT CASE WHEN status='expired' OR expires_at<=$4 THEN 'EXPIRED' ELSE 'OPEN' END
            FROM checkout_sessions WHERE merchant_id=$1 AND payment_id IS NULL AND created_at>=$2 AND created_at<$3
         ) orders")
        .bind(merchant.id.as_str()).bind(start).bind(end).bind(now)
        .fetch_one(&state.pool).await.map_err(db_error)?;
    // Measure creation to settlement for the same order cohort as the success rate.
    let average_seconds: Option<i64> = sql::query_scalar(
        "SELECT CAST(round(avg(extract(epoch FROM p.updated_at - coalesce(s.created_at,p.created_at)))) AS BIGINT)
         FROM payments p LEFT JOIN checkout_sessions s ON s.payment_id=p.id AND s.merchant_id=p.merchant_id
         WHERE p.merchant_id=$1 AND p.status='SUCCEEDED'
           AND coalesce(s.created_at,p.created_at)>=$2 AND coalesce(s.created_at,p.created_at)<$3")
        .sqlite("SELECT CAST(round(avg(unixepoch(p.updated_at) - unixepoch(coalesce(s.created_at,p.created_at)))) AS INTEGER)
         FROM payments p LEFT JOIN checkout_sessions s ON s.payment_id=p.id AND s.merchant_id=p.merchant_id
         WHERE p.merchant_id=$1 AND p.status='SUCCEEDED'
           AND coalesce(s.created_at,p.created_at)>=$2 AND coalesce(s.created_at,p.created_at)<$3")
        .bind(merchant.id.as_str()).bind(start).bind(end)
        .fetch_one(&state.pool).await.map_err(db_error)?;
    let rows = if matches!(&state.pool, crate::db::Pool::Sqlite(_)) {
        sqlite_receipts(&state.pool, merchant.id.as_str(), start, end)
            .await
            .map_err(db_error)?
    } else {
        sql::query_as(
        "SELECT (p.updated_at AT TIME ZONE 'UTC')::date::text AS day, p.network::text, p.asset,
                count(*) AS count, sum(coalesce(t.amount_base_units, p.amount_base_units))::text AS amount_base_units
         FROM payments p LEFT JOIN chain_transfers t ON t.payment_id = p.id
         WHERE p.merchant_id = $1 AND p.status = 'SUCCEEDED'
           AND p.updated_at >= $2 AND p.updated_at < $3
         GROUP BY day, p.network, p.asset ORDER BY day, p.network, p.asset",
    ).bind(merchant.id.as_str()).bind(start).bind(end).fetch_all(&state.pool).await.map_err(db_error)?
    };
    let (needs_review, paid, checkout, webhook): (i64, bool, Option<String>, bool) = sql::query_as(
        "SELECT
           (SELECT count(*) FROM payments WHERE merchant_id = $1 AND status = 'REVIEW_REQUIRED'),
           EXISTS (SELECT 1 FROM payments WHERE merchant_id = $1 AND status = 'SUCCEEDED'),
           (SELECT id FROM checkout_sessions WHERE merchant_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1),
           EXISTS (SELECT 1 FROM webhook_endpoints WHERE merchant_id = $1 AND enabled)",
    )
    .bind(merchant.id.as_str())
    .fetch_one(&state.pool)
    .await
    .map_err(db_error)?;
    Ok(Json(json!({
        "data": rows,
        "today": today.to_string(),
        "from": start.date_naive().to_string(), "to": (end-chrono::TimeDelta::days(1)).date_naive().to_string(),
        "orders": {"total":stats.0,"paid":stats.1,"pending":stats.2,"expired":stats.3,"average_seconds":average_seconds},
        "needs_review": needs_review,
        "setup": {"has_receipts": paid, "last_checkout": checkout, "has_webhook": webhook},
    })))
}

// SQLite SUM coerces decimal text to a machine integer or float.
async fn sqlite_receipts(
    pool: &crate::db::Pool,
    merchant: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<Receipt>, sqlx::Error> {
    let rows: Vec<(String, String, String, i64, String)> = sql::query_as(
        "SELECT substr(p.updated_at, 1, 10) AS day, p.network, p.asset, count(*),
                json_group_array(coalesce(t.amount_base_units, p.amount_base_units))
         FROM payments p LEFT JOIN chain_transfers t ON t.payment_id = p.id
         WHERE p.merchant_id = $1 AND p.status = 'SUCCEEDED'
           AND p.updated_at >= $2 AND p.updated_at < $3
         GROUP BY day, p.network, p.asset ORDER BY day, p.network, p.asset",
    )
    .bind(merchant)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|(day, network, asset, count, amounts)| {
            let amounts: Vec<&str> =
                serde_json::from_str(&amounts).map_err(|err| sqlx::Error::Decode(err.into()))?;
            let amount_base_units = amounts
                .into_iter()
                .try_fold(U256::ZERO, |total, value| {
                    value.parse::<U256>().map(|amount| total + amount)
                })
                .map_err(|err| sqlx::Error::Decode(err.into()))?
                .to_string();
            Ok(Receipt {
                day,
                network,
                asset,
                count,
                amount_base_units,
            })
        })
        .collect()
}

#[derive(Deserialize)]
pub(super) struct AddressUpdate {
    network: String,
    address: String,
    enabled: bool,
}

pub(super) async fn update_address(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(input): Json<AddressUpdate>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    let network = Network::from_wire(&input.network)
        .map_err(|_| V1Error::invalid("invalid_network", "network is not supported"))?;
    let address = ReceivingAddress::parse(network, &input.address)
        .map_err(|_| V1Error::invalid("invalid_address", "address is invalid"))?;
    let updated = sql::query(
        "UPDATE payment_addresses SET state = $4
         WHERE merchant_id = $1 AND network = $2 AND address = $3 AND state IN ('available', 'disabled')",
    )
    .bind(merchant.id.as_str()).bind(network.as_str()).bind(address.as_str())
    .bind(if input.enabled { "available" } else { "disabled" })
    .execute(&state.pool).await.map_err(db_error)?;
    if updated.rows_affected() == 0 {
        return Err(V1Error::conflict(
            "address_unavailable",
            "only an idle address owned by this merchant can be changed",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(sqlx::FromRow, Serialize)]
struct RateSettings {
    enabled: bool,
    currency: String,
    network: String,
    asset: String,
    mode: String,
    rate_num: Option<String>,
    rate_den: Option<String>,
    refresh_status: Option<String>,
    market_num: Option<String>,
    market_den: Option<String>,
    #[serde(serialize_with = "quote_time")]
    as_of: Option<DateTime<Utc>>,
}

fn quote_time<S: serde::Serializer>(
    time: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    time.map(|value| value.to_rfc3339()).serialize(serializer)
}

pub(super) async fn rates(
    State(state): State<ApiState>,
    merchant: Merchant,
) -> Result<Json<Value>, V1Error> {
    let rows: Vec<RateSettings> = sql::query_as(
        "SELECT r.enabled, r.currency, CAST(r.network AS TEXT) AS network, r.asset, r.mode,
                CAST(r.rate_num AS TEXT) AS rate_num, CAST(r.rate_den AS TEXT) AS rate_den,
                f.status AS refresh_status, CAST(m.rate_num AS TEXT) AS market_num, CAST(m.rate_den AS TEXT) AS market_den,
                CASE WHEN r.mode = 'fixed' THEN r.updated_at ELSE m.as_of END AS as_of
         FROM merchant_rates r
         LEFT JOIN market_rates m ON r.enabled AND r.mode = 'automatic' AND m.asset = r.asset
            AND m.currency = CASE WHEN r.currency = 'usdc' THEN 'usd' ELSE r.currency END
         LEFT JOIN market_refresh f ON r.enabled AND r.mode = 'automatic' AND f.checked_at >= r.updated_at
            AND f.currency = CASE WHEN r.currency = 'usdc' THEN 'usd' ELSE r.currency END
         WHERE r.merchant_id = $1 ORDER BY r.currency, r.network, r.asset",
    )
    .bind(merchant.id.as_str())
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    let settings: Vec<(String,String,bool)> = sql::query_as(
        "SELECT CAST(network AS TEXT), asset, enabled FROM merchant_receiving_options WHERE merchant_id = $1"
    ).bind(merchant.id.as_str()).fetch_all(&state.pool).await.map_err(db_error)?;
    let receiving = crate::asset::launch_pairs()
        .iter()
        .map(|pair| {
            let name = format!("{}/{}", pair.network.as_str(), pair.asset.symbol());
            let enabled = settings
                .iter()
                .find(|(network, asset, _)| {
                    network == pair.network.as_str() && asset == pair.asset.symbol()
                })
                .map_or(state.app_env == AppEnv::Demo || name != "base/USDT", |s| {
                    s.2
                });
            (name, enabled)
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    Ok(Json(
        json!({"data": rows, "receiving":receiving, "checked_at": Utc::now().to_rfc3339()}),
    ))
}

pub(super) async fn set_receiving(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(changes): Json<std::collections::BTreeMap<String, bool>>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    for (name, enabled) in changes {
        let pair = crate::asset::launch_pairs()
            .iter()
            .find(|pair| name == format!("{}/{}", pair.network.as_str(), pair.asset.symbol()))
            .ok_or_else(|| V1Error::invalid("invalid_pair", "Unsupported receiving option"))?;
        sql::query(
            "INSERT INTO merchant_receiving_options (merchant_id,network,asset,enabled)
            VALUES ($1,$2,$3,$4)
            ON CONFLICT (merchant_id,network,asset) DO UPDATE SET enabled = excluded.enabled",
        )
        .bind(merchant.id.as_str())
        .bind(pair.network.as_str())
        .bind(pair.asset.symbol())
        .bind(enabled)
        .execute(&mut tx)
        .await
        .map_err(db_error)?;
    }
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CurrencyUpdate {
    changes: std::collections::BTreeMap<String, bool>,
}

pub(super) async fn update_currencies(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(input): Json<CurrencyUpdate>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    if input
        .changes
        .keys()
        .any(|code| code == "usdc" || crate::asset::fiat::pricing_minor_units(code).is_none())
    {
        return Err(V1Error::invalid(
            "invalid_currency",
            "Select a supported fiat currency",
        ));
    }
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    for (code, enabled) in input.changes {
        if enabled {
            // Preserve fixed overrides and their original quote timestamps on reactivation.
            for pair in crate::asset::launch_pairs() {
                sql::query("INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode)
                    VALUES ($1, $2, $3, $4, 'automatic')
                    ON CONFLICT (merchant_id, currency, network, asset) DO UPDATE SET enabled = TRUE")
                    .bind(merchant.id.as_str()).bind(code.as_str()).bind(pair.network.as_str())
                    .bind(pair.asset.symbol()).execute(&mut tx).await.map_err(db_error)?;
            }
        } else {
            sql::query("UPDATE merchant_rates SET enabled = FALSE WHERE merchant_id = $1 AND currency = $2")
                .bind(merchant.id.as_str()).bind(code).execute(&mut tx).await.map_err(db_error)?;
        }
    }
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct RateUpdate {
    mode: String,
    rate_num: Option<String>,
    rate_den: Option<String>,
}

pub(super) async fn set_rate(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path((currency, network, asset)): Path<(String, String, String)>,
    Json(input): Json<RateUpdate>,
) -> Result<StatusCode, V1Error> {
    set_rates(
        State(state),
        merchant,
        Json(RateBatch {
            currency,
            asset,
            networks: vec![network],
            rate: input,
        }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RateBatch {
    currency: String,
    asset: String,
    networks: Vec<String>,
    rate: RateUpdate,
}

pub(super) async fn set_rates(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(batch): Json<RateBatch>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    let RateBatch {
        currency,
        asset,
        networks,
        rate: input,
    } = batch;
    let invalid = || {
        V1Error::invalid(
            "invalid_pair",
            "choose supported networks, asset and currency",
        )
    };
    if networks.is_empty()
        || networks.len() > crate::asset::launch_pairs().len()
        || crate::asset::fiat::pricing_minor_units(&currency).is_none()
    {
        return Err(invalid());
    }
    let asset = Asset::parse(&asset).map_err(|_| invalid())?;
    // Validate every target before writing and lock rows in a consistent order.
    let mut targets = std::collections::BTreeSet::new();
    for name in &networks {
        let network = Network::from_wire(name).map_err(|_| invalid())?;
        if find_pair(network, asset).is_none() || !targets.insert(network.as_str()) {
            return Err(invalid());
        }
    }
    let merchant = merchant.id.as_str();
    let parse = |value: Option<String>| {
        value
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0)
    };
    let (num, den) = match input.mode.as_str() {
        "default" | "automatic" => (None, None),
        "fixed" => {
            let num = parse(input.rate_num);
            let den = parse(input.rate_den);
            if num.is_none() || den.is_none() {
                return Err(V1Error::invalid(
                    "invalid_rate",
                    "fixed rates require two positive integers",
                ));
            }
            (num, den)
        }
        _ => {
            return Err(V1Error::invalid(
                "invalid_mode",
                "mode must be default, fixed, or automatic",
            ));
        }
    };
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    for network in targets {
        if input.mode == "default" {
            sql::query("DELETE FROM merchant_rates WHERE merchant_id = $1 AND currency = $2 AND network = $3 AND asset = $4")
                .bind(merchant).bind(currency.as_str()).bind(network).bind(asset.symbol())
                .execute(&mut tx).await.map_err(db_error)?;
            continue;
        }
        sql::query(
            "INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode, rate_num, rate_den)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (merchant_id, currency, network, asset) DO UPDATE
             SET enabled = TRUE, mode = $5, rate_num = $6, rate_den = $7, updated_at = now()",
        )
        .sqlite("INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode, rate_num, rate_den)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (merchant_id, currency, network, asset) DO UPDATE
             SET enabled = TRUE, mode = $5, rate_num = $6, rate_den = $7, updated_at = (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')")
        .bind(merchant).bind(currency.as_str()).bind(network).bind(asset.symbol())
            .bind(input.mode.as_str()).bind(num).bind(den).execute(&mut tx).await.map_err(db_error)?;
    }
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn telegram(
    State(state): State<ApiState>,
    merchant: Merchant,
) -> Result<Json<Value>, V1Error> {
    let chat_id: Option<String> =
        sql::query_scalar("SELECT chat_id FROM telegram_settings WHERE merchant_id = $1")
            .bind(merchant.id.as_str())
            .fetch_optional(&state.pool)
            .await
            .map_err(db_error)?;
    Ok(Json(
        json!({"enabled": chat_id.is_some(), "chat_id": chat_id}),
    ))
}

#[derive(Deserialize)]
pub(super) struct TelegramUpdate {
    bot_token: String,
    chat_id: String,
}

pub(super) async fn set_telegram(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(input): Json<TelegramUpdate>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    if state.app_env == AppEnv::Demo {
        return Err(V1Error::conflict(
            "demo_mode",
            "outbound Telegram notifications are disabled in demo mode",
        ));
    }
    let token = input.bot_token.trim();
    let chat = input.chat_id.trim();
    let valid_token = token.len() <= 128
        && token.split_once(':').is_some_and(|(id, secret)| {
            id.parse::<u64>().is_ok_and(|id| id > 0)
                && secret.len() >= 20
                && secret
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        });
    if !valid_token || !chat.parse::<i64>().is_ok_and(|id| id != 0) {
        return Err(V1Error::invalid(
            "invalid_telegram_settings",
            "enter a valid bot token and numeric chat ID",
        ));
    }
    sql::query(
        "INSERT INTO telegram_settings (merchant_id, bot_token, chat_id) VALUES ($1, $2, $3)
         ON CONFLICT (merchant_id) DO UPDATE SET bot_token = $2, chat_id = $3, enabled_at = now()
         WHERE telegram_settings.bot_token <> $2 OR telegram_settings.chat_id <> $3",
    )
    .sqlite("INSERT INTO telegram_settings (merchant_id, bot_token, chat_id) VALUES ($1, $2, $3)
         ON CONFLICT (merchant_id) DO UPDATE SET bot_token = $2, chat_id = $3, enabled_at = (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
         WHERE telegram_settings.bot_token <> $2 OR telegram_settings.chat_id <> $3")
    .bind(merchant.id.as_str())
    .bind(token)
    .bind(chat)
    .execute(&state.pool)
    .await
    .map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn clear_telegram(
    State(state): State<ApiState>,
    merchant: Merchant,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    sql::query("DELETE FROM telegram_settings WHERE merchant_id = $1")
        .bind(merchant.id.as_str())
        .execute(&state.pool)
        .await
        .map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(sqlx::FromRow, Serialize)]
struct NodeHealth {
    network: String,
    priority: i32,
    status: String,
    checked_at: Option<i64>,
}

async fn nodes(state: &ApiState) -> Result<Vec<NodeHealth>, V1Error> {
    sql::query_as(
        "SELECT network::text, priority, CASE
            WHEN status <> 'standby' AND checked_at < now() - interval '10 minutes' THEN 'stale'
            ELSE status END AS status, extract(epoch FROM checked_at)::bigint AS checked_at
         FROM rpc_health ORDER BY network, priority",
    )
    .sqlite("SELECT network, priority, CASE
            WHEN status <> 'standby' AND checked_at < (strftime('%Y-%m-%dT%H:%M:%f', 'now', '-10 minutes') || '000+00:00') THEN 'stale'
            ELSE status END AS status, CAST(strftime('%s', checked_at) AS INTEGER) AS checked_at
         FROM rpc_health ORDER BY network, priority")
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)
}

pub(super) async fn rpc_nodes(
    State(state): State<ApiState>,
    _merchant: Merchant,
) -> Result<Json<Value>, V1Error> {
    Ok(Json(json!({"data": nodes(&state).await?})))
}

pub(super) async fn diagnostics(
    State(state): State<ApiState>,
    merchant: Merchant,
) -> Result<Response, V1Error> {
    let merchant_id = merchant.id.as_str();
    let counts: (i64, i64, i64, i64) = sql::query_as(
        "SELECT
            (SELECT count(*) FROM payments WHERE merchant_id = $1 AND status = 'REVIEW_REQUIRED'),
            (SELECT count(*) FROM payment_addresses WHERE merchant_id = $1 AND state = 'available'),
            (SELECT count(*) FROM telegram_deliveries WHERE merchant_id = $1 AND status = 'pending'),
            (SELECT count(*) FROM telegram_deliveries WHERE merchant_id = $1 AND status = 'failed')",
    ).bind(merchant_id).fetch_one(&state.pool).await.map_err(db_error)?;
    let cursors: Vec<(String, i64, i64)> = sql::query_as(
        "SELECT network::text, last_height, extract(epoch FROM updated_at)::bigint
         FROM scan_cursors ORDER BY network",
    )
    .sqlite(
        "SELECT network, last_height, CAST(strftime('%s', updated_at) AS INTEGER)
         FROM scan_cursors ORDER BY network",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    let body = json!({
        "generated_at": Utc::now().to_rfc3339(),
        "version": env!("CARGO_PKG_VERSION"),
        "demo": state.app_env == AppEnv::Demo,
        "scanner_cursors": cursors.into_iter().map(|(network, height, updated_at)| json!({"network": network, "height": height, "updated_at": updated_at})).collect::<Vec<_>>(),
        "rpc_nodes": nodes(&state).await?,
        "payments_in_review": counts.0,
        "available_addresses": counts.1,
        "telegram_pending": counts.2,
        "telegram_failed": counts.3,
    });
    Ok((
        [(
            header::CONTENT_DISPOSITION,
            "attachment; filename=crabpay-diagnostics.json",
        )],
        Json(body),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct AddressFilters {
    network: Option<String>,
    state: Option<String>,
    q: Option<String>,
    page: Option<u32>,
}

pub(super) async fn address_page(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<AddressFilters>,
) -> Result<Json<Value>, V1Error> {
    merchant.require("payments:read").map_err(auth_error)?;
    let search = query.q.as_deref().unwrap_or("").trim();
    if search.len() > 128 || search.contains('\0') {
        return Err(V1Error::invalid("invalid_search", "Invalid address search"));
    }
    let pattern = format!(
        "%{}%",
        search
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_")
    );
    let page = i64::from(query.page.unwrap_or(1).max(1));
    let rows: Vec<(String, String, String)> = sql::query_as(
        "SELECT CAST(network AS TEXT), CAST(address AS TEXT), CAST(state AS TEXT)
        FROM payment_addresses WHERE merchant_id=$1
        AND (CAST($2 AS TEXT) IS NULL OR CAST(network AS TEXT)=$2)
        AND (CAST($3 AS TEXT) IS NULL OR CAST(state AS TEXT)=$3)
        AND lower(CAST(address AS TEXT)) LIKE lower($4) ESCAPE '!'
        ORDER BY created_at, id LIMIT 26 OFFSET $5",
    )
    .bind(merchant.id.as_str())
    .bind(query.network)
    .bind(query.state)
    .bind(pattern)
    .bind((page - 1) * 25)
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    let has_more = rows.len() > 25;
    let data: Vec<_> = rows
        .into_iter()
        .take(25)
        .map(|(network, address, state)| json!({"network":network,"address":address,"state":state}))
        .collect();
    Ok(Json(json!({"data":data,"has_more":has_more})))
}
