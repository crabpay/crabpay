//! CoinGecko HTTP requests and exact price decoding.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::asset::Asset;

use super::MarketRate;

pub(super) const ENDPOINT: &str = "https://api.coingecko.com/api/v3/simple/price";

pub(super) async fn fetch<'a>(
    client: reqwest::ClientBuilder,
    endpoint: &str,
    key: Option<&str>,
    currencies: &[&'a str],
) -> anyhow::Result<Vec<MarketRate<'a>>> {
    let prices: Value = price_request(client, endpoint, key, currencies)?
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(decode_prices(&prices, currencies))
}

fn price_request(
    client: reqwest::ClientBuilder,
    endpoint: &str,
    key: Option<&str>,
    currencies: &[&str],
) -> reqwest::Result<reqwest::RequestBuilder> {
    let requested = currencies.join(",");
    let client = client
        .user_agent(concat!("CrabPay/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let request = client.get(endpoint).query(&[
        ("ids", "tether,usd-coin,tron"),
        ("vs_currencies", requested.as_str()),
        ("include_last_updated_at", "true"),
    ]);
    let request = match key {
        Some(key) => request.header("x-cg-demo-api-key", key),
        None => request,
    };
    Ok(request)
}

fn decode_prices<'a>(prices: &Value, currencies: &[&'a str]) -> Vec<MarketRate<'a>> {
    let mut rates = Vec::new();
    for (id, asset) in [
        ("tether", Asset::Usdt),
        ("usd-coin", Asset::Usdc),
        ("tron", Asset::Trx),
    ] {
        let item = &prices[id];
        let Some(as_of) = item["last_updated_at"]
            .as_i64()
            .and_then(|value| DateTime::from_timestamp(value, 0))
        else {
            continue;
        };
        if as_of > Utc::now() {
            continue;
        }
        for &currency in currencies {
            let Some((num, den)) = item[currency]
                .as_number()
                .and_then(|price| price_fraction(&price.to_string()))
            else {
                continue;
            };
            rates.push(MarketRate {
                currency,
                asset,
                num: den,
                den: num,
                as_of,
            });
        }
    }
    rates
}

fn price_fraction(value: &str) -> Option<(i64, i64)> {
    let (mantissa, exponent) = match value.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (value, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut num: i64 = format!("{whole}{fraction}").parse().ok()?;
    let scale = i32::try_from(fraction.len()).ok()?.checked_sub(exponent)?;
    let den = if scale >= 0 {
        10_i64.checked_pow(scale as u32)?
    } else {
        num = num.checked_mul(10_i64.checked_pow(scale.unsigned_abs())?)?;
        1
    };
    (num > 0).then_some((num, den))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_public_and_authenticated_cny_requests() {
        for key in [None, Some("test")] {
            let request = price_request(
                reqwest::Client::builder().no_proxy(),
                ENDPOINT,
                key,
                &["cny"],
            )
            .unwrap()
            .build()
            .unwrap();
            assert_eq!(
                request
                    .headers()
                    .get("x-cg-demo-api-key")
                    .map(|value| value.to_str().unwrap()),
                key
            );
            assert!(
                request
                    .url()
                    .query_pairs()
                    .any(|(k, v)| k == "vs_currencies" && v == "cny")
            );
        }
        let now = Utc::now().timestamp();
        let prices = serde_json::json!({
            "tether": {"cny": 7.12, "last_updated_at": now},
            "usd-coin": {"cny": 7.15, "last_updated_at": now}
        });
        let rates = decode_prices(&prices, &["cny"]);
        assert_eq!(rates.len(), 2);
        assert_eq!(
            (rates[0].asset, rates[0].num, rates[0].den),
            (Asset::Usdt, 100, 712)
        );
        assert_eq!(
            (rates[1].asset, rates[1].num, rates[1].den),
            (Asset::Usdc, 100, 715)
        );
    }

    #[test]
    fn market_prices_preserve_decimal_precision() {
        assert_eq!(price_fraction("0.125"), Some((125, 1_000)));
        assert_eq!(price_fraction("1.25e-3"), Some((125, 100_000)));
        assert_eq!(price_fraction("1.25e3"), Some((1_250, 1)));
        assert_eq!(price_fraction("0"), None);
        assert_eq!(price_fraction("1e-100"), None);
    }
}
