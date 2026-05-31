# Dodo Payments Backend Assignment

Minimal Invoice & Payment Service in Rust using Axum, PostgreSQL, SQLx, and a separate mock PSP service.

## Run

```bash
docker compose up --build
```

Services:

- Invoice API: `http://localhost:4000`
- Mock PSP: `http://localhost:4001`
- Postgres: `localhost:5432`

Demo API key:

```bash
export API_KEY=dodo_test_sk_1234567890
```

## Curl Examples

Create a customer:

```bash
curl -s http://localhost:4000/customers \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"name":"Ada Lovelace","email":"ada@example.com"}'
```

Create an invoice:

```bash
curl -s http://localhost:4000/invoices \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "customer_id":"<customer_id>",
    "due_date":"2026-12-31",
    "line_items":[
      {"description":"Pro plan","quantity":2,"unit_amount_cents":2500}
    ]
  }'
```

Register a webhook endpoint:

```bash
curl -s http://localhost:4000/webhook-endpoints \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"url":"https://webhook.site/<your-id>"}'
```

Successful payment:

```bash
curl -s http://localhost:4000/invoices/<invoice_id>/pay \
  -H "Authorization: Bearer $API_KEY" \
  -H "Idempotency-Key: pay-success-001" \
  -H "Content-Type: application/json" \
  -d '{"card_token":"tok_success"}'
```

Failed payment:

```bash
curl -i http://localhost:4000/invoices/<invoice_id>/pay \
  -H "Authorization: Bearer $API_KEY" \
  -H "Idempotency-Key: pay-fail-001" \
  -H "Content-Type: application/json" \
  -d '{"card_token":"tok_card_declined"}'
```

Timeout behavior:

```bash
curl -i http://localhost:4000/invoices/<invoice_id>/pay \
  -H "Authorization: Bearer $API_KEY" \
  -H "Idempotency-Key: pay-timeout-001" \
  -H "Content-Type: application/json" \
  -d '{"card_token":"tok_timeout"}'
```

The timeout request returns `202 Accepted` after roughly three seconds, leaves the invoice in `payment_pending`, and a background task completes it when the mock PSP returns.

## Tests

The local machine used to create this repository did not have Rust installed, so I could not execute the test suite here. The tests are written as Docker-backed integration checks and can be run after the stack is up:

```bash
docker compose up --build
cargo test --test payment_correctness -- --ignored
```

Covered cases:

- N concurrent `POST /pay` calls for one invoice.
- Idempotency replay returns the same payment attempt response.
- PSP network error leaves invoice in a retriable failed state.

## Demo Video

ScreenRec: https://screenrec.com/share/6paOFPZ8Ey

The required recording should show:

- Architecture overview.
- `docker compose up` and live customer/invoice/payment demo.
- State machine walkthrough.
- One failure-mode walkthrough in code, preferably `tok_timeout` or concurrent payment handling.
