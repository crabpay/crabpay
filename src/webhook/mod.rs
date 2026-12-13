//! Outbox delivery. A failed POST does not change the payment.

mod signing;
mod target;

use crate::db::query as sql;
use std::time::Duration;

use crate::db::Pool;
use chrono::{DateTime, Utc};
use reqwest::{Client, ClientBuilder};
use url::{Host, Url};
use uuid::Uuid;

use crate::config::AppEnv;

pub use signing::sign;
pub use target::target_allowed;

/// One dispatch pass failed on a database statement.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("webhook dispatch query failed")]
    Database,
}

/// Publishes events and claims each due delivery before making its HTTP request.
pub async fn dispatch_once(
    pool: &Pool,
    env: AppEnv,
    max_attempts: u32,
    now: DateTime<Utc>,
) -> Result<(), DispatchError> {
    publish_events(pool, now).await?;
    let max_attempts = i32::try_from(max_attempts).unwrap_or(i32::MAX);
    let due: Vec<String> = sql::query_scalar(
        "SELECT d.id FROM webhook_deliveries d JOIN webhook_endpoints w ON w.id = d.endpoint_id
         WHERE w.enabled AND d.delivered_at IS NULL AND d.attempts_in_cycle < $1
           AND (d.next_attempt_at IS NOT NULL OR d.attempts_in_cycle = 0)
           AND (d.next_attempt_at IS NULL OR d.next_attempt_at <= $2)
           AND (d.attempt_until IS NULL OR d.attempt_until <= now())
         ORDER BY d.created_at, d.id LIMIT 20",
    )
                           .sqlite("SELECT d.id FROM webhook_deliveries d JOIN webhook_endpoints w ON w.id = d.endpoint_id
         WHERE w.enabled AND d.delivered_at IS NULL AND d.attempts_in_cycle < $1
           AND (d.next_attempt_at IS NOT NULL OR d.attempts_in_cycle = 0)
           AND (d.next_attempt_at IS NULL OR d.next_attempt_at <= $2)
           AND (d.attempt_until IS NULL OR d.attempt_until <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))
         ORDER BY d.created_at, d.id LIMIT 20")
    .bind(max_attempts)
    .bind(now)
    .fetch_all(pool)
    .await
    .map_err(db_err)?;
    for id in due {
        let token = Uuid::new_v4().simple().to_string();
        let claimed: Option<Delivery> = sql::query_as(
            "UPDATE webhook_deliveries d SET attempt_token = $4, attempt_until = now() + interval '40 seconds'
             FROM outbox_events e, webhook_endpoints w
             WHERE d.id = $1 AND e.id = d.outbox_event_id AND w.id = d.endpoint_id
               AND w.enabled AND d.delivered_at IS NULL AND d.attempts_in_cycle < $2
               AND (d.next_attempt_at IS NOT NULL OR d.attempts_in_cycle = 0)
               AND (d.next_attempt_at IS NULL OR d.next_attempt_at <= $3)
               AND (d.attempt_until IS NULL OR d.attempt_until <= now())
             RETURNING d.attempts_in_cycle, e.id AS event_id, e.payload::text AS payload,
                       w.url, w.signing_secret",
        )
    .sqlite("UPDATE webhook_deliveries AS d SET attempt_token = $4, attempt_until = (strftime('%Y-%m-%dT%H:%M:%f', 'now', '+40 seconds') || '000+00:00')
             FROM outbox_events e, webhook_endpoints w
             WHERE d.id = $1 AND e.id = d.outbox_event_id AND w.id = d.endpoint_id
               AND w.enabled AND d.delivered_at IS NULL AND d.attempts_in_cycle < $2
               AND (d.next_attempt_at IS NOT NULL OR d.attempts_in_cycle = 0)
               AND (d.next_attempt_at IS NULL OR d.next_attempt_at <= $3)
               AND (d.attempt_until IS NULL OR d.attempt_until <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))
             RETURNING attempts_in_cycle, outbox_event_id AS event_id,
                       (SELECT payload FROM outbox_events WHERE id = webhook_deliveries.outbox_event_id) AS payload,
                       (SELECT url FROM webhook_endpoints WHERE id = webhook_deliveries.endpoint_id) AS url,
                       (SELECT signing_secret FROM webhook_endpoints WHERE id = webhook_deliveries.endpoint_id) AS signing_secret").bind(&id).bind(max_attempts).bind(now).bind(&token)
            .fetch_optional(pool).await.map_err(db_err)?;
        let Some(delivery) = claimed else {
            continue;
        };
        let (status, error) = send(env, &delivery, now).await;
        let delay = 2_i64.pow(
            u32::try_from(delivery.attempts_in_cycle)
                .unwrap_or(8)
                .min(10),
        );
        let next = (error.is_some() && delivery.attempts_in_cycle + 1 < max_attempts)
            .then(|| now + chrono::TimeDelta::seconds(delay));
        sql::query(
            "UPDATE webhook_deliveries SET delivered_at = $3, last_status_code = $4, last_error = $5,
             next_attempt_at = $6, attempt_count = attempt_count + 1, attempts_in_cycle = attempts_in_cycle + 1,
             attempt_token = NULL, attempt_until = NULL WHERE id = $1 AND attempt_token = $2",
        ).bind(&id).bind(&token).bind(error.is_none().then_some(now)).bind(status).bind(error).bind(next)
            .execute(pool).await.map_err(db_err)?;
    }
    Ok(())
}

async fn publish_events(pool: &Pool, now: DateTime<Utc>) -> Result<(), DispatchError> {
    let mut tx = pool.begin().await.map_err(db_err)?;
    let events: Vec<(String, String, String)> = sql::query_as(
        "SELECT id, merchant_id, event_type FROM outbox_events WHERE published_at IS NULL
         ORDER BY created_at, id LIMIT 50 FOR UPDATE SKIP LOCKED",
    )
    .sqlite(
        "SELECT id, merchant_id, event_type FROM outbox_events WHERE published_at IS NULL
         ORDER BY created_at, id LIMIT 50",
    )
    .fetch_all(&mut tx)
    .await
    .map_err(db_err)?;
    for (event_id, merchant_id, event_type) in events {
        sql::query(
            "INSERT INTO webhook_deliveries (id, outbox_event_id, endpoint_id, next_attempt_at)
             SELECT 'dlv_' || replace(gen_random_uuid()::text, '-', ''), $1, id, $3
             FROM webhook_endpoints
             WHERE merchant_id = $2 AND enabled
               AND (cardinality(enabled_events) = 0 OR $4 = ANY(enabled_events))
             ON CONFLICT (outbox_event_id, endpoint_id) DO NOTHING",
        )
        .sqlite("INSERT INTO webhook_deliveries (id, outbox_event_id, endpoint_id, next_attempt_at)
             SELECT 'dlv_' || lower(hex(randomblob(16))), $1, id, $3
             FROM webhook_endpoints
             WHERE merchant_id = $2 AND enabled
               AND (json_array_length(enabled_events) = 0 OR $4 IN (SELECT value FROM json_each(enabled_events)))
             ON CONFLICT (outbox_event_id, endpoint_id) DO NOTHING")
        .bind(&event_id)
        .bind(&merchant_id)
        .bind(now)
        .bind(event_type)
        .execute(&mut tx)
        .await
        .map_err(db_err)?;
        sql::query("UPDATE outbox_events SET published_at = $2 WHERE id = $1")
            .bind(&event_id)
            .bind(now)
            .execute(&mut tx)
            .await
            .map_err(db_err)?;
    }
    tx.commit().await.map_err(db_err)
}

async fn send(
    env: AppEnv,
    delivery: &Delivery,
    now: DateTime<Utc>,
) -> (Option<i32>, Option<String>) {
    let client = match delivery_client(&delivery.url, env).await {
        Ok(client) => client,
        Err(error) => return (None, Some(error.to_owned())),
    };
    let signature = sign(&delivery.signing_secret, now.timestamp(), &delivery.payload);
    match client
        .post(&delivery.url)
        .header("content-type", "application/json")
        .header("crabpay-signature", signature)
        .header("crabpay-event-id", &delivery.event_id)
        .body(delivery.payload.clone())
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            (
                Some(i32::from(status.as_u16())),
                (!status.is_success()).then(|| format!("HTTP {status}")),
            )
        }
        Err(err) if err.is_timeout() => (None, Some("request timed out".to_owned())),
        Err(_) => (None, Some("network or TLS request failed".to_owned())),
    }
}

async fn delivery_client(raw: &str, env: AppEnv) -> Result<Client, &'static str> {
    if !target_allowed(raw, env) {
        return Err("webhook target is not allowed");
    }
    let url = Url::parse(raw).map_err(|_| "webhook URL is invalid")?;
    let mut builder: ClientBuilder = Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if matches!(env, AppEnv::Production | AppEnv::Demo)
        && let Some(Host::Domain(host)) = url.host()
    {
        let port = url
            .port_or_known_default()
            .ok_or("webhook port is invalid")?;
        let addresses = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| "webhook DNS lookup timed out")?
        .map_err(|_| "webhook DNS lookup failed")?
        .collect::<Vec<_>>();
        if addresses.is_empty()
            || addresses
                .iter()
                .any(|address| !target::public_ip(address.ip()))
        {
            return Err("webhook DNS resolved to a non-public address");
        }
        // Reuse these addresses for the request while preserving the original TLS hostname.
        builder = builder.resolve_to_addrs(host, &addresses);
    }
    builder
        .build()
        .map_err(|_| "webhook request client is unavailable")
}

#[derive(sqlx::FromRow)]
struct Delivery {
    attempts_in_cycle: i32,
    event_id: String,
    payload: String,
    url: String,
    signing_secret: String,
}

fn db_err(err: sqlx::Error) -> DispatchError {
    tracing::warn!(error = %err, "webhook dispatch query failed");
    DispatchError::Database
}
