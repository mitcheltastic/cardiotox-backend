mod api;
mod auth;
mod config;
mod db;
mod email;
mod error;
mod logging;
mod models;
mod services;
mod state;
mod telemetry;
mod admin;
mod pipeline;
mod retention;
mod export;

use axum::{response::IntoResponse, routing::get, Router};
use axum_login::AuthManagerLayerBuilder;
use std::{net::SocketAddr, sync::Arc};
use tower_http::{
    cors::CorsLayer,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use axum_login::tower_sessions::{SessionManagerLayer, cookie::SameSite, Expiry};
use tower_sessions_sqlx_store::PostgresStore;
use tower_governor::{governor::GovernorConfigBuilder, GovernorLayer, key_extractor::SmartIpKeyExtractor};

use crate::{
    auth::backend::Backend,
    config::Config,
    email::Mailer,
    error::AppError,
    state::AppState,
};

async fn healthz(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Result<impl IntoResponse, AppError> {
    sqlx::query("SELECT 1").execute(&state.db).await?;
    Ok("OK")
}

async fn livez() -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();

    // 1. Initialize telemetry
    telemetry::init();

    // 2. Load configuration
    let config = Config::from_env()?;

    // 3. Setup Database
    let db = db::connect_and_migrate(&config.database_url).await?;

    // Reset stale simulation jobs (non-fatal)
    pipeline::reset_stale_jobs(&db).await;

    // Trace retention check at startup (non-fatal)
    tracing::info!(
        retention_days = config.retention_trace_days,
        max_jobs_per_user = config.retention_trace_max_jobs_per_user,
        apply_from = %config.retention_apply_from,
        "Trace retention policy active (age limit: {} days, per-user cap: {} jobs, historical cutoff: {})",
        config.retention_trace_days,
        config.retention_trace_max_jobs_per_user,
        config.retention_apply_from,
    );
    match retention::run_trace_eviction(
        &db,
        config.retention_trace_days,
        config.retention_trace_max_jobs_per_user,
        config.retention_apply_from,
        None,
    )
    .await
    {
        Ok(evicted) => {
            if evicted > 0 {
                tracing::info!(evicted_count = evicted, "Startup trace retention eviction completed");
            } else {
                tracing::info!("Startup trace retention check completed (0 jobs evicted)");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "Startup trace retention eviction failed (non-fatal)");
        }
    }

    // 4. Setup Session Store (axum-login requirement)
    let session_store = PostgresStore::new(db.clone());
    session_store.migrate().await?;

    // Cross-site cookie logic
    let mut cookie_secure = config.cookie_secure;
    let samesite = match config.cookie_samesite.as_str() {
        "none" => {
            cookie_secure = true;
            SameSite::None
        }
        _ => SameSite::Lax,
    };

    // Note: Google OAuth top-level redirect works with Lax, but the SPA fetch()-based session
    // needs None+Secure in production (cross-site frontend).
    let session_layer = SessionManagerLayer::new(session_store)
        .with_secure(cookie_secure)
        .with_same_site(samesite)
        .with_expiry(Expiry::OnInactivity(time::Duration::days(7)));

    // 5. Setup AuthManagerLayer
    let backend = Backend { db: db.clone() };
    let auth_layer = AuthManagerLayerBuilder::new(backend, session_layer).build();

    let http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let mailer = Mailer::new(&config, http_client.clone())?;

    // 6. Build app state
    let state = AppState {
        db: db.clone(),
        config: Arc::new(config.clone()),
        mailer,
        http_client,
    };

    // CSRF Note: We do not add a separate CSRF token. CORS is locked to the exact frontend origin 
    // with credentials. State-changing routes are POST with application/json (forces preflight).
    // The CORS allowlist + JSON-only + credentialed-preflight provides robust protection against CSRF.
    let origins = config.frontend_origin.iter()
        .map(|o| o.parse::<axum::http::HeaderValue>())
        .collect::<Result<Vec<_>, _>>()?;

    let cors_layer = CorsLayer::new()
        .allow_origin(tower_http::cors::AllowOrigin::list(origins))
        .allow_credentials(true)
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::DELETE,
        ])
        .allow_headers([axum::http::header::CONTENT_TYPE])
        .expose_headers([axum::http::header::CONTENT_DISPOSITION]);

    let trace_layer = TraceLayer::new_for_http()
        .make_span_with(|request: &axum::http::Request<_>| {
            let req_id = request
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("unknown");
            tracing::info_span!(
                "request",
                request_id = req_id,
                method = %request.method(),
                path = %request.uri().path()
            )
        })
        .on_response(tower_http::trace::DefaultOnResponse::new().include_headers(true));

    let middleware = tower::ServiceBuilder::new()
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .layer(trace_layer)
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(cors_layer)
        .layer(auth_layer);

    // 6.5 Rate Limiter
    let api_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_millisecond(500)
            .burst_size(10)
            .key_extractor(SmartIpKeyExtractor)
            .finish()
            .unwrap(),
    );
    let api_rate_limit_layer = GovernorLayer::new(api_governor_conf);

    let auth_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(1)
            .burst_size(5)
            .key_extractor(SmartIpKeyExtractor)
            .finish()
            .unwrap(),
    );
    let auth_rate_limit_layer = GovernorLayer::new(auth_governor_conf);

    let api_router = api::router().merge(pipeline::router()).layer(api_rate_limit_layer);
    let auth_router = auth::email_auth::unthrottled_router().merge(
        auth::email_auth::rate_limited_router()
            .merge(auth::google_oauth::router())
            .layer(auth_rate_limit_layer),
    );

    // 7. Build router
    let app = Router::new()
        .nest("/api", api_router)
        .nest("/auth", auth_router)
        .nest("/admin", admin::router())
        .route("/healthz", get(healthz))
        .layer(middleware)
        .route("/livez", get(livez))
        .with_state(state);

    // 8. Start server
    let addr = format!("0.0.0.0:{}", config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {}", addr);

    // Periodic trace retention background task (every 1 hour)
    let retention_db = db.clone();
    let retention_days = config.retention_trace_days;
    let retention_cap = config.retention_trace_max_jobs_per_user;
    let retention_apply_from = config.retention_apply_from;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        interval.tick().await; // skip initial tick since startup check already ran
        loop {
            interval.tick().await;
            match retention::run_trace_eviction(
                &retention_db,
                retention_days,
                retention_cap,
                retention_apply_from,
                None,
            )
            .await
            {
                Ok(evicted) => {
                    if evicted > 0 {
                        tracing::info!(evicted_count = evicted, "Periodic trace retention eviction completed");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Periodic trace retention eviction failed (non-fatal)");
                }
            }
        }
    });

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_livez_handler() {
        assert_eq!(livez().await, "ok");
    }

    #[tokio::test]
    async fn test_livez_route() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = Router::new().route("/livez", get(livez));
        let response = app
            .oneshot(Request::builder().uri("/livez").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"ok");
    }
}
