pub mod error;
pub(crate) mod multipart;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::de::DeserializeOwned;
use sqlx::SqlitePool;
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

use crate::{
    auth::{self, Auth},
    config::Config,
    db, shares,
    storage::Storage,
};
use error::{ApiError, Result};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub public_origin: Arc<str>,
    pub db: SqlitePool,
    pub auth: Arc<Auth>,
    pub storage: Arc<Storage>,
}

impl AppState {
    pub async fn new(config: Config) -> anyhow::Result<Self> {
        let storage = Storage::open(&config.data_dir).await?;
        let db = db::open(&config.data_dir).await?;
        storage.recover(&db).await?;
        let public_origin: Arc<str> = config.public_url.origin().ascii_serialization().into();
        Ok(Self {
            config: Arc::new(config),
            public_origin,
            db,
            auth: Arc::new(Auth::new().await?),
            storage: Arc::new(storage),
        })
    }
}

pub fn json<T: DeserializeOwned>(
    request: std::result::Result<Json<T>, JsonRejection>,
) -> Result<T> {
    request.map(|Json(body)| body).map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::limit("The request exceeds the configured byte limit.")
        } else {
            ApiError::invalid("Send a valid JSON request.")
        }
    })
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route(
            "/login",
            post(auth::login).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/logout", post(auth::logout))
        .route("/session", get(auth::session))
        .route("/shares", get(shares::list))
        .route("/shares/pastes", shares::paste_route(&state.config))
        .route("/shares/files", shares::upload::route(&state.config))
        .route("/uploads/{key}", get(shares::upload::get_status))
        .route("/uploads/{key}/discard", post(shares::upload::discard))
        .route("/shares/{id}", delete(shares::delete))
        .route("/public/shares/{token}", get(shares::public))
        .route(
            "/public/shares/{token}/files/{entry_id}",
            get(shares::download::file),
        )
        .route(
            "/public/shares/{token}/archive.zip",
            get(shares::download::archive),
        )
        .fallback(|| async {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "route_not_found",
                "API route not found.",
            )
        })
        .method_not_allowed_fallback(|| async {
            ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "This method is unavailable for the API route.",
            )
        })
        .layer(middleware::from_fn_with_state(state.clone(), check_origin))
        .layer(no_store());

    let index = state.config.static_dir.join("index.html");
    Router::new()
        .merge(
            Router::new()
                .route_service("/", ServeFile::new(&index))
                .route_service("/login", ServeFile::new(&index))
                .layer(SetResponseHeaderLayer::overriding(header::REFERRER_POLICY, HeaderValue::from_static("same-origin")))
                .layer(no_store()),
        )
        .merge(
            Router::new()
                .route_service("/s/{token}", ServeFile::new(&index))
                .route_service("/s/{token}/", ServeFile::new(&index))
                .layer(no_store()),
        )
        .nest_service(
            "/assets",
            Router::new()
                .fallback_service(ServeDir::new(state.config.static_dir.join("assets")))
                .layer(middleware::from_fn(immutable_assets)),
        )
        .nest("/api", api)
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/readyz", get(ready))
        .with_state(state)
        .layer(SetResponseHeaderLayer::if_not_present(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")))
        .layer(SetResponseHeaderLayer::overriding(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")))
        .layer(SetResponseHeaderLayer::overriding(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")))
        .layer(SetResponseHeaderLayer::overriding(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
        )))
}

fn no_store() -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
}

async fn immutable_assets(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    response
}

async fn check_origin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response> {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) && request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        != Some(state.public_origin.as_ref())
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "origin_mismatch",
            "Open Binbin at its configured address to continue.",
        ));
    }
    let response = next.run(request).await;
    let status = response.status();
    if (status.is_client_error() || status.is_server_error())
        && !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    {
        return Ok(ApiError::new(
            status,
            "request_failed",
            "The server could not process this request.",
        )
        .into_response());
    }
    Ok(response)
}

async fn ready(State(state): State<AppState>) -> StatusCode {
    if sqlx::query("SELECT 1").execute(&state.db).await.is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}
