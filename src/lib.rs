use anyhow::Context;
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    async_trait,
    extract::{FromRequestParts, Path, Query, State},
    http::{request::Parts, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use chrono::{DateTime, NaiveDate, Utc};
use hmac::{Hmac, Mac};
use rand_core::OsRng;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgPoolOptions, FromRow, PgPool, Postgres, Row, Transaction};
use std::{env, net::SocketAddr, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::{sync::oneshot, time::timeout};
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub psp_url: String,
    pub http: Client,
}

#[derive(Debug, Clone)]
pub struct AuthBusiness {
    pub id: Uuid,
    pub webhook_secret: String,
}

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unprocessable(String),
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            ApiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg),
            ApiError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "unauthorized", msg),
            ApiError::NotFound(msg) => (StatusCode::NOT_FOUND, "not_found", msg),
            ApiError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg),
            ApiError::Unprocessable(msg) => (StatusCode::UNPROCESSABLE_ENTITY, "unprocessable", msg),
            ApiError::Internal(err) => {
                error!(error = ?err, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "internal error".to_string(),
                )
            }
        };
        (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
    }
}

#[async_trait]
impl FromRequestParts<Arc<AppState>> for AuthBusiness {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| ApiError::Unauthorized("missing Authorization header".into()))?;
        let key = header
            .strip_prefix("Bearer ")
            .ok_or_else(|| ApiError::Unauthorized("Authorization must use Bearer token".into()))?;
        let prefix = key_prefix(key);
        let row = sqlx::query(
            r#"SELECT id, api_key_hash, webhook_secret FROM businesses
               WHERE api_key_prefix = $1 AND api_key_revoked_at IS NULL"#,
        )
        .bind(prefix)
        .fetch_optional(&state.db)
        .await
        .context("lookup api key")?;

        let row = row.ok_or_else(|| ApiError::Unauthorized("invalid API key".into()))?;
        let api_key_hash: String = row.get("api_key_hash");
        let parsed = PasswordHash::new(&api_key_hash)
            .map_err(|_| ApiError::Unauthorized("invalid API key".into()))?;
        Argon2::default()
            .verify_password(key.as_bytes(), &parsed)
            .map_err(|_| ApiError::Unauthorized("invalid API key".into()))?;

        Ok(AuthBusiness {
            id: row.get("id"),
            webhook_secret: row.get("webhook_secret"),
        })
    }
}

#[derive(Serialize, FromRow)]
pub struct Customer {
    id: Uuid,
    name: String,
    email: String,
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
pub struct CreateCustomerRequest {
    name: String,
    email: String,
}

#[derive(Deserialize)]
pub struct CreateInvoiceRequest {
    customer_id: Uuid,
    due_date: NaiveDate,
    line_items: Vec<CreateLineItem>,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct CreateLineItem {
    description: String,
    quantity: i32,
    unit_amount_cents: i64,
}

#[derive(Serialize)]
pub struct InvoiceResponse {
    id: Uuid,
    customer_id: Uuid,
    total_amount_cents: i64,
    state: String,
    due_date: NaiveDate,
    line_items: Vec<LineItemResponse>,
    created_at: DateTime<Utc>,
    paid_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, FromRow)]
pub struct LineItemResponse {
    description: String,
    quantity: i32,
    unit_amount_cents: i64,
    amount_cents: i64,
}

#[derive(Deserialize)]
pub struct ListInvoicesQuery {
    state: Option<String>,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct PayInvoiceRequest {
    card_token: String,
}

#[derive(Deserialize)]
pub struct RegisterWebhookRequest {
    url: String,
}

#[derive(Serialize)]
struct PayResponse {
    invoice_id: Uuid,
    payment_attempt_id: Uuid,
    status: String,
    invoice_state: String,
    psp_ref: Option<String>,
    error_code: Option<String>,
}

#[derive(Deserialize)]
struct PspResponse {
    status: String,
    psp_ref: Option<String>,
    code: Option<String>,
}

pub async fn build_state() -> anyhow::Result<Arc<AppState>> {
    let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    let db = PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await
        .context("connect postgres")?;
    sqlx::migrate!("./migrations").run(&db).await.context("run migrations")?;
    ensure_demo_business(&db).await?;

    let http = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .build()
        .context("build http client")?;
    Ok(Arc::new(AppState {
        db,
        psp_url: env::var("PSP_URL").unwrap_or_else(|_| "http://127.0.0.1:4001".into()),
        http,
    }))
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "service": "dodo invoice service",
                    "ok": true,
                    "docs": "See README.md and API.md",
                    "health": "/health"
                }))
            }),
        )
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/customers", post(create_customer).get(list_customers))
        .route("/customers/:id", get(get_customer))
        .route("/invoices", post(create_invoice).get(list_invoices))
        .route("/invoices/:id", get(get_invoice))
        .route("/invoices/:id/pay", post(pay_invoice))
        .route("/webhook-endpoints", post(register_webhook))
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

pub async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .init();
    let state = build_state().await?;
    spawn_webhook_worker(state.clone());
    let addr: SocketAddr = env::var("APP_BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:4000".into())
        .parse()
        .context("parse APP_BIND_ADDR")?;
    info!(%addr, "invoice service listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app(state)).await?;
    Ok(())
}

async fn ensure_demo_business(db: &PgPool) -> anyhow::Result<()> {
    let key = env::var("DEMO_API_KEY").unwrap_or_else(|_| "dodo_test_sk_1234567890".into());
    let prefix = key_prefix(&key);
    let exists: Option<Uuid> = sqlx::query_scalar("SELECT id FROM businesses WHERE api_key_prefix = $1")
        .bind(&prefix)
        .fetch_optional(db)
        .await?;
    if exists.is_some() {
        return Ok(());
    }
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(key.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("hash api key: {e}"))?
        .to_string();
    sqlx::query("INSERT INTO businesses (id, name, api_key_prefix, api_key_hash, webhook_secret) VALUES ($1, $2, $3, $4, $5)")
    .bind(Uuid::new_v4())
    .bind("Demo Business")
    .bind(prefix)
    .bind(hash)
    .bind(format!("whsec_{}", Uuid::new_v4().simple()))
    .execute(db)
    .await?;
    info!("created demo business; API key is available in DEMO_API_KEY");
    Ok(())
}

fn key_prefix(key: &str) -> String {
    key.chars().take(12).collect()
}

async fn create_customer(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Json(req): Json<CreateCustomerRequest>,
) -> Result<Json<Customer>, ApiError> {
    if req.name.trim().is_empty() || req.email.trim().is_empty() {
        return Err(ApiError::BadRequest("name and email are required".into()));
    }
    let row = sqlx::query_as::<_, Customer>(
        "INSERT INTO customers (id, business_id, name, email) VALUES ($1, $2, $3, $4)
         RETURNING id, name, email, created_at",
    )
    .bind(Uuid::new_v4())
    .bind(auth.id)
    .bind(req.name)
    .bind(req.email)
    .fetch_one(&state.db)
    .await
    .context("insert customer")?;
    Ok(Json(row))
}

async fn list_customers(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
) -> Result<Json<Vec<Customer>>, ApiError> {
    let rows = sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, created_at FROM customers WHERE business_id = $1 ORDER BY created_at DESC",
    )
    .bind(auth.id)
    .fetch_all(&state.db)
    .await
    .context("list customers")?;
    Ok(Json(rows))
}

async fn get_customer(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Path(id): Path<Uuid>,
) -> Result<Json<Customer>, ApiError> {
    let row = sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, created_at FROM customers WHERE id = $1 AND business_id = $2",
    )
    .bind(id)
    .bind(auth.id)
    .fetch_optional(&state.db)
    .await
    .context("get customer")?
    .ok_or_else(|| ApiError::NotFound("customer not found".into()))?;
    Ok(Json(row))
}

async fn create_invoice(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Json(req): Json<CreateInvoiceRequest>,
) -> Result<(StatusCode, Json<InvoiceResponse>), ApiError> {
    if req.line_items.is_empty() {
        return Err(ApiError::BadRequest("at least one line item is required".into()));
    }
    let mut total: i64 = 0;
    for item in &req.line_items {
        if item.description.trim().is_empty() || item.quantity <= 0 || item.unit_amount_cents < 0 {
            return Err(ApiError::BadRequest("invalid line item".into()));
        }
        let amount = item
            .unit_amount_cents
            .checked_mul(item.quantity as i64)
            .ok_or_else(|| ApiError::BadRequest("line item amount overflow".into()))?;
        total = total
            .checked_add(amount)
            .ok_or_else(|| ApiError::BadRequest("invoice total overflow".into()))?;
    }
    let customer_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM customers WHERE id = $1 AND business_id = $2)",
    )
    .bind(req.customer_id)
    .bind(auth.id)
    .fetch_one(&state.db)
    .await
    .context("check customer")?;
    if !customer_exists {
        return Err(ApiError::NotFound("customer not found".into()));
    }

    let mut tx = state.db.begin().await.context("begin invoice tx")?;
    let invoice_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO invoices (id, business_id, customer_id, total_amount_cents, state, due_date)
         VALUES ($1, $2, $3, $4, 'open', $5)",
    )
    .bind(invoice_id)
    .bind(auth.id)
    .bind(req.customer_id)
    .bind(total)
    .bind(req.due_date)
    .execute(&mut *tx)
    .await
    .context("insert invoice")?;
    for item in req.line_items {
        let amount = item.unit_amount_cents * item.quantity as i64;
        sqlx::query(
            "INSERT INTO invoice_line_items (id, invoice_id, description, quantity, unit_amount_cents, amount_cents)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::new_v4())
        .bind(invoice_id)
        .bind(item.description)
        .bind(item.quantity)
        .bind(item.unit_amount_cents)
        .bind(amount)
        .execute(&mut *tx)
        .await
        .context("insert line item")?;
    }
    tx.commit().await.context("commit invoice")?;
    enqueue_webhook(&state.db, auth.id, "invoice.created", json!({ "invoice_id": invoice_id })).await?;
    let invoice = fetch_invoice(&state.db, auth.id, invoice_id).await?;
    Ok((StatusCode::CREATED, Json(invoice)))
}

async fn get_invoice(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Path(id): Path<Uuid>,
) -> Result<Json<InvoiceResponse>, ApiError> {
    Ok(Json(fetch_invoice(&state.db, auth.id, id).await?))
}

async fn list_invoices(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Query(query): Query<ListInvoicesQuery>,
) -> Result<Json<Vec<InvoiceResponse>>, ApiError> {
    if let Some(ref state_filter) = query.state {
        validate_state(state_filter)?;
    }
    let ids = if let Some(state_filter) = query.state {
        sqlx::query_scalar(
            "SELECT id FROM invoices WHERE business_id = $1 AND state = $2 ORDER BY created_at DESC",
        )
        .bind(auth.id)
        .bind(state_filter)
        .fetch_all(&state.db)
        .await
        .context("list invoice ids")?
    } else {
        sqlx::query_scalar("SELECT id FROM invoices WHERE business_id = $1 ORDER BY created_at DESC")
            .bind(auth.id)
        .fetch_all(&state.db)
        .await
        .context("list invoice ids")?
    };
    let mut invoices = Vec::with_capacity(ids.len());
    for id in ids {
        invoices.push(fetch_invoice(&state.db, auth.id, id).await?);
    }
    Ok(Json(invoices))
}

async fn pay_invoice(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Path(invoice_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<PayInvoiceRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let idem_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Idempotency-Key header is required".into()))?
        .to_string();
    if idem_key.len() > 200 || idem_key.trim().is_empty() {
        return Err(ApiError::BadRequest("invalid Idempotency-Key".into()));
    }
    let request_hash = request_hash(invoice_id, &req);

    if let Some(existing) = load_idempotency(&state.db, auth.id, &idem_key).await? {
        if existing.request_hash != request_hash {
            return Err(ApiError::Conflict("idempotency key reused with a different request body".into()));
        }
        let body = existing.response_json.unwrap_or_else(|| {
            json!({
                "invoice_id": invoice_id,
                "payment_attempt_id": existing.id,
                "status": "pending",
                "invoice_state": "payment_pending"
            })
        });
        let status = StatusCode::from_u16(existing.http_status.unwrap_or(202) as u16)
            .unwrap_or(StatusCode::ACCEPTED);
        return Ok((status, Json(body)));
    }

    let mut tx = state.db.begin().await.context("begin pay tx")?;
    let row = sqlx::query("SELECT id, state, total_amount_cents FROM invoices WHERE id = $1 AND business_id = $2 FOR UPDATE")
    .bind(invoice_id)
    .bind(auth.id)
    .fetch_optional(&mut *tx)
    .await
    .context("lock invoice")?
    .ok_or_else(|| ApiError::NotFound("invoice not found".into()))?;

    let invoice_state: String = row.get("state");
    let amount_cents: i64 = row.get("total_amount_cents");
    match invoice_state.as_str() {
        "open" | "payment_failed" => {}
        "payment_pending" => return Err(ApiError::Conflict("invoice already has a payment in progress".into())),
        "paid" => return Err(ApiError::Conflict("invoice is already paid".into())),
        "void" | "uncollectible" => return Err(ApiError::Conflict("invoice is terminal and cannot be paid".into())),
        _ => return Err(ApiError::Internal(anyhow::anyhow!("unknown invoice state"))),
    }

    let attempt_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO payment_attempts (id, business_id, invoice_id, idempotency_key, request_hash, status)
         VALUES ($1, $2, $3, $4, $5, 'pending')",
    )
    .bind(attempt_id)
    .bind(auth.id)
    .bind(invoice_id)
    .bind(idem_key)
    .bind(request_hash)
    .execute(&mut *tx)
    .await
    .context("insert payment attempt")?;
    sqlx::query("UPDATE invoices SET state = 'payment_pending', updated_at = now() WHERE id = $1")
    .bind(invoice_id)
    .execute(&mut *tx)
    .await
    .context("mark invoice pending")?;
    tx.commit().await.context("commit pay tx")?;

    let (sender, receiver) = oneshot::channel();
    spawn_psp_task(state.clone(), auth.id, invoice_id, attempt_id, req.card_token, amount_cents, Some(sender));
    match timeout(Duration::from_secs(3), receiver).await {
        Ok(Ok(Ok((status, body)))) => Ok((status, Json(body))),
        Ok(Ok(Err(err))) => Err(err),
        _ => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "invoice_id": invoice_id,
                "payment_attempt_id": attempt_id,
                "status": "pending",
                "invoice_state": "payment_pending"
            })),
        )),
    }
}

#[derive(sqlx::FromRow)]
struct IdempotencyRow {
    id: Uuid,
    request_hash: String,
    http_status: Option<i32>,
    response_json: Option<Value>,
}

async fn load_idempotency(db: &PgPool, business_id: Uuid, key: &str) -> Result<Option<IdempotencyRow>, ApiError> {
    sqlx::query_as::<_, IdempotencyRow>(
        "SELECT id, request_hash, http_status, response_json FROM payment_attempts
         WHERE business_id = $1 AND idempotency_key = $2",
    )
    .bind(business_id)
    .bind(key)
    .fetch_optional(db)
    .await
    .context("load idempotency")
    .map_err(ApiError::Internal)
}

fn request_hash(invoice_id: Uuid, req: &PayInvoiceRequest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(invoice_id.as_bytes());
    hasher.update(req.card_token.as_bytes());
    hex::encode(hasher.finalize())
}

fn spawn_psp_task(
    state: Arc<AppState>,
    business_id: Uuid,
    invoice_id: Uuid,
    attempt_id: Uuid,
    card_token: String,
    amount_cents: i64,
    sender: Option<oneshot::Sender<Result<(StatusCode, Value), ApiError>>>,
) {
    tokio::spawn(async move {
        let result = complete_psp_payment(state, business_id, invoice_id, attempt_id, card_token, amount_cents).await;
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    });
}

async fn complete_psp_payment(
    state: Arc<AppState>,
    business_id: Uuid,
    invoice_id: Uuid,
    attempt_id: Uuid,
    card_token: String,
    amount_cents: i64,
) -> Result<(StatusCode, Value), ApiError> {
    let psp_result = state
        .http
        .post(format!("{}/charge", state.psp_url))
        .json(&json!({ "card_token": card_token, "amount_cents": amount_cents }))
        .send()
        .await;

    let mut tx = state.db.begin().await.context("begin psp completion tx")?;
    let response = match psp_result {
        Ok(resp) if resp.status().is_success() => {
            let body: PspResponse = resp.json().await.context("parse psp success")?;
            if body.status == "succeeded" {
                persist_success(&mut tx, business_id, invoice_id, attempt_id, body.psp_ref).await?
            } else {
                persist_failure(&mut tx, business_id, invoice_id, attempt_id, body.code.or(Some("psp_failed".into()))).await?
            }
        }
        Ok(resp) => {
            let code = format!("psp_http_{}", resp.status().as_u16());
            persist_failure(&mut tx, business_id, invoice_id, attempt_id, Some(code)).await?
        }
        Err(err) => {
            let code = if err.is_timeout() { "psp_timeout" } else { "psp_network_error" }.to_string();
            persist_failure(&mut tx, business_id, invoice_id, attempt_id, Some(code)).await?
        }
    };
    tx.commit().await.context("commit psp completion")?;
    Ok(response)
}

async fn persist_success(
    tx: &mut Transaction<'_, Postgres>,
    business_id: Uuid,
    invoice_id: Uuid,
    attempt_id: Uuid,
    psp_ref: Option<String>,
) -> Result<(StatusCode, Value), ApiError> {
    sqlx::query(
        "UPDATE invoices SET state = 'paid', paid_at = now(), updated_at = now()
         WHERE id = $1 AND business_id = $2 AND state = 'payment_pending'",
    )
    .bind(invoice_id)
    .bind(business_id)
    .execute(&mut **tx)
    .await
    .context("mark paid")?;
    let body = json!(PayResponse {
        invoice_id,
        payment_attempt_id: attempt_id,
        status: "succeeded".into(),
        invoice_state: "paid".into(),
        psp_ref: psp_ref.clone(),
        error_code: None,
    });
    sqlx::query(
        "UPDATE payment_attempts SET status = 'succeeded', psp_ref = $1, http_status = 200,
         response_json = $2, updated_at = now() WHERE id = $3",
    )
    .bind(psp_ref)
    .bind(body.clone())
    .bind(attempt_id)
    .execute(&mut **tx)
    .await
    .context("mark attempt succeeded")?;
    enqueue_webhook_tx(tx, business_id, "invoice.paid", json!({ "invoice_id": invoice_id, "payment_attempt_id": attempt_id })).await?;
    Ok((StatusCode::OK, body))
}

async fn persist_failure(
    tx: &mut Transaction<'_, Postgres>,
    business_id: Uuid,
    invoice_id: Uuid,
    attempt_id: Uuid,
    error_code: Option<String>,
) -> Result<(StatusCode, Value), ApiError> {
    sqlx::query(
        "UPDATE invoices SET state = 'payment_failed', updated_at = now()
         WHERE id = $1 AND business_id = $2 AND state = 'payment_pending'",
    )
    .bind(invoice_id)
    .bind(business_id)
    .execute(&mut **tx)
    .await
    .context("mark failed")?;
    let body = json!(PayResponse {
        invoice_id,
        payment_attempt_id: attempt_id,
        status: "failed".into(),
        invoice_state: "payment_failed".into(),
        psp_ref: None,
        error_code: error_code.clone(),
    });
    sqlx::query(
        "UPDATE payment_attempts SET status = 'failed', error_code = $1, http_status = 402,
         response_json = $2, updated_at = now() WHERE id = $3",
    )
    .bind(error_code.clone())
    .bind(body.clone())
    .bind(attempt_id)
    .execute(&mut **tx)
    .await
    .context("mark attempt failed")?;
    enqueue_webhook_tx(tx, business_id, "invoice.payment_failed", json!({ "invoice_id": invoice_id, "payment_attempt_id": attempt_id, "error_code": error_code })).await?;
    Ok((StatusCode::PAYMENT_REQUIRED, body))
}

async fn fetch_invoice(db: &PgPool, business_id: Uuid, id: Uuid) -> Result<InvoiceResponse, ApiError> {
    let invoice = sqlx::query(
        "SELECT id, customer_id, total_amount_cents, state, due_date, created_at, paid_at
         FROM invoices WHERE id = $1 AND business_id = $2",
    )
    .bind(id)
    .bind(business_id)
    .fetch_optional(db)
    .await
    .context("fetch invoice")?
    .ok_or_else(|| ApiError::NotFound("invoice not found".into()))?;
    let line_items = sqlx::query_as::<_, LineItemResponse>(
        "SELECT description, quantity, unit_amount_cents, amount_cents
         FROM invoice_line_items WHERE invoice_id = $1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .context("fetch line items")?;
    Ok(InvoiceResponse {
        id: invoice.get("id"),
        customer_id: invoice.get("customer_id"),
        total_amount_cents: invoice.get("total_amount_cents"),
        state: invoice.get("state"),
        due_date: invoice.get("due_date"),
        line_items,
        created_at: invoice.get("created_at"),
        paid_at: invoice.get("paid_at"),
    })
}

async fn register_webhook(
    State(state): State<Arc<AppState>>,
    auth: AuthBusiness,
    Json(req): Json<RegisterWebhookRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !(req.url.starts_with("http://") || req.url.starts_with("https://")) {
        return Err(ApiError::BadRequest("webhook URL must be http or https".into()));
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO webhook_endpoints (id, business_id, url) VALUES ($1, $2, $3)")
    .bind(id)
    .bind(auth.id)
    .bind(req.url)
    .execute(&state.db)
    .await
    .context("register webhook")?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

async fn enqueue_webhook(db: &PgPool, business_id: Uuid, event_type: &str, payload: Value) -> Result<(), ApiError> {
    let mut tx = db.begin().await.context("begin webhook enqueue")?;
    enqueue_webhook_tx(&mut tx, business_id, event_type, payload).await?;
    tx.commit().await.context("commit webhook enqueue")?;
    Ok(())
}

async fn enqueue_webhook_tx(
    tx: &mut Transaction<'_, Postgres>,
    business_id: Uuid,
    event_type: &str,
    payload: Value,
) -> Result<(), ApiError> {
    sqlx::query("INSERT INTO webhook_events (id, business_id, event_type, payload) VALUES ($1, $2, $3, $4)")
    .bind(Uuid::new_v4())
    .bind(business_id)
    .bind(event_type)
    .bind(payload)
    .execute(&mut **tx)
    .await
    .context("enqueue webhook")?;
    Ok(())
}

fn spawn_webhook_worker(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if let Err(err) = deliver_due_webhooks(state.clone()).await {
                warn!(error = ?err, "webhook delivery loop failed");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

async fn deliver_due_webhooks(state: Arc<AppState>) -> anyhow::Result<()> {
    let events = sqlx::query(
        "SELECT e.id, e.business_id, e.event_type, e.payload, e.attempts, b.webhook_secret
         FROM webhook_events e JOIN businesses b ON b.id = e.business_id
         WHERE e.delivered_at IS NULL AND e.exhausted_at IS NULL AND e.next_attempt_at <= now()
         ORDER BY e.created_at ASC LIMIT 20"
    )
    .fetch_all(&state.db)
    .await?;
    for event in events {
        let event_id: Uuid = event.get("id");
        let business_id: Uuid = event.get("business_id");
        let event_type: String = event.get("event_type");
        let payload: Value = event.get("payload");
        let attempts: i32 = event.get("attempts");
        let webhook_secret: String = event.get("webhook_secret");
        let endpoints = sqlx::query("SELECT url FROM webhook_endpoints WHERE business_id = $1 AND enabled = true")
        .bind(business_id)
        .fetch_all(&state.db)
        .await?;
        if endpoints.is_empty() {
            sqlx::query("UPDATE webhook_events SET delivered_at = now() WHERE id = $1")
                .bind(event_id)
                .execute(&state.db)
                .await?;
            continue;
        }
        let body = json!({
            "id": event_id,
            "type": event_type,
            "created_at": Utc::now(),
            "data": payload
        });
        let body_text = serde_json::to_string(&body)?;
        let timestamp = Utc::now().timestamp();
        let signature = webhook_signature(&webhook_secret, timestamp, &body_text);
        let mut delivered_any = false;
        let mut last_error = None;
        for endpoint in endpoints {
            let url: String = endpoint.get("url");
            let response = state
                .http
                .post(url)
                .header("Dodo-Signature", format!("t={},v1={}", timestamp, signature))
                .header("Content-Type", "application/json")
                .body(body_text.clone())
                .send()
                .await;
            match response {
                Ok(resp) if resp.status().is_success() => delivered_any = true,
                Ok(resp) => last_error = Some(format!("http {}", resp.status())),
                Err(err) => last_error = Some(err.to_string()),
            }
        }
        if delivered_any {
            sqlx::query("UPDATE webhook_events SET delivered_at = now(), attempts = attempts + 1 WHERE id = $1")
                .bind(event_id)
                .execute(&state.db)
                .await?;
        } else {
            let attempts = attempts + 1;
            if attempts >= 8 {
                sqlx::query(
                    "UPDATE webhook_events SET attempts = $2, exhausted_at = now(), last_error = $3 WHERE id = $1",
                )
                .bind(event_id)
                .bind(attempts)
                .bind(last_error)
                .execute(&state.db)
                .await?;
            } else {
                let delay_secs = [10, 30, 60, 300, 900, 1800, 3600][(attempts - 1) as usize];
                sqlx::query(
                    "UPDATE webhook_events SET attempts = $2, next_attempt_at = now() + ($3 || ' seconds')::interval, last_error = $4 WHERE id = $1",
                )
                .bind(event_id)
                .bind(attempts)
                .bind(delay_secs.to_string())
                .bind(last_error)
                .execute(&state.db)
                .await?;
            }
        }
    }
    Ok(())
}

fn webhook_signature(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(format!("{}.{}", timestamp, body).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn validate_state(state: &str) -> Result<(), ApiError> {
    match state {
        "open" | "payment_pending" | "paid" | "payment_failed" | "void" | "uncollectible" => Ok(()),
        _ => Err(ApiError::BadRequest("invalid invoice state filter".into())),
    }
}

pub fn basic_auth_token() -> String {
    STANDARD_NO_PAD.encode("unused")
}
