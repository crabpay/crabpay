//! Independent, durable Telegram delivery for payment success events.

use crate::db::Pool;
use crate::db::query as sql;
use reqwest::Client;
use serde_json::{Value, json};

#[derive(sqlx::FromRow)]
struct Job {
    event_id: String,
    text: String,
    bot_token: String,
    chat_id: String,
    attempts: i32,
}

pub async fn dispatch(pool: &Pool, client: &Client) -> anyhow::Result<()> {
    sql::query(
        "UPDATE telegram_deliveries AS d SET status = 'cancelled'
         WHERE status = 'pending' AND NOT EXISTS (
             SELECT 1 FROM telegram_settings s
             WHERE s.merchant_id = d.merchant_id AND s.enabled_at = d.settings_version
         )",
    )
    .execute(pool)
    .await?;
    sql::query(
        "INSERT INTO telegram_deliveries (event_id, merchant_id, settings_version, text)
         SELECT e.id, e.merchant_id, s.enabled_at,
             concat('CrabPay payment received', chr(10), e.aggregate_id, chr(10),
                e.payload #>> '{data,amount_base_units}', ' base units of ', e.payload #>> '{data,asset}',
                ' · ', e.payload #>> '{data,network}')
         FROM telegram_settings s JOIN outbox_events e ON e.merchant_id = s.merchant_id
         WHERE e.event_type = 'payment.succeeded' AND e.created_at >= s.enabled_at
           AND NOT EXISTS (SELECT 1 FROM telegram_deliveries d WHERE d.event_id = e.id)
         ORDER BY e.created_at, e.id LIMIT 50
         ON CONFLICT DO NOTHING",
    )
    .sqlite(
        "INSERT INTO telegram_deliveries (event_id, merchant_id, settings_version, text)
         SELECT e.id, e.merchant_id, s.enabled_at,
             concat('CrabPay payment received', char(10), e.aggregate_id, char(10),
                json_extract(e.payload, '$.data.amount_base_units'), ' base units of ',
                json_extract(e.payload, '$.data.asset'), ' · ', json_extract(e.payload, '$.data.network'))
         FROM telegram_settings s JOIN outbox_events e ON e.merchant_id = s.merchant_id
         WHERE e.event_type = 'payment.succeeded' AND e.created_at >= s.enabled_at
           AND NOT EXISTS (SELECT 1 FROM telegram_deliveries d WHERE d.event_id = e.id)
         ORDER BY e.created_at, e.id LIMIT 50
         ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await?;
    let job: Option<Job> = sql::query_as(
        "SELECT d.event_id, d.text, s.bot_token, s.chat_id, d.attempts
         FROM telegram_deliveries d JOIN telegram_settings s
           ON s.merchant_id = d.merchant_id AND s.enabled_at = d.settings_version
         WHERE d.status = 'pending' AND d.next_attempt <= now()
         ORDER BY d.next_attempt, d.event_id LIMIT 1",
    )
                           .sqlite("SELECT d.event_id, d.text, s.bot_token, s.chat_id, d.attempts
         FROM telegram_deliveries d JOIN telegram_settings s
           ON s.merchant_id = d.merchant_id AND s.enabled_at = d.settings_version
         WHERE d.status = 'pending' AND d.next_attempt <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
         ORDER BY d.next_attempt, d.event_id LIMIT 1")
    .fetch_optional(pool)
    .await?;
    if let Some(job) = job {
        let sent = send(client, &job).await;
        let attempts = job.attempts + 1;
        let status = if sent {
            "sent"
        } else if attempts >= 8 {
            "failed"
        } else {
            "pending"
        };
        sql::query(
            "UPDATE telegram_deliveries SET status = $2, attempts = $3,
                next_attempt = now() + make_interval(secs => $4)
             WHERE event_id = $1 AND status = 'pending'",
        )
        .sqlite("UPDATE telegram_deliveries SET status = $2, attempts = $3,
                next_attempt = (strftime('%Y-%m-%dT%H:%M:%f', 'now', printf('+%g seconds', $4)) || '000+00:00')
             WHERE event_id = $1 AND status = 'pending'")
        .bind(job.event_id)
        .bind(status)
        .bind(attempts)
        .bind(30.0 * 2_f64.powi(attempts - 1))
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn send(client: &Client, job: &Job) -> bool {
    let url = format!("https://api.telegram.org/bot{}/sendMessage", job.bot_token);
    match client
        .post(url)
        .json(&json!({"chat_id": job.chat_id, "text": job.text}))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response
            .json::<Value>()
            .await
            .is_ok_and(|envelope| envelope["ok"] == true),
        _ => false,
    }
}
