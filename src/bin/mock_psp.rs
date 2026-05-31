use axum::{routing::{get, post}, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{env, net::SocketAddr, time::Duration};
use tokio::time::sleep;
use tracing::info;
use uuid::Uuid;

#[derive(Deserialize)]
struct ChargeRequest {
    card_token: String,
    amount_cents: i64,
}

#[derive(Serialize)]
struct ChargeResponse {
    status: String,
    psp_ref: Option<String>,
    code: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();
    let app = Router::new()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "service": "mock psp",
                    "ok": true,
                    "health": "/health",
                    "charge": "POST /charge"
                }))
            }),
        )
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/charge", post(charge));
    let addr: SocketAddr = env::var("PSP_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:4001".into())
        .parse()?;
    info!(%addr, "mock psp listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn charge(Json(req): Json<ChargeRequest>) -> (axum::http::StatusCode, Json<ChargeResponse>) {
    if req.amount_cents < 0 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(ChargeResponse {
                status: "failed".into(),
                psp_ref: None,
                code: Some("invalid_amount".into()),
            }),
        );
    }
    match req.card_token.as_str() {
        "tok_success" => {
            sleep(Duration::from_millis(100)).await;
            (
                axum::http::StatusCode::OK,
                Json(ChargeResponse {
                    status: "succeeded".into(),
                    psp_ref: Some(Uuid::new_v4().to_string()),
                    code: None,
                }),
            )
        }
        "tok_insufficient_funds" => fail("insufficient_funds").await,
        "tok_card_declined" => fail("card_declined").await,
        "tok_timeout" => {
            sleep(Duration::from_secs(30)).await;
            (
                axum::http::StatusCode::OK,
                Json(ChargeResponse {
                    status: "succeeded".into(),
                    psp_ref: Some(Uuid::new_v4().to_string()),
                    code: None,
                }),
            )
        }
        "tok_network_error" => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(ChargeResponse {
                status: "failed".into(),
                psp_ref: None,
                code: Some("network_error".into()),
            }),
        ),
        _ => fail("unknown_token").await,
    }
}

async fn fail(code: &str) -> (axum::http::StatusCode, Json<ChargeResponse>) {
    sleep(Duration::from_millis(100)).await;
    (
        axum::http::StatusCode::OK,
        Json(ChargeResponse {
            status: "failed".into(),
            psp_ref: None,
            code: Some(code.into()),
        }),
    )
}
