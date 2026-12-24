# Lagrange v2 전략 기반 실계좌 자동매매 스펙 및 작업계획서

작성일 2026-12-23. 이 문서는 현재 운영 중인 `lagrange-v2` 스택 위에 1순위 목표인 **전략 기반 실계좌 자동매매**를 안전하게 올리고, 향후 2순위 목표인 **AI 기반 자동매매**가 동일한 안전 경계 앞단에 붙을 수 있도록 확정하는 기준 스펙과 단계별 작업계획서다.

이 문서는 설계와 승인 기준을 정의한다. 실제 실거래 코드는 Phase 0 확인과 Owner의 명시적 승인 이후에만 작성한다.

## 1. 목표와 확정 결정

1순위 목표는 한국투자증권 실계좌에 자금을 넣어두면 정해진 전략 규칙대로 자동 매도, 체결 확인, 자동 매수, 잔고 대사, 결과 알림까지 끝나는 자동매매 시스템을 가동하는 것이다. 2순위 목표인 AI 기반 자동매매는 이번 구현 범위에서 제외하되, 나중에 주문 실행기를 다시 짜지 않도록 신호 입력 경계만 고정한다.

| 항목 | 확정 내용 | 비고 |
| --- | --- | --- |
| 1순위 실거래 계좌 | 한국투자증권 중개형 ISA 계좌 | Phase 0에서 실전 API 앱키 발급 및 주문 가능 여부 직접 확인. 불가 시 일반 위탁계좌 전환 여부 재결정 |
| 자동화 전환 방식 | 1단계 원클릭 승인(OTP) 반자동, 2단계 정시 완전 무인 자동 | 1단계 실계좌 무사고 검증 통과 후 2단계 활성화 |
| 초기 자금 및 주문 상한 | 초기 투입금 100만 원, 계좌 총 상한 150만 원, 1회 주문 상한 50만 원 | `live_control` 기본값은 `1,500,000원`과 `500,000원`으로 fail-closed 고정. 수익 발생 시 상한 오차단 방지용 여유 포함 |
| 1차 실전 전략과 확장 순서 | 기존 ETF11 `relative_momentum`(3종목 분산)으로 자동매매 검증 후, TR·글로벌 ETF로 전략 확장 | 100만 원에서 종목당 약 33만 원으로 1주 단위 오차와 50만 원 단일 주문 상한을 모두 통과 |
| 알림 채널 | Discord 또는 Slack 웹훅 | 주문 시작, 체결 완료, 무거래, 중단, `UNKNOWN_LOCKED`, 비상 정지 즉시 알림 |
| 2순위 AI 자동매매 | 당장 미구현, 신호 계약만 예약 | 규칙 전략과 AI 모두 `SignalV2Input` 목표 비중만 산출하고 주문 실행기와 한도 검사를 공유 |

## 2. 아키텍처 경계와 안전 규칙

현재 호스트에는 `lagrange-v2-nginx-1`, `lagrange-v2-postgres-1`, `lagrange-v2-lagrange-api-1`, `lagrange-v2-kis-vts-executor-1` 컨테이너 4개가 가동 중이다. 기존 `kis-vts-executor`에 환경 변수 플래그를 추가해 실거래로 전환하지 않는다. 환경 변수 오설정으로 모의 주문이 실계좌로 나가는 사고를 컴파일 타임에 막기 위해 실거래 전용 실행기를 별도 크레이트와 컨테이너로 분리한다.

```mermaid
flowchart LR
	sig["신호 생성기<br/>규칙 전략 (현재) / AI 모듈 (향후)"]
	core["lagrange-core<br/>순수 Rust 비중·호가·안전한도 계산"]
	api["lagrange-api<br/>내부망 전용, reqwest 0, KIS 키 0"]
	pg["PostgreSQL lagrange_v2<br/>live_* 4테이블, live_executor Role"]
	live["kis-live-executor<br/>openapi:9443 고정, TTTC* 전용, UID 10003"]
	kis["KIS 실전 API (중개형 ISA)"]
	hook["Discord / Slack 웹훅"]

	sig --> core
	api --> core
	api --> pg
	pg --> live
	live --> core
	live --> kis
	live --> hook
```

### 2.1 컴파일 타임 및 런타임 격리

1. **별도 크레이트와 바이너리.** 워크스페이스에 6번째 크레이트 `crates/kis-live-executor`를 추가한다. 기존 `crates/kis-vts-executor`는 `https://openapivts.koreainvestment.com:29443`과 `VTTC*` 전용으로 영구 보존한다.
2. **하드코딩된 실전 호스트와 허용 TR 목록.** `kis-live-executor`는 호스트를 `https://openapi.koreainvestment.com:9443`으로 상수 고정한다. 허용 채널은 5개만 닫힌 열거형으로 정의한다.
	- 잔고 조회: `GET /uapi/domestic-stock/v1/trading/inquire-balance` (`TTTC8434R`)
	- 매수가능 조회: `GET /uapi/domestic-stock/v1/trading/inquire-psbl-order` (`TTTC8908R`)
	- 당일 체결 조회: `GET /uapi/domestic-stock/v1/trading/inquire-daily-ccld` (`TTTC0081R`)
	- 현금 매수 주문: `POST /uapi/domestic-stock/v1/trading/order-cash` (`TTTC0012U`)
	- 현금 매도 주문: `POST /uapi/domestic-stock/v1/trading/order-cash` (`TTTC0011U`)
3. **Cargo 의존성 그래프 CI 강제.** 기존 `cargo tree` 검사를 확장해 아래 조건을 강제한다.
	- `lagrange-api`와 `lagrange-collector`는 `kis-vts-executor`와 `kis-live-executor` 어느 쪽도 의존하지 않는다.
	- `lagrange-api`는 `reqwest`를 의존하지 않는다.
	- `kis-live-executor`는 `lagrange-store`, `arrow`, `parquet`, `kis-vts-executor`를 의존하지 않는다.
4. **컨테이너, 계정, 시크릿 분리.** [compose.yml](../../deploy/compose.yml)에 `profiles: ["live"]` 전용 서비스 `kis-live-executor`를 추가한다. 실행 UID는 `10003:10003`으로 `lagrange-api`(`10001`) 및 `kis-vts-executor`(`10002`)와 분리한다. 전용 시크릿 파일 `kis_live_app_key`, `kis_live_app_secret`, `kis_live_cano`, `kis_live_acnt_prdt_cd`, `db_live_password`, `live_webhook_url`만 마운트하고 `/var/lib/lagrange/data`는 마운트하지 않는다.
5. **DB Role과 테이블 분리.** 신규 마이그레이션 `0002_live_execution.sql`로 `live_control`, `live_account_snapshots`, `live_order_intents`, `live_order_legs` 4개 테이블과 전용 DB Role `live_executor`를 생성한다. `live_executor`는 `live_*` 4개 테이블 외 모든 테이블 접근 권한을 갖지 못하며, `live_control`의 `kill_switch`와 안전 상한을 해제할 수 없다.

### 2.2 실계좌 안전 한도와 초기 전략 적합성

[execution.rs](../../crates/lagrange-core/src/execution.rs#L1020-L1360)의 `VtsSafetyLimits`와 `plan_vts_rebalance` 계산 함수를 공용 엔진으로 재사용한다. 단, 실계좌 테이블 `live_control`에서는 아래 안전 한도 컬럼을 `NOT NULL`로 강제해 상한 미설정 상태의 주문을 원천 차단한다.

| 안전 장치 | 초기 기본값 | 동작 규칙 |
| --- | --- | --- |
| `kill_switch` 및 `.kill` 파일 | `TRUE` (초기 잠금 상태) | 둘 중 하나라도 활성이면 즉시 모든 주문 차단. 웹 TOTP Step-up으로만 해제 |
| `max_account_nav_krw` | `1,500,000` | 초기 투입금 100만 원 기준 수익 여유 포함. 계좌 순자산(`nass_amt`) 초과 시 전체 리밸런싱 차단 |
| `max_single_order_krw` | `500,000` | 단일 종목 주문 금액 초과 시 전체 리밸런싱 차단 |
| `min_dispersed_nav_krw` / `max_concentrated_positions` | `5,000,000` / `3` | 순자산 500만 원 미만에서 활성 목표 종목이 3개를 넘으면 단주 오차 가드로 차단 |
| `max_daily_turnover_bps` | `20,500` | [execution.rs](../../crates/lagrange-core/src/execution.rs#L1350-L1355)의 회전율은 매도와 매수 합산 기준이므로 전액 교체(200%) + 버퍼 여유분으로 설정 |
| `max_daily_orders` | `10` | 당일 누적 주문 건수 초과 시 차단 |
| `max_reference_gap_bps` | `300` | 기준 종가 대비 현재가 괴리가 3%를 넘으면 차단 |
| 매도 우선 및 미체결 중단 | 항상 활성 | 매도 전량 체결 확인 뒤 `TTTC8908R` 매수가능 조회를 거쳐 매수 진행. 매도 미체결 시 매수 전면 중단 |
| 응답 유실 잠금 | `UNKNOWN_LOCKED` | 주문 응답 불명 시 자동 재전송 금지. DB 단일 활성 인덱스(`uq_live_single_active_intent`)로 계좌 잠금 후 알림 |

**초기 100만 원 시드와 1차 전략 선택 근거.** 한국 ETF는 소수점 매수가 불가능하고 1주 단위로만 거래된다. 현재 ETF11 전략 중 `relative_momentum`은 상위 3종목에 각 33.33%를 배분한다. 100만 원 기준 종목당 약 33만 원이므로 1주 10만 원 안팎인 채권 ETF도 3주 이상 매수할 수 있으며, `max_single_order_krw = 500,000`과 3종목 단주 가드(`active_target_count <= 3`)를 모두 통과한다. 반면 11종목 분산 전략인 `inverse_volatility`는 100만 원에서 종목당 약 9만 원이 되어 10만 원 이상 채권 ETF를 0주 매수하는 문제가 생기므로 500만 원 미만 단주 가드에 걸린다. `dual_momentum`과 `trend_following`은 1종목 100% 집중이라 1회 주문 상한 50만 원을 넘는다. 따라서 1차 보수적 소액 검증 기본 전략은 `relative_momentum`으로 고정하고, 추후 시드와 상한을 올릴 때 전략을 재검토한다.

### 2.3 1단계 반자동에서 2단계 완전 무인 전환 규칙

`live_control`에 `execution_mode` 컬럼(`MANUAL_OTP` 기본값, `SCHEDULED_AUTO` 선택)과 `auto_strategy_id` 컬럼을 둔다.

- **1단계 (`MANUAL_OTP`).** 웹 `/execution`의 **Live (ISA)** 탭에서 Owner가 최신 발행 비중, 예상 매도·매수 수량, 지정가, 한도 통과 여부를 미리 본다. TOTP Step-up을 입력해 승인하면 `lagrange-api`가 `live_order_intents`에 `approval_mode = 'MANUAL_OTP'`, `status = 'APPROVED'` 행을 기록하고 `kis-live-executor`가 집행한다.
- **2단계 (`SCHEDULED_AUTO`).** 1단계에서 실계좌 리밸런싱을 최소 2회 이상 무사고로 완주한 뒤에만 웹 TOTP Step-up으로 `execution_mode = 'SCHEDULED_AUTO'`를 켠다. 리밸런싱 거래일 장 시작 전(예: `08:40 KST`) 단발성 스케줄러(`lagrange-collector` 또는 전용 단발성 `live-auto-propose` 커맨드)가 아래 6개 조건을 모두 만족할 때만 `approval_mode = 'SCHEDULED_AUTO'`, `status = 'APPROVED'` 행을 1건 삽입한다.
	1. `live_control.kill_switch = false`이며 `.kill` 파일이 없다.
	2. `live_control.execution_mode = 'SCHEDULED_AUTO'`이다.
	3. `trading_calendar` 기준 오늘이 개장일이며, `etf11_publications`의 현재 발행 `as_of`가 직전 거래일(T-1)과 일치한다.
	4. 기존 `live_order_intents`에 `CLAIMED`, `SELLING`, `BUYING`, `UNKNOWN_LOCKED` 상태 행이 0건이다.
	5. 당일 동일 전략으로 이미 생성된 의도가 0건이다.
	6. 최신 `live_account_snapshots`가 신선하며 `plan_vts_rebalance` 사전 점검이 차단 사유 없이 통과한다.

조건 중 하나라도 실패하면 주문을 만들지 않고 차단 사유 코드와 함께 Discord 또는 Slack 알림을 보낸다.

### 2.4 Discord 및 Slack 웹훅 알림 계약

`lagrange-api`의 외부 인터넷 차단(`networks: [internal]`, `reqwest` 금지)을 유지하기 위해 웹훅 발송은 `kis-live-executor` 내부의 비치명적 후처리 훅에서만 수행한다.

- **시크릿 관리.** 웹훅 URL은 `/run/secrets/live_webhook_url`에서 `Secret<String>`으로 읽으며 로그, DB, 에러 메시지에 출력하지 않는다.
- **비차단 발송.** 타임아웃은 5초로 고정한다. 웹훅 전송 실패가 주문 체결 조회, DB 저장, 킬스위치 동작을 막아서는 안 된다.
- **발송 이벤트.** `INTENT_CLAIMED`, `COMPLETED`, `NO_TRADE`, `HALTED`, `UNKNOWN_LOCKED`, `KILL_SWITCH_ACTIVE`, `AUTO_PROPOSE_BLOCKED`, `WORKER_ERROR`.
- **페이로드 비식별 규칙.** 알림 본문에는 이벤트 코드, 전략 ID, 실행일, 매도·매수 레그 수, 체결·미체결 건수, 총 체결 금액(원), 정적 `error_code`만 포함한다. 계좌번호(`CANO`, `ACNT_PRDT_CD`), 앱 키, 토큰, 브로커 주문번호, 브로커 원시 응답 본문은 절대 포함하지 않는다.

### 2.5 향후 2순위 AI 자동매매 연결 경계

지금 AI 모듈은 구현하지 않는다. 대신 `live_order_intents`에 `signal_source` 컬럼(`RULE_ENGINE`, `AI_PROPOSAL`)을 예약하고, 모든 신호 생산자가 [execution.rs](../../crates/lagrange-core/src/execution.rs#L97-L115)의 `SignalV2Input` 구조(`strategy_id`, `as_of`, `execution_date`, `target_snapshot_sha256`, `cash_ppm`, 허용 종목 목록 안의 `targets` 합계 `1_000_000 ppm`)만 출력하도록 경계를 고정한다. 향후 AI가 추가되더라도 AI 프로세스는 KIS 자격증명을 갖지 못하며 `live_control`의 자금 상한, 단일 주문 상한, 허용 종목 목록, 킬스위치를 우회할 수 없다.

---

## 3. 단계별 작업계획서

각 단계는 실제 동작 검증을 통과해야 다음 단계로 넘어간다.

### Phase 0. 사전 실확인, 이력 복구 및 정책 승인 게이트 (예상 1~2일)

코드 작성 전 현실 제약과 운영 데이터 정합성을 먼저 검증한다.

1. **선행 결함 해소, `curated/bars` 10년 이력 누락 복구.** 2026-12-24 운영 DB 점검에서 `/var/lib/lagrange/data/curated/bars/market=kr/symbol=XXXXXX.KRX/` 아래에 `year=2026` 파티션만 존재해 `relative_momentum`, `dual_momentum`, `trend_following`이 12개월·200일 지표 결측(`EXCLUDED_MANDATORY_FACTOR_NULL`)으로 전액 현금 발행되는 문제를 확인했다. 기존 보관 원본(2016~2026)에서 `year=2016..2025` Curated Parquet 파티션을 복구해 6개 전략이 모두 정상 비중을 발행하게 만든다.
2. **모의투자(`kis-vts-executor`) 실전 1회 완주 검증.** 현재 가동 중인 `lagrange-v2-kis-vts-executor-1`(잔고 10,000,000원 동기화 정상, `kill_switch=true` 대기 중)에서 `buffer_limit` 설정, 킬스위치 해제, 웹 `/execution` TOTP 승인, 매도·매수 체결, `VTTC8908R` 조회, 최종 잔고 대사 완료까지 1회 완주한다.
3. **한투 중개형 ISA API 실확인.** KIS Developers 포털에서 보유 중인 중개형 ISA 계좌에 실전 `APP_KEY`·`APP_SECRET` 발급과 국내 ETF 잔고 조회(`TTTC8434R`)·매수가능 조회(`TTTC8908R`)·현금 주문(`TTTC0012U`/`TTTC0011U`) 가능 여부를 확인한다. 중개형 ISA 주문이 막혀 있으면 일반 위탁계좌로 갈지 이 시점에 결정한다.
4. **Discord 또는 Slack 웹훅 URL 준비.** 알림 수신용 전용 채널과 웹훅 URL을 생성해 `/etc/lagrange-v2/secrets/live_webhook_url`(`0400`)로 배치할 준비를 마친다.
5. **Owner 실거래 코드 작성 승인 및 `AGENTS.md` 개정.** Phase 0 통과 후 Owner가 실거래 실행기 구현을 명시 승인하면, [AGENTS.md](../../AGENTS.md)의 실거래 금지 조항을 "`kis-live-executor` 격리 크레이트·컨테이너·상한 가드 범위 내 허용"으로 개정하는 커밋을 먼저 반영한다.

**완료 게이트.** 6개 ETF11 전략 정상 발행(`relative_momentum` 3종목 비중 확인), VTS 모의계좌 1회 완주 기록, 중개형 ISA(또는 확정된 실계좌) API 주문 가능 확인, Owner 실거래 승인 기록.

### Phase 1. 격리 실거래 실행기(`kis-live-executor`) 및 1단계 원클릭 반자동 구현 (예상 3~5일)

1. **공용 계획기 정리 (`lagrange-core`).** `plan_vts_rebalance`의 핵심 안전 한도 검증을 모의·실계좌 공용 함수로 정리하고, 실계좌 모드에서 `max_account_nav_krw` 등 5개 상한이 `None`이면 즉시 거부하는 계약 테스트를 추가한다.
2. **DB 스키마 및 Role 추가 (`0002_live_execution.sql`).** `live_control`, `live_account_snapshots`, `live_order_intents`, `live_order_legs` 4개 테이블과 `live_executor` Role 권한, `bootstrap-db-roles.sh` 업데이트를 구현하고 통합 테스트로 권한 격리를 검증한다.
3. **`crates/kis-live-executor` 구현.** `https://openapi.koreainvestment.com:9443`과 `TTTC*` 5개 채널만 허용하는 클라이언트, `live_*` 워커, Discord/Slack 비식별 웹훅 발송기, 단위·계약 테스트를 구현한다.
4. **웹 API 및 UI (`/execution` Live 탭) 추가.** `lagrange-api`에 `/api/live/*` 조회·미리보기·TOTP Step-up 승인·킬스위치 엔드포인트를 추가하고, 웹 `/execution`에 **VTS 모의**, **Live 실계좌**, **수동 주문표** 3개 탭을 구성한다.
5. **Compose 및 CI 격리 게이트 갱신.** [compose.yml](../../deploy/compose.yml)에 `profiles: ["live"]` 서비스를 추가하고, CI `cargo tree` 검사에 `kis-live-executor` 역의존 차단 규칙을 추가한다. `COMPOSE_PARALLEL_LIMIT=1`, `CARGO_BUILD_JOBS=2`로 이미지 빌드를 완주한다.

**완료 게이트.** `cargo test --workspace` 전체 통과, `cargo tree` 격리 검사 통과, 가짜 브로커 트랜스포트로 매도 우선·미체결 중단·`UNKNOWN_LOCKED`·킬스위치·웹훅 비식별 테스트 통과, 14 GiB 호스트 Docker 순차 빌드 성공.

### Phase 2. 실계좌 소액 검증 운용, 1단계 반자동 (예상 1~2개월, 최소 2회 리밸런싱)

1. **초기 배포 및 잔고 읽기 전용 점검.** `kill_switch = TRUE` 상태로 `kis-live-executor`를 기동해 실계좌 지문 바인딩과 잔고 스냅샷 조회(`TTTC8434R`), Discord/Slack 테스트 알림만 먼저 확인한다.
2. **소액 1주 스모크 테스트.** 주문 상한을 최소로 낮춰 1건 매수·매도 체결 및 대사와 웹훅 알림이 실제 KIS 실전 서버에서 정확히 맞는지 확인한다.
3. **본 검증 운용.** 100만 원 투입금(총 상한 150만 원, 1회 주문 상한 50만 원) 범위에서 `relative_momentum` 전략으로 월간 리밸런싱을 최소 2회(OTP 원클릭 승인 방식) 실행한다. 매 실행마다 실제 체결가, 슬리피지, 수수료, 세금, 잔고 대사 일치 여부를 기록한다.

**완료 게이트.** 실계좌 리밸런싱 2회 이상 연속 완료, `UNKNOWN_LOCKED`·중복 주문·잔고 불일치 0건, Discord/Slack 알림 100% 수신.

### Phase 3. 2단계 정시 완전 무인 자동매매 전환 (예상 2~3일 구현 + 실전 관찰)

1. **자동 의도 생성기 및 타이머 구현.** 개장일 장 시작 전(`08:40 KST`) 2.3절의 6개 사전 조건을 검증해 `approval_mode = 'SCHEDULED_AUTO'` 의도를 생성하는 단발성 CLI와 `systemd` 타이머를 추가한다.
2. **웹 UI 전환 토글 및 비상 정지 연동.** `/execution`의 Live 탭에 TOTP Step-up으로만 켜고 끌 수 있는 `execution_mode` 전환과 즉시 `kill_switch` 버튼을 연결한다.
3. **모의 검증 후 실계좌 활성화.** `SCHEDULED_AUTO` 모드로 휴장일 스킵, 구 발행일 차단, 킬스위치 차단, 정상 자동 집행을 통합 테스트로 검증한 뒤 실계좌에 적용한다.

**완료 게이트.** 사람의 수동 승인 없이 정해진 리밸런싱 거래일에 자동 매도, 매수, 잔고 대사, Discord/Slack 완료 알림까지 1회 이상 무사고 완주.

### Phase 4. 전략 업그레이드 및 향후 AI 연결 준비 (Phase 2~3 안정화 이후)

1. **평가 지표 개선 (`lagrange-alpha`).** 오프라인 연구에서 무위험수익률 `0` 기준 Sharpe 대신 단기채권(`153130.KRX`) 대비 초과수익 Sharpe, 세후 CAGR, MDD 조합으로 평가 기준을 재설계한다. 2026-12-20 소비된 1회용 held-out `evaluation` 잠금은 Owner 명시 재승인 없이 재실행하지 않는다.
2. **ETF 유니버스 확장 연구.** 기존 KIS 읽기 전용 허용 경로 안에서 배당 재투자(TR) ETF와 국내 상장 미국·글로벌 주식, 채권, 달러, 금 ETF로 유니버스를 넓혀 백테스트한다. 검증을 통과한 전략만 `lagrange-core`에 추가한다.
3. **2순위 AI 신호 연결(후속 별도 스펙).** 자동매매 파이프라인과 전략 운용이 자리 잡은 뒤, AI 모듈이 `SignalV2Input`을 생성해 동일한 `live_order_intents` 안전 한도를 통과하도록 별도 스펙으로 착수한다.
