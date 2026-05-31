# AI Usage

I used ChatGPT/Codex to help implement this assignment quickly.

Specific usage:

- Extracted and summarized the assignment requirements from the provided Word document.
- Used Codex to scaffold the Rust Axum project, SQL migrations, Docker Compose setup, mock PSP, and documentation.
- Used Codex to reason through the payment state machine, especially idempotency and concurrent `POST /pay` behavior.
- Used Codex to draft the first version of `DESIGN.md`, then adjusted it to explicitly call out the crash-after-PSP-success limitation with this mock PSP.

Three decisions I made myself:

- I chose row-level locking with `SELECT ... FOR UPDATE` over advisory locks. Advisory locks were an option, but invoice-row locking keeps the concurrency boundary visible in the data model.
- I chose `payment_pending` as an invoice state. A simpler model could leave the invoice `open` while the PSP call runs, but that makes concurrent double charges harder to reject cleanly.
- I chose to document the crash-after-charge reconciliation gap instead of inventing a fake guarantee. The mock PSP does not expose a lookup API or accept idempotency keys, so true recovery would require a production PSP feature.

One thing AI got wrong or I corrected:

- The first implementation used SQLx compile-time checked macros. That would make Docker builds fragile because the build container does not have a live Postgres database. I changed the code to runtime-checked `sqlx::query` calls so `docker compose up --build` can work on a clean machine.
