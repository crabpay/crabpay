use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, Query, State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use chrono::SecondsFormat;

use crate::address::ReceivingAddress;
use crate::config::AppEnv;
use chrono::Utc;

use crate::payment::postgres::{BulkImportError, ScannerRequirement};
use crate::payment::{
    Asset, BaseUnits, CreatePayment, CreatePaymentService, ExternalId, IdempotencyKey, ListError,
    Network, Payment, PaymentFilters, PaymentId, PaymentStatus, PaymentStore, PostgresStore,
    ResolveError, ReviewAction, SystemClock, SystemIds,
};

use super::auth::Merchant;
use super::dto::{
    AddressResponse, BulkImportAddressesRequest, BulkImportAddressesResponse, CreatePaymentRequest,
    ImportAddressRequest, PaymentListResponse, PaymentResponse, ResolvePaymentRequest,
};
use super::error::ApiError;
use super::sessions::auth_error;
use super::state::ApiState;
use super::v1error::V1Error;

/// Creates a payment or replays the same idempotency key.
pub async fn create_payment(
    State(state): State<ApiState>,
    merchant: Merchant,
    headers: HeaderMap,
    Json(body): Json<CreatePaymentRequest>,
) -> Result<(StatusCode, Json<PaymentResponse>), ApiError> {
    merchant.require("payments:write")?;
    let idempotency_key = header_value(&headers, "idempotency-key").ok_or(ApiError::bad(
        "idempotency_key_required",
        "Idempotency-Key is required",
    ))?;
    let command = command_from_request(
        &merchant,
        idempotency_key,
        &body,
        state.default_expiry_seconds,
    )?;
    let scanner_requirement = match (command.network, state.tron_scanner_network) {
        _ if state.app_env == AppEnv::Demo => ScannerRequirement::Unavailable,
        (Network::Base, _) if state.base_enabled => ScannerRequirement::Checkpoint,
        (Network::Base, _) => ScannerRequirement::Unavailable,
        (network, Some(configured)) if network == configured => ScannerRequirement::Checkpoint,
        (_, Some(_)) => ScannerRequirement::Unavailable,
        (_, None) if command.asset == Asset::Trx || state.app_env == AppEnv::Production => {
            ScannerRequirement::Unavailable
        }
        (_, None) => ScannerRequirement::None,
    };
    let store = PostgresStore::new(state.pool).with_scanner_requirement(scanner_requirement);
    let service = CreatePaymentService::new(store, SystemClock, SystemIds);
    match service.execute(command).await {
        Ok(outcome) => {
            let status = if outcome.is_replay() {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            Ok((
                status,
                Json(payment_response(outcome.payment(), &state.public_base_url)),
            ))
        }
        Err(err) => Err(ApiError::from_create(err)),
    }
}

/// Lists the merchant's payments, newest first.
pub async fn list_payments(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<ListQuery>,
) -> Result<Json<PaymentListResponse>, ApiError> {
    merchant.require("payments:read")?;
    let starting_after = match query.starting_after.as_deref() {
        Some(raw) => Some(
            PaymentId::parse(raw)
                .map_err(|_| ApiError::bad("invalid_cursor", "starting_after is invalid"))?,
        ),
        None => None,
    };
    let filters = PaymentFilters {
        network: filter_network(query.network.as_deref())?,
        asset: query
            .asset
            .as_deref()
            .map(Asset::parse)
            .transpose()
            .map_err(|_| ApiError::bad("invalid_asset", "asset is not supported"))?,
        status: query
            .status
            .as_deref()
            .map(|value| {
                PaymentStatus::parse(value)
                    .ok_or_else(|| ApiError::bad("invalid_status", "status is not supported"))
            })
            .transpose()?,
    };
    let store = PostgresStore::new(state.pool);
    match store
        .list_payments(
            &merchant.id,
            starting_after.as_ref(),
            query.limit.unwrap_or(20),
            filters,
        )
        .await
    {
        Ok(page) => Ok(Json(PaymentListResponse {
            data: page
                .payments
                .iter()
                .map(|payment| payment_response(payment, &state.public_base_url))
                .collect(),
            has_more: page.has_more,
        })),
        Err(ListError::UnknownCursor) => Err(ApiError::bad(
            "invalid_cursor",
            "starting_after was not found",
        )),
        Err(ListError::Database) => Err(ApiError::Unavailable),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct ListQuery {
    limit: Option<u32>,
    starting_after: Option<String>,
    network: Option<String>,
    asset: Option<String>,
    status: Option<String>,
}

/// Returns one payment belonging to the authenticated merchant.
pub async fn get_payment(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path(id): Path<String>,
) -> Result<Json<PaymentResponse>, ApiError> {
    merchant.require("payments:read")?;
    let payment_id = PaymentId::parse(&id).map_err(|_| ApiError::NotFound)?;
    let store = PostgresStore::new(state.pool);
    match store.fetch_payment(&merchant.id, &payment_id).await {
        Ok(Some(payment)) => Ok(Json(payment_response(&payment, &state.public_base_url))),
        Ok(None) => Err(ApiError::NotFound),
        Err(crate::payment::StoreError::Database) => Err(ApiError::Unavailable),
        Err(_) => Err(ApiError::Unavailable),
    }
}

/// Adds one watch-only address to the merchant pool.
pub async fn import_address(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(body): Json<ImportAddressRequest>,
) -> Result<(StatusCode, Json<AddressResponse>), ApiError> {
    merchant.require("payments:write")?;
    let network = Network::from_wire(&body.network)
        .map_err(|_| ApiError::bad("invalid_network", "network is not supported"))?;
    let address = ReceivingAddress::parse(network, &body.address).map_err(|_| {
        ApiError::bad(
            "invalid_address",
            "address does not match the selected network",
        )
    })?;
    if !allowed_receiving_address(state.app_env, network, &address) {
        return Err(ApiError::bad(
            "invalid_address",
            "demo requires synthetic Base addresses starting with 0xdeaddec0",
        ));
    }
    let store = PostgresStore::new(state.pool);
    match store
        .import_address(merchant.id, network, address.clone())
        .await
    {
        Ok(()) => Ok((
            StatusCode::CREATED,
            Json(AddressResponse {
                network: network.as_str().to_owned(),
                address: address.as_str().to_owned(),
                state: "available".to_owned(),
            }),
        )),
        Err(crate::payment::StoreError::AddressExists) => Err(ApiError::conflict(
            "address_exists",
            "receiving address is already imported",
        )),
        Err(_) => Err(ApiError::Unavailable),
    }
}

/// Imports a complete batch or leaves the pool untouched.
pub async fn bulk_import_addresses(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    headers: HeaderMap,
    body: Result<Json<BulkImportAddressesRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<BulkImportAddressesResponse>), V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:write").map_err(auth_error)?;
    let key = super::sessions::idempotency(&headers)?;
    let Json(body) = body?;
    let network = Network::from_wire(&body.network).map_err(|_| {
        V1Error::invalid_param("invalid_network", "network", "network is not supported")
    })?;
    if !(1..=100).contains(&body.addresses.len()) {
        return Err(V1Error::invalid_param(
            "invalid_addresses",
            "addresses",
            "addresses must contain 1 to 100 entries",
        ));
    }
    let mut seen = HashSet::new();
    let mut addresses = Vec::with_capacity(body.addresses.len());
    for (index, input) in body.addresses.iter().enumerate() {
        let param = format!("addresses[{index}]");
        let address = ReceivingAddress::parse(network, input).map_err(|_| {
            V1Error::invalid_param(
                "invalid_address",
                &param,
                "address does not match the selected network",
            )
        })?;
        if !allowed_receiving_address(state.app_env, network, &address) {
            return Err(V1Error::invalid_param(
                "invalid_address",
                param,
                "demo requires synthetic Base addresses starting with 0xdeaddec0",
            ));
        }
        if !seen.insert(address.as_str().to_owned()) {
            return Err(V1Error::conflict_param(
                "address_exists",
                param,
                "address is repeated in the batch",
            ));
        }
        addresses.push(address);
    }

    let store = PostgresStore::new(state.pool);
    let replay = match store
        .bulk_import_addresses(&merchant.id, &key, network, &addresses)
        .await
    {
        Ok(replay) => replay,
        Err(BulkImportError::AddressExists(index)) => {
            return Err(V1Error::conflict_param(
                "address_exists",
                format!("addresses[{index}]"),
                "receiving address is already imported",
            ));
        }
        Err(BulkImportError::IdempotencyConflict) => {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key was already used with a different payload",
            ));
        }
        Err(BulkImportError::Store(_)) => return Err(auth_error(ApiError::Unavailable)),
    };
    let body = BulkImportAddressesResponse {
        imported_count: addresses.len(),
        data: addresses
            .iter()
            .map(|address| AddressResponse {
                network: network.as_str().to_owned(),
                address: address.as_str().to_owned(),
                state: "available".to_owned(),
            })
            .collect(),
    };
    Ok((
        if replay {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(body),
    ))
}

#[derive(serde::Deserialize)]
pub struct AddressQuery {
    network: Option<String>,
    state: Option<String>,
}

/// Lists the merchant's imported addresses, oldest first.
pub async fn list_addresses(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<AddressQuery>,
) -> Result<Json<Vec<AddressResponse>>, ApiError> {
    merchant.require("payments:read")?;
    let network = filter_network(query.network.as_deref())?;
    let address_state = query.state.as_deref();
    if address_state
        .is_some_and(|value| !matches!(value, "available" | "reserved" | "used" | "disabled"))
    {
        return Err(ApiError::bad(
            "invalid_state",
            "address state is not supported",
        ));
    }
    let store = PostgresStore::new(state.pool);
    match store
        .list_addresses(&merchant.id, network, address_state)
        .await
    {
        Ok(rows) => Ok(Json(
            rows.into_iter()
                .map(|row| AddressResponse {
                    network: row.network,
                    address: row.address,
                    state: row.state,
                })
                .collect(),
        )),
        Err(_) => Err(ApiError::Unavailable),
    }
}

fn allowed_receiving_address(env: AppEnv, network: Network, address: &ReceivingAddress) -> bool {
    env != AppEnv::Demo || (network == Network::Base && address.as_str().starts_with("0xdeaddec0"))
}

fn filter_network(network: Option<&str>) -> Result<Option<Network>, ApiError> {
    network
        .map(Network::from_wire)
        .transpose()
        .map_err(|_| ApiError::bad("invalid_network", "network is not supported"))
}

/// Approves or closes a payment that is in `REVIEW_REQUIRED`.
pub async fn resolve_payment(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path(id): Path<String>,
    Json(body): Json<ResolvePaymentRequest>,
) -> Result<Json<PaymentResponse>, ApiError> {
    merchant.require("payments:write")?;
    let action = match body.action.as_str() {
        "approve" => ReviewAction::Approve,
        "close" => ReviewAction::Close,
        _ => {
            return Err(ApiError::bad(
                "invalid_action",
                "action must be approve or close",
            ));
        }
    };
    let reason = body.reason.as_deref().map(str::trim);
    if reason.is_some_and(|value| value.is_empty() || value.chars().count() > 500) {
        return Err(ApiError::bad(
            "invalid_reason",
            "reason must be 1 to 500 characters",
        ));
    }
    let payment_id = PaymentId::parse(&id).map_err(|_| ApiError::NotFound)?;
    let store = PostgresStore::new(state.pool);
    match store
        .resolve_review(
            &merchant.id,
            &payment_id,
            action,
            reason,
            Utc::now(),
            &state.public_base_url,
        )
        .await
    {
        Ok(payment) => Ok(Json(payment_response(&payment, &state.public_base_url))),
        Err(ResolveError::NotFound) => Err(ApiError::NotFound),
        Err(ResolveError::InvalidStatus) => Err(ApiError::conflict(
            "invalid_status",
            "only a payment in review can be approved or closed",
        )),
        Err(ResolveError::Database) => Err(ApiError::Unavailable),
    }
}

fn command_from_request(
    merchant: &Merchant,
    idempotency_key: &str,
    body: &CreatePaymentRequest,
    default_expiry: u64,
) -> Result<CreatePayment, ApiError> {
    let network = Network::from_wire(&body.network)
        .map_err(|_| ApiError::bad("invalid_network", "network is not supported"))?;
    let asset = Asset::parse(&body.asset)
        .ok()
        .filter(|asset| asset.supports(network))
        .ok_or_else(|| ApiError::bad("invalid_asset", "asset is not supported on this network"))?;
    Ok(CreatePayment {
        merchant_id: merchant.id.clone(),
        idempotency_key: IdempotencyKey::parse(idempotency_key)
            .map_err(|_| ApiError::bad("invalid_idempotency_key", "Idempotency-Key is invalid"))?,
        external_id: ExternalId::parse(&body.external_id)
            .map_err(|_| ApiError::bad("invalid_external_id", "external_id is invalid"))?,
        network,
        asset,
        amount: BaseUnits::from_decimal(&body.amount, asset.decimals(network)).map_err(|_| {
            ApiError::bad("invalid_amount", "amount must be a positive decimal string")
        })?,
        expires_in_seconds: body.expires_in_seconds.unwrap_or(default_expiry),
        success_url: body.success_url.clone(),
    })
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// JSON body for a stored payment. Amounts stay decimal strings.
pub fn payment_response(payment: &Payment, public_base_url: &str) -> PaymentResponse {
    let base = public_base_url.trim_end_matches('/');
    PaymentResponse {
        id: payment.id.as_str().to_owned(),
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
        checkout_url: format!("{base}/checkout/{}", payment.checkout_token.as_str()),
    }
}
