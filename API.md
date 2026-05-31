# API Documentation

Base URL: `http://localhost:4000`

Authentication: `Authorization: Bearer <api_key>`

Error format:

```json
{
  "error": {
    "code": "conflict",
    "message": "invoice is already paid"
  }
}
```

## Customers

### Create Customer

`POST /customers`

Request:

```json
{
  "name": "Ada Lovelace",
  "email": "ada@example.com"
}
```

Response `201`:

```json
{
  "id": "uuid",
  "name": "Ada Lovelace",
  "email": "ada@example.com",
  "created_at": "2026-05-30T10:00:00Z"
}
```

### Get Customer

`GET /customers/{id}`

### List Customers

`GET /customers`

## Invoices

### Create Invoice

`POST /invoices`

Request:

```json
{
  "customer_id": "uuid",
  "due_date": "2026-12-31",
  "line_items": [
    {
      "description": "Pro plan",
      "quantity": 2,
      "unit_amount_cents": 2500
    }
  ]
}
```

Response `201`:

```json
{
  "id": "uuid",
  "customer_id": "uuid",
  "total_amount_cents": 5000,
  "state": "open",
  "due_date": "2026-12-31",
  "line_items": [
    {
      "description": "Pro plan",
      "quantity": 2,
      "unit_amount_cents": 2500,
      "amount_cents": 5000
    }
  ],
  "created_at": "2026-05-30T10:00:00Z",
  "paid_at": null
}
```

### Get Invoice

`GET /invoices/{id}`

### List Invoices

`GET /invoices?state=open`

Valid states: `open`, `payment_pending`, `paid`, `payment_failed`, `void`, `uncollectible`.

## Payments

### Pay Invoice

`POST /invoices/{id}/pay`

Headers:

- `Idempotency-Key: <unique key>`

Request:

```json
{
  "card_token": "tok_success"
}
```

Mock PSP tokens:

- `tok_success`
- `tok_insufficient_funds`
- `tok_card_declined`
- `tok_timeout`
- `tok_network_error`

Successful response `200`:

```json
{
  "invoice_id": "uuid",
  "payment_attempt_id": "uuid",
  "status": "succeeded",
  "invoice_state": "paid",
  "psp_ref": "uuid",
  "error_code": null
}
```

Failed response `402`:

```json
{
  "invoice_id": "uuid",
  "payment_attempt_id": "uuid",
  "status": "failed",
  "invoice_state": "payment_failed",
  "psp_ref": null,
  "error_code": "card_declined"
}
```

Slow PSP response `202`:

```json
{
  "invoice_id": "uuid",
  "payment_attempt_id": "uuid",
  "status": "pending",
  "invoice_state": "payment_pending"
}
```

## Webhooks

### Register Endpoint

`POST /webhook-endpoints`

Request:

```json
{
  "url": "https://example.com/webhooks/dodo"
}
```

Response `201`:

```json
{
  "id": "uuid"
}
```

Events:

- `invoice.created`
- `invoice.paid`
- `invoice.payment_failed`

Signature header:

`Dodo-Signature: t=<unix_timestamp>,v1=<hmac_sha256_hex>`

The signed payload is `<timestamp>.<raw_json_body>`.
