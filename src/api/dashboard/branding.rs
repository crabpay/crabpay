use super::db_error;
use crate::api::{auth::Merchant, sessions::auth_error, state::ApiState, v1error::V1Error};
use crate::db::query as sql;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub(crate) struct Branding {
    pub(crate) display_name: String,
    logo_url: String,
    brand_color: String,
    support_url: String,
    terms_url: String,
    privacy_url: String,
    reminder: String,
    #[serde(default = "default_auto_return")]
    auto_return: bool,
}

fn default_auto_return() -> bool {
    true
}

pub(crate) async fn load(state: &ApiState, merchant_id: &str) -> Result<Branding, V1Error> {
    sql::query_as(
        "SELECT COALESCE(NULLIF(b.display_name,''),m.name) AS display_name,
        COALESCE(b.logo_url,'') AS logo_url, COALESCE(b.brand_color,'#19191b') AS brand_color,
        COALESCE(b.support_url,'') AS support_url, COALESCE(b.terms_url,'') AS terms_url,
        COALESCE(b.privacy_url,'') AS privacy_url, COALESCE(b.reminder,'') AS reminder,
        COALESCE(b.auto_return,TRUE) AS auto_return
        FROM merchants m LEFT JOIN checkout_branding b ON b.merchant_id=m.id WHERE m.id=$1",
    )
    .bind(merchant_id)
    .fetch_one(&state.pool)
    .await
    .map_err(db_error)
}

pub(super) async fn get(
    State(state): State<ApiState>,
    merchant: Merchant,
) -> Result<Json<Branding>, V1Error> {
    load(&state, merchant.id.as_str()).await.map(Json)
}

pub(super) async fn save(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(input): Json<Branding>,
) -> Result<StatusCode, V1Error> {
    merchant.require("payments:write").map_err(auth_error)?;
    for link in [
        &input.logo_url,
        &input.support_url,
        &input.terms_url,
        &input.privacy_url,
    ] {
        if !link.is_empty()
            && (link.len() > 2048
                || !url::Url::parse(link).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                }))
        {
            return Err(V1Error::invalid(
                "invalid_url",
                "Use HTTPS URLs without credentials",
            ));
        }
    }
    if input.display_name.trim().chars().count() > 80
        || input.reminder.chars().count() > 240
        || !input
            .brand_color
            .strip_prefix('#')
            .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(V1Error::invalid(
            "invalid_branding",
            "Check the name, reminder length and six-digit hex color",
        ));
    }
    sql::query("INSERT INTO checkout_branding (merchant_id,display_name,logo_url,brand_color,support_url,terms_url,privacy_url,reminder,auto_return)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
        ON CONFLICT (merchant_id) DO UPDATE SET display_name=excluded.display_name,logo_url=excluded.logo_url,
        brand_color=excluded.brand_color,support_url=excluded.support_url,terms_url=excluded.terms_url,
        privacy_url=excluded.privacy_url,reminder=excluded.reminder,auto_return=excluded.auto_return")
        .bind(merchant.id.as_str()).bind(input.display_name.trim()).bind(input.logo_url)
        .bind(input.brand_color).bind(input.support_url).bind(input.terms_url).bind(input.privacy_url)
        .bind(input.reminder.trim()).bind(input.auto_return).execute(&state.pool).await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}
