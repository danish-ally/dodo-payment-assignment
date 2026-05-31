# Design

## 1. Data Model

The core tenant boundary is `businesses`. Every customer, invoice, payment attempt, webhook endpoint, and webhook event carries `business_id`, so API-key authentication naturally scopes all reads and writes.

Tables:

- `businesses`: UUID primary key, name, API-key prefix, Argon2 API-key hash, optional revocation timestamp, webhook secret. The prefix gives fast lookup without storing plaintext keys. At 100x scale I would support multiple active keys per business in a separate `api_keys` table for rotation and audit trails.
- `customers`: UUID primary key, `business_id`, name, email, created timestamp. Indexed by `(business_id, created_at desc)`.
- `invoices`: UUID primary key, `business_id`, `customer_id`, integer `total_amount_cents`, state, due date, timestamps. Indexed by `(business_id, state, created_at desc)` for dashboard-style filtering.
- `invoice_line_items`: UUID primary key, invoice ID, description, quantity, integer unit amount, integer computed amount. The invoice total is stored as a snapshot so later line-item reads do not need to recalculate historical totals.
- `payment_attempts`: UUID primary key, `business_id`, invoice ID, idempotency key, request hash, status, PSP reference/error, cached HTTP response. Unique `(business_id, idempotency_key)` guarantees replay behavior.
- `webhook_endpoints`: URLs registered per business.
- `webhook_events`: outbox-style delivery queue with attempts, next attempt time, delivery and exhaustion timestamps.

UUIDs avoid sequence leakage and are easy to create before inserts. Money is always `BIGINT` cents. No float is used in request validation, storage, or PSP calls.

## 2. Invoice State Machine

```mermaid
stateDiagram-v2
  [*] --> open: invoice.created
  open --> payment_pending: POST /pay accepted
  payment_failed --> payment_pending: retry POST /pay
  payment_pending --> paid: PSP succeeded
  payment_pending --> payment_failed: PSP failed/network error
  open --> void: operator voids invoice
  payment_failed --> void: operator voids invoice
  open --> uncollectible: operator marks uncollectible
  payment_failed --> uncollectible: operator marks uncollectible
  paid --> [*]
  void --> [*]
  uncollectible --> [*]
```

The implemented API exposes create/pay/get/list. `void` and `uncollectible` are modeled but not exposed because the assignment does not require operator endpoints. Terminal states are `paid`, `void`, and `uncollectible`. `payment_failed` is intentionally reversible because the customer can retry with a different card. Invalid transitions are rejected before any PSP call. For example, paying a `paid` invoice returns `409 conflict`, and paying `payment_pending` returns `409` unless the same idempotency key is being replayed.

## 3. Payment Correctness & Failure Modes

(a) If two clients pay the same invoice at the same instant, the service starts a Postgres transaction and locks the invoice row with `SELECT ... FOR UPDATE`. The first request that sees `open` or `payment_failed` inserts a pending payment attempt and moves the invoice to `payment_pending`. The second request waits, then sees `payment_pending` and returns `409`. This row-level lock is simple, local to the invoice, and easier to reason about than advisory locks.

(b) For `tok_timeout`, the API does not wait 30 seconds. It creates a pending attempt, commits `payment_pending`, starts the PSP call in a background task, and waits up to three seconds for a quick answer. If the PSP is still slow, the endpoint returns `202 accepted`. The caller can poll `GET /invoices/{id}`. When the background task receives the PSP success, it marks the invoice `paid`, stores the idempotent response, and enqueues `invoice.paid`.

(c) If the PSP succeeds but the service crashes before persisting success, the attempt remains `pending` and a replay with the same idempotency key returns the pending response instead of charging again. In a production PSP integration I would send the payment attempt ID as the PSP idempotency key and run a reconciliation worker to query the PSP by that key. The mock PSP has no lookup API, so this repository documents the gap rather than pretending it can prove the external result after process death.

(d) If an idempotency key is reused with a different request body, the stored SHA-256 request hash will not match and the API returns `409 conflict`. It does not call the PSP.

(e) If a paid invoice receives another `POST /pay`, the API returns `409 conflict`. Terminal states never call the PSP.

## 4. Webhook Design

Webhook delivery uses an outbox table. API transactions enqueue events such as `invoice.created`, `invoice.paid`, and `invoice.payment_failed`; a background worker delivers them separately, so API responses do not block on merchant endpoints.

Each delivery signs `timestamp.body` using HMAC-SHA256 with the business webhook secret and sends `Dodo-Signature: t=<unix>,v1=<hex>`. Receivers should reject timestamps older than five minutes to prevent replay. Retries use 8 attempts with delays of 10s, 30s, 60s, 5m, 15m, 30m, and 60m. Exhausted events keep `exhausted_at` and `last_error`. A production API should expose webhook event listing/replay so businesses can reconcile missed events.

## 5. API Key Model

The demo business is created at startup with `DEMO_API_KEY`. Clients transmit it as `Authorization: Bearer <key>`. The service stores only an Argon2 hash plus a short prefix for lookup. Revocation is modeled with `api_key_revoked_at`. If a key leaks, the blast radius is one business. At production scale I would move keys into a separate table with last-used timestamps, rotation windows, and per-environment scopes.

## 6. What I Cut and Why

- Refunds and partial payments: useful, but they add a second money state machine.
- Subscriptions, plans, usage billing, credits, and entitlements: explicitly out of scope.
- Operator endpoints for void/uncollectible: the states are modeled, but the assignment focuses on payment correctness.
- Production rate limiting: important for abuse control, but not needed to demonstrate the core payment flow.
- Full webhook management and replay APIs: documented as a production gap to keep the implementation small.

## 7. Production Readiness Gap

Top gaps before shipping:

- Observability: structured logs exist, but metrics, traces, alerting, and payment-attempt dashboards are missing.
- PSP reconciliation: real PSP idempotency keys and a reconciliation job are needed for crash-after-charge cases.
- Audit/security hardening: API-key rotation APIs, audit logs, rate limits, request IDs, and stricter webhook replay validation should be added.
