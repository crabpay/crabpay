use crate::db::query as sql;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, Request, State, rejection::JsonRejection};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use ring::pbkdf2;
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::api::auth::{Merchant, api_key_hash};
use crate::api::state::ApiState;
use crate::api::v1error::V1Error;
use crate::config::AppEnv;

use super::db_error;

pub(super) const SCOPES: &[&str] = &[
    "payments:read",
    "payments:write",
    "webhooks:read",
    "webhooks:write",
];
const COOKIE: &str = "crabpay_session";
const SESSION_AGE_SECONDS: i64 = 8 * 60 * 60;
const PASSWORD_ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
static PASSWORD_WORK: Semaphore = Semaphore::const_new(4);
static AUTH_ATTEMPTS: LazyLock<Mutex<HashMap<IpAddr, (Instant, u8)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    name: String,
    email: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Login {
    email: String,
    password: String,
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct Session {
    id: String,
    pub(super) merchant_id: String,
    user_id: String,
    name: String,
    email: String,
    csrf_token: String,
    expires_at: DateTime<Utc>,
}

pub(super) async fn auth_rate_limit(request: Request, next: Next) -> Result<Response, V1Error> {
    if let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() {
        let now = Instant::now();
        let mut attempts = AUTH_ATTEMPTS.lock().map_err(|_| V1Error::rate_limited())?;
        attempts.retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
        if attempts.len() >= 4096 && !attempts.contains_key(&peer.ip()) {
            return Err(V1Error::rate_limited());
        }
        let (_, count) = attempts.entry(peer.ip()).or_insert((now, 0));
        if *count >= 12 {
            return Err(V1Error::rate_limited());
        }
        *count += 1;
    }
    Ok(next.run(request).await)
}

pub(super) async fn register(
    State(state): State<ApiState>,
    body: Result<Json<Registration>, JsonRejection>,
) -> Result<Response, V1Error> {
    if !state.dashboard_registration_open {
        return Err(V1Error::forbidden_message(
            "merchant registration is closed",
        ));
    }
    let Json(body) = body?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(V1Error::invalid_param(
            "invalid_name",
            "name",
            "enter a merchant name of 1 to 128 characters",
        ));
    }
    let email = normalize_email(&body.email).ok_or_else(|| {
        V1Error::invalid_param("invalid_email", "email", "enter a valid email address")
    })?;
    if !(12..=256).contains(&body.password.chars().count()) {
        return Err(V1Error::invalid_param(
            "invalid_password",
            "password",
            "use 12 to 256 characters",
        ));
    }
    let password_hash = password_work(move || derive_password(&body.password)).await?;
    let merchant_id = format!("mch_{}", ulid::Ulid::generate());
    let user_id = format!("usr_{}", ulid::Ulid::generate());
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    sql::query("INSERT INTO merchants (id, name) VALUES ($1, $2)")
        .bind(&merchant_id)
        .bind(name)
        .execute(&mut tx)
        .await
        .map_err(db_error)?;
    let inserted = sql::query(
        "INSERT INTO users (id, merchant_id, email, password_hash) VALUES ($1, $2, $3, $4)
         ON CONFLICT (email) DO NOTHING",
    )
    .bind(&user_id)
    .bind(&merchant_id)
    .bind(&email)
    .bind(password_hash)
    .execute(&mut tx)
    .await
    .map_err(db_error)?;
    if inserted.rows_affected() == 0 {
        return Err(V1Error::conflict(
            "email_in_use",
            "this email address is already registered",
        ));
    }
    if state.app_env == AppEnv::Demo {
        for network in ["base", "tron-mainnet"] {
            let (ids, addresses): (Vec<_>, Vec<_>) = (0..16)
                .map(|_| {
                    let id = format!("adr_{}", ulid::Ulid::generate());
                    let seed = Uuid::new_v4();
                    let address = if network == "base" {
                        format!("0xdeaddec0{}", seed.simple())
                    } else {
                        // TRON version + demo marker + random 16 bytes yields prefix TWGdJM.
                        let mut payload = vec![0x41, 0xde, 0xad, 0xde, 0xc0];
                        payload.extend_from_slice(seed.as_bytes());
                        bs58::encode(payload).with_check().into_string()
                    };
                    (id, address)
                })
                .unzip();
            sql::query(
                "INSERT INTO payment_addresses (id, merchant_id, network, address, state)
             SELECT id, $1, $4, address, 'available'
             FROM unnest($2::text[], $3::text[]) AS demo(id, address)",
            )
            .sqlite(
                "INSERT INTO payment_addresses (id, merchant_id, network, address, state)
             SELECT ids.value, $1, $4, addresses.value, 'available'
             FROM json_each($2) AS ids JOIN json_each($3) AS addresses ON ids.key = addresses.key",
            )
            .bind(&merchant_id)
            .bind(&ids)
            .bind(&addresses)
            .bind(network)
            .execute(&mut tx)
            .await
            .map_err(db_error)?;
        }
    }
    tx.commit().await.map_err(db_error)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "merchant": {"id": merchant_id, "name": name},
            "user": {"id": user_id, "email": email}
        })),
    )
        .into_response())
}

pub(super) async fn login(
    State(state): State<ApiState>,
    headers: HeaderMap,
    body: Result<Json<Login>, JsonRejection>,
) -> Result<Response, V1Error> {
    let Json(body) = body?;
    let email = normalize_email(&body.email).ok_or_else(V1Error::unauthorized)?;
    if body.password.len() > 1024 {
        return Err(V1Error::unauthorized());
    }
    let user: Option<LoginRow> = sql::query_as(
        "SELECT u.id AS user_id, u.merchant_id, u.password_hash, m.name
         FROM users u JOIN merchants m ON m.id = u.merchant_id WHERE u.email = $1",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await
    .map_err(db_error)?;
    let password_hash = user.as_ref().map(|user| user.password_hash.clone());
    let verified =
        password_work(move || verify_password(&body.password, password_hash.as_deref())).await?;
    let user = user
        .filter(|_| verified)
        .ok_or_else(V1Error::unauthorized)?;

    let token = random_token();
    let session = Session {
        id: format!("dss_{}", ulid::Ulid::generate()),
        merchant_id: user.merchant_id,
        user_id: user.user_id,
        name: user.name,
        email,
        csrf_token: random_token(),
        expires_at: Utc::now() + TimeDelta::seconds(SESSION_AGE_SECONDS),
    };
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    // Serialize login against password changes after the expensive password check.
    let current: String =
        sql::query_scalar("SELECT password_hash FROM users WHERE id = $1 FOR UPDATE")
            .sqlite("SELECT password_hash FROM users WHERE id = $1")
            .bind(&session.user_id)
            .fetch_one(&mut tx)
            .await
            .map_err(db_error)?;
    if current != user.password_hash {
        return Err(V1Error::unauthorized());
    }
    if let Some(previous) = session_token(&headers) {
        sql::query("DELETE FROM user_sessions WHERE token_hash = $1 AND user_id = $2")
            .bind(api_key_hash(previous))
            .bind(&session.user_id)
            .execute(&mut tx)
            .await
            .map_err(db_error)?;
    }
    sql::query("DELETE FROM user_sessions WHERE expires_at <= now()")
    .sqlite("DELETE FROM user_sessions WHERE expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')")
        .execute(&mut tx)
        .await
        .map_err(db_error)?;
    sql::query(
        "INSERT INTO user_sessions (id, merchant_id, user_id, token_hash, csrf_token, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&session.id)
    .bind(&session.merchant_id)
    .bind(&session.user_id)
    .bind(api_key_hash(&token))
    .bind(&session.csrf_token)
    .bind(session.expires_at)
    .execute(&mut tx)
    .await
    .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok((
        [(
            header::SET_COOKIE,
            cookie(&state, &token, SESSION_AGE_SECONDS)?,
        )],
        session_json(&state, &session),
    )
        .into_response())
}

pub(super) async fn require_session(
    State(state): State<ApiState>,
    mut request: Request,
    next: Next,
) -> Result<Response, V1Error> {
    let token = session_token(request.headers()).ok_or_else(V1Error::unauthorized)?;
    let session: Session = sql::query_as(
        "SELECT s.id, s.merchant_id, s.user_id, m.name, u.email, s.csrf_token, s.expires_at
         FROM user_sessions s JOIN merchants m ON m.id = s.merchant_id
         JOIN users u ON u.id = s.user_id AND u.merchant_id = s.merchant_id
         WHERE s.token_hash = $1 AND s.expires_at > now()",
    )
                           .sqlite("SELECT s.id, s.merchant_id, s.user_id, m.name, u.email, s.csrf_token, s.expires_at
         FROM user_sessions s JOIN merchants m ON m.id = s.merchant_id
         JOIN users u ON u.id = s.user_id AND u.merchant_id = s.merchant_id
         WHERE s.token_hash = $1 AND s.expires_at > (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')")
    .bind(api_key_hash(token))
    .fetch_optional(&state.pool)
    .await
    .map_err(db_error)?
    .ok_or_else(V1Error::unauthorized)?;
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        let csrf = request
            .headers()
            .get("x-csrf-token")
            .map(HeaderValue::as_bytes)
            .unwrap_or_default();
        if !bool::from(csrf.ct_eq(session.csrf_token.as_bytes())) {
            return Err(V1Error::forbidden_message("valid CSRF token required"));
        }
    }
    request.extensions_mut().insert(
        Merchant::from_dashboard(&session.merchant_id)
            .map_err(super::super::sessions::auth_error)?,
    );
    request.extensions_mut().insert(session);
    Ok(next.run(request).await)
}

pub(super) async fn current_session(
    State(state): State<ApiState>,
    axum::Extension(session): axum::Extension<Session>,
) -> impl IntoResponse {
    session_json(&state, &session)
}

pub(super) async fn logout(
    State(state): State<ApiState>,
    axum::Extension(session): axum::Extension<Session>,
) -> Result<Response, V1Error> {
    sql::query("DELETE FROM user_sessions WHERE id = $1")
        .bind(session.id)
        .execute(&state.pool)
        .await
        .map_err(db_error)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie(&state, "", 0)?)],
    )
        .into_response())
}

fn session_json(state: &ApiState, session: &Session) -> Json<serde_json::Value> {
    Json(json!({
        "merchant": {"id": session.merchant_id, "name": session.name},
        "user": {"id": session.user_id, "email": session.email},
        "csrf_token": session.csrf_token,
        "expires_at": session.expires_at.timestamp(),
        "demo": state.app_env == AppEnv::Demo
    }))
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|cookie| cookie.to_str().ok())
        .flat_map(|cookie| cookie.split(';'))
        .find_map(|field| {
            let (name, token) = field.trim().split_once('=')?;
            (name == COOKIE && token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(token)
        })
}

fn cookie(state: &ApiState, token: &str, max_age: i64) -> Result<HeaderValue, V1Error> {
    let secure =
        if state.app_env == AppEnv::Production || state.public_base_url.starts_with("https://") {
            "; Secure"
        } else {
            ""
        };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/dashboard; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}"
    ))
    .map_err(|_| V1Error::unavailable("unavailable", "could not issue session cookie"))
}

fn normalize_email(email: &str) -> Option<String> {
    let email = email.trim();
    let (local, domain) = email.split_once('@')?;
    (email.len() <= 254
        && !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.contains('@')
        && email.bytes().all(|b| b.is_ascii_graphic()))
    .then(|| email.to_ascii_lowercase())
}

pub(super) fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn password_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, V1Error> {
    let permit = PASSWORD_WORK
        .try_acquire()
        .map_err(|_| V1Error::rate_limited())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| V1Error::unavailable("unavailable", "password verification is unavailable"))
}

fn derive_password(password: &str) -> String {
    let salt = Uuid::new_v4();
    let mut hash = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        PASSWORD_ITERATIONS,
        salt.as_bytes(),
        password.as_bytes(),
        &mut hash,
    );
    format!("pbkdf2-sha256${}${}", salt.simple(), hex::encode(hash))
}

fn verify_password(password: &str, stored: Option<&str>) -> bool {
    let parsed = stored.and_then(|value| {
        let fields = value.strip_prefix("pbkdf2-sha256$")?;
        let (salt, hash) = fields.split_once('$')?;
        let salt = Uuid::parse_str(salt).ok()?;
        let mut decoded = [0u8; 32];
        hex::decode_to_slice(hash, &mut decoded).ok()?;
        Some((salt, decoded))
    });
    let (salt, hash) = parsed.unwrap_or((Uuid::nil(), [0u8; 32]));
    let result = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        PASSWORD_ITERATIONS,
        salt.as_bytes(),
        password.as_bytes(),
        &hash,
    );
    parsed.is_some() && result.is_ok()
}

#[derive(sqlx::FromRow)]
struct LoginRow {
    user_id: String,
    merchant_id: String,
    name: String,
    password_hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PasswordChange {
    current_password: String,
    new_password: String,
}

pub(super) async fn change_password(
    State(state): State<ApiState>,
    axum::Extension(session): axum::Extension<Session>,
    body: Result<Json<PasswordChange>, JsonRejection>,
) -> Result<StatusCode, V1Error> {
    let Json(body) = body?;
    if !(12..=256).contains(&body.new_password.chars().count())
        || body.current_password.len() > 1024
        || body.current_password == body.new_password
    {
        return Err(V1Error::invalid(
            "invalid_password",
            "Choose a different password with 12 to 256 characters.",
        ));
    }
    let original: String =
        sql::query_scalar("SELECT password_hash FROM users WHERE id=$1 AND merchant_id=$2")
            .bind(&session.user_id)
            .bind(&session.merchant_id)
            .fetch_one(&state.pool)
            .await
            .map_err(db_error)?;
    let hash = original.clone();
    let replacement = password_work(move || {
        verify_password(&body.current_password, Some(&hash))
            .then(|| derive_password(&body.new_password))
    })
    .await?
    .ok_or_else(|| V1Error::invalid("incorrect_password", "Current password is incorrect."))?;
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    let changed = sql::query(
        "UPDATE users SET password_hash=$1 WHERE id=$2 AND password_hash=$3
        AND EXISTS (SELECT 1 FROM user_sessions WHERE id=$4 AND user_id=$2)",
    )
    .bind(replacement)
    .bind(&session.user_id)
    .bind(original)
    .bind(&session.id)
    .execute(&mut tx)
    .await
    .map_err(db_error)?;
    if changed.rows_affected() != 1 {
        return Err(V1Error::unauthorized());
    }
    sql::query("DELETE FROM user_sessions WHERE user_id=$1 AND id<>$2")
        .bind(&session.user_id)
        .bind(&session.id)
        .execute(&mut tx)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn logout_others(
    State(state): State<ApiState>,
    axum::Extension(session): axum::Extension<Session>,
) -> Result<StatusCode, V1Error> {
    sql::query("DELETE FROM user_sessions WHERE user_id=$1 AND id<>$2")
        .bind(session.user_id)
        .bind(session.id)
        .execute(&state.pool)
        .await
        .map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}
