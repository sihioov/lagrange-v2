# Repository agent instructions

## Authoritative design baseline

Read the architecture specification and handoff documents before architecture or implementation work.

- `docs/architecture/2026-12-23-rust-web-v2-architecture.md`
- `docs/handoffs/2026-12-23-rust-web-v2-design-brief.md`
- `docs/handoffs/2026-12-23-rust-web-v2-owner-decisions.md`

## Mandatory technical constraints

- Keep the Rust workspace free of `polars`. Read and write Parquet files with `arrow` and `parquet` directly in `lagrange-store`, and compute indicators, strategies, tax, and integer-share ledgers in pure Rust inside `lagrange-core`.
- Do not add `grep -Fq` shell static-check scripts that pin literal strings. Validate behavior with Rust unit, contract, and integration tests, plus Cargo dependency graph (`cargo tree`) isolation checks.
- Keep `COMPOSE_PARALLEL_LIMIT=1` and `CARGO_BUILD_JOBS=2` for 14 GiB host Docker or release builds. Never run concurrent Rust image builds on the 14 GiB host.
- Do not add `nt/` (Nautilus Python), internal Paper (`R5`), live market WebSocket (`R3`), Auth0, multi-user RBAC, or PostgreSQL multi-tenant RLS.

## KIS Open API safety boundary

### Read-only market data (`lagrange-collector::kis_read`)

Allowlist only. Reject every other method, host, path, or TR ID.

- `POST /oauth2/tokenP` (reuse cached token; never issue a token per request).
- `GET /uapi/domestic-stock/v1/quotations/inquire-daily-itemchartprice` (`FHKST03010100`)
- `GET /uapi/domestic-stock/v1/quotations/inquire-price` (`FHKST01010100`)
- `GET /uapi/domestic-stock/v1/quotations/chk-holiday` (`CTCA0903R`, single-page, once per run)
- `GET /uapi/domestic-stock/v1/ksdinfo/paidin-capin` (`HHKDB669100C0`)
- `GET /uapi/domestic-stock/v1/ksdinfo/bonus-issue` (`HHKDB669101C0`)
- `GET /uapi/domestic-stock/v1/ksdinfo/dividend` (`HHKDB669102C0`)
- `GET /uapi/domestic-stock/v1/ksdinfo/merger-split` (`HHKDB669104C0`)
- `GET /uapi/domestic-stock/v1/ksdinfo/rev-split` (`HHKDB669105C0`)
- `GET /uapi/domestic-stock/v1/ksdinfo/cap-dcrs` (`HHKDB669106C0`)

Maintain the 1 req/s ceiling, per-symbol `SHT_CD` queries for ETF11 KSD endpoints, max 10 pages, and fail-closed rejection whenever a final KSD page carries `tr_cont=F` or 100 or more `output1` rows.

### Isolated KIS VTS mock executor (`kis-vts-executor`)

- Hardcode the VTS host `openapivts.koreainvestment.com:29443`. Never add live-account order execution without new explicit Owner approval.
- Isolate `kis-vts-executor` in its own crate, binary, container, DB role (`vts_executor`), and VTS-only credential store.
- Enforce in CI that `lagrange-api` and `lagrange-collector` never depend on `kis-vts-executor`, that `lagrange-api` never depends on `reqwest` or `lagrange-collector`, and that `kis-vts-executor` never depends on `lagrange-store`, `arrow`, or `parquet`.

### Secret redaction and forbidden external sources

- Never print, log, persist in Git, or include in diagnostics any App Key, App Secret, access token, account identifier (`CANO`, `ACNT_PRDT_CD`), raw response body, or free-form broker message.
- Never call OpenDART, `data.go.kr`, `openapi.krx.co.kr`, `data.krx.co.kr`, `kind.krx.co.kr`, `seibro.or.kr`, or `api.seibro.or.kr` from automated code.
- Keep ETF11 `PRICE_RETURN_ONLY` and Stock V2 `FID_ORG_ADJ_PRC=1` screening-only boundaries.
- Never re-run the 2026-12-20 consumed one-time held-out `evaluation` lock without new explicit Owner approval.
