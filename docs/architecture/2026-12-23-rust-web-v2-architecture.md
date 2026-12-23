# Lagrange Rust + Web v2 상세 아키텍처 설계서

작성일 2026-12-23. 이 문서는 [목표서](../handoffs/2026-12-23-rust-web-v2-design-brief.md)와 [Owner 확정 설계 결정서](../handoffs/2026-12-23-rust-web-v2-owner-decisions.md)의 D1부터 D16 합의를 전제로, 하드 제약을 모두 충족하면서 불필요한 크레이트·화면·컨테이너 경계를 최소 단위로 단순화한 Lagrange v2 구현 기준 설계서다. 이 단계는 설계 전용이며 애플리케이션 코드는 포함하지 않는다.

## 0. 기준선과 하드 제약

### 코드 대조 기준점

| 저장소 | 경로 | 확인 커밋 | 대조 항목 |
| --- | --- | --- | --- |
| `Lagrange` | `/data/worktrees/3puw275b/scrawny-beaver` | `origin/develop` `fbbbe33` | `Cargo.toml`, `crates/domain`, `crates/factor-engine`, `crates/market-data`, `crates/kis-client`, `crates/job-queue/src/owner_beta`, `deploy/compose/compose.yml`, `deploy/nginx/nginx.conf`, `scripts/ops/lib/release-image-manifest.sh`, `apps/web` |
| `lagrange-vts` | `/data/workspace/lagrange-vts` | `origin/main` `c035ce3` (PR #17 `953e625`) | `vts/kis.py`, `vts/kis_vts.py`, `vts/kis_vts_orders.py`, `vts/order_limits.py`, `vts/order_models.py`, `vts/orders.py`, `vts/auto_orders.py`, `vts/order_repository.py`, `vts/worker_env.py` |
| `lagrange-alpha` | `/data/research/lagrange-alpha` | `origin/main` `eb9ad40` | `src/lagrange_alpha/profiles.py`, `ledger.py`, `strategies.py`, `panel_io.py`, `live_journal/planner.py`, `live_journal/reconciler.py` |

### 변경 불가 하드 제약

1. **KIS 읽기 전용과 주문 실행기의 컴파일 타임 및 런타임 격리.** 시세 수집 허용 목록은 `POST /oauth2/tokenP`와 9개 읽기 전용 `GET` 경로만 허용한다. 주문 실행기(`kis-vts-executor`)는 VTS 호스트(`openapivts.koreainvestment.com:29443`)를 상수로 고정하고 별도 크레이트, 바이너리, 컨테이너, DB Role(`vts_executor`), 시크릿 마운트로 격리한다. `lagrange-api`와 `lagrange-collector`는 `kis-vts-executor`를 의존하지 못하며, `lagrange-api`는 어떠한 KIS 클라이언트나 KIS 자격증명도 갖지 않는다.
2. **실계좌 실거래 금지 및 외부 금지 출처 차단.** 실거래 주문 코드는 작성하지 않는다. OpenDART, `data.go.kr`, `openapi.krx.co.kr`, `data.krx.co.kr`, `kind.krx.co.kr`, `seibro.or.kr`, `api.seibro.or.kr` 자동 호출을 금지한다. ETF11은 `PRICE_RETURN_ONLY`, Stock V2는 `FID_ORG_ADJ_PRC=1` 참고용 스크리닝 경계를 유지한다. 2026-12-20 소비된 1회용 held-out `evaluation` 잠금은 Owner 명시 재승인 없이 재실행하지 않는다.
3. **시크릿·계좌·원시 응답 비노출.** App Key, App Secret, 액세스 토큰, 계좌번호(`CANO`, `ACNT_PRDT_CD`), 원시 응답 본문, 브로커 자유 문자열 메시지는 로그, DB, Git, HTTP 응답, 진단에 남기지 않는다.
4. **Polars 금지.** Rust 워크스페이스 전체에서 `polars` 의존성을 배제한다. Parquet 입출력은 `arrow`와 `parquet` 크레이트만 직접 사용하고, 지표·전략·세금·정수주 원장은 순수 Rust로 계산한다.
5. **14 GiB 단일 호스트 자원 제약.** 로컬 `cargo check`, `cargo test`, Docker 이미지 빌드가 OOM 없이 완주해야 하며, 호스트 빌드 시 `COMPOSE_PARALLEL_LIMIT=1`과 `CARGO_BUILD_JOBS=2`를 지킨다. `grep -Fq` 셸 리터럴 고정 검사를 만들지 않는다.
6. **단일 Owner 로컬 인증과 단순 Cold Cutover.** Auth0, 다중 사용자, PG RLS, 상시 무중단 롤링 배포, `:8443` 병행 Shadow 서버를 배제한다.

### 첫 원리 단순화 요약 (초안 8크레이트·6화면 대비)

하드 제약을 유지하면서 단일 호출자 래퍼와 중복 화면을 제거한 최종 구조다.

| 축 | 구 `Lagrange` (`fbbbe33`) | 결정서 초안 (D2/D12) | 최종 단순화 설계 | 절감 근거 |
| --- | --- | --- | --- | --- |
| Rust 크레이트 | 16개 워크스페이스 멤버 (`polars` 포함) | 8개 크레이트 | **5개 크레이트** | 단일 호출자 크레이트(`kis-market-data`)와 Polars 회피용 분리(`domain`/`engine`, `storage`/`db`)를 통합하고, 실제 격리·순수성 경계만 유지 |
| 상시 컨테이너 | 24개 Compose 서비스, 13개 고정 이미지 | 상시 3개 + 단발성 1개 + opt-in 1개 | **상시 3개 + 단발성 1개 + opt-in 1개** | `nginx`, `postgres`, `lagrange-api` 3개만 상시 유지, Node 24 컨테이너 제거 |
| PostgreSQL 스키마 | 152개 마이그레이션, 7개 Role, RLS | `0001_init.sql`, 3개 Role | **14개 테이블, 3개 Role, RLS 0개** | 단일 Owner 기준 큐·권한·Paper·WS 테이블 제거, `vts_*` 4개 테이블만 `vts_executor`에 격리 |
| 웹 UI 화면 | 12개 인증 라우트 (Next.js SSR) | 6개 화면 (Vite SPA) | **4개 화면 (+ `/login`)** | ETF11 추천과 시뮬레이션을 `/` 단일 전략 화면의 두 탭으로 통합, 종목 상세는 `/stocks?symbol=` 마스터-디테일로 통합 |
| 교차 저장소 연결 코드 | 8,426줄 + SQLite 2종 + Python 복제본 | Rust 단일 출처 | **0줄 (PG 4개 테이블 직결)** | `vts-strategy-signal`, `owner_beta_vts_handoff`, Python VTS 서버, Python 복제 원장 전부 폐기 |

---

## 1. 구조 선택 근거 (B안 대 C안)

### 1.1 B안(본체 내부 해체) 대 C안(신규 워크스페이스 추출) 비교

| 비교 항목 | B안: `Lagrange` 내부 해체 | C안: `/data/workspace/lagrange-v2` 신규 추출 (확정, D1/D2) | 실측 근거 |
| --- | --- | --- | --- |
| 초기 잔존 코드량 | 동결 트랙(`R5`, `R3`, `nt/`) 100% 삭제 후에도 `1,146,695`줄(`82.7%`) 잔존 | `0`줄에서 필요한 핵심 모듈만 선별 이식 (목표 프로덕션 Rust `12,000~18,000`줄 수준) | 목표서 실측: 전체 `1,385,995`줄 중 동결 트랙은 `239,300`줄(`17.3%`)뿐 |
| `polars` 제거 공수 | `crates/factor-engine`이 `selector`, `portfolio-model`, `job-queue`, `api-server`, `result-model`, `collectors`에 연쇄 결합돼 전면 수정 필요 | 새 `lagrange-core`를 처음부터 `polars` 없이 작성, `Cargo.lock`에 `polars` 0건 | `crates/factor-engine/Cargo.toml:15`, `Cargo.toml:40-68` (`86.7 GB` deps, 테스트당 `790 MB` 심볼) |
| DB 마이그레이션 및 Role | 152개 마이그레이션(`34,908`줄), 7개 Role, RLS 정책을 하위 호환하며 축소해야 함 | 신규 `lagrange_v2` DB에 `0001_init.sql` 1개, 14개 테이블, 3개 Role로 즉시 시작 | 목표서 실측 + D8 |
| CI 및 배포 족쇄 | `release-image-manifest.sh`의 13개 고정 이미지 목록(`V2`/`V3`), `build-production-images-static-check.sh`의 `grep -Fq` 검사, 24개 Compose 서비스 의존성을 단계마다 해제해야 함 | 새 저장소에 3+1+1 Compose와 Rust 계약 테스트만 구성 | `scripts/ops/lib/release-image-manifest.sh:10-37`, `deploy/compose/compose.yml` |
| 운영 `v0.1.0` 안전성 | 같은 저장소·같은 DB 스키마를 건드려 롤백 경계가 흐려짐 | 구 `Lagrange`와 구 `lagrange` DB를 건드리지 않고 Cold Cutover 실패 시 구 컨테이너 재기동만으로 복귀 | D16 |

### 1.2 이식 대상과 영구 폐기 대상

- **선택적 이식(계약과 순수 로직 재사용).** `crates/domain`의 `FixedPoint`·`TradingDate`·`InstrumentId`·`OwnerEquityMembershipState`·`ContentHash`, `crates/kis-client`의 `Secret<T>` 마스킹·`ReadChannel` 9개 허용 목록·토큰 단일발급 규칙, `crates/market-data`의 Raw 배치/매니페스트 포맷과 Curated `bars-v1`/`adjusted-bars-v1` Parquet 스키마 및 KSD 7종 검증 규칙, `crates/job-queue/src/owner_beta/target.rs`의 ETF11 5개 전략 수식과 `ReasonCode`, `crates/factor-engine/src/owner_equity_v2.rs`의 Stock V2 팩터 수식, `lagrange-alpha`의 `AccountProfile`·15.4% 세금·`snap_limit`·`lot_quantization_l1_drag`·`live_journal`, `lagrange-vts` PR #17의 sell-first 다종목 리밸런싱·`VTTC8908R` 가드·500만 원/3종목 상한·`.kill` 스위치.
- **영구 폐기.** `nt/`(Nautilus Python 및 `exchange_calendars` 스크립트), `crates/market-stream`(`R3` 실시간 WebSocket 및 프로비저닝), `crates/r5-close-custody`와 내부 Paper(`R5`), `crates/selector`·`crates/portfolio-model`·`crates/result-model`·`crates/risk-gateway`·`crates/job-queue`(`197,278`줄 단일 워커), `recommendation-runner`·`candidate-runner`·`nt-backtest-worker-1/2`, `owner-beta-daily-producer`/`admitter` 이중 V3 사본, `release-image-manifest.sh` 13개 이미지 체계, `grep -Fq` 셸 정적 검사, Auth0 OIDC, `member` 역할, 7개 DB Role, PG RLS, `vts-strategy-signal.rs`(`1,946`줄), `owner_beta_vts_handoff.rs`(`1,002`줄), Python `lagrange-vts` 웹 서버와 SQLite(`5,478`줄 연결 코드 포함), Node 24 Next.js SSR 런타임.

---

## 2. Rust 5-크레이트 워크스페이스 DAG와 컴파일 타임 격리

### 2.1 왜 8개에서 5개 크레이트로 줄이는가

결정서 초안은 8개 크레이트(`domain`, `storage`, `engine`, `db`, `kis-market-data`, `collector`, `api`, `kis-vts-executor`)를 두었다. 실제 컴파일 타임 격리와 의존성 경계를 따지면 3개 분리는 실익이 없고 보일러플레이트만 늘린다.

1. **`lagrange-domain` + `lagrange-engine`을 `lagrange-core`로 통합.** 구 `Lagrange`에서 `domain`을 `factor-engine`과 나눈 이유는 `polars` 전파를 막기 위해서였다. `polars`가 없는 순수 Rust 엔진은 `chrono`, `serde`, `serde_json`, `sha2`, `thiserror`만 의존하므로 `lagrange-core` 하나로 합쳐도 빌드 시간이 수 초 수준이며, `kis-vts-executor`를 포함한 모든 바이너리가 도메인 타입과 계산 함수를 한 크레이트에서 바로 공유한다.
2. **`lagrange-storage` + `lagrange-db`를 `lagrange-store`로 통합.** `lagrange-api`와 `lagrange-collector` 두 바이너리 모두 Parquet(`arrow`, `parquet`)과 `app` Role PostgreSQL(`sqlx`)을 함께 쓴다. 반면 `kis-vts-executor`는 Parquet을 전혀 읽지 않고 `vts_*` 4개 테이블만 쓰므로 `lagrange-store`를 의존하지 않고 자체 4테이블 `vts_db` 모듈을 둔다. 결과적으로 `kis-vts-executor`는 `arrow`/`parquet`과 `app` Role 리포지토리를 컴파일 타임에 아예 볼 수 없다.
3. **`kis-market-data`를 `lagrange-collector` 내부 봉인 모듈(`kis_read`)로 통합.** 읽기 전용 KIS HTTP 클라이언트의 호출자는 `lagrange-collector` 단 하나다. `lagrange-api`와 `kis-vts-executor`는 `lagrange-collector`를 의존할 수 없으므로(바이너리 크레이트), 별도 라이브러리 크레이트 없이도 동일한 컴파일 타임 격리가 성립한다. 단위 테스트는 `lagrange-collector` 내부 `HttpTransport` 트레이트 주입으로 네트워크와 DB 없이 실행한다.

> **참고 (`AGENTS.md` 동기화).** M1 워크스페이스 초기화 커밋에서 `AGENTS.md`의 크레이트 이름 표기를 8개 기준(`kis-market-data`)에서 5개 기준(`lagrange-collector::kis_read`)으로 함께 맞춘다. KIS 읽기 전용 허용 목록과 `kis-vts-executor` 격리 규칙은 단 하나도 완화하지 않는다.

### 2.2 워크스페이스 크레이트 DAG

```mermaid
flowchart TD
    core["lagrange-core (lib)<br/>순수 Rust: 도메인·지표·ETF11·Stock V2·원장·세금·live_journal·VTS 수량계산<br/>I/O 0, 네트워크 0, polars 0"]
    store["lagrange-store (lib)<br/>Raw/Curated Parquet (arrow/parquet) + PG app Role (sqlx) + 0001_init.sql<br/>HTTP 0, KIS 0"]
    api["lagrange-api (bin)<br/>Axum REST + Argon2id/TOTP 인증<br/>ReadOnlyDataRoot, reqwest 0, KIS 0, VTS 0"]
    collector["lagrange-collector (bin)<br/>단발성 Catch-up CLI + 봉인 kis_read 모듈 (9 GET + tokenP)<br/>WritableDataRoot, 주문/계좌 타입 0"]
    vts["kis-vts-executor (bin)<br/>격리 VTS 실행기 + openapivts:29443 고정 + vts_* 4테이블 sqlx<br/>Parquet 0, lagrange-store 0, 실거래 호스트 0"]

    store --> core
    api --> core
    api --> store
    collector --> core
    collector --> store
    vts --> core
```

### 2.3 크레이트별 권한·의존성 매트릭스

| 크레이트 | 종류 | 허용 워크스페이스 의존 | 외부 I/O 의존 | KIS 엔드포인트 | DB Role | 파일시스템 |
| --- | --- | --- | --- | --- | --- | --- |
| `lagrange-core` | lib | 없음 | 없음 (`serde`, `chrono`, `sha2`, `thiserror`, `uuid`) | 없음 | 없음 | 없음 |
| `lagrange-store` | lib | `lagrange-core` | `arrow`, `parquet`, `sqlx`, `fs2`, `tempfile` | 없음 | `migrator`, `app` | Raw + Curated Parquet |
| `lagrange-api` | bin | `lagrange-core`, `lagrange-store` | `axum`, `tokio`, `argon2`, `totp-rs`, `tower-http` (`reqwest` 금지) | 없음 | `app` | `/var/lib/lagrange/data:ro` |
| `lagrange-collector` | bin | `lagrange-core`, `lagrange-store` | `reqwest` (rustls), `tokio`, `clap` | `POST /oauth2/tokenP` + 9개 `GET`만 | `app` | `/var/lib/lagrange/data:rw` |
| `kis-vts-executor` | bin | `lagrange-core` | `reqwest` (rustls), `sqlx`, `tokio`, `clap`, `hmac` | VTS 전용 4개 TR + `tokenP`만 | `vts_executor` | `.kill` 마운트만 (Parquet 마운트 금지) |

### 2.4 워크스페이스 `Cargo.toml` 14 GiB 프로파일 기준

```toml
[workspace]
resolver = "3"
members = [
	"crates/lagrange-core",
	"crates/lagrange-store",
	"crates/lagrange-api",
	"crates/lagrange-collector",
	"crates/kis-vts-executor",
]

[workspace.package]
version = "2.0.0"
edition = "2024"
rust-version = "1.97.1"

[profile.dev]
debug = "line-tables-only"

[profile.test]
debug = "line-tables-only"

[profile.dev.package."*"]
debug = 0

[profile.test.package."*"]
debug = 0

[profile.release]
lto = "thin"
codegen-units = 2
strip = "symbols"
```

### 2.5 크레이트별 경계 근거, 폐기 항목, 핵심 타입·트레이트 시그니처

#### 1) `lagrange-core` (lib)

- **왜 이 경계가 필요한지.** 전략 계산, 세금(`15.4%`), KRX 호가 스냅, 정수주 원장, `live_journal` 수동 주문표, VTS 리밸런싱 수량 계산이 단 하나의 순수 Rust 크레이트에서 실행되어야 백테스트·모의주문·수동 실계좌 집행 간 수치 괴리가 발생하지 않는다. I/O와 비동기를 완전히 배제해 14 GiB 호스트에서 단위 테스트가 2초 이내에 끝난다.
- **무엇을 버리는지.** `polars`, 구 `factor-engine`의 `LazyFrame` 빌더(`bars.rs`, `lazy_util.rs`), `lagrange-alpha` Python 전략·원장·`live_journal`, `lagrange-vts` Python 수량·호가 계산 중복, `crates/selector`·`crates/portfolio-model`·`crates/result-model`의 다층 추상화 래퍼.

```rust
// crates/lagrange-core/src/domain.rs
pub const MONEY_SCALE: u8 = 4;
pub const PRICE_SCALE: u8 = 4;
pub const WEIGHT_SCALE_PPM: i64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TradingDate(chrono::NaiveDate);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstrumentId {
	symbol: [u8; 6], // ASCII digits only, e.g. "069500"
	venue: Venue,    // Venue::Krx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FixedPoint { bits: i128, scale: u8 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Price(FixedPoint); // strictly > 0, canonical scale 4

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MoneyKrw(i64); // integer KRW for orders/cash bounds; FixedPoint for exact ledger

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeightPpm(u32); // invariant: 0..=1_000_000

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]); // formatted as "sha256:<64 hex>"

/// Debug/Display는 항상 "<redacted>"를 출력하며 Serialize를 의도적으로 구현하지 않는다.
#[derive(Clone)]
pub struct Secret<T>(T);
impl<T> Secret<T> {
	pub fn new(inner: T) -> Self { Self(inner) }
	pub fn expose(&self) -> &T { &self.0 }
}

/// CANO + ACNT_PRDT_CD의 솔트 포함 SHA-256 지문. 원문 계좌번호는 보관하지 않는다.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountFingerprint(ContentHash);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StockMembershipState {
	Requested, Validating, Backfilling, Materializing,
	Ready, InsufficientHistory, Failed, Disabled,
}
impl StockMembershipState {
	pub const fn can_transition_to(self, next: Self) -> bool { /* explicit 8-state FSM */ }
}
```

```rust
// crates/lagrange-core/src/engine.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Etf11StrategyId {
	BuyAndHold,
	InverseVolatility,
	TrendFollowing,
	RelativeMomentum,
	DualMomentum,
	EqualWeight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaxMode {
	Untaxed,       // ISA 또는 R4 기준선
	KrIndividual,  // 비주식형 ETF 8종 매도 실현차익 15.4% 과세
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillMode {
	NextOpen,              // R4 기준선 (다음 거래일 시가 체결)
	PriorCloseBufferLimit, // 현실 프로필 (전일 종가 버퍼 지정가 + KRX 호가 스냅)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountProfile {
	pub id: &'static str,
	pub initial_capital_krw: i64,
	pub monthly_inflow_krw: i64,
	pub cost_bps: u16,
	pub tax_mode: TaxMode,
	pub fill_mode: FillMode,
	pub limit_buffer_bps: u16, // 0..=9999
}

pub fn compute_etf11_target(
	strategy: Etf11StrategyId,
	panel: &Etf11PanelView<'_>,
	as_of: TradingDate,
) -> Result<Etf11TargetSnapshot, EngineError>;

pub fn simulate_etf11(
	strategy: Etf11StrategyId,
	panel: &Etf11PanelView<'_>,
	profile: &AccountProfile,
	eval_range: std::ops::RangeInclusive<TradingDate>,
) -> Result<SimulationResult, EngineError>;

pub fn compute_stock_v2_snapshot(
	inputs: &[StockV2AdmittedInput],
	as_of: TradingDate,
) -> Result<StockV2SignalSnapshot, EngineError>;

pub fn snap_krx_limit_price(raw_price: FixedPoint, side: OrderSide) -> Result<i64, EngineError>;

pub fn plan_live_journal(
	signal: &Etf11TargetSnapshot,
	account: &ManualAccountState,
	tax_mode: TaxMode,
	cost_bps: u16,
	limit_buffer_bps: u16,
) -> Result<OrderSheet, EngineError>;

pub fn reconcile_live_journal(
	sheet: &OrderSheet,
	fills: &[ManualExecutionFill],
	session_opens: &std::collections::BTreeMap<InstrumentId, i64>,
) -> Result<LiveJournalReconciliation, EngineError>;

pub fn plan_vts_rebalance(
	signal: &Etf11TargetSnapshot,
	account: &VtsBalanceState,
	limits: &VtsSafetyLimits,
	price_mode: VtsPriceMode,
	limit_buffer_bps: u16,
) -> Result<VtsRebalancePlan, VtsBlockReason>;
```

#### 2) `lagrange-store` (lib)

- **왜 이 경계가 필요한지.** `/var/lib/lagrange/data`의 무복사 Raw·Curated Parquet 입출력(`arrow`/`parquet`)과 `lagrange_v2` `app` Role PostgreSQL 접근(`sqlx`)을 단일 데이터 계층으로 모아 `lagrange-api`와 `lagrange-collector`가 같은 스키마와 같은 Parquet 로더를 공유하게 한다. 동시에 `ReadOnlyDataRoot`와 `WritableDataRoot` 타입 분리로 `lagrange-api`가 컴파일 타임에 파일 쓰기 메서드를 호출하지 못하게 막는다.
- **무엇을 버리는지.** `polars` Parquet 리더, `daily/historical-base/{producer,admitter}` 이중 V3 사본 관리 코드, `owner-equity-v2-artifacts` JSON 디렉터리 트리(Curated Parquet과 PG 스냅샷으로 일원화), 152개 구 마이그레이션 및 7개 Role 연결 풀(`admin`, `audit_writer`, `research_writer`, `daily_input_admitter`).

```rust
// crates/lagrange-store/src/parquet.rs
/// 읽기 전용 루트 핸들. lagrange-api는 이 타입만 생성한다.
pub struct ReadOnlyDataRoot { root: std::path::PathBuf }

/// 쓰기 가능 루트 핸들. lagrange-collector만 생성한다.
pub struct WritableDataRoot { root: std::path::PathBuf }

impl ReadOnlyDataRoot {
	pub fn open(root: impl Into<std::path::PathBuf>) -> Result<Self, StoreError>;
	pub fn read_etf11_panel(
		&self,
		range: std::ops::RangeInclusive<TradingDate>,
	) -> Result<Etf11Panel, StoreError>;
	pub fn read_stock_v2_bars(
		&self,
		instrument: &InstrumentId,
		generation: u64,
	) -> Result<Vec<DailyBar>, StoreError>;
	pub fn verify_raw_manifest_integrity(&self) -> Result<ManifestAuditReport, StoreError>;
}

impl WritableDataRoot {
	pub fn open(root: impl Into<std::path::PathBuf>) -> Result<Self, StoreError>;
	pub fn as_read_only(&self) -> ReadOnlyDataRoot;
	/// 기존 파일 덮어쓰기 금지(create_new) + fsync + append-only manifest.jsonl 잠금 기록
	pub fn commit_raw_batch(&self, batch: RawBatchWrite) -> Result<CommittedRawBatch, StoreError>;
	/// 임시 파일 작성 -> fsync -> atomic rename. 기존 version={v} 불변 유지.
	pub fn write_curated_bars_partition(
		&self,
		market: &str,
		instrument: &InstrumentId,
		year: i32,
		version: u32,
		bars: &[CuratedBarRow],
	) -> Result<ContentHash, StoreError>;
}
```

#### 3) `lagrange-collector` (bin)

- **왜 이 경계가 필요한지.** 외부 KIS 읽기 전용 API 자격증명과 인터넷 이그레스 권한을 상시 HTTP 서버(`lagrange-api`)에서 완전히 분리해, 일 1회 또는 수동 실행 후 즉시 종료하는 단발성 배치 프로세스에만 부여한다. 내부 `kis_read` 모듈은 `ReadChannel` 닫힌 열거형으로 9개 `GET`과 `/oauth2/tokenP`만 컴파일 타임에 허용한다.
- **무엇을 버리는지.** 상시 상주 수집 워커(`research-worker`, `owner-beta-runner`, `owner-equity-v2-runner`), `owner-beta-daily-producer`/`admitter` 이중 릴레이 프로세스, `nt/` Python `exchange_calendars` 스크립트, KIS WebSocket 스트림 코드, 계좌번호(`CANO`)·주문 타입.

```rust
// crates/lagrange-collector/src/kis_read.rs
/// 허용된 9개 읽기 전용 GET 엔드포인트만 표현하는 닫힌 열거형.
/// 이 열거형 밖의 경로·TR ID·HTTP 메서드는 호출 함수 자체가 존재하지 않는다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadChannel {
	DailyItemChartPrice,    // GET /uapi/domestic-stock/v1/quotations/inquire-daily-itemchartprice | FHKST03010100
	InquirePrice,           // GET /uapi/domestic-stock/v1/quotations/inquire-price              | FHKST01010100
	CheckHoliday,           // GET /uapi/domestic-stock/v1/quotations/chk-holiday                | CTCA0903R
	PaidInCapitalIncrease,  // GET /uapi/domestic-stock/v1/ksdinfo/paidin-capin                  | HHKDB669100C0
	BonusIssue,             // GET /uapi/domestic-stock/v1/ksdinfo/bonus-issue                   | HHKDB669101C0
	Dividend,               // GET /uapi/domestic-stock/v1/ksdinfo/dividend                      | HHKDB669102C0
	MergerSplit,            // GET /uapi/domestic-stock/v1/ksdinfo/merger-split                  | HHKDB669104C0
	ReverseSplit,           // GET /uapi/domestic-stock/v1/ksdinfo/rev-split                     | HHKDB669105C0
	CapitalDecrease,        // GET /uapi/domestic-stock/v1/ksdinfo/cap-dcrs                      | HHKDB669106C0
}

pub const KIS_READ_MAX_RPS: u32 = 1;
pub const KSD_MAX_PAGES: usize = 10;
pub const KSD_MAX_ROWS_PER_PAGE: usize = 100;

#[async_trait::async_trait]
pub trait HttpTransport: Send + Sync {
	async fn send(&self, req: SafeHttpRequest) -> Result<SafeHttpResponse, TransportError>;
}

pub struct KisReadClient<T: HttpTransport> {
	transport: T, // 호스트 고정, 리다이렉트 금지, 프록시 금지
	app_key: Secret<String>,
	app_secret: Secret<String>,
	token_cache: tokio::sync::Mutex<Option<CachedToken>>, // 실행 내 재사용(요청당 재발급 금지)
	pacer: tokio::sync::Mutex<tokio::time::Instant>,      // 최소 1,000ms 간격
	holiday_called: std::sync::atomic::AtomicBool,        // 실행당 chk-holiday 1회 상한
}

impl<T: HttpTransport> KisReadClient<T> {
	pub async fn get_channel(
		&self,
		channel: ReadChannel,
		query: &[(&str, &str)],
		tr_cont: Option<&str>,
	) -> Result<RawKismarketReply, KisReadError>;

	/// KSD 6개 엔드포인트(7개 논리 클래스)를 종목별 SHT_CD로 최대 10페이지 조회한다.
	/// 마지막 페이지에 tr_cont == "F" 또는 output1.len() >= 100이면 fail-closed 에러 반환.
	pub async fn fetch_etf11_ksd_actions(
		&self,
		symbol: &InstrumentId,
		from: TradingDate,
		to: TradingDate,
	) -> Result<Vec<RawKsdPage>, KisReadError>;
}
```

#### 4) `lagrange-api` (bin)

- **왜 이 경계가 필요한지.** 외부 HTTPS 요청을 받는 유일한 애플리케이션 프로세스이므로 최소 권한 원칙을 가장 강하게 적용한다. `reqwest`, KIS 키, Parquet 쓰기 권한, VTS 주문 전송 능력을 모두 배제해 웹 계층 취약점이 브로커 계좌나 원본 데이터 훼손으로 번지는 경로를 구조적으로 차단한다.
- **무엇을 버리는지.** Auth0 OIDC 클라이언트와 콜백 핸들러, `crates/auth`의 다중 테넌트 JWT·초대장·RBAC 미들웨어, `owner_beta_vts_handoff.rs` 교차 HTTP 서명, `vts-strategy-signal` 서브프로세스 실행, SSE 장중 시세 스트림(`/market-stream`, `/stream-leases`), `X-Accel-Redirect` 구 아티팩트 다운로드.

```rust
// crates/lagrange-api/src/state.rs
pub struct ApiState {
	pub db: lagrange_store::PgAppRepo,         // PostgreSQL `app` Role 전용
	pub data: lagrange_store::ReadOnlyDataRoot, // `/var/lib/lagrange/data` :ro 전용
	pub auth: AuthConfig,                      // Argon2id 해시 + TOTP 시크릿 (Secret<T>)
	pub vts_enabled: bool,                     // UI 표시용 플래그 (실행기 연결 없음)
}
```

#### 5) `kis-vts-executor` (bin)

- **왜 이 경계가 필요한지.** 브로커 주문 전송과 계좌번호(`CANO`, `ACNT_PRDT_CD`) 접근 권한을 단 하나의 opt-in 바이너리·컨테이너·DB Role(`vts_executor`)에 가둔다. 실거래 호스트 문자열과 주문 경로가 코드베이스 어디에도 존재하지 않으며, `lagrange-api`와는 PostgreSQL `vts_*` 4개 테이블을 통해서만 비동기 통신한다.
- **무엇을 버리는지.** Python `lagrange-vts` 서버(`vts/server.py`, `vts/balance_service.py`), SQLite DB 2종(`.data/manual-orders.sqlite3`, `.data/order-receiver.sqlite3`), `vts-strategy-signal` CLI 서브프로세스, `c1-synthetic-producer` HMAC 핸드오프.

```rust
// crates/kis-vts-executor/src/kis_vts.rs
/// VTS 모의투자 호스트 하드코딩. 환경 변수나 설정으로 변경할 수 없다.
pub const KIS_VTS_ORIGIN: &str = "https://openapivts.koreainvestment.com:29443";

/// 허용된 VTS 거래 TR ID 닫힌 열거형. 실거래 TR(TTTC*)은 타입 수준에서 존재하지 않는다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VtsChannel {
	InquireBalance,      // GET  /uapi/domestic-stock/v1/trading/inquire-balance    | VTTC8434R
	InquireBuyable,      // GET  /uapi/domestic-stock/v1/trading/inquire-psbl-order | VTTC8908R
	InquireDailyOrders,  // GET  /uapi/domestic-stock/v1/trading/inquire-daily-ccld | VTTC0081R
	OrderCashBuy,        // POST /uapi/domestic-stock/v1/trading/order-cash         | VTTC0012U
	OrderCashSell,       // POST /uapi/domestic-stock/v1/trading/order-cash         | VTTC0011U
}

pub struct VtsCredentials {
	app_key: Secret<String>,
	app_secret: Secret<String>,
	cano: Secret<String>,        // 8 digits
	acnt_prdt_cd: Secret<String>,// 2 digits
	fingerprint: AccountFingerprint,
}

pub struct VtsExecutor<T: VtsHttpTransport> {
	transport: T,
	creds: VtsCredentials,
	repo: VtsPgRepo, // PostgreSQL `vts_executor` Role, vts_* 4개 테이블만 접근
	kill_file: std::path::PathBuf, // 존재 시 즉시 신규 주문 차단
}
```

### 2.6 컴파일 타임 격리 및 Polars 금지 CI 강제 규칙

`grep -Fq` 셸 문자열 검사 대신 Cargo 의존성 그래프 검사와 Rust 단위·통합 테스트로 강제한다.

```bash
# 1) 워크스페이스 전체에서 polars 금지 (--prefix none --format "{p}"로 트리 기호 제거 후 검사)
ALL_DEPS=$(cargo tree --workspace --edges all --prefix none --format "{p}" | awk '{print $1}' | sort -u)
! printf '%s\n' "$ALL_DEPS" | grep -Eq '^polars(-|$)'

# 2) lagrange-api와 lagrange-collector가 kis-vts-executor를 직간접 의존하면 즉시 실패
API_COLL_DEPS=$(cargo tree -p lagrange-api -p lagrange-collector --prefix none --format "{p}" | awk '{print $1}' | sort -u)
! printf '%s\n' "$API_COLL_DEPS" | grep -Eq '^kis-vts-executor$'

# 3) lagrange-api가 reqwest(외부 HTTP 클라이언트)나 lagrange-collector를 의존하면 즉시 실패
API_DEPS=$(cargo tree -p lagrange-api --prefix none --format "{p}" | awk '{print $1}' | sort -u)
! printf '%s\n' "$API_DEPS" | grep -Eq '^(reqwest|lagrange-collector)$'

# 4) kis-vts-executor가 lagrange-store, arrow, parquet를 의존하면 즉시 실패
VTS_DEPS=$(cargo tree -p kis-vts-executor --prefix none --format "{p}" | awk '{print $1}' | sort -u)
! printf '%s\n' "$VTS_DEPS" | grep -Eq '^(lagrange-store|arrow|parquet)$'
```

추가로 Rust 계약 테스트가 다음을 검증한다.

- `lagrange-collector::kis_read`: `ReadChannel::ALL`이 정확히 9개 경로/TR 쌍과 일치하고, KSD 마지막 페이지 `tr_cont=F` 또는 `output1.len() >= 100`에서 에러를 반환하며, `Secret<T>`의 `Debug`/`Display` 출력에 원문이 포함되지 않음을 테스트한다.
- `kis-vts-executor`: `KIS_VTS_ORIGIN`이 `openapivts.koreainvestment.com:29443`인지, 모든 `VtsChannel` TR ID가 `VTTC` 접두사인지, `kill_file` 또는 `vts_control.kill_switch=true`에서 주문 POST가 0건인지, 응답 유실 시 `UNKNOWN_LOCKED`로 잠기고 재전송하지 않는지 테스트한다.

---

## 3. 순수 Rust 지표, 전략, 원장 단일 엔진 계약 (`lagrange-core`)

### 3.1 Polars 없는 순수 Rust 팩터 계산

구 `crates/factor-engine/src/factors/`의 6개 기본 지표(`416`줄)는 전부 정렬된 시계열 슬라이스 `&[DailyBar]` 위의 `O(N)` 슬라이딩 윈도우 연산이다. Polars `DataFrame`/`LazyFrame` 대신 종목별 `Vec<DailyBar>`(거래일 오름차순 불변식 검증) 위에서 순수 Rust `f64` 팩터를 계산한다.

| 지표 ID | 수식과 윈도우 | 소비 전략 / 용도 |
| --- | --- | --- |
| `sma_20`, `sma_50`, `sma_60`, `sma_200` | 최근 $W$ 거래일 종가 산술평균 (표본 수 $< W$이면 `None`) | ETF11 `trend_following`(`50`, `200`), Stock V2 `trend_20_60` |
| `vol_20`, `vol_60`, `vol_120` | ETF11 `vol_60`: 최근 $W$개 일간 로그수익률 $\ln(P_t/P_{t-1})$ 표본표준편차(`ddof=1`) $\times \sqrt{252}$. Stock V2: 단순수익률 모표준편차(`ddof=0`) $\times \sqrt{252}$ (`owner_equity_v2.rs` 동치) | ETF11 `inverse_volatility`(`60`), Stock V2 변동성 필터 |
| `return_20`, `return_60`, `return_120` | $P_t / P_{t-W} - 1$ (거래일 기준) | Stock V2 횡단면 점수 및 `ResearchCondition` |
| `return_12m` | 달력 기준 12개월 전 말일 이하 마지막 거래일 종가 대비 수익률 | ETF11 `dual_momentum` |
| `momentum_12_1` | 12개월 전 종가 대비 1개월 전 종가 수익률 ($P_{t-1m}/P_{t-12m} - 1$) | ETF11 `relative_momentum` |
| `max_drawdown_120` | 최근 120거래일 누적 최고가 대비 최대 낙폭 ($\le 0$) | Stock V2 횡단면 점수 및 `Bearish` 판정 |
| `volume_ratio_20_60`, `avg_trading_value_20` | 20일 평균 거래량 / 60일 평균 거래량, 20일 평균 거래대금 | Stock V2 활동성 프록시 (실행 유동성 아님 명시) |

### 3.2 ETF11 유니버스와 출하 전략 계약 (`PRICE_RETURN_ONLY`)

고정 ETF11 유니버스(사전순 11종목): `069500.KRX`, `102110.KRX`, `114260.KRX`, `132030.KRX`, `133690.KRX`, `143850.KRX`, `148070.KRX`, `153130.KRX`, `192090.KRX`, `195930.KRX`, `229200.KRX`.

- **비과세 국내주식형 ETF (3종):** `069500.KRX`, `102110.KRX`, `229200.KRX`.
- **과세 비주식형 ETF (8종):** `114260.KRX`, `132030.KRX`, `133690.KRX`, `143850.KRX`, `148070.KRX`, `153130.KRX`, `192090.KRX`, `195930.KRX` (`kr_individual` 매도 실현차익에 `15.4%` 적용).
- **미승격 후보 배제.** 2026-12-20 1회용 held-out `evaluation` 잠금 소비 결과(`promoted_candidates=none`)에 따라 Track A 후보 4종은 프로덕션 엔진에 포함하지 않는다.

| 전략 ID | 리밸런싱 주기 | 비중 산정 규칙 (`SCALE_PPM = 1,000,000`, `STEP = 100`) | 현금 잔여 처리 및 동률 규칙 |
| --- | --- | --- | --- |
| `buy_and_hold` | 최초 매수 후 유지 | `069500.KRX = 1,000,000` | 현금 `0` |
| `inverse_volatility` | 월간 | 11종목 `1 / vol_60` 정규화 후 `300,000 ppm`(30%) 상한, `ROUND_HALF_EVEN`으로 100 ppm 반올림, 합계 초과 시 역순(`229200`→`069500`)으로 100 ppm씩 차감 | `1,000,000 - sum(weights)`를 현금으로 배정 (`vol_60` 미존재 초기 구간은 전액 현금) |
| `trend_following` | 일간 평가, 비중 변경 시 리밸런싱 | `069500.KRX` `sma_50 > sma_200`이면 `069500.KRX = 1,000,000`, 아니면 전액 현금 | 사유 코드 `TREND_POSITIVE` / `TREND_NEGATIVE_CASH` |
| `relative_momentum` | 월간 | 11종목 `momentum_12_1` 내림차순, 동률 시 `instrument_id` 오름차순 상위 3종목 각 `333,300 ppm` | 잔여 `100 ppm` 현금 (`WEIGHT_ROUNDING_RESIDUE_TO_CASH`) |
| `dual_momentum` | 월간 | 11종목 `return_12m` 최대값이 `> 0`이면 최고 종목 `1,000,000 ppm`(동률 시 `instrument_id` 내림차순, 기존 `target.rs`·`strategies.py` 동치), 아니면 전액 현금 | 사유 코드 `ABSOLUTE_MOMENTUM_PASSED` / `DEFENSIVE_CASH_SELECTED` |
| `equal_weight` | 월간 (비교선) | 11종목 각 `90,900 ppm` | 잔여 `100 ppm` 현금 |

모든 목표 스냅샷은 `crates/job-queue/src/owner_beta/target.rs`의 닫힌 14개 `ReasonCode` 열거형과 한영(`ko`/`en`) 파라미터 템플릿, 정규 JSON 바이트의 `target_snapshot_sha256`을 생성한다.

### 3.3 통합 `AccountProfile` 원장, 세금, 호가 스냅, 단주 오차 계약

`lagrange-core::ledger`는 R4 기준선과 `lagrange-alpha` 현실 계좌 프로필을 동일한 `simulate_etf11` 함수로 실행한다.

| 프로필 ID | 초기 자본 | 편도 비용 | 세금 모드 | 체결 모드 | 버퍼(bp) | 용도 |
| --- | --- | --- | --- | --- | --- | --- |
| `isa_15bp_buf200` | 10,000,000원 | 15bp | `Untaxed` | `PriorCloseBufferLimit` | 200 | 현실 ISA 운용 기준 |
| `kr_individual_buf200` | 10,000,000원 | 15bp | `KrIndividual` (8종 `15.4%`) | `PriorCloseBufferLimit` | 200 | 현실 일반과세 계좌 기준 |
| `illustrative_10bp` | 10,000,000원 | 10bp | `Untaxed` | `NextOpen` | 0 | 구 R4 인수 기준선 대조 |
| `zero_cost` | 10,000,000원 | 0bp | `Untaxed` | `NextOpen` | 0 | 구 R4 무비용 기준선 대조 |

불변 회계·집행 규칙(`lagrange-alpha/ledger.py` 및 `live_journal`과 100% 수치 동치):

1. **KRX ETF 호가 스냅(`snap_krx_limit_price`).** `2,000원` 이상은 `5원` 호가, `2,000원` 미만은 `1원` 호가다. 매도 지정가(`close * (1 - buf/10000)`)는 **올림(CEIL)**, 매수 지정가(`close * (1 + buf/10000)`)는 **내림(FLOOR)**으로 스냅한다.
2. **매도 우선 및 매도 미체결 시 매수 전면 중단(`halt_all_buys_until_all_sells_fill`).** 계획된 매도 종목을 모두 실행한 뒤에만 매수를 진행한다. `PriorCloseBufferLimit` 모드에서 당일 고가(`raw_high`)가 매도 지정가 미만이라 1종목이라도 미체결되면 해당 리밸런싱의 모든 매수를 중단하고 `halted_sell_rebalance_count`를 증가시킨다. 매수 종목은 당일 저가(`raw_low`)가 매수 지정가 초과면 해당 매수만 건너뛴다.
3. **정수주 수량과 세금 계산.** 목표 수량은 `floor(pretrade_nav * weight_ppm / 1_000_000 / ref_price)`, 매수 가능 수량은 `floor(available_cash / (limit_price * (1 + fee_rate)))`로 절사한다. 과세 대상 매도 시 `tax = max(0, proceeds - avg_cost * qty - fee) * 0.154`를 현금에서 차감하고 이동평균 매입단가(`avg_cost`)를 유지한다.
4. **단주 오차와 회계 보존 검증.** 매 리밸런싱마다 `lot_quantization_l1_drag = sum(|actual_w_i - target_w_i|) + |actual_cash_w - target_cash_w|`를 기록하고 `> 0.06`(6%) 시 경고를 띄운다. 시뮬레이션 종료 시 `|ending_nav - (initial_capital + total_inflows + market_pnl - total_costs - total_tax_paid)| <= 10^-6`을 강제 검증한다.

### 3.4 VTS 리밸런싱과 `live_journal`의 단일 계산 공유

- **`live_journal` (`plan_live_journal`, `reconcile_live_journal`).** 웹 `/execution` 두 번째 탭과 CLI가 호출한다. `AccountState` 입력에 `cano`, `app_key`, `app_secret`, `account_number`, `access_token`, `token`, `kis_*` 키가 들어 있으면 즉시 거부한다. 매도 우선 주문표, KRX 호가 스냅, 예상 수수료·15.4% 세금, 6% 단주 오차 경고, MTS 체결 입력 후 전일종가·당일시가 대비 슬리피지(bp), `buy_while_sell_incomplete_violation`, 회계 보존 오차를 `lagrange-core`에서 계산한다.
- **VTS 다종목 리밸런싱(`plan_vts_rebalance`).** `lagrange-vts` PR #17의 규칙을 그대로 계승한다.
  - `nass_amt`(순자산) 기준 목표 수량 산정, 매도 우선(`-notional`, `symbol` 순) 후 매수(`-notional`, `symbol` 순).
  - 소액 분산 방지 가드: `nass_amt < 5,000,000원`이고 `active_target_count > 3`이면 `LotQuantizationGuardBlocked`로 차단한다.
  - 추가 안전 상한: `max_account_nav_krw`, `max_single_order_krw`, `max_daily_turnover_bps`, `max_daily_orders`, `max_reference_gap_bps`, 미지 보유 종목(`UnknownHoldingSymbol`) 차단.
  - 매수 레그 실행 직전 `kis-vts-executor`가 `VTTC8908R`(`ORD_DVSN=01`, `ORD_UNPR=""`, `CMA_EVLU_AMT_ICLD_YN=N`, `OVRS_ICLD_YN=N`)을 호출해 `min(nrcvb_buy_qty, nrcvb_buy_amt / limit_price)`로 T+2 당일 매도 대금 재사용 가능 수량을 재확인한다.

### 3.5 Stock V2 참고용 스크리닝 계약 (`FID_ORG_ADJ_PRC=1`)

- **가격 의미 고정.** `FID_ORG_ADJ_PRC=1_ORIGINAL_UNADJUSTED`, `owner_only=true`, `vendor_snapshot=true`, `strict_pit=false`, `capability=PRICE_VOLUME_RESEARCH_ONLY`. 자동 주문과 정밀 장기 백테스트 입력으로 사용하지 않는다.
- **횡단면 점수와 상태 분류.** `READY`이고 `as_of`(T-1 확정 거래일) 관측치가 존재하며 최소 121거래일(목표 261거래일) 이상인 종목만 포함한다. `crates/factor-engine/src/owner_equity_v2.rs`의 가중치(`return_20` 0.20, `return_60` 0.30, `return_120` 0.25, `trend_20_60` 0.10, `volume_ratio_20_60` 0.10, `max_drawdown_120` 0.05)로 점수와 순위를 매기고, `Bullish`(`return_20 >= 0.02`, `volatility_120 <= 0.45`), `Bearish`(`return_20 <= -0.02` 또는 `max_drawdown_120 <= -0.15`), `Neutral`로 분류한다.
- **단일 종목 충돌 격리(`#189`).** 특정 종목 증분 수집에서 겹침 거래일 값이 변하면(`INCREMENTAL_OVERLAP_CHANGED`) 해당 종목만 `isolated_from_signals=true` 및 `failure_code='INCREMENTAL_OVERLAP_CHANGED'`로 격리하고, 나머지 `READY` 종목의 T-1 스냅샷 발행을 정상 진행한다. Owner가 확인 후 `lagrange-collector correct-generation --symbol <XXXXXX>`로 세대(generation + 1)를 정정한다.

---

## 4. 데이터 저장소와 PostgreSQL `0001_init.sql` DDL

### 4.1 `/var/lib/lagrange/data` 무복사 재사용 계약

기존 `/var/lib/lagrange/data`(`root:lagrange 0750`, 컨테이너 실행 UID `10001`, GID `lagrange`)의 디렉터리와 Parquet 포맷을 그대로 읽고 이어 쓴다.

- **보존·호환 경로.**
  - Raw 불변 존: `raw/provider=kis/market=kr/date=YYYY-MM-DD/batch=<uuid>/{*.json, batch.json}`, `raw/manifests/provider=kis/market=kr/manifest.jsonl`.
  - Curated Parquet 존: `curated/bars/market=kr/symbol=<XXXXXX.KRX>/year=<YYYY>/version=<V>/{bars.parquet, adjusted_bars.parquet}`, `curated/corporate_actions/market=kr/symbol=<XXXXXX.KRX>/year=<YYYY>/version=<V>/corporate_actions.parquet`, `curated/datasets/<dataset_id>/version=<V>/manifest.json`.
  - `bars.parquet` (`bars-v1`) 및 `adjusted_bars.parquet` (`adjusted-bars-v1`) Arrow 스키마: `instrument_id: Utf8`, `trading_date: Date32`, `market_open_ts: Timestamp(Microsecond, None)`, `market_close_ts: Timestamp(Microsecond, None)`, `open/high/low/close: Decimal128(18, 4)` (부동소수점 컬럼 없음), `volume: Int64`, `trading_value: Int64?`, `currency/source/batch_id/raw_hash: Utf8`, `ingested_at: Timestamp(Microsecond, None)` (`adjusted_bars`는 `adjustment_kind`, `adjustment_factor: Decimal128(18, 8)`, `adjustment_events` 추가).
- **폐기 트리.** `owner-beta-daily/historical-base/{producer,admitter}` 이중 V3 사본, `owner-beta-daily/{candidates,admitted,frontiers}` 릴레이 파일, `owner-equity-v2-artifacts/` JSON 사본. Stock V2 봉 데이터도 동일한 `curated/bars/.../version=<generation>/bars.parquet` 규격으로 단일화한다.

### 4.2 PostgreSQL 18 `0001_init.sql` DDL과 3개 Role 권한

신규 `lagrange_v2` 데이터베이스에 152개 구 마이그레이션과 RLS를 버리고 14개 테이블과 3개 Role(`migrator`, `app`, `vts_executor`)만 구성한다.

```sql
-- migrations/0001_init.sql
-- 실행 주체: migrator (신규 lagrange_v2 DB 전용, SUPERUSER·pgcrypto·RLS 불필요, PG 18 내장 gen_random_uuid() 사용)

-- =====================================================================
-- 1. 단일 Owner 로컬 인증 및 보안 감사 (app 전용)
-- =====================================================================

CREATE TABLE owner_auth_state (
	id SMALLINT PRIMARY KEY CHECK (id = 1),
	failed_attempts INT NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
	locked_until TIMESTAMPTZ,
	last_accepted_totp_step BIGINT NOT NULL DEFAULT 0,
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO owner_auth_state (id) VALUES (1);

CREATE TABLE owner_sessions (
	session_hash BYTEA PRIMARY KEY CHECK (octet_length(session_hash) = 32),
	csrf_hash BYTEA NOT NULL CHECK (octet_length(csrf_hash) = 32),
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	expires_at TIMESTAMPTZ NOT NULL,
	totp_stepup_until TIMESTAMPTZ,
	revoked_at TIMESTAMPTZ,
	client_ip_hash BYTEA CHECK (client_ip_hash IS NULL OR octet_length(client_ip_hash) = 32)
);

CREATE INDEX idx_owner_sessions_active ON owner_sessions (expires_at) WHERE revoked_at IS NULL;

CREATE TABLE audit_events (
	event_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	category TEXT NOT NULL CHECK (category IN ('AUTH', 'OPS', 'VTS', 'JOURNAL')),
	action TEXT NOT NULL CHECK (action ~ '^[A-Z][A-Z0-9_]{1,63}$'),
	outcome TEXT NOT NULL CHECK (outcome IN ('OK', 'DENIED', 'FAILED')),
	detail_code TEXT CHECK (detail_code IS NULL OR detail_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_audit_events_created ON audit_events (created_at DESC);

-- =====================================================================
-- 2. KRX 거래일 달력, 수집 이력, 백업 이력 (app 전용)
-- =====================================================================

CREATE TABLE trading_calendar (
	trading_date DATE PRIMARY KEY,
	is_open BOOLEAN NOT NULL,
	source_batch_id UUID NOT NULL,
	raw_sha256 TEXT NOT NULL CHECK (raw_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	observed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE collector_runs (
	run_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	scope TEXT NOT NULL CHECK (scope IN ('ETF11', 'STOCK_V2', 'ALL', 'CORRECT_GENERATION')),
	from_date DATE,
	to_date DATE,
	status TEXT NOT NULL CHECK (status IN ('RUNNING', 'SUCCEEDED', 'HALTED_KSD', 'FAILED')),
	kis_get_count INT NOT NULL DEFAULT 0 CHECK (kis_get_count >= 0),
	ksd_halt_code TEXT CHECK (ksd_halt_code IS NULL OR ksd_halt_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	error_code TEXT CHECK (error_code IS NULL OR error_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	finished_at TIMESTAMPTZ
);

CREATE INDEX idx_collector_runs_started ON collector_runs (started_at DESC);

CREATE TABLE backup_runs (
	backup_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	backup_date_kst DATE NOT NULL,
	status TEXT NOT NULL CHECK (status IN ('SUCCEEDED', 'FAILED')),
	pg_dump_sha256 TEXT CHECK (pg_dump_sha256 IS NULL OR pg_dump_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	pg_restore_verified BOOLEAN NOT NULL DEFAULT FALSE,
	files_sha256_verified BOOLEAN NOT NULL DEFAULT FALSE,
	total_backup_bytes BIGINT NOT NULL CHECK (total_backup_bytes >= 0),
	free_disk_bytes BIGINT NOT NULL CHECK (free_disk_bytes >= 0),
	pruned_sets INT NOT NULL DEFAULT 0 CHECK (pruned_sets >= 0),
	error_code TEXT CHECK (error_code IS NULL OR error_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	started_at TIMESTAMPTZ NOT NULL,
	finished_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX idx_backup_runs_date ON backup_runs (backup_date_kst DESC, finished_at DESC);

-- =====================================================================
-- 3. ETF11 발행, Stock V2 종목·신호, 수동 live_journal (app 전용)
-- =====================================================================

CREATE TABLE etf11_publications (
	publication_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	as_of DATE NOT NULL,
	strategy_id TEXT NOT NULL CHECK (strategy_id IN (
		'buy_and_hold', 'inverse_volatility', 'trend_following',
		'relative_momentum', 'dual_momentum', 'equal_weight'
	)),
	strategy_version TEXT NOT NULL,
	cash_weight_ppm INT NOT NULL CHECK (cash_weight_ppm BETWEEN 0 AND 1000000),
	targets_json JSONB NOT NULL,
	portfolio_reasons_json JSONB NOT NULL DEFAULT '[]'::jsonb,
	data_manifest_sha256 TEXT NOT NULL CHECK (data_manifest_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	target_snapshot_sha256 TEXT NOT NULL CHECK (target_snapshot_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	is_current BOOLEAN NOT NULL DEFAULT TRUE,
	published_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	UNIQUE (as_of, strategy_id, target_snapshot_sha256)
);

CREATE UNIQUE INDEX uq_etf11_current_strategy ON etf11_publications (strategy_id) WHERE is_current;
CREATE INDEX idx_etf11_pub_as_of ON etf11_publications (strategy_id, as_of DESC);

CREATE TABLE stock_universe (
	instrument_id TEXT PRIMARY KEY CHECK (instrument_id ~ '^[0-9]{6}\.KRX$'),
	display_name TEXT NOT NULL,
	state TEXT NOT NULL CHECK (state IN (
		'REQUESTED', 'VALIDATING', 'BACKFILLING', 'MATERIALIZING',
		'READY', 'INSUFFICIENT_HISTORY', 'FAILED', 'DISABLED'
	)),
	generation BIGINT NOT NULL DEFAULT 1 CHECK (generation >= 1),
	last_observed_date DATE,
	observed_sessions INT NOT NULL DEFAULT 0 CHECK (observed_sessions >= 0),
	isolated_from_signals BOOLEAN NOT NULL DEFAULT FALSE,
	failure_code TEXT CHECK (failure_code IS NULL OR failure_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	retryable BOOLEAN NOT NULL DEFAULT TRUE,
	raw_manifest_sha256 TEXT CHECK (raw_manifest_sha256 IS NULL OR raw_manifest_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	parquet_sha256 TEXT CHECK (parquet_sha256 IS NULL OR parquet_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE stock_signal_snapshots (
	snapshot_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	as_of DATE NOT NULL,
	universe_sha256 TEXT NOT NULL CHECK (universe_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	content_sha256 TEXT NOT NULL UNIQUE CHECK (content_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	rows_json JSONB NOT NULL,
	exclusions_json JSONB NOT NULL DEFAULT '[]'::jsonb,
	published_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_stock_signals_as_of ON stock_signal_snapshots (as_of DESC);

CREATE TABLE live_journal_entries (
	journal_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	publication_id UUID REFERENCES etf11_publications (publication_id),
	account_type TEXT NOT NULL CHECK (account_type IN ('isa', 'kr_individual')),
	execution_date DATE NOT NULL,
	status TEXT NOT NULL CHECK (status IN ('PLANNED', 'RECONCILED')),
	order_sheet_json JSONB NOT NULL,
	reconciliation_json JSONB,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	reconciled_at TIMESTAMPTZ
);

CREATE INDEX idx_live_journal_date ON live_journal_entries (execution_date DESC, created_at DESC);

-- =====================================================================
-- 4. VTS 격리 경계 테이블 4개 (vts_executor는 이 4개만 접근)
--    CANO, ACNT_PRDT_CD, 토큰, 브로커 원시 본문·자유 문자열 컬럼 금지
-- =====================================================================

CREATE TABLE vts_control (
	id SMALLINT PRIMARY KEY CHECK (id = 1),
	kill_switch BOOLEAN NOT NULL DEFAULT TRUE, -- 기본값 TRUE (fail-closed)
	account_fingerprint TEXT CHECK (account_fingerprint IS NULL OR account_fingerprint ~ '^sha256:[0-9a-f]{64}$'),
	price_mode TEXT NOT NULL DEFAULT 'prior_close' CHECK (price_mode IN ('prior_close', 'buffer_limit')),
	limit_buffer_bps INT NOT NULL DEFAULT 0 CHECK (limit_buffer_bps BETWEEN 0 AND 500),
	min_dispersed_nav_krw BIGINT NOT NULL DEFAULT 5000000 CHECK (min_dispersed_nav_krw > 0),
	max_concentrated_positions INT NOT NULL DEFAULT 3 CHECK (max_concentrated_positions BETWEEN 1 AND 11),
	max_account_nav_krw BIGINT CHECK (max_account_nav_krw IS NULL OR max_account_nav_krw > 0),
	max_single_order_krw BIGINT CHECK (max_single_order_krw IS NULL OR max_single_order_krw > 0),
	max_daily_turnover_bps INT CHECK (max_daily_turnover_bps IS NULL OR max_daily_turnover_bps BETWEEN 1 AND 100000),
	max_daily_orders INT CHECK (max_daily_orders IS NULL OR max_daily_orders > 0),
	max_reference_gap_bps INT CHECK (max_reference_gap_bps IS NULL OR max_reference_gap_bps BETWEEN 1 AND 10000),
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO vts_control (id) VALUES (1);

CREATE TABLE vts_account_snapshots (
	snapshot_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	observed_at TIMESTAMPTZ NOT NULL,
	read_state TEXT NOT NULL CHECK (read_state IN ('current', 'stale', 'unavailable')),
	net_asset_krw BIGINT NOT NULL CHECK (net_asset_krw >= 0),
	deposit_krw BIGINT NOT NULL,
	holdings_json JSONB NOT NULL, -- [{symbol, name, quantity, orderable_quantity, reference_price_krw}]
	error_code TEXT CHECK (error_code IS NULL OR error_code ~ '^[A-Z][A-Z0-9_]{0,63}$')
);

CREATE INDEX idx_vts_snapshots_observed ON vts_account_snapshots (observed_at DESC);

-- etf11_publications에 FK를 두지 않고 필요 스냅샷을 복사해 vts_executor의 타 테이블 접근을 원천 제거한다.
CREATE TABLE vts_order_intents (
	intent_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	publication_id UUID NOT NULL,
	strategy_id TEXT NOT NULL CHECK (strategy_id IN (
		'buy_and_hold', 'inverse_volatility', 'trend_following',
		'relative_momentum', 'dual_momentum', 'equal_weight'
	)),
	as_of DATE NOT NULL,
	execution_date DATE NOT NULL,
	target_snapshot_sha256 TEXT NOT NULL CHECK (target_snapshot_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	targets_json JSONB NOT NULL,
	price_mode TEXT NOT NULL CHECK (price_mode IN ('prior_close', 'buffer_limit')),
	limit_buffer_bps INT NOT NULL CHECK (limit_buffer_bps BETWEEN 0 AND 500),
	status TEXT NOT NULL DEFAULT 'APPROVED' CHECK (status IN (
		'APPROVED', 'CLAIMED', 'SELLING', 'BUYING',
		'COMPLETED', 'NO_TRADE', 'HALTED', 'CANCELLED', 'UNKNOWN_LOCKED'
	)),
	cancel_requested BOOLEAN NOT NULL DEFAULT FALSE,
	approved_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	claimed_at TIMESTAMPTZ,
	completed_at TIMESTAMPTZ,
	error_code TEXT CHECK (error_code IS NULL OR error_code ~ '^[A-Z][A-Z0-9_]{0,63}$')
);

CREATE UNIQUE INDEX uq_vts_intent_session
	ON vts_order_intents (strategy_id, execution_date)
	WHERE status <> 'CANCELLED';

-- 계좌 단위 동시 활성 주문 및 UNKNOWN_LOCKED 잠금을 DB 제약으로 구조 강제한다.
CREATE UNIQUE INDEX uq_vts_single_active_intent
	ON vts_order_intents ((1))
	WHERE status IN ('CLAIMED', 'SELLING', 'BUYING', 'UNKNOWN_LOCKED');

CREATE TABLE vts_order_legs (
	leg_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
	intent_id UUID NOT NULL REFERENCES vts_order_intents (intent_id),
	sequence_no INT NOT NULL CHECK (sequence_no >= 0),
	side TEXT NOT NULL CHECK (side IN ('SELL', 'BUY')),
	symbol TEXT NOT NULL CHECK (symbol ~ '^[0-9]{6}$'),
	planned_qty BIGINT NOT NULL CHECK (planned_qty > 0),
	limit_price_krw BIGINT NOT NULL CHECK (limit_price_krw > 0),
	filled_qty BIGINT NOT NULL DEFAULT 0 CHECK (filled_qty >= 0),
	avg_fill_price_krw NUMERIC(18, 4),
	cancelled_qty BIGINT NOT NULL DEFAULT 0 CHECK (cancelled_qty >= 0),
	remaining_qty BIGINT NOT NULL DEFAULT 0 CHECK (remaining_qty >= 0),
	rejected_qty BIGINT NOT NULL DEFAULT 0 CHECK (rejected_qty >= 0),
	state TEXT NOT NULL DEFAULT 'PENDING' CHECK (state IN (
		'PENDING', 'RESERVED', 'SUBMITTED', 'OPEN', 'PARTIALLY_FILLED',
		'FILLED', 'CANCELLED', 'REJECTED', 'UNKNOWN', 'SKIPPED_SELL_HALT'
	)),
	reconciliation_state TEXT NOT NULL DEFAULT 'not_required' CHECK (
		reconciliation_state IN ('not_required', 'unresolved', 'reconciled')
	),
	-- 브로커 주문 식별자는 vts_executor 내부 대사 전용. app Role SELECT 권한에서 제외한다.
	broker_order_date DATE,
	broker_branch_no TEXT CHECK (broker_branch_no IS NULL OR broker_branch_no ~ '^[0-9]{5}$'),
	broker_order_no TEXT CHECK (broker_order_no IS NULL OR broker_order_no ~ '^[0-9]{10}$'),
	broker_order_time TEXT CHECK (broker_order_time IS NULL OR broker_order_time ~ '^[0-9]{6}$'),
	error_code TEXT CHECK (error_code IS NULL OR error_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	UNIQUE (intent_id, sequence_no)
);

-- 동일 브로커 주문 식별자가 두 레그에 중복 연결되지 않도록 DB 제약으로 차단한다.
CREATE UNIQUE INDEX uq_vts_broker_order_identity
	ON vts_order_legs (broker_order_date, broker_branch_no, broker_order_no, broker_order_time)
	WHERE broker_order_no IS NOT NULL;

-- =====================================================================
-- 5. 3개 Role 최소 권한 부여 (기본 거부 후 명시 허용)
-- =====================================================================

REVOKE ALL ON SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM PUBLIC;

-- migrator: DDL 소유자 (단발성 마이그레이션 실행 시에만 사용, 상시 컨테이너 미마운트)
GRANT ALL ON SCHEMA public TO migrator;

-- app: lagrange-api 및 lagrange-collector 공용
GRANT USAGE ON SCHEMA public TO app;
GRANT SELECT, INSERT, UPDATE, DELETE ON
	owner_auth_state, owner_sessions,
	trading_calendar, collector_runs, backup_runs,
	etf11_publications, stock_universe, stock_signal_snapshots,
	live_journal_entries
TO app;
-- audit_events는 append-only로 제한해 app Role이 보안 감사 이력을 변조/삭제하지 못하게 차단한다.
GRANT SELECT, INSERT ON audit_events TO app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO app;

-- app의 VTS 경계 권한: 제어 설정 변경 + APPROVED 의도 등록 + 취소 요청 + 비식별 조회만 허용
GRANT SELECT ON vts_control, vts_account_snapshots, vts_order_intents TO app;
GRANT UPDATE (
	kill_switch, price_mode, limit_buffer_bps,
	min_dispersed_nav_krw, max_concentrated_positions,
	max_account_nav_krw, max_single_order_krw,
	max_daily_turnover_bps, max_daily_orders, max_reference_gap_bps,
	updated_at
) ON vts_control TO app;
GRANT INSERT (
	intent_id, publication_id, strategy_id, as_of, execution_date,
	target_snapshot_sha256, targets_json, price_mode, limit_buffer_bps, approved_at
) ON vts_order_intents TO app;
GRANT UPDATE (cancel_requested) ON vts_order_intents TO app;
-- 컬럼 수준 SELECT로 app Role이 broker_branch_no / broker_order_no를 읽지 못하게 차단
GRANT SELECT (
	leg_id, intent_id, sequence_no, side, symbol, planned_qty, limit_price_krw,
	filled_qty, avg_fill_price_krw, cancelled_qty, remaining_qty, rejected_qty,
	state, reconciliation_state, error_code, updated_at
) ON vts_order_legs TO app;

-- vts_executor: kis-vts-executor 전용. vts_* 4개 테이블 외 모든 테이블 접근 불가.
-- kill_switch 및 안전 상한 해제(UPDATE) 불가.
GRANT USAGE ON SCHEMA public TO vts_executor;
GRANT SELECT ON vts_control TO vts_executor;
GRANT UPDATE (account_fingerprint, updated_at) ON vts_control TO vts_executor;
GRANT SELECT, INSERT ON vts_account_snapshots TO vts_executor;
GRANT SELECT ON vts_order_intents TO vts_executor;
GRANT UPDATE (status, claimed_at, completed_at, error_code) ON vts_order_intents TO vts_executor;
GRANT SELECT, INSERT ON vts_order_legs TO vts_executor;
GRANT UPDATE (
	filled_qty, avg_fill_price_krw, cancelled_qty, remaining_qty, rejected_qty,
	state, reconciliation_state,
	broker_order_date, broker_branch_no, broker_order_no, broker_order_time,
	error_code, updated_at
) ON vts_order_legs TO vts_executor;
```

### 4.3 구 DB 메타데이터 1회 이관 범위

구 `lagrange` PostgreSQL DB에서 1회성 SQL/CLI 이관 스크립트로 옮기는 항목은 3종으로 한정한다.

1. `stock_universe`: 구 Owner 등록 활성/비활성 개별 종목 목록(`instrument_id`, `display_name`, `state`, `generation`, `last_observed_date`).
2. `etf11_publications`: 전환 직전 최신 `is_current=true` 5개 전략 발행 요약(또는 M2 Catch-up 최초 실행으로 기존 Parquet에서 즉시 재생성해 대체 가능).
3. `trading_calendar`: 기존 검증된 KRX 거래일 달력 행.

구 DB의 `users`, `invitations`, `sessions`, `paper_*`, `backtest_*`, `market_stream_*`, `job_queue_*` 테이블은 이관하지 않는다.

---

## 5. 통합 웹 UI (4개 화면), HTTP API 및 TOTP 인증 계약

### 5.1 프론트엔드 스택 전환 근거

- **채택.** 기존 `apps/web`의 React 19 UI 컴포넌트, `lightweight-charts`, `@phosphor-icons/react`, `zod`, `pretendard`, 한영 다국어 사전을 이식하고 **Vite 정적 SPA**로 빌드한다. 산출물(`/usr/share/nginx/html`)을 `nginx` 컨테이너가 직접 서빙한다.
- **폐기.** Node 24 상주 `web` 컨테이너, Next.js 16 SSR/RSC 서버, `server-only`, `/login`·`/callback` Auth0 BFF 라우트. 상시 메모리 ~250~400 MiB와 Node 이미지 보안 유지 비용을 제거한다.

### 5.2 확정 4개 화면 (결정서 6개 화면에서 단순화)

단일 Owner의 일일 EOD 업무 흐름(**판단 → 집행·대사 → 종목 점검 → 운영 확인**)에 맞춰 4개 라우트(+ `/login`)로 압축한다.

| 라우트 | 역할 | 핵심 구성 요소 | 왜 이 경계가 필요한지 | 무엇을 버리는지 |
| --- | --- | --- | --- | --- |
| `/` | **ETF11 전략 (추천 · 시뮬레이션)** | 상단 운영/최신성 요약 띠 + 전략 선택기(5개 기준 전략 + `equal_weight`) + 탭 1 **오늘 추천**(목표 비중, 한영 사유 코드, 기준일 이력) + 탭 2 **성과 시뮬레이션**(프로필 선택 `isa_15bp_buf200`·`kr_individual_buf200`·R4 기준선, 적립금, `lightweight-charts` 수익률 곡선, 세금·단주 오차 6% 경고) | 추천과 백테스트는 동일한 ETF11 5+1 전략의 현재와 과거다. 한 화면에서 탭으로 전환하면 전략 선택 상태가 유지되고 대시보드 중복 카드가 사라진다. | 별도 대시보드 `/` 중복 카드, `/recommendations`와 `/simulations`의 이원화 라우트, `/strategies` 구형 설정 화면 |
| `/execution` | **주문 집행 및 대사** | 탭 1 **KIS VTS 모의계좌**(잔고 `nass_amt`, 매도 우선 미리보기, 500만 원/3종목 가드 표시, **TOTP Step-up 승인**, 주문·대사 상태, **킬스위치**) + 탭 2 **수동 `live_journal`**(현금·보유 입력 → 매도 우선 호가 스냅 주문표 생성 → MTS 체결 입력 및 슬리피지·세금·회계 보존 대사) | 읽기 전용 리서치 화면과 상태 변경·주문 승인 화면을 물리적으로 분리해 오조작 반경을 줄인다. | `/paper`(동결 R5), `/live`(스텁), Python `lagrange-vts` 별도 웹 UI(`:8765`), CLI 전용 `live_journal` 수작업 |
| `/stocks` | **개별 종목 모니터링 (`Stock V2`)** | 상단 **무수정 원주가(`FID_ORG_ADJ_PRC=1`) 참고용 스크리닝 경고 배너** + 등록 종목 관리(최대 100종목 추가·비활성화·재시도, 세대·`#189` 격리 배지) + 횡단면 랭킹 표 + 우측/하단 인라인 일봉 차트 패널(`?symbol=005930` 딥링크) | ETF11과 데이터 계약(`PRICE_RETURN_ONLY` 대 `FID_ORG_ADJ_PRC=1`)이 다르므로 별도 화면에 경고 배너를 고정한다. 마스터-디테일 통합으로 목록↔상세 왕복을 없앤다. | `/candidates`, `/screener`, 별도 `/stocks/[instrument]`·`/stock-beta/[instrument]` 라우트, 실시간 WebSocket 시세 틱 패널 |
| `/ops` | **운영 · 수집 · 백업** | `lagrange-collector` Catch-up 이력(수집 일수, KIS GET 수, KSD 기업행동 중단 사유, `correct-generation` 안내), 야간 2계층 백업 이력(PG 격리 복원 여부, 파일 SHA-256 검증, 용량/여유공간 게이지), 현재 세션·로그아웃 | 장애·수집 지연·백업 실패 점검을 한곳에 모아 일상 화면의 시각적 잡음을 없앤다. | 다중 사용자 `/admin` 초대·역할 관리, 22행 구 서비스 상태 패널, `collect-service-status.py` 호스트 폴링 타이머 |

### 5.3 단일 Owner 로컬 인증 (Argon2id + RFC 6238 TOTP MFA + Step-up)

- **자격증명 저장소.** `/run/secrets/owner_auth.json` (`root:10001`, mode `0440`, Git 금지). 필드는 `password_phc`(Argon2id `m=65536, t=3, p=1`), `totp_secret_base32`(160비트 이상, RFC 6238 SHA-1, 30초 스텝, 6자리, 허용 드리프트 `±1` 스텝), `issuer: "Lagrange v2"`. 부트스트랩 CLI(`lagrange-api init-owner-auth`)가 로컬 터미널에서 에코 비활성 입력으로 생성한다.
- **로그인과 리플레이 방지.** `POST /api/v1/auth/login`은 비밀번호와 6자리 TOTP 코드를 동시에 검증한다. `nginx`는 `limit_req` `5r/m`(burst 3)으로 제한하고, `owner_auth_state`는 연속 5회 실패 시 15분 잠금(`locked_until`)을 건다. 검증 성공 시 `current_step > last_accepted_totp_step` 조건으로 단조 증가 갱신해 30초 창 내 TOTP 코드 재사용을 차단한다.
- **세션 쿠키와 CSRF.** 로그인 성공 시 256비트 난수 세션 토큰과 CSRF 토큰을 생성해 SHA-256 해시만 `owner_sessions`에 저장한다. 세션 쿠키는 `__Host-lagrange_sid=<hex>; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=43200`(절대 만료 12시간, 유휴 만료 4시간)로 발급하고, 응답 JSON으로 `csrf_token`을 반환한다. 모든 상태 변경 요청(`POST`/`PUT`/`PATCH`/`DELETE`)은 `X-CSRF-Token` 헤더의 상수시간 비교 검증을 통과해야 한다.
- **민감 변경 Step-up MFA.** VTS 주문 승인(`POST /api/v1/vts/intents`), VTS 킬스위치 해제 및 안전 상한 변경(`PATCH /api/v1/vts/control`)은 요청 본문에 **새 6자리 `totp_code`**를 필수로 요구한다(`step > last_accepted_totp_step` 재검증, 1회성 소비). 별도 장기 Step-up 창을 열어두지 않아 탈취된 세션만으로 주문을 승인할 수 없다.

### 5.4 HTTP API 엔드포인트 계약 (`/api/v1/*`)

모든 응답은 JSON이며 숫자 금액·비중은 정밀도 보존을 위해 정수(KRW/ppm) 또는 정규 문자열로 반환한다. 에러 응답은 `{ "code": "MACHINE_CODE", "message": "safe static text" }` 형식만 허용하며 브로커 원문이나 내부 스택을 포함하지 않는다.

| 메서드 | 경로 | 인증 / 보안 | 요청 및 응답 핵심 계약 |
| --- | --- | --- | --- |
| `GET` | `/healthz` | 공개 (내부/엣지) | `200 ok` (DB `SELECT 1` 확인은 `/api/v1/ops/health`에서 인증 후 제공) |
| `POST` | `/api/v1/auth/login` | 공개 (`limit_req 5r/m`) | Req: `{ password, totp_code }` → Res: `Set-Cookie: __Host-lagrange_sid`, `{ expires_at, csrf_token }` |
| `POST` | `/api/v1/auth/logout` | 세션 + CSRF | 현재 세션 `revoked_at=now()`, 쿠키 만료 |
| `GET` | `/api/v1/auth/session` | 세션 | `{ authenticated: true, expires_at, csrf_token, vts_enabled }` |
| `GET` | `/api/v1/etf11/recommendations` | 세션 | Query: `?strategy=<id>&as_of=<YYYY-MM-DD>` → 최신/지정일 `targets_json`, `cash_weight_ppm`, `portfolio_reasons`, `as_of`, `target_snapshot_sha256`, `available_dates` |
| `POST` | `/api/v1/etf11/simulations` | 세션 + CSRF | Req: `{ strategy_id, profile_id, initial_capital_krw?, monthly_inflow_krw?, start_date?, end_date? }` → `lagrange-core::simulate_etf11` 즉시 실행(읽기 전용 Parquet, `< 0.5s`) → `metrics`, `daily_nav[]`, `rebalances[]` |
| `GET` | `/api/v1/stocks` | 세션 | 등록 종목 목록(`stock_universe`), 최신 T-1 `stock_signal_snapshots` 랭킹, `exclusions`, 원주가 경고 메타 |
| `POST` | `/api/v1/stocks` | 세션 + CSRF | Req: `{ instrument_id, display_name }` → 활성 100종목 상한 검증 후 `REQUESTED` 등록 |
| `POST` | `/api/v1/stocks/{instrument_id}/action` | 세션 + CSRF | Req: `{ action: "retry" | "disable" }` → 8상태 FSM 전이 검증 후 갱신 |
| `GET` | `/api/v1/stocks/{instrument_id}/bars` | 세션 | Query: `?limit=261` → `ReadOnlyDataRoot`에서 해당 세대 `bars.parquet` OHLCV + 최신 지표 반환 |
| `GET` | `/api/v1/vts/state` | 세션 | `vts_control`, 최신 `vts_account_snapshots`, 최근 `vts_order_intents`와 `vts_order_legs`(브로커 주문번호 컬럼 제외) |
| `POST` | `/api/v1/vts/preview` | 세션 + CSRF | Req: `{ publication_id, execution_date }` → 최신 VTS 잔고와 `lagrange-core::plan_vts_rebalance`로 매도 우선 레그 및 가드 통과 여부 미리보기(주문 미전송) |
| `POST` | `/api/v1/vts/intents` | 세션 + CSRF + **TOTP Step-up** | Req: `{ publication_id, execution_date, totp_code }` → `kill_switch=false` 및 사전 가드 확인 후 `vts_order_intents`에 `APPROVED` 행 삽입 |
| `POST` | `/api/v1/vts/intents/{intent_id}/cancel` | 세션 + CSRF | `cancel_requested=true` 설정 (`APPROVED` 미착수 건만 실행기가 취소) |
| `PATCH` | `/api/v1/vts/control` | 세션 + CSRF + **TOTP Step-up**(해제/완화 시) | 킬스위치 활성(`true`)은 세션+CSRF만으로 즉시 허용, 킬스위치 해제(`false`) 및 한도 변경은 **TOTP Step-up** 필수 |
| `POST` | `/api/v1/journal/plan` | 세션 + CSRF | Req: `{ publication_id, account_type, cash_krw, holdings, avg_cost_krw?, cost_bps, limit_buffer_bps }` → 자격증명 키 거부 후 `plan_live_journal` 결과 반환 및 `live_journal_entries` 저장 |
| `POST` | `/api/v1/journal/{journal_id}/reconcile` | 세션 + CSRF | Req: `{ fills[], session_opens? }` → `reconcile_live_journal` 실행 및 저장 |
| `GET` | `/api/v1/journal` | 세션 | 수동 `live_journal_entries` 이력 조회 |
| `GET` | `/api/v1/ops/status` | 세션 | 최신 `collector_runs`, `backup_runs`, `trading_calendar` 최신일, ETF11/Stock V2 최신성, `audit_events` 최근 50건 |

---

## 6. 14 GiB 단일 호스트 배포, 단발성 Catch-up 수집기, 야간 백업

### 6.1 컨테이너 및 네트워크 토폴로지

```mermaid
flowchart LR
    browser["Owner 브라우저 (HTTPS :443)"]
    nginx["nginx (상시)<br/>TLS + Vite SPA 정적 서빙 + /api/* 프록시"]
    api["lagrange-api (상시)<br/>UID 10001, read_only, KIS 키 0"]
    pg["postgres 18.4 (상시)<br/>lagrange_v2 (internal only)"]
    collector["lagrange-collector (단발성 Catch-up)<br/>systemd timer / 수동, 완료 즉시 종료"]
    vts["kis-vts-executor (opt-in profile)<br/>VTS 키 전용, vts_executor Role"]
    data[("/var/lib/lagrange/data<br/>Raw + Curated Parquet")]
    kis_read(("KIS Open API<br/>읽기 전용 9 GET"))
    kis_vts(("openapivts:29443<br/>VTS 모의투자 전용"))

    browser --> nginx
    nginx --> api
    api --> pg
    api -. ":ro" .-> data
    collector --> pg
    collector --> data
    collector --> kis_read
    vts --> pg
    vts --> kis_vts
```

### 6.2 컨테이너별 경계 근거, 폐기 항목, 14 GiB 메모리 예산

| 서비스 | 구동 형태 | 네트워크 | 메모리 상한 (`mem_limit`) | 왜 이 경계가 필요한지 | 무엇을 버리는지 |
| --- | --- | --- | --- | --- | --- |
| `nginx` | 상시 | `edge` (호스트 `443:8443` 유일 공개 포트) | `128 MiB` | TLS 종단, 보안 헤더, 로그인 레이트 리밋, Vite SPA 정적 파일 서빙(`try_files $uri $uri/ /index.html;` + `/api/` 전용 프록시)을 한 경량 컨테이너에서 처리한다. | Node 24 `web` 컨테이너, Next.js SSR, `X-Accel-Redirect` 아티팩트 볼륨 |
| `postgres` | 상시 | `internal` (`internal: true`) | `1,024 MiB` | 포트 미공개 내부 전용 DB. 3개 Role 권한 경계와 VTS 비동기 큐를 담당한다. | `backtest-iso`, `owner-beta-db`, `owner-equity-v2-egress` 4중 네트워크 분할, 7개 Role, RLS |
| `lagrange-api` | 상시 | `edge`, `internal` (인터넷 이그레스 없음) | `512 MiB` | `read_only: true`, `/var/lib/lagrange/data:ro`, KIS 키 미마운트. 외부 요청 처리 프로세스의 공격 표면을 최소화한다. | `api-server`의 3개 DB 풀, Auth0, SSE 스트림, VTS 핸드오프 |
| `lagrange-collector` | 단발성 (`profiles: ["collector"]`) | `internal`, `kis-egress` | `1,024 MiB` (실행 시에만 점유) | KIS 읽기 전용 키와 `/var/lib/lagrange/data:rw` 권한을 일 1회 수 분 실행에만 부여하고 종료 즉시 RAM을 반환한다. | 상시 워커 6개(`research-worker`, `owner-beta-runner`, `owner-equity-v2-runner` 등), producer/admitter 2단계 릴레이 |
| `kis-vts-executor` | opt-in (`profiles: ["vts"]`) | `internal`, `vts-egress` | `256 MiB` | VTS 계좌 시크릿과 주문 전송 권한을 완전 분리한다. `/var/lib/lagrange/data` 미마운트. | Python `lagrange-vts` 서버 2종, SQLite 파일 2종, `vts-strategy-signal` CLI |

상시 3개 컨테이너(`nginx` + `postgres` + `lagrange-api`)의 실사용 RSS 합계는 약 `400~700 MiB`(상한 합 `1.66 GiB`)로, 14 GiB 단일 호스트에 충분한 여유(로컬 `cargo test`, Docker 빌드, 야간 백업 격리 복원)를 남긴다.

### 6.3 단발성 Compose 구조 (`deploy/compose.yml` 기준)

```yaml
name: lagrange-v2

x-common-hardening: &common-hardening
  init: true
  read_only: true
  security_opt:
    - no-new-privileges:true
  cap_drop:
    - ALL
  logging:
    driver: json-file
    options:
      max-size: "10m"
      max-file: "3"

services:
  nginx:
    <<: *common-hardening
    image: lagrange-v2-nginx:${LAGRANGE_TAG:-local} # nginxinc/nginx-unprivileged + Vite dist
    restart: unless-stopped
    mem_limit: 128m
    ports:
      - "443:8443"
    tmpfs:
      - /tmp
      - /var/cache/nginx:uid=101,gid=101,mode=0750
      - /var/run:uid=101,gid=101,mode=0750
    secrets:
      - source: tls_cert
        target: lagrange_tls_cert
        uid: "101"
        gid: "101"
        mode: 0440
      - source: tls_key
        target: lagrange_tls_key
        uid: "101"
        gid: "101"
        mode: 0440
    networks: [edge]
    depends_on:
      lagrange-api:
        condition: service_healthy
    healthcheck:
      test: ["CMD-SHELL", "wget -q -O /dev/null http://127.0.0.1:8080/healthz || exit 1"]
      interval: 15s
      timeout: 5s
      retries: 5

  postgres:
    image: postgres@sha256:3a82e1f56c8f0f5616a11103ac3d47e632c3938698946a7ad26da0df1334744a # 18.4
    init: true
    restart: unless-stopped
    mem_limit: 1024m
    environment:
      POSTGRES_DB: lagrange_v2
      POSTGRES_USER: postgres
      POSTGRES_PASSWORD_FILE: /run/secrets/pg_superuser_password
    secrets: [pg_superuser_password]
    volumes:
      - pgdata_v2:/var/lib/postgresql
    networks: [internal]
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U postgres -d lagrange_v2"]
      interval: 10s
      timeout: 5s
      retries: 10

  lagrange-api:
    <<: *common-hardening
    image: lagrange-v2-api:${LAGRANGE_TAG:-local}
    user: "10001:${LAGRANGE_GID}"
    restart: unless-stopped
    mem_limit: 512m
    tmpfs: [/tmp]
    environment:
      APP_ADDR: "0.0.0.0:8080"
      DB_HOST: postgres
      DB_NAME: lagrange_v2
      DB_USER: app
      DB_PASSWORD_FILE: /run/secrets/db_app_password
      OWNER_AUTH_FILE: /run/secrets/owner_auth.json
      DATA_ROOT: /var/lib/lagrange/data
      VTS_ENABLED: ${VTS_ENABLED:-false}
    secrets:
      - db_app_password
      - source: owner_auth_json
        target: owner_auth.json
        uid: "10001"
        mode: 0440
    volumes:
      - /var/lib/lagrange/data:/var/lib/lagrange/data:ro
    networks: [edge, internal]
    depends_on:
      postgres:
        condition: service_healthy
    healthcheck:
      # 경량 Rust 이미지에 wget/curl을 넣지 않기 위해 바이너리 내장 로컬 TCP/HTTP 헬스 프로브를 사용한다.
      test: ["CMD-SHELL", "/usr/local/bin/lagrange-api --healthcheck || exit 1"]
      interval: 15s
      timeout: 5s
      retries: 5

  lagrange-collector:
    <<: *common-hardening
    profiles: ["collector"]
    image: lagrange-v2-collector:${LAGRANGE_TAG:-local}
    user: "10001:${LAGRANGE_GID}"
    restart: "no"
    mem_limit: 1024m
    tmpfs: [/tmp]
    environment:
      DB_HOST: postgres
      DB_NAME: lagrange_v2
      DB_USER: app
      DB_PASSWORD_FILE: /run/secrets/db_app_password
      KIS_READ_APP_KEY_FILE: /run/secrets/kis_read_app_key
      KIS_READ_APP_SECRET_FILE: /run/secrets/kis_read_app_secret
      DATA_ROOT: /var/lib/lagrange/data
    secrets: [db_app_password, kis_read_app_key, kis_read_app_secret]
    volumes:
      - /var/lib/lagrange/data:/var/lib/lagrange/data:rw
    networks: [internal, kis-egress]

  kis-vts-executor:
    <<: *common-hardening
    profiles: ["vts"]
    image: lagrange-v2-vts:${LAGRANGE_TAG:-local}
    user: "10002:10002"
    restart: unless-stopped
    mem_limit: 256m
    tmpfs: [/tmp]
    environment:
      DB_HOST: postgres
      DB_NAME: lagrange_v2
      DB_USER: vts_executor
      DB_PASSWORD_FILE: /run/secrets/db_vts_password
      KIS_VTS_APP_KEY_FILE: /run/secrets/kis_vts_app_key
      KIS_VTS_APP_SECRET_FILE: /run/secrets/kis_vts_app_secret
      KIS_VTS_CANO_FILE: /run/secrets/kis_vts_cano
      KIS_VTS_ACNT_PRDT_CD_FILE: /run/secrets/kis_vts_acnt_prdt_cd
      VTS_KILL_FILE: /run/vts-kill/executor.kill
      VTS_TICK_SECONDS: "60"
    secrets: [db_vts_password, kis_vts_app_key, kis_vts_app_secret, kis_vts_cano, kis_vts_acnt_prdt_cd]
    volumes:
      - /var/lib/lagrange-v2/vts-kill:/run/vts-kill:ro
    networks: [internal, vts-egress]

networks:
  edge: {}
  internal:
    internal: true
  kis-egress: {}
  vts-egress: {}

volumes:
  pgdata_v2: {}
```

### 6.4 단발성 멱등 Catch-up 수집기 실행 흐름

`lagrange-v2-collector.timer`가 평일 `16:45 KST`(장 마감 확정 여유 반영)에 호스트 `flock -n /run/lock/lagrange-v2-collector.lock` 아래 `docker compose --profile collector run --rm lagrange-collector catch-up`을 1회 실행한다.

1. **거래일 달력 갱신 (1회 상한).** DB `trading_calendar`가 오늘(KST)까지 커버하지 않으면 `chk-holiday`(`CTCA0903R`)를 실행당 최대 1회 호출해 Raw 배치로 커밋하고 `trading_calendar`를 갱신한다.
2. **빈 구간 자동 계산.** ETF11은 마지막 Curated 거래일 다음 날부터 최신 확정 거래일(당일 `16:35 KST` 이후 당일, 그 이전이면 T-1)까지, Stock V2는 각 종목의 `last_observed_date`(1일 겹침 포함)부터 **T-1 확정 거래일**까지 빈 구간을 산출한다. 빈 구간이 없으면 KIS GET `0`건으로 즉시 종료한다.
3. **ETF11 수집·KSD 검증·발행.** 종목별 `FHKST03010100`(최대 100일 창 분할), `FHKST01010100`, KSD 6개 엔드포인트(7개 클래스, 종목별 `SHT_CD`, 최대 10페이지)를 1 req/s로 수집한다. 마지막 페이지에 `tr_cont=F` 또는 `output1 >= 100`이거나 비현금 기업행동(분할·병합·감자·무상·유상)이 감지되면 `HALTED_KSD`로 fail-closed 종료하고 Curated/DB를 오염시키지 않는다. 통과 시 원자적 Parquet 커밋 후 `lagrange-core`로 6개 전략(`5+1`) 목표를 계산해 `etf11_publications`에 단일 트랜잭션으로 발행한다.
4. **Stock V2 수집·격리·발행.** `REQUESTED` 신규 종목 초기 수집(목표 261거래일)과 `READY` 종목 증분 수집(겹침 1일 포함)을 `FHKST03010100`(`FID_ORG_ADJ_PRC=1` 무수정 원주가 고정)과 `FHKST01010100`으로 수행한다. 겹침 거래일 OHLCV가 기존 Parquet과 다르면 해당 종목만 `isolated_from_signals=true`, `failure_code='INCREMENTAL_OVERLAP_CHANGED'`로 표시하고 나머지 정상 종목으로 `stock_signal_snapshots`를 발행한다.
5. **재실행 멱등성.** 중간 크래시 시 이미 커밋된 Raw 배치는 SHA-256 검증 후 재사용하고, 미완료 Parquet 임시 파일(`.tmp-*`)은 다음 실행에서 정리한다. DB 발행은 `UNIQUE (as_of, strategy_id, target_snapshot_sha256)`와 `UNIQUE (content_sha256)`로 중복 삽입을 방지한다.
6. **세대 정정 CLI.** `lagrange-collector correct-generation --symbol 005380 --reason OPERATOR_CONFIRMED`는 기존 Raw 증거를 검증해 `generation + 1` Parquet을 새로 쓰고 `isolated_from_signals=false`로 복구한다(0-GET 또는 필요 시 명시 재수집 옵션).

### 6.5 14 GiB 호스트 순차 빌드 정책

멀티스테이지 `Dockerfile`은 단일 Rust 빌더 스테이지에서 `lagrange-api`, `lagrange-collector`, `kis-vts-executor` 세 바이너리를 순차 컴파일하거나 서비스별로 1개씩 빌드한다.

```bash
export COMPOSE_PARALLEL_LIMIT=1
export CARGO_BUILD_JOBS=2
docker compose build lagrange-api
docker compose --profile collector build lagrange-collector
docker compose --profile vts build kis-vts-executor
docker compose build nginx
```

동시 Docker/Rust 이미지 빌드는 금지한다. `polars` 제거로 예상 로컬 디버그 `target/` 크기는 `86.7 GB`에서 `2~4 GB` 수준으로 줄어든다.

### 6.6 2계층 경량 야간 백업 (`02:15 KST`)

`lagrange-v2-backup.timer`가 매일 `02:15 KST`(+ 최대 15분 지터)에 실행한다. 기존 3.3 GB 전체 압축과 온라인 코호트 quiesce 스크립트를 폐기한다.

1. **사전 공간 바닥 검사.** 백업 대상 파티션 여유 공간이 `30 GiB` 미만이면 즉시 실패를 `backup_runs`에 기록하고 중단한다.
2. **1계층: PostgreSQL 암호화 덤프 + 격리 복원 검증.**
   - `docker compose exec -T postgres pg_dump -U postgres -Fc lagrange_v2`를 `age`(또는 `openssl enc -aes-256-gcm`)로 암호화해 `/srv/backups/lagrange-v2/sets/<YYYY-MM-DD-HHMMSS>/pg.dump.enc`와 `pg.dump.sha256`으로 저장한다.
   - 네트워크가 차단된(`--network none`) 일회용 `postgres:18.4` 컨테이너를 띄워 방금 만든 암호화 덤프를 복호화·`pg_restore`하고, 14개 테이블 존재·`etf11_publications`·`stock_universe`·`vts_order_intents` 건수 무결성을 검증한 뒤 컨테이너를 즉시 파기한다.
3. **2계층: `/var/lib/lagrange/data` 증분 동기화 + SHA-256 대조.**
   - `rsync -aH --delete --link-dest=../latest /var/lib/lagrange/data/ /srv/backups/lagrange-v2/data-mirror/staging/` 실행 후 원자적 심볼릭 링크 갱신(`latest` 스왑). Raw 파일은 불변이므로 신규 일자 배치만 실제 디스크를 차지한다.
   - `lagrange-collector verify-manifest --root /srv/backups/lagrange-v2/data-mirror/latest`로 `manifest.jsonl` SHA-256과 Curated 매니페스트 무결성을 검증한다.
4. **자동 순환 삭제(`prune`).** 검증 통과 후에만 `backup_runs`에 `SUCCEEDED`를 기록하고, 오래된 PG 덤프·스냅샷 세트를 정리한다. 유지 조건은 **최근 14일 보관, 최소 7세트 강제 유지, 총량 80 GiB 상한(`85,899,345,920` 바이트)**이며, 7세트 미만으로 줄어들어야 하는 상황이면 삭제를 멈추고 경고 코드를 남긴다.

---

## 7. 기존 저장소 거취, 이행 로드맵 (M1부터 M3) 및 Cold Cutover 체크리스트

### 7.1 기존 3개 저장소 최종 거취

| 저장소 | 전환 전 상태 | 전환 완료 후 거취 | 근거 |
| --- | --- | --- | --- |
| `Lagrange` (`/data/worktrees/3puw275b/scrawny-beaver`, 운영 `/opt/lagrange/current`) | `v0.1.0` 참조본 및 롤백 대기 | GitHub 읽기 전용 아카이브, 호스트 구 컨테이너·타이머 영구 비활성화 | D1, D2, D16 |
| `lagrange-vts` (`/data/workspace/lagrange-vts`) | PR #17 기준 참조본 | GitHub 읽기 전용 아카이브, Python 서버 및 SQLite 폐기 | D4, D10 |
| `lagrange-alpha` (`/data/research/lagrange-alpha`) | 연구 스크래치패드 + 복제 엔진 | 복제된 기준 전략·원장·`live_journal` 제거 후 오프라인 탐색 연구 전용으로만 유지 | D6 |

### 7.2 단계적 이행 로드맵 (M1 → M3)

각 마일스톤은 단위 테스트, 실제 아티팩트 실행 검증, 14 GiB 자원 검증을 모두 통과해야 다음 단계로 넘어간다.

#### M1. 5-크레이트 골격, `lagrange-core` 단일 엔진 및 수치 동치 증명

- **산출물.** `Cargo.toml` 5-크레이트 워크스페이스, `AGENTS.md` 크레이트명 동기화, `lagrange-core` 전체(도메인·순수 Rust 팩터·ETF11 5+1 전략·Stock V2 스크리닝·통합 `AccountProfile` 원장·`live_journal`·VTS 리밸런싱 계산), `lagrange-store` 읽기 전용 Parquet 리더(`ReadOnlyDataRoot`), CI 컴파일 타임 격리 + `polars` 금지 검사.
- **종료 검증 게이트.**
  - 기존 `/var/lib/lagrange/data` 실데이터 Parquet(읽기 전용)을 입력으로 ETF11 5+1 전략 목표 비중과 `target_snapshot_sha256`이 구 `Lagrange` 출력과 100% 일치.
  - `illustrative_10bp`·`zero_cost` 원장 결과가 구 R4 인수 수치와 일치.
  - `isa_15bp_buf200`·`kr_individual_buf200` 원장(15.4% 세금, 버퍼 지정가, 단주 오차)과 `live_journal` 주문표·대사 결과가 `lagrange-alpha` 출력과 100% 일치.
  - 14 GiB 호스트에서 `CARGO_BUILD_JOBS=2 cargo test --workspace`가 OOM 없이 완료되고 `target/` 크기가 5 GiB 미만.

#### M2. DB·API·수집기·Vite 웹 구축 및 Cold Cutover

- **산출물.** `0001_init.sql`과 3개 Role 부트스트랩, `lagrange-collector` Catch-up + `correct-generation`, `lagrange-api` + Argon2id/TOTP 인증, 4개 화면 Vite SPA + `nginx`, `deploy/compose.yml`, 2계층 야간 백업 타이머.
- **종료 검증 게이트.**
  - 임시 PostgreSQL 18 인스턴스에서 `0001_init.sql` 적용 후 `app` Role이 `vts_order_legs.broker_order_no`를 SELECT 시 `permission denied`, `vts_executor` Role이 `owner_sessions`·`etf11_publications` 접근 및 `vts_control.kill_switch` UPDATE 시 `permission denied` 반환을 통합 테스트로 증명.
  - Mock KIS 서버 대상 `lagrange-collector` Catch-up 2회 연속 실행 멱등성, KSD `tr_cont=F`/`output1 >= 100` fail-closed, `#189` 단일 종목 격리 검증.
  - 브라우저(Playwright)로 `/login`(TOTP) → `/`(추천·시뮬레이션) → `/execution`(`live_journal`) → `/stocks` → `/ops` E2E 통과.
  - 아래 Cold Cutover 체크리스트 수행 및 첫 야간 백업·격리 복원 통과.

#### M3. 격리 `kis-vts-executor` opt-in 가동 및 구 저장소 아카이브

- **산출물.** `kis-vts-executor` 바이너리·컨테이너, VTS 시크릿 파일 구성, `.kill` 킬스위치 및 계좌 지문 바인딩 검증.
- **종료 검증 게이트.**
  - Mock VTS HTTP 피어 대상 다종목 sell-first, `VTTC8908R` T+2 가드, 500만 원/3종목 차단, 응답 유실 시 `UNKNOWN_LOCKED` 잠금 및 재전송 0건, 킬스위치 차단 테스트 통과.
  - Owner 입회 하에 `VTS_ENABLED=true`로 `--profile vts` 기동, 첫 VTS 잔고 조회 대조, 소액/단주 확인 및 체결 대사 완료.
  - 구 `Lagrange`, `lagrange-vts` 읽기 전용 아카이브 전환 및 `lagrange-alpha` 중복 코드 정리.

### 7.3 Cold Cutover 체크리스트 (무중단 병행 서버 없음)

1. **사전 백업과 롤백 기준 고정.**
   - [ ] 구 `v0.1.0` PostgreSQL DB 최종 덤프를 별도 롤백 경로(`/srv/backups/v0.1.0-pre-cutover/`)에 저장하고 복원 가능성을 확인한다.
   - [ ] 구 `v0.1.0` Docker 이미지와 `/opt/lagrange/current` 디렉터리는 삭제하지 않고 그대로 둔다.
   - [ ] `/var/lib/lagrange/data` Raw 매니페스트 무결성을 `lagrange-collector verify-manifest`로 읽기 전용 확인한다.
2. **구 서비스 완전 정지.**
   - [ ] `v0.1.0` systemd 타이머(`lagrange-production-backup.timer`, 일일 수집 타이머 등)를 `stop` 및 `disable`한다.
   - [ ] 구 `Lagrange` Compose 스택을 `docker compose down`으로 정지한다(볼륨 삭제 금지: `-v` 사용 금지).
   - [ ] `ss -tlnp | grep :443`으로 포트 `443`이 완전히 비었는지 확인한다.
3. **v2 초기화 및 기동.**
   - [ ] `COMPOSE_PARALLEL_LIMIT=1 CARGO_BUILD_JOBS=2`로 v2 이미지를 순차 빌드한다.
   - [ ] `lagrange-api init-owner-auth`로 `/run/secrets/owner_auth.json`을 생성하고 권한 `0440`을 확인한다.
   - [ ] `postgres` 단독 기동 후 `migrator` Role로 `0001_init.sql` 적용, 3개 Role 비밀번호 설정, 구 DB 메타데이터(`stock_universe`, `trading_calendar`) 1회 이관을 실행한다.
   - [ ] 상시 3개 컨테이너(`postgres`, `lagrange-api`, `nginx`)를 `docker compose up -d`로 기동한다(`vts` 프로필은 M3까지 미기동).
4. **Catch-up 수집 및 화면 인수.**
   - [ ] `docker compose --profile collector run --rm lagrange-collector catch-up`을 실행해 정지 기간 동안 누락된 거래일을 일괄 백필하고 ETF11 6개 전략 및 Stock V2 T-1 신호 발행을 확인한다.
   - [ ] `https://<host>/`에 Argon2id + TOTP로 로그인해 4개 화면(`/`, `/execution` `live_journal`, `/stocks`, `/ops`)의 데이터 최신성과 경고 배너를 확인한다.
   - [ ] `lagrange-v2-collector.timer`와 `lagrange-v2-backup.timer`를 활성화하고 야간 백업 1회 수동 실행으로 격리 복원 검증 `SUCCEEDED`를 확인한다.

### 7.4 즉시 롤백 절차

Cutover 후 치명적 오류가 확인되면 다음 4단계로 구 `v0.1.0`에 복귀한다.

1. `lagrange-v2-collector.timer`와 `lagrange-v2-backup.timer`를 정지한다.
2. `lagrange-v2` 스택을 `docker compose down`으로 정지한다(구 DB 볼륨과 `/var/lib/lagrange/data` Raw 원본은 훼손되지 않음).
3. `/opt/lagrange/current`에서 보존된 `v0.1.0` Compose 스택과 타이머를 재기동한다.
4. `https://<host>/healthz`와 기존 추천 화면 응답을 확인한다.
