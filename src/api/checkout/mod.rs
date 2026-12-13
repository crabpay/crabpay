mod page;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use chrono::SecondsFormat;

use crate::payment::{CheckoutToken, PostgresStore};

use super::dto::CheckoutResponse;
use super::error::ApiError;
use super::state::ApiState;

pub(super) use page::{hosted_page, payment_page};

pub(super) async fn qrcode_asset() -> impl IntoResponse {
    (
        [
            ("content-type", "text/javascript; charset=utf-8"),
            ("cache-control", "public, max-age=86400"),
            ("x-content-type-options", "nosniff"),
        ],
        include_str!("vendor/qrcodegen.js"),
    )
}

/// Public payment status addressed by the unguessable checkout token.
pub async fn checkout_session(
    State(state): State<ApiState>,
    Path(token): Path<String>,
) -> Result<Json<CheckoutResponse>, ApiError> {
    let token = CheckoutToken::parse(&token).map_err(|_| ApiError::NotFound)?;
    let store = PostgresStore::new(state.pool);
    match store.fetch_checkout(&token).await {
        Ok(Some(payment)) => Ok(Json(CheckoutResponse {
            status: payment.status.as_str().to_owned(),
            network: payment.network.as_str().to_owned(),
            asset: payment.asset.symbol().to_owned(),
            amount: payment
                .amount
                .format_decimal(payment.asset.decimals(payment.network)),
            amount_base_units: payment.amount.get().to_string(),
            address: payment.address.as_str().to_owned(),
            expires_at: payment
                .expires_at
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            success_url: payment.success_url,
        })),
        Ok(None) => Err(ApiError::NotFound),
        Err(_) => Err(ApiError::Unavailable),
    }
}
