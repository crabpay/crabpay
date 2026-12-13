//! Persisted merchant settings and market quotes.

use chrono::{DateTime, Utc};

use crate::asset::{Asset, Network};
use crate::db::{Pool, query as sql, query::Executor};

use super::{MarketRate, Rate};

pub(crate) async fn lookup<'a>(
    merchant: &str,
    currency: &str,
    network: Network,
    asset: Asset,
    executor: impl Into<Executor<'a>>,
) -> Result<Option<Rate>, sqlx::Error> {
    let row: Option<(i64, i64, String, Option<DateTime<Utc>>)> = sql::query_as(
        "WITH config AS (
            SELECT * FROM merchant_rates
            WHERE merchant_id = $1 AND currency = $2 AND network = $3 AND asset = $4 AND enabled
        )
        SELECT * FROM (SELECT rate_num, rate_den, 'fixed', updated_at FROM config WHERE mode = 'fixed'
        UNION ALL
        SELECT rate_num, rate_den, 'coingecko', as_of FROM market_rates
        WHERE currency = CASE WHEN $2 = 'usdc' THEN 'usd' ELSE $2 END AND asset = $4
          AND as_of BETWEEN now() - interval '10 minutes' AND now()
          AND (EXISTS (SELECT 1 FROM config WHERE mode = 'automatic')
             OR ($4 = 'TRX' AND $2 = 'usdc' AND NOT EXISTS (SELECT 1 FROM config)))
        UNION ALL
        SELECT 1, 1, 'default', NULL WHERE $5 AND NOT EXISTS (SELECT 1 FROM config)) AS quotes
        WHERE COALESCE((SELECT enabled FROM merchant_receiving_options
                        WHERE merchant_id = $1 AND network = $3 AND asset = $4),
            NOT ($3 = 'base' AND $4 = 'USDT' AND EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'live')))",
    )
    .sqlite("WITH config AS (
            SELECT * FROM merchant_rates
            WHERE merchant_id = $1 AND currency = $2 AND network = $3 AND asset = $4 AND enabled
        )
        SELECT * FROM (SELECT rate_num, rate_den, 'fixed', updated_at FROM config WHERE mode = 'fixed'
        UNION ALL
        SELECT rate_num, rate_den, 'coingecko', as_of FROM market_rates
        WHERE currency = CASE WHEN $2 = 'usdc' THEN 'usd' ELSE $2 END AND asset = $4
          AND as_of BETWEEN (strftime('%Y-%m-%dT%H:%M:%f', 'now', '-10 minutes') || '000+00:00') AND (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
          AND (EXISTS (SELECT 1 FROM config WHERE mode = 'automatic')
             OR ($4 = 'TRX' AND $2 = 'usdc' AND NOT EXISTS (SELECT 1 FROM config)))
        UNION ALL
        SELECT 1, 1, 'default', NULL WHERE $5 AND NOT EXISTS (SELECT 1 FROM config)) AS quotes
        WHERE COALESCE((SELECT enabled FROM merchant_receiving_options
                        WHERE merchant_id = $1 AND network = $3 AND asset = $4),
            NOT ($3 = 'base' AND $4 = 'USDT' AND EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'live')))")
    .bind(merchant)
    .bind(currency)
    .bind(network.as_str())
    .bind(asset.symbol())
    .bind(currency == "usdc" && crate::asset::find_pair(network, asset).is_some_and(|p| p.has_default_parity()))
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|(num, den, source, as_of)| Rate {
        num: num as u64,
        den: den as u64,
        source,
        as_of,
    }))
}

pub(super) async fn automatic_currencies(pool: &Pool) -> Result<Vec<String>, sqlx::Error> {
    sql::query_scalar(
        "SELECT DISTINCT currency FROM merchant_rates WHERE enabled AND mode = 'automatic'",
    )
    .fetch_all(pool)
    .await
}

pub(super) async fn store(pool: &Pool, rates: Vec<MarketRate<'_>>) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for rate in rates {
        sql::query(
            "INSERT INTO market_rates (currency, asset, rate_num, rate_den, as_of)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (currency, asset) DO UPDATE SET rate_num = $3, rate_den = $4, as_of = $5
         WHERE market_rates.as_of <= $5",
        )
        .bind(rate.currency)
        .bind(rate.asset.symbol())
        .bind(rate.num)
        .bind(rate.den)
        .bind(rate.as_of)
        .execute(&mut tx)
        .await?;
    }
    tx.commit().await
}

pub(super) async fn record_refresh(
    pool: &Pool,
    currencies: &[&str],
    status: &str,
) -> Result<(), sqlx::Error> {
    if currencies.is_empty() {
        return Ok(());
    }
    let checked_at = Utc::now();
    let mut tx = pool.begin().await?;
    for currency in currencies {
        sql::query(
            "INSERT INTO market_refresh (currency, status, checked_at)
            VALUES ($1, $2, $3) ON CONFLICT (currency) DO UPDATE
            SET status=excluded.status, checked_at=excluded.checked_at",
        )
        .bind(*currency)
        .bind(status)
        .bind(checked_at)
        .execute(&mut tx)
        .await?;
    }
    tx.commit().await
}
