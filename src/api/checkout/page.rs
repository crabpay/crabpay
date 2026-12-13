use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{Html, IntoResponse, Response};

use crate::config::AppEnv;
use crate::payment::{CheckoutToken, Payment, PaymentStatus, PostgresStore};
use serde_json::json;

use super::super::sessions::{buyer_json, db_static, receipt, session_by_token};
use super::super::state::ApiState;
use super::super::v1error::V1Error;

async fn direct_payment(state: &ApiState, token: &CheckoutToken) -> Result<Payment, V1Error> {
    PostgresStore::new(state.pool.clone())
        .fetch_checkout(token)
        .await
        .map_err(|_| db_static())?
        .ok_or_else(|| V1Error::not_found("checkout was not found"))
}

/// Buyer view of a hosted checkout. The token is the public page token.
pub async fn payment_page(
    State(state): State<ApiState>,
    Path(token): Path<String>,
) -> Result<Response, V1Error> {
    if let Ok(checkout) = CheckoutToken::parse(&token) {
        let payment = direct_payment(&state, &checkout).await?;
        let branding =
            crate::api::dashboard::branding::load(&state, payment.merchant_id.as_str()).await?;
        let decimals = payment.asset.decimals(payment.network);
        let paid = payment.status == PaymentStatus::Succeeded;
        let expired =
            payment.status == PaymentStatus::Expired || payment.expires_at <= chrono::Utc::now();
        let page = json!({
            "server_time":chrono::Utc::now().timestamp(), "created":payment.created_at.timestamp(),
            "merchant_name":branding.display_name,"branding":branding,
            "demo":state.app_env==AppEnv::Demo,
            "items":[], "currency":payment.asset.symbol(), "minor_units":decimals,
            "amount_total":payment.amount.get().to_string(),
            "status":if paid {"complete"} else if expired {"expired"} else {"open"},
            "payment_status":if paid {"paid"} else {"unpaid"},
            "settlement_status":payment.status.as_str(),
            "expires_at":payment.expires_at.timestamp(),
            "success_url": if paid {payment.success_url} else {None},
            "receipt":receipt(&state,payment.id.as_str(),decimals).await?,
            "quote":{"network":payment.network.as_str(),"asset":payment.asset.symbol(),
                "amount":payment.amount.format_decimal(decimals),"address":payment.address.as_str()},
        });
        return Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(page)).into_response());
    }
    let id = session_by_token(&state, &token).await?;
    buyer_json(&state, &id).await
}

/// Hosted buyer page for a session token or a direct-payment checkout token.
pub async fn hosted_page(
    State(state): State<ApiState>,
    Path(token): Path<String>,
) -> Result<Response, V1Error> {
    let demo_notice = if state.app_env == AppEnv::Demo {
        "<p class=\"demo-note\" data-zh=\"演示订单，所有转账均为模拟，请勿支付真实资金。\">Demo checkout · All transfers are simulated. Do not send real funds.</p>"
    } else {
        ""
    };
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let language = include_str!("language.js");
    let style = include_str!("style.css");
    if let Ok(checkout) = CheckoutToken::parse(&token) {
        direct_payment(&state, &checkout).await?;
    } else {
        session_by_token(&state, &token).await?;
    }
    let body = include_str!("page.html")
        .replace("__NONCE__", &nonce)
        .replace("__STYLE__", style)
        .replace("__LANGUAGE__", language)
        .replace("__DEMO_NOTICE__", demo_notice);
    let policy = format!(
        "default-src 'none'; script-src 'self' 'nonce-{nonce}'; style-src 'self' 'nonce-{nonce}'; font-src 'self'; img-src https:; connect-src 'self'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'"
    );
    Ok((
        [
            (header::CONTENT_SECURITY_POLICY, policy.as_str()),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(body),
    )
        .into_response())
}
