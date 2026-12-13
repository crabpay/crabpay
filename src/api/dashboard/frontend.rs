use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::api::state::ApiState;

include!(concat!(env!("OUT_DIR"), "/dashboard_assets.rs"));

pub(in crate::api) async fn page(State(state): State<ApiState>) -> Response {
    let Some(index) = INDEX else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Dashboard not built. Run npm --prefix web ci and npm --prefix web run build, then rebuild CrabPay.",
        )
            .into_response();
    };
    let policy = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' https:; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";
    let html = index.replace(
        "__REGISTRATION_OPEN__",
        if state.dashboard_registration_open {
            "true"
        } else {
            "false"
        },
    );
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Body::from(html),
    )
        .into_response()
}

pub(super) async fn asset(Path(name): Path<String>) -> Response {
    let Ok(index) = ASSETS.binary_search_by_key(&name.as_str(), |(asset, _)| asset) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        _ => "application/octet-stream",
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (
                header::HeaderName::from_static("x-content-type-options"),
                "nosniff",
            ),
        ],
        Body::from(ASSETS[index].1),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    use super::*;
    use crate::config::AppEnv;

    #[tokio::test]
    async fn dashboard_navigation_and_assets_are_separate_from_api_paths() {
        let state = ApiState::new(
            "crabpay-api",
            PgPoolOptions::new()
                .connect_lazy("postgres://localhost/crabpay")
                .unwrap(),
            "http://localhost:8080",
            900,
            AppEnv::Production,
        );
        let app = crate::api::router(state);
        let get = |path: &str| {
            app.clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        };
        for path in ["/dashboard", "/dashboard/", "/dashboard/payments"] {
            let response = get(path).await.unwrap();
            if INDEX.is_none() {
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                continue;
            }
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let html = std::str::from_utf8(&bytes).unwrap();
            assert!(html.contains("name=\"crabpay-registration\" content=\"false\""));
            assert!(html.contains("/dashboard/assets/"));
        }
        for (name, _) in ASSETS {
            let response = get(&format!("/dashboard/assets/{name}")).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
        }
        for path in ["/dashboard/assets/missing.js", "/dashboard/v1/missing"] {
            assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
        }
    }
}
