pub mod error;
pub(crate) mod multipart;

use std::{sync::Arc, time::Instant};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, MatchedPath, Request, State, rejection::JsonRejection},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::de::DeserializeOwned;
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};
use tracing::Instrument;
use uuid::Uuid;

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
    pub(crate) open_stats_db: SqlitePool,
    pub auth: Arc<Auth>,
    pub storage: Arc<Storage>,
}

impl AppState {
    pub async fn new(config: Config) -> anyhow::Result<Self> {
        let storage = Storage::open(&config.data_dir).await?;
        let db = db::open(&config.data_dir).await?;
        storage.recover(&db).await?;
        // SQLite can keep waiting for a writer after an async caller times out.
        let open_stats_db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(db.connect_options().as_ref().clone());
        let public_origin: Arc<str> = config.public_url.origin().ascii_serialization().into();
        Ok(Self {
            config: Arc::new(config),
            public_origin,
            db,
            open_stats_db,
            auth: Arc::new(Auth::new().await?),
            storage: Arc::new(storage),
        })
    }

    pub async fn close(&self) {
        self.open_stats_db.close().await;
        self.db.close().await;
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
        .route("/shares/{id}", shares::item_route())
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
                .route("/s/{token}", get(shares::preview::page))
                .route("/s/{token}/", get(shares::preview::page))
                .route("/s/{token}/raw", get(shares::raw))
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
        .layer(SetResponseHeaderLayer::if_not_present(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
        )))
        .layer(middleware::from_fn(log_requests))
}

async fn log_requests(request: Request, next: Next) -> Response {
    if matches!(request.uri().path(), "/healthz" | "/readyz" | "/assets")
        || request.uri().path().starts_with("/assets/")
    {
        return next.run(request).await;
    }
    // Keep request context available when only warnings and errors are logged.
    let span = tracing::error_span!(
        "http_request",
        request_id = %Uuid::new_v4().simple(),
        method = %request.method(),
        path = request.extensions().get::<MatchedPath>().map(MatchedPath::as_str).unwrap_or("unmatched"),
    );
    let started = Instant::now();
    let response = next.run(request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    let latency_ms = started.elapsed().as_millis() as u64;
    span.in_scope(|| {
        if response.status().is_server_error() {
            tracing::error!(
                event = "http.request",
                status,
                latency_ms,
                "HTTP response returned a server error"
            );
        } else {
            tracing::info!(
                event = "http.request",
                status,
                latency_ms,
                "HTTP response ready"
            );
        }
    });
    response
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
        tracing::warn!(
            event = "security.origin_mismatch",
            "Rejected request with mismatched Origin header"
        );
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
    if let Err(error) = sqlx::query("SELECT 1").execute(&state.db).await {
        tracing::error!(event = "health.not_ready", %error, "Readiness check failed");
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
    }
}
