//! Exchange-rate selection and shared market refresh.

mod cache;
mod coingecko;

use chrono::{DateTime, Utc};

use crate::asset::{Asset, fiat};
use crate::config::AppEnv;
use crate::db::Pool;

pub(crate) use cache::lookup;

pub(crate) struct Rate {
    pub num: u64,
    pub den: u64,
    pub source: String,
    pub as_of: Option<DateTime<Utc>>,
}

struct MarketRate<'a> {
    currency: &'a str,
    asset: Asset,
    num: i64,
    den: i64,
    as_of: DateTime<Utc>,
}

/// Polls CoinGecko when a merchant has selected automatic rates or TRON supports native checkout.
pub async fn refresh(pool: &Pool, auto_trx: bool, env: AppEnv) -> anyhow::Result<()> {
    let configured = std::env::var("COINGECKO_DEMO_API_KEY").ok();
    let key = configured
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if key.is_none() && env != AppEnv::Demo {
        let codes = cache::automatic_currencies(pool).await?;
        let currencies = codes
            .iter()
            .map(|code| if code == "usdc" { "usd" } else { code.as_str() })
            .collect::<Vec<_>>();
        return Ok(cache::record_refresh(pool, &currencies, "missing_key").await?);
    }
    refresh_market_prices(
        pool,
        auto_trx,
        reqwest::Client::builder(),
        coingecko::ENDPOINT,
        key,
    )
    .await
}

async fn refresh_market_prices(
    pool: &Pool,
    auto_trx: bool,
    client: reqwest::ClientBuilder,
    endpoint: &str,
    key: Option<&str>,
) -> anyhow::Result<()> {
    let configured = cache::automatic_currencies(pool).await?;
    let mut currencies: Vec<&str> = configured
        .iter()
        .filter(|code| fiat::pricing_minor_units(code).is_some())
        .map(|code| if code == "usdc" { "usd" } else { code.as_str() })
        .collect();
    if auto_trx {
        // USDC-priced TRX uses the USD market even without a fiat selection.
        currencies.push("usd");
    }
    currencies.sort_unstable();
    currencies.dedup();
    if currencies.is_empty() {
        return Ok(());
    }
    let result = coingecko::fetch(client, endpoint, key, &currencies).await;
    match result {
        Ok(rates) => {
            cache::store(pool, rates).await?;
            cache::record_refresh(pool, &currencies, "ok").await?;
        }
        Err(error) => {
            cache::record_refresh(pool, &currencies, "failed").await?;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::Network;
    use crate::db::query as sql;

    #[tokio::test]
    async fn live_base_usdt_requires_merchant_opt_in() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&format!("sqlite://{}/live.db", directory.path().display()))
            .await
            .unwrap();
        crate::db::verify_deployment_mode(&pool, false)
            .await
            .unwrap();
        sql::query("INSERT INTO merchants (id,name) VALUES ('m','Shop')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            lookup("m", "usdc", Network::Base, Asset::Usdt, &pool)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            lookup("m", "usdc", Network::Base, Asset::Usdc, &pool)
                .await
                .unwrap()
                .is_some()
        );
        sql::query("INSERT INTO merchant_receiving_options VALUES ('m','base','USDT',TRUE)")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            lookup("m", "usdc", Network::Base, Asset::Usdt, &pool)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn default_parity_is_limited_to_unconfigured_stablecoin_pairs() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&format!("sqlite://{}/rates.db", directory.path().display()))
            .await
            .unwrap();
        for pair in crate::asset::launch_pairs() {
            let rate = lookup("merchant", "usdc", pair.network, pair.asset, &pool)
                .await
                .unwrap();
            if pair.asset == Asset::Trx {
                assert!(rate.is_none());
            } else {
                let rate = rate.unwrap();
                assert_eq!(
                    (rate.num, rate.den, rate.source.as_str(), rate.as_of),
                    (1, 1, "default", None)
                );
            }
        }
        assert!(
            lookup("merchant", "eur", Network::Base, Asset::Usdc, &pool)
                .await
                .unwrap()
                .is_none()
        );
        sql::query("INSERT INTO merchants (id,name) VALUES ('merchant','FX')")
            .execute(&pool)
            .await
            .unwrap();
        sql::query(
            "INSERT INTO merchant_rates (merchant_id,currency,network,asset,mode)
                    VALUES ('merchant','usdc','base','USDC','automatic')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            lookup("merchant", "usdc", Network::Base, Asset::Usdc, &pool)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn market_cache_is_shared_but_currency_access_is_per_merchant() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&format!("sqlite://{}/rates.db", directory.path().display()))
            .await
            .unwrap();
        sql::query("INSERT INTO merchants (id,name) VALUES ('a','First'), ('b','Second')")
            .execute(&pool)
            .await
            .unwrap();
        sql::query(
            "INSERT INTO merchant_rates (merchant_id,currency,network,asset,mode,enabled)
                    VALUES ('a','cny','tron-mainnet','TRX','automatic',TRUE),
                           ('a','cny','tron-nile','TRX','automatic',TRUE),
                           ('b','cny','tron-mainnet','TRX','automatic',FALSE),
                           ('b','jpy','base','USDC','automatic',FALSE)",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(cache::automatic_currencies(&pool).await.unwrap(), ["cny"]);
        cache::store(
            &pool,
            vec![MarketRate {
                currency: "cny",
                asset: Asset::Trx,
                num: 2,
                den: 3,
                as_of: Utc::now() - chrono::TimeDelta::seconds(2),
            }],
        )
        .await
        .unwrap();
        let rate = lookup("a", "cny", Network::TronMainnet, Asset::Trx, &pool)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (rate.num, rate.den, rate.source.as_str()),
            (2, 3, "coingecko")
        );
        for network in [Network::TronMainnet, Network::TronNile] {
            assert!(
                lookup("b", "cny", network, Asset::Trx, &pool)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        sql::query("UPDATE merchant_rates SET enabled = FALSE")
            .execute(&pool)
            .await
            .unwrap();
        assert!(cache::automatic_currencies(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn failed_refresh_preserves_previous_market_quote() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&format!(
            "sqlite://{}/status.db",
            directory.path().display()
        ))
        .await
        .unwrap();
        sql::query("INSERT INTO merchants (id, name) VALUES ('merchant', 'FX')")
            .execute(&pool)
            .await
            .unwrap();
        sql::query("INSERT INTO merchant_rates (merchant_id,currency,network,asset,mode) VALUES ('merchant','cny','base','USDC','automatic')").execute(&pool).await.unwrap();
        cache::store(
            &pool,
            vec![MarketRate {
                currency: "cny",
                asset: Asset::Usdc,
                num: 100,
                den: 668,
                as_of: Utc::now(),
            }],
        )
        .await
        .unwrap();
        cache::record_refresh(&pool, &["cny"], "ok").await.unwrap();
        let result = refresh_market_prices(
            &pool,
            false,
            reqwest::Client::builder().no_proxy(),
            "invalid-url",
            None,
        )
        .await;
        assert!(result.is_err());
        let status: String =
            sql::query_scalar("SELECT status FROM market_refresh WHERE currency='cny'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "failed");
        let rate = lookup("merchant", "cny", Network::Base, Asset::Usdc, &pool)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((rate.num, rate.den), (100, 668));
    }

    #[tokio::test]
    async fn refresh_batches_automatic_pricing_currencies() {
        use axum::{Json, Router, extract::Query, routing::get};
        use serde_json::json;
        use std::collections::HashMap;

        let directory = tempfile::tempdir().unwrap();
        let pool = crate::db::open(&format!(
            "sqlite://{}/crabpay.db",
            directory.path().display()
        ))
        .await
        .unwrap();
        sql::query("INSERT INTO merchants (id, name) VALUES ('merchant', 'FX')")
            .execute(&pool)
            .await
            .unwrap();
        sql::query(
            "INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode, rate_num, rate_den)
             VALUES ('merchant', 'cny', 'base', 'USDC', 'automatic', NULL, NULL),
                    ('merchant', 'jpy', 'base', 'USDC', 'automatic', NULL, NULL),
                    ('merchant', 'kwd', 'base', 'USDC', 'automatic', NULL, NULL),
                    ('merchant', 'usd', 'base', 'USDC', 'automatic', NULL, NULL),
                    ('merchant', 'usdc', 'base', 'USDC', 'automatic', NULL, NULL),
                    ('merchant', 'eur', 'base', 'USDC', 'fixed', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let market = Router::new().route(
            "/",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query["vs_currencies"], "cny,jpy,kwd,usd");
                Json(json!({
                    "usd-coin": {"cny": 7.15, "jpy": 150, "kwd": 0.3125, "usd": 1, "last_updated_at": Utc::now().timestamp()}
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async { axum::serve(listener, market).await.unwrap() });
        refresh_market_prices(
            &pool,
            false,
            reqwest::Client::builder().no_proxy(),
            &endpoint,
            Some("test"),
        )
        .await
        .unwrap();
        server.abort();

        for (currency, expected) in [
            ("cny", (100, 715)),
            ("jpy", (1, 150)),
            ("kwd", (10_000, 3125)),
            ("usdc", (1, 1)),
        ] {
            let rate = lookup("merchant", currency, Network::Base, Asset::Usdc, &pool)
                .await
                .unwrap()
                .unwrap();
            assert_eq!((rate.num, rate.den), expected);
            assert_eq!(rate.source, "coingecko");
        }
    }
}
