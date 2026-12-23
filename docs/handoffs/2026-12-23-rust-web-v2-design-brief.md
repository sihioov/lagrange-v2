# Lagrange Rust + Web v2 아키텍처 재설계 목표서

작성일 2026-12-23. 이 문서는 새 세션의 설계 담당 AI에게 넘기는 목표와 제약 조건 문서입니다. 코드를 바로 수정하지 말고, 아래 실측 근거와 제약 조건을 만족하는 아키텍처 설계안과 단계적 이행 계획을 작성하세요.

## 목표

사용자가 브라우저로 사용하는 **Rust 핵심 엔진 + 웹 서비스**를 단일하고 가벼운 구조로 재설계합니다.

- 핵심 트레이딩 엔진, 시세 수집, 전략 계산, 원장 시뮬레이션, API 서버는 모두 Rust로 유지합니다.
- 사용자가 브라우저에서 시세, 추천, 성과, 운영 상태, 승인된 모의 주문 흐름을 한곳에서 쓰는 웹 화면을 유지합니다.
- 현재 3개 저장소(`Lagrange`, `lagrange-vts`, `lagrange-alpha`)에 흩어진 중복 로직과 137만 줄 규모의 비대 구조를 정리합니다.
- 권장 목표 방향은 **단일 Rust + Web v2 워크스페이스(C안)**입니다. 단, 설계 단계에서 기존 본체 내부 해체(B안)보다 실제로 비용과 위험이 낮은지 근거를 들어 비교한 뒤 최종 구조를 확정하세요.
- 전면 일괄 재작성은 금지합니다. 기존 `Lagrange` 운영 `v0.1.0` 일일 수집을 끊지 않고, 검증된 모듈을 단계적으로 추출해 전환하는 이행 경로를 설계합니다.

## 현재 상태와 실측 근거

아래 수치는 2026-12-23 기준 각 저장소에서 직접 실측한 값입니다.

### 대상 저장소 기준점

| 저장소 | 경로 | 기준 커밋 | 현재 규모 |
| --- | --- | --- | --- |
| `Lagrange` | `/data/worktrees/3puw275b/scrawny-beaver` | `origin/develop` `fbbbe33`, `origin/main` `203aba7`, 운영 `/opt/lagrange/current` `v0.1.0` (`22f26d45`) | `1,385,995`줄, `2,608`개 추적 파일 |
| `lagrange-vts` | `/data/workspace/lagrange-vts` | `origin/main` `c035ce3` | `26,084`줄 Python, `43`개 파일 |
| `lagrange-alpha` | `/data/research/lagrange-alpha` | `origin/main` `eb9ad40` | `9,405`줄 Python, `32`개 파일 |

### 구조가 무너진 네 가지 실측 원인

1. **동결 트랙 삭제만으로는 본체가 가벼워지지 않습니다.**
   `Lagrange` 추적 파일은 총 `1,385,995`줄(`2,608`개 파일)입니다. 공식 동결된 내부 Paper(`R5`), `crates/market-stream`(`R3`), `nt/`, 관련 운영 스크립트와 테스트, 웹 Paper와 Live 스텁을 100% 삭제해도 줄어드는 양은 `239,300`줄(`17.3%`)뿐입니다. 삭제 후에도 `1,146,695`줄(`82.7%`)이 남습니다. 이 중 비 Paper, 비 스트림, 비 시뮬레이션 Rust 소스가 `263,810`줄(`176,412`줄 프로덕션 코드와 `86,156`줄 인라인 `#[cfg(test)]`), R4 시뮬레이션이 `83,650`줄, 나머지 `scripts/ops`와 `scripts/qa`가 `136,865`줄, `apps/web`이 `71,640`줄, `migrations/`가 `34,908`줄(`152`개 파일), `docs/`가 `162,375`줄입니다.

2. **본체 안에 두 개의 중복 제품과 13개 이미지 체계가 겹쳐 있습니다.**
   `deploy/compose/compose.yml`과 `docs/diagrams/runtime_deployment.puml`은 `24`개 Compose 서비스를 정의합니다. 초기 다중 사용자 스택(`recommendation-runner`, `candidate-runner`, `nt-backtest-worker-1`, `nt-backtest-worker-2`) 위에 `owner-beta-runner`, `owner-beta-simulation-runner`, `owner-equity-v2-runner`와 일회성 수집, 복구 컨테이너가 그대로 겹쳐 있습니다. `crates/job-queue`는 `197,278`줄 단일 크레이트에 모든 워커를 묶고 있습니다. `scripts/ops/lib/release-image-manifest.sh`와 `scripts/ops/build-production-images-static-check.sh`는 `13`개 프로덕션 이미지 목록과 셸 리터럴 문자열까지 `grep` 테스트로 고정해 구조 변경을 막습니다. `apps/web/components/shell/app-shell.tsx`도 구형 화면(`/candidates`, `/screener`, `/paper`, `/live`)과 신형 화면(`/recommendations`, `/stock-beta`)을 함께 노출합니다.

3. **Rust 빌드를 마비시킨 직접 원인은 `crates/factor-engine`의 Polars 의존성입니다.**
   `Cargo.toml` 40~68행에 기록된 `86.7 GB` `target/debug/deps`, 테스트 바이너리당 `790 MB` 심볼, 14 GiB 호스트 OOM과 로컬 Rust 빌드 차단의 주범은 `crates/factor-engine/Cargo.toml` 15행의 `polars 0.54.*`입니다. 실측 결과 활성 운영 계산 파일(`daily_price_only.rs`, `price_only.rs`, `owner_equity_v2.rs`, `owner_equity_daily.rs`, `candidate.rs`, `fixed_stock_price_beta.rs`)은 Polars를 전혀 쓰지 않습니다(`0`건 참조). `crates/factor-engine/src/factors/` 아래 `416`줄짜리 6개 기본 지표와 `bars.rs`, `lazy_util.rs` 때문에 Polars가 `selector`, `portfolio-model`, `job-queue`, `api-server`, `result-model`, `collectors` 전체에 링크됩니다.

4. **3개 저장소 분리가 안전 경계 대신 로직 중복과 연결 비용을 키웠습니다.**
   `lagrange-vts`는 별도 Python 웹 서버(`python3 -m vts.server`)와 SQLite DB를 운영합니다. 본체와 이를 연결하는 데 `crates/api-server/src/bin/vts-strategy-signal.rs`(`1,946`줄), `crates/api-server/src/http/owner_beta_vts_handoff.rs`(`1,002`줄), `lagrange-vts` 어댑터와 E2E(`5,478`줄)까지 총 `8,426`줄의 교차 저장소 연결 코드가 들어갔습니다. `lagrange-alpha`는 `crates/job-queue/src/owner_beta/target.rs`와 `crates/job-queue/src/owner_beta/simulation/ledger.rs`의 5개 전략과 정수주 원장, 세금 계산을 Python으로 복제했고, `v2` 신호를 소비하는 별도 수동 주문 계획기(`live_journal`)까지 더해져 전략과 주문 로직이 세 곳에 흩어졌습니다.

### 재검증용 참고 경로

- **워크스페이스와 Polars 디버그 기록.** `Cargo.toml`, `crates/factor-engine/Cargo.toml`
- **현재 구성도와 배포 목록.** `docs/diagrams/component_architecture.puml`, `docs/diagrams/runtime_deployment.puml`, `deploy/compose/compose.yml`, `scripts/ops/lib/release-image-manifest.sh`
- **웹 내비게이션과 화면 목록.** `apps/web/components/shell/app-shell.tsx`, `apps/web/app/(authenticated)/`
- **정책과 안전 경계 원문.** `AGENTS.md`, `docs/decisions/0012-track-consolidation-and-operational-policies.md`, `docs/ROADMAP.md`
- **교차 저장소 연결 지점.** `crates/api-server/src/bin/vts-strategy-signal.rs`, `crates/api-server/src/http/owner_beta_vts_handoff.rs`, `/data/workspace/lagrange-vts/README.md`, `/data/research/lagrange-alpha/README.md`

## 반드시 지켜야 할 제약 조건

설계안은 아래 조건을 모두 만족해야 합니다.

### 제품과 언어

- 핵심 엔진, 데이터 수집, 전략, 원장, API는 Rust로 구현합니다.
- 사용자가 브라우저로 이용하는 웹 UI를 포함합니다.
- 전략, 세금, 수량 계산의 단일 출처(single source of truth)는 순수 Rust 크레이트 하나입니다.

### 14 GiB 단일 호스트 자원 제약

- Rust 코어에서 `polars` 의존성을 제거하고 순수 Rust로 지표와 전략을 계산합니다.
- 14 GiB RAM 호스트에서 `cargo check`, `cargo test`, 프로덕션 이미지 빌드가 OOM 없이 로컬에서 완주할 수 있어야 합니다.
- 운영 배포 컨테이너는 `3~4`개 수준(`postgres`, `api` + 엔진 또는 `worker`, `web`, 선택적 격리 `order-executor`)을 목표로 합니다.

### KIS Open API 안전 경계 (`AGENTS.md`, `ADR-0012`)

- 시세 수집 경로는 기본 거부(deny-by-default) 허용 목록만 사용합니다. 허용 목록은 `POST /oauth2/tokenP`와 9개 읽기 전용 `GET` 경로(`inquire-daily-itemchartprice`, `inquire-price`, `chk-holiday`, KSD 6개 경로)입니다.
- 초당 1회 요청 상한, KSD 종목별 `SHT_CD` 조회, `tr_cont=F` 또는 `output1` 100행 이상 fail-closed 규칙을 유지합니다.
- 읽기 전용 시세 수집 크레이트와 주문 가능 실행기(KIS VTS 모의투자)는 크레이트 의존성, 별도 바이너리, 별도 프로세스, 별도 키 파일로 컴파일 타임과 런타임 모두에서 격리합니다. `api-server`나 시세 수집기가 주문 크레이트에 의존하면 빌드가 실패하도록 설계합니다.
- 실계좌 실거래 주문은 별도 Owner 승인 전까지 범위 밖입니다.
- App Key, App Secret, 토큰, 계좌번호, 원시 응답 본문, 브로커 자유 문자열 메시지는 로그, DB, Git, 진단에 절대 남기지 않습니다.

### 데이터 권리와 운영 연속성

- 운영 데이터 경로 `/var/lib/lagrange/data`(`root:lagrange 0750`, Raw + Curated Parquet)와 현재 가동 중인 `v0.1.0` 일일 EOD 수집은 전환 완료 전까지 중단하지 않습니다.
- ETF11은 `PRICE_RETURN_ONLY` 경계를 유지합니다.
- OpenDART, `data.go.kr`, KRX, SEIBro 자동 호출은 금지합니다.
- 2026-12-20 소비된 1회용 held-out `evaluation` 잠금은 Owner 재승인 없이 재실행하지 않습니다.

### 비대화 방지 원칙

- 동결된 내부 Paper(`R5`), 실시간 WebSocket(`R3`), Nautilus Trader(`nt/`), 구형 다중 사용자 중복 스택은 새 설계에 넣지 않습니다.
- 셸 파일의 문자열을 `grep -Fq`로 고정하는 정적 검증 스크립트는 새로 만들지 않습니다. 실제 계약과 동작을 Rust와 통합 테스트로 검증합니다.
- 재사용 가치가 있는 검증된 기존 코어(`crates/domain`, `crates/kis-client`의 읽기 전용 부분 등)는 최대한 재사용하고, 불필요한 추상화 계층과 일회성 래퍼를 금지합니다.

## 다음 세션 설계 AI가 작성해야 할 산출물

새 세션의 설계 AI는 코드를 쓰기 전에 아래 7개 항목을 담은 구체적 설계 문서를 작성해야 합니다.

1. **구조 선택 근거 (B안 대 C안 비교).**
   기존 `Lagrange` 내부 해체(B안)와 새 단일 Rust + Web v2 워크스페이스 추출(C안)을 공수, 위험, 152개 마이그레이션 처리, 빌드 시간 관점에서 비교하고 하나를 권장합니다.

2. **Rust 워크스페이스 크레이트 DAG와 안전 격리 설계.**
   크레이트 목록, 책임, 단방향 의존성 그래프, `polars` 제거 방안, 읽기 전용 `kis-market-data`와 선택적 `kis-order-executor`의 컴파일 타임 격리 규칙을 명시합니다.

3. **순수 Rust 지표, 전략, 원장 단일 엔진 계약.**
   ETF11 5개 기준 전략과 향후 신규 전략, 정수주 체결, 세금(`15.4%`), 단주 오차 계산을 한 크레이트에서 처리하는 데이터 타입과 경계를 정의합니다.

4. **데이터 저장소와 DB 스키마 전략.**
   기존 `/var/lib/lagrange/data` Raw와 Curated Parquet를 그대로 읽을지, PostgreSQL 스키마를 152개 마이그레이션 대신 깔끔한 초기 스키마로 다시 잡을지와 데이터 이관 방식을 정합니다.

5. **통합 웹 UI 화면 범위와 API 계약.**
   사용자에게 실제로 필요한 핵심 화면(대시보드, ETF11 추천과 비중, 종목 모니터링, 성과 시뮬레이션, VTS 주문 검토, 수집 상태)만 남기고 버릴 구형 화면을 명시합니다. 인증 방식(기존 Auth0 유지 대 단순 단일 Owner 인증)의 장단점을 비교합니다.

6. **14 GiB 호스트 배포, 빌드, 백업 구조.**
   `3~4`개 컨테이너 구성, Docker 빌드 순서, 야간 백업과 복구 절차를 단순하게 설계합니다.

7. **`lagrange-vts`와 `lagrange-alpha`의 거취, 단계적 이행 계획, Owner 미결 결정.**
   기존 `v0.1.0` 운영 수집을 유지하면서 안전하게 전환하고 롤백하는 마일스톤 순서를 제시합니다. 코드 착수 전 Owner가 결정해야 할 질문(저장소 위치와 이름, Stock V2 포함 여부, VTS 모의주문 내장 여부, 인증 방식, `lagrange-alpha` 유지 범위)을 마지막에 정리합니다.

## 새 세션 시작용 프롬프트

아래 프롬프트를 새 세션에 그대로 붙여넣어 설계를 시작하세요.

```text
/data/worktrees/3puw275b/scrawny-beaver/docs/handoffs/2026-12-23-rust-web-v2-design-brief.md 를 먼저 끝까지 읽고, 문서에 적힌 참조 경로들을 직접 코드로 확인한 뒤 Lagrange Rust + Web v2 아키텍처 설계안을 작성해줘.

규칙:
- 이번 단계는 설계 전용이야. 코드는 수정하지 마.
- 문서의 7개 산출물을 빠짐없이 채우고, 모든 크레이트/컨테이너/화면 결정에 "왜 이 경계가 필요한지"와 "무엇을 버리는지"를 구체적으로 적어줘.
- 14 GiB 단일 호스트에서 Rust polars 없이 로컬 cargo build가 가볍게 돌고, KIS 읽기 전용/주문 격리가 컴파일 타임에 강제되는 구조로 설계해줘.
- 코드 착수 전 Owner가 결정해야 할 선택지를 트레이드오프와 함께 마지막에 질문으로 정리해줘.
```
