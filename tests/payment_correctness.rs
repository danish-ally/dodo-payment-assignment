use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::task::JoinSet;
use uuid::Uuid;

const BASE: &str = "http://127.0.0.1:4000";
const API_KEY: &str = "dodo_test_sk_1234567890";

#[derive(Deserialize)]
struct Customer {
    id: Uuid,
}

#[derive(Deserialize, Clone)]
struct Invoice {
    id: Uuid,
    state: String,
}

fn client() -> Client {
    Client::new()
}

async fn create_customer(http: &Client) -> Customer {
    http.post(format!("{BASE}/customers"))
        .bearer_auth(API_KEY)
        .json(&json!({ "name": "Test Customer", "email": format!("{}@example.com", Uuid::new_v4()) }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn create_invoice(http: &Client) -> Invoice {
    let customer = create_customer(http).await;
    http.post(format!("{BASE}/invoices"))
        .bearer_auth(API_KEY)
        .json(&json!({
            "customer_id": customer.id,
            "due_date": "2026-12-31",
            "line_items": [{ "description": "Seat", "quantity": 1, "unit_amount_cents": 2000 }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn get_invoice(http: &Client, id: Uuid) -> Invoice {
    http.get(format!("{BASE}/invoices/{id}"))
        .bearer_auth(API_KEY)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires docker compose up"]
async fn concurrent_payments_do_not_double_charge() {
    let http = client();
    let invoice = create_invoice(&http).await;
    let mut tasks = JoinSet::new();
    for _ in 0..10 {
        let http = http.clone();
        let invoice_id = invoice.id;
        tasks.spawn(async move {
            http.post(format!("{BASE}/invoices/{invoice_id}/pay"))
                .bearer_auth(API_KEY)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({ "card_token": "tok_success" }))
                .send()
                .await
                .unwrap()
        });
    }

    let mut ok = 0;
    let mut conflicts = 0;
    while let Some(result) = tasks.join_next().await {
        let status = result.unwrap().status();
        if status == StatusCode::OK || status == StatusCode::ACCEPTED {
            ok += 1;
        } else if status == StatusCode::CONFLICT {
            conflicts += 1;
        }
    }
    let final_invoice = get_invoice(&http, invoice.id).await;
    assert_eq!(ok, 1);
    assert_eq!(conflicts, 9);
    assert_eq!(final_invoice.state, "paid");
}

#[tokio::test]
#[ignore = "requires docker compose up"]
async fn idempotency_replay_returns_same_attempt_without_second_charge() {
    let http = client();
    let invoice = create_invoice(&http).await;
    let idem = Uuid::new_v4().to_string();
    let first: Value = http
        .post(format!("{BASE}/invoices/{}/pay", invoice.id))
        .bearer_auth(API_KEY)
        .header("Idempotency-Key", &idem)
        .json(&json!({ "card_token": "tok_success" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = http
        .post(format!("{BASE}/invoices/{}/pay", invoice.id))
        .bearer_auth(API_KEY)
        .header("Idempotency-Key", &idem)
        .json(&json!({ "card_token": "tok_success" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["payment_attempt_id"], second["payment_attempt_id"]);
    assert_eq!(first["status"], second["status"]);
}

#[tokio::test]
#[ignore = "requires docker compose up"]
async fn psp_network_error_leaves_invoice_retriable() {
    let http = client();
    let invoice = create_invoice(&http).await;
    let response = http
        .post(format!("{BASE}/invoices/{}/pay", invoice.id))
        .bearer_auth(API_KEY)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "card_token": "tok_network_error" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    let invoice = get_invoice(&http, invoice.id).await;
    assert_eq!(invoice.state, "payment_failed");
}
