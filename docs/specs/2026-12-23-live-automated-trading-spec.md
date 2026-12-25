# Lagrange v2 전략 플러그인 플랫폼 및 자동매매 스펙

작성일 2026-12-23, 2차 개정 2026-12-24 (`origin/main` `3d83ec7` 기준), 2026-12-26 진행 현황 반영 (`origin/main` `bc2e558`). 이 문서는 `lagrange-v2`를 하드코딩된 ETF11 6개 전략 실행기에서 2계층 전략 플러그인 플랫폼으로 확장하는 기준 스펙과 단계별 작업계획서다.

다중 모델 병행 검증, `SHADOW` 전진 추적, 유효 모델 비중 점진 확대(모델 믹스) 및 `lagrange-alpha` 연구소 도구 로드맵은 후속 문서 [2026-12-26-multi-model-validation-and-allocation-roadmap.md](2026-12-26-multi-model-validation-and-allocation-roadmap.md)에 정의한다.

실계좌 주문 코드(`kis-live-executor`)는 Phase 0의 한투 중개형 ISA API 확인, Owner의 명시적 실거래 승인, [AGENTS.md](../../AGENTS.md) 개정 커밋 이후에만 작성한다.

## 1. 궁극적 목표와 현재 기준선

### 1.1 목표 우선순위

1. **1순위, 전략 플러그인 자동매매 플랫폼.** 새로운 알고리즘 전략을 코드 플러그인으로 추가하고, 동일한 현실 비용·세금·전진 검증 원장에서 비교·튜닝한 뒤, 검증을 통과한 전략을 모의계좌와 실계좌에 갈아 끼워 자동으로 운용한다.
2. **2순위(나중, 경계만 예약), AI 기반 자동매매.** 이번 구현 범위에서 제외한다. 추후 AI 모듈이 규칙 전략과 동일한 표준 목표 비중 신호 계약(`SignalV2Input`)만 출력해 같은 안전 한도와 주문 실행기를 통과하도록 입력 경계만 예약한다.

### 1.2 2026-12-24 운영 기준선 (`3d83ec7`)

현재 호스트에서 `lagrange-v2` 컨테이너 4개(`nginx`, `postgres`, `lagrange-api`, `kis-vts-executor`)가 가동 중이다.

| 항목 | 현재 상태 | 근거 커밋 및 파일 |
| --- | --- | --- |
| 10년 ETF11 `curated/bars` 복구 | 완료. 6개 전략 모두 정상 목표 비중 발행 | `69f491a` (`import-raw-history`) |
| KRX 정규장 주문 대기 가드 | 완료. 평일 `09:00~15:20 KST` 외 구간은 클레임·주문 보류 | `4e1914b`, [worker.rs](../../crates/kis-vts-executor/src/worker.rs#L65-L105) |
| `VTTC8908R` 지정가 매수가능 계산 및 말미 잔여 현금 맞춤 | 완료. 15bp 수수료 여유 반영 및 5% 이내 또는 1주 부족분 자동 조정 | `1ce6efb`, PR #7 |
| 모의계좌(VTS) 실전 실행 | 2026-12-24 오전 `relative_momentum`으로 `195930`(143주), `069500`(40주) 체결 완료. 다음 개장일(2026-12-28 월요일) 잔여 `102110` 매수 및 `COMPLETED` 최종 확인 예정 | 운영 VTS 상태 |
| 실계좌(ISA) 및 웹훅 준비 | 미완료. 한투 중개형 ISA 실전 API 확인, 웹훅 URL 배치, Owner 실거래 승인 대기 | Phase 0 잔여 게이트 |

### 1.3 확정 운영 결정

| 항목 | 확정 내용 | 비고 |
| --- | --- | --- |
| 플랫폼 구조 | 윗층(전략 연구소·등록소) + 아랫층(전략 독립형 자동실행 엔진) | 계좌별 `active_strategy_id` 바인딩으로 전략 교체 |
| 선행 검증 순서 | 모의계좌(VTS)에 플랫폼과 자동 스케줄러를 먼저 구현한 뒤 첫 새 전략 팩(선택 C, 팩 A 글로벌 동적 자산배분 ETF 먼저 검증 후 팩 B 매직포뮬러 추가)을 붙이고, ISA 확인 및 승인 후 실계좌에 착수한다 | 실거래 코드 작성 전 모의계좌에서 플랫폼 전체 검증 |
| 1순위 실거래 계좌 | 한국투자증권 중개형 ISA 계좌 | Phase 0에서 실전 `APP_KEY`·`APP_SECRET` 및 `TTTC*` 주문 가능 여부 확인. 불가 시 일반 위탁계좌 전환 재결정 |
| 실계좌 자금 및 한도 | 초기 투입금 100만 원, 계좌 상한 150만 원, 1회 주문 상한 기본 50만 원(3종목 전략 기준) 또는 75만 원(2종목 전략 허용 시 계좌 상한의 50%) | `live_control`의 5개 상한 컬럼을 `NOT NULL` fail-closed 고정 |
| 실계좌 자동화 전환 | 1단계 OTP 반자동(`MANUAL_OTP`)에서 2단계 무인 자동(`SCHEDULED_AUTO`)으로 전환한다 | 1단계 실계좌 리밸런싱 최소 2회 무사고 완주 후 2단계 활성화 |
| 알림 채널 | Discord 또는 Slack 비식별 웹훅 | VTS 선택 적용으로 사전 검증 후 Live 필수 적용 |

---

## 2. 왜 2계층 전략 플러그인 플랫폼으로 재설계하는가

현재 코드베이스에는 ETF11 6개 전략과 11개 종목 목록이 6개 경계에 하드코딩되어 있다.

1. [domain.rs](../../crates/lagrange-core/src/domain.rs#L22-L54)의 `KR_ETF_CORE_INSTRUMENTS`, `KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS`, `InstrumentId::is_etf11()`.
2. [etf11.rs](../../crates/lagrange-core/src/etf11.rs#L30-L59)의 `Etf11StrategyId` 6종 열거형과 `Etf11Panel` 11종목 강제 검증.
3. [ledger.rs](../../crates/lagrange-core/src/ledger.rs#L430-L448)의 `sell_realized_gain_tax` 비과세 ETF 하드코딩.
4. [execution.rs](../../crates/lagrange-core/src/execution.rs#L264-L300)과 [execution.rs](../../crates/lagrange-core/src/execution.rs#L1164-L1220)의 `plan_live_journal`, `plan_vts_rebalance` 내 `is_etf11()` 및 `KR_ETF_CORE_INSTRUMENTS.len()` 검사.
5. [0001_init.sql](../../crates/lagrange-store/migrations/0001_init.sql#L90-L109)과 [0001_init.sql](../../crates/lagrange-store/migrations/0001_init.sql#L196-L202)의 `etf11_publications`, `vts_order_intents` 6전략 `CHECK` 제약.
6. [schemas.ts](../../apps/web/src/api/schemas.ts)와 [i18n.ts](../../apps/web/src/i18n.ts)의 고정 6전략 목록.

새 전략을 추가할 때마다 이 6곳을 반복 수정하는 대신, 전략 정의와 연구 계층(윗층)을 주문 집행 계층(아랫층)에서 완전히 분리한다.

```mermaid
flowchart TD
	subgraph L1["윗층, 전략 연구소 및 등록소"]
		cat["Instrument Catalog (종목 카탈로그 및 과세 분류)"]
		reg["Strategy Registry (engine_kind, 허용 종목, 주기, 상태)"]
		plug["RUST_BUILTIN 플러그인 및 EXTERNAL_SIGNAL CLI (lagrange-alpha, 향후 AI)"]
		lab["통합 원장 (simulate_portfolio, 현실 비용·세금)"]
		sig["표준 신호 계약 (SignalV2Input, 합계 1,000,000 ppm)"]
	end

	subgraph L2["아랫층, 전략 독립형 자동실행 엔진"]
		coll["lagrange-collector catch-up (16:45 KST, 활성 전략 합집합 수집·발행)"]
		prop["lagrange-collector auto-propose (08:40 KST, 7개 게이트 검증, 웹훅 키 0)"]
		api["lagrange-api (내부망 전용, reqwest 0, KIS 키 0, TOTP Step-up)"]
		pgv["PG vts_* 4테이블 (active_strategy_id, allowed_symbols_json, vts_executor Role)"]
		pgl["PG live_* 4테이블 (active_strategy_id, allowed_symbols_json, live_executor Role)"]
		vts["kis-vts-executor (openapivts:29443, VTTC*, UID 10002)"]
		live["kis-live-executor (openapi:9443, TTTC*, UID 10003)"]
		hook["Discord / Slack 비식별 웹훅 (실행기 단일 발송)"]
	end

	cat --> reg
	reg --> plug
	plug --> lab
	plug --> sig
	reg --> coll
	coll --> sig
	sig --> prop
	sig --> api
	prop --> pgv
	prop --> pgl
	api --> pgv
	api --> pgl
	pgv --> vts
	pgl --> live
	vts --> hook
	live --> hook
```

---

## 3. 윗층 설계, 전략 연구소 및 등록소

### 3.1 종목 카탈로그 (`InstrumentSpec`, `instrument_catalog`)

모든 전략이 사용하는 종목 메타데이터를 단일 카탈로그에서 관리한다.

| 필드 | 타입 / 제약 | 역할 |
| --- | --- | --- |
| `instrument_id` | `TEXT PRIMARY KEY` (`^[0-9]{6}\.KRX$`) | 표준 종목 식별자 |
| `display_name` | `TEXT NOT NULL` | 화면 표시 종목명 |
| `asset_class` | `KR_EQUITY_ETF`, `GLOBAL_EQUITY_ETF`, `BOND_ETF`, `COMMODITY_ETF`, `FX_ETF`, `CASH_EQUIV_ETF`, `KR_COMMON_STOCK` | 자산군 분류 및 비교 집계 |
| `tax_class` | `EXEMPT_DOMESTIC_EQUITY_ETF`, `TAXABLE_NON_EQUITY_ETF`, `KR_COMMON_STOCK` | 일반계좌(`kr_individual`) 매도 시 15.4% 과세 여부 결정. ISA는 전 종목 비과세 |
| `return_basis` | `PRICE_RETURN_ONLY`, `TR_ETF`, `UNADJUSTED_SCREENING_ONLY` | 수익률·배당 데이터 계약 명시 |
| `data_source` | `KIS_READ_DAILY_KSD` (향후 `KIS_PLUS_OPENDART`) | 수집기 파이프라인 선택 |
| `is_active` | `BOOLEAN NOT NULL DEFAULT TRUE` | 비활성화 시 신규 전략 바인딩 차단 |

`lagrange-core::ledger::sell_realized_gain_tax`는 기존 `KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS` 상수 대신 종목별 `TaxClass` 맵을 입력받아 과세 여부를 판단한다.

### 3.2 전략 등록소 (`StrategyDefinition`, `strategy_registry`)

전략 실행 경로를 `engine_kind`로 분리해 확정 전략의 안전성과 실험 전략의 속도를 함께 확보한다. 검증을 마친 상시 전략은 `RUST_BUILTIN`(`lagrange-core` 내 `StrategyPlugin` 구현)으로 편입하고, 빠른 실험·튜닝(향후 OpenDART 매직포뮬러와 AI 신호 포함)은 `EXTERNAL_SIGNAL`로 등록해 Python(`lagrange-alpha`) 등이 표준 `SignalV2Input` JSON을 생성하면 `lagrange-collector publish-signal --file <path>` CLI로 검증 후 `strategy_publications`에 발행한다.

```rust
// crates/lagrange-core/src/registry.rs (목표 인터페이스)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyEngineKind {
	RustBuiltin,    // lagrange-core StrategyPlugin으로 일일 catch-up이 직접 계산·발행
	ExternalSignal, // Python(lagrange-alpha) 또는 향후 AI가 SignalV2Input JSON을 CLI로 검증·발행
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyFamily {
	Etf11Baseline,
	GlobalDaaEtf,
	FundamentalFactor,
	AiSignal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebalanceCadence {
	MonthlyLastBday,   // 매월 마지막 거래일 종가로 산출하고 익월 첫 거래일에 집행
	WeeklyLastBday,    // 매주 마지막 거래일 종가로 산출하고 다음 주 첫 거래일에 집행
	DailySignalChange, // 매일 종가로 산출하고 직전 발행 대비 목표 비중이 바뀔 때 집행
	ManualOnly,        // 자동 제안 비대상, 수동 OTP 승인만 허용
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyStatus {
	Research,     // 백테스트·전진 검증 비교 전용. 일일 발행·계좌 바인딩 불가
	Shadow,       // 일일 수집·발행 추적 전용. 계좌 자동 실행 바인딩 불가
	VtsEligible,  // VTS 모의계좌 active_strategy_id 바인딩 허용
	LiveEligible, // VTS 및 실계좌 active_strategy_id 바인딩 허용
	Deprecated,   // 과거 이력 조회 전용. 신규 바인딩 및 자동 제안 차단
}

pub struct StrategyDefinition {
	pub strategy_id: String,
	pub engine_kind: StrategyEngineKind,
	pub strategy_family: StrategyFamily,
	pub strategy_version: String,
	pub display_name_ko: String,
	pub display_name_en: String,
	pub status: StrategyStatus,
	pub rebalance_cadence: RebalanceCadence,
	pub allowed_universe: Vec<InstrumentId>, // 정렬·중복 제거, SHA-256 해시 계산
	pub max_active_positions: u16,
	pub max_single_weight_ppm: u32,          // 단일 종목 최대 비중(ppm). 단일 주문 상한 정합성 검증용
	pub min_recommended_nav_krw: i64,
	pub return_basis: ReturnBasis,
}
```

**`publish-signal` 외부 신호 검증 경계.** `lagrange-collector publish-signal --file <signal.json>`은 `strategy_registry`에서 대상 전략이 `EXTERNAL_SIGNAL`이고 `SHADOW`, `VTS_ELIGIBLE`, `LIVE_ELIGIBLE` 중 하나인지 확인한 뒤, 자격증명 키 거부(`reject_forbidden_credential_keys`), `allowed_universe` 부분집합 검증, `sum(weight_ppm) + cash_ppm == 1_000_000`, KRX 호가 단위, 정규 `target_snapshot_sha256` 재계산을 통과한 JSON만 `strategy_publications`에 기록한다.

**전략 승격 사다리.** 모든 신규 전략은 아래 게이트를 순서대로 통과해야 상태를 올릴 수 있다.

1. `RESEARCH`에서 `SHADOW` 승격. 현실 프로필(`isa_15bp_buf200`, `kr_individual_buf200`) 원장 회계 보존 오차 `<= 10^-6`, 전진 검증(Walk-Forward) 리포트 생성(Phase 2), 필수 팩터 결측 시 현금 방어(fail-closed) 테스트를 통과해야 한다.
2. `SHADOW`에서 `VTS_ELIGIBLE` 승격. 일일 수집·발행 5영업일 이상 결측과 KSD 중단 없이 정상 발행해야 한다.
3. `VTS_ELIGIBLE`에서 `LIVE_ELIGIBLE` 승격. VTS 모의계좌에서 최소 1회 이상 리밸런싱을 완주하고, 단주 오차(`lot_quantization_l1_drag`) 6% 이하와 `max_account_nav_krw * max_single_weight_ppm / 1_000_000 <= max_single_order_krw` 정합성을 확인해야 한다.

### 3.3 표준 목표 비중 신호 계약 (`SignalV2Input`)

모든 전략 플러그인과 향후 AI 모듈은 [execution.rs](../../crates/lagrange-core/src/execution.rs#L97-L116)의 `SignalV2Input`을 확장한 단일 계약만 출력한다.

- **필수 불변식.** `sum(targets[i].weight_ppm) + cash_ppm == 1_000_000`, `targets`의 모든 종목은 해당 전략의 `allowed_universe` 부분집합(또는 전략 전환 시 명시된 `exit_only` 청산 종목), `close_krw > 0`이며 KRX 호가 단위 충족, `target_snapshot_sha256`은 정규 JSON 바이트의 SHA-256.
- **출처 식별.** `signal_source` 열거형(`RULE_ENGINE`, `AI_PROPOSAL`)을 `strategy_publications`와 주문 의도 테이블(`vts_order_intents`, `live_order_intents`)에 공통 기록한다.
- **AI 경계 불변식.** 향후 AI 모듈이 추가되더라도 AI 프로세스는 KIS 자격증명이나 주문 실행기 권한을 갖지 못한다. AI 신호는 반드시 `strategy_registry`의 허용 종목, `*_control`의 자금 상한, 1회 주문 상한, 단주 가드, 킬스위치를 동일하게 통과한다.

### 3.4 통합 현실 비교 및 전진 검증 기준 (`lagrange-core::ledger`)

기존 `simulate_etf11`을 종목 독립형 `simulate_portfolio`로 일반화한다. 모든 전략은 아래 공통 기준에서 비교한다.

- **동일 체결·비용·세금 프로필.** `isa_15bp_buf200`(15bp, 비과세, 200bp 버퍼 지정가, KRX 호가 스냅), `kr_individual_buf200`(15bp, 비주식형 ETF 15.4% 실현차익 과세), `illustrative_10bp`(10bp, 익일 시가), `zero_cost`.
- **시드 민감도 비교.** 1,000만 원 기준 비교와 함께 **100만 원 소액 시드** 기준 정수주 단주 오차(`mean_lot_quantization_l1_drag`, `max_lot_quantization_l1_drag`), 미체결 매수 건수, 50만 원 단일 주문 상한 초과 여부를 함께 산출한다.
- **평가 지표 개선.** 무위험수익률 `0` 기준 Sharpe 대신 단기채권(`153130.KRX`) 대비 **초과수익 Sharpe**, 세후 CAGR, MDD, Calmar, 연 회전율, 실효 세금·비용 합계를 기본 비교표로 제공한다.
- **전진 검증(Walk-Forward)과 기존 잠금 보호.** 공통 거래일 구간을 3년 학습·1년 검증 롤링 창으로 분할해 구간별 초과수익과 MDD 일관성을 비교한다. 2026-12-20 소비된 1회용 ETF11 held-out `evaluation` 잠금은 Owner 명시 재승인 없이 재실행하지 않는다.

### 3.5 확정 전략 팩 순서 (선택 C 확정, 팩 A 먼저 검증 후 팩 B 추가)

#### 팩 A, 글로벌 동적 자산배분 ETF 전략군 (1차 구현)

국내 상장 글로벌 주식·채권·금·달러·단기채 ETF만 사용해 기존 `lagrange-collector::kis_read` 허용 목록(9개 `GET`) 안에서 즉시 수집·검증·실행할 수 있다.

**단일 주문 상한과 종목 수 정합성 규칙.** 계좌 상한 `max_account_nav_krw = 1,500,000`원 구간에서 2종목 전략(종목당 약 49.5%)을 운용하면 시드 100만 원이 `+2%`만 올라도 단일 레그 금액이 50만 원을 초과해 `SingleOrderCapExceeded`로 차단된다. 따라서 전략별 단일 주문 상한 정합성 공식 `max_single_order_krw >= ceil(max_account_nav_krw * max_single_weight_ppm / 1_000_000)`을 적용한다.

- **3종목 분산 전략(`max_single_weight_ppm <= 333_300` 또는 `<= 333_400`, 예: `relative_momentum`, `baa_g4_top3_kr`, `vol_target_global_kr`).** 계좌 상한 150만 원에서 단일 주문 최대 금액이 50만 원 이하이므로 기본값 `max_single_order_krw = 500,000`원을 유지한다.
- **2종목 집중 전략(`max_single_weight_ppm <= 500_000`, 예: `vaa_g4_top2_kr`, `baa_g4_top2_kr`).** 계좌 상한 150만 원에서 수익이 발생해도 오차단되지 않도록, 해당 전략을 실계좌에 바인딩할 때 웹 TOTP Step-up으로 `max_single_order_krw`를 계좌 상한의 절반인 `750,000`원으로 맞추거나 3종목 변형을 선택한다. 바인딩 API는 `max_account_nav_krw * max_single_weight_ppm / 1_000_000 > max_single_order_krw`이면 경고를 반환하고 확인 없이는 바인딩을 차단한다.

| 전략 ID (초안) | 로직 요약 | `max_single_weight_ppm` 및 150만 원 상한 정합성 | 데이터·정책 제약 |
| --- | --- | --- | --- |
| `vaa_g4_top2_kr` | 공격 자산 4종(미국 주식, 선진국·한국 주식, 신흥국 주식, 미국 장기채·종합채)의 13612W 모멘텀이 모두 양수면 상위 2종 각 49.5%, 하나라도 음수면 방어 자산(단기채·중기채·달러) 상위 2종 각 49.5% | `495_000`. 3종목 가드 통과, 계좌 상한 150만 원 기준 `max_single_order_krw = 750,000` 필요 | 기존 KIS 읽기 전용 API만 사용. 정책 충돌 0건 |
| `baa_g4_top3_kr` / `baa_g4_top2_kr` | 카나리아 4자산이 모두 양수면 공격 자산 상위 3종(또는 2종, SMA12 비율 기준), 하나라도 음수면 방어 자산 상위 2~3종 | `top3`은 `333_300`(50만 원 상한 유지 가능), `top2`는 `495_000`(75만 원 상한 필요) | 기존 KIS 읽기 전용 API만 사용. 정책 충돌 0건 |
| `vol_target_global_kr` | 글로벌 주식·채권·금(또는 달러) 3종 핵심 자산을 `1 / vol_60` 역변동성으로 배분하고, 포트폴리오 목표 변동성(연 10%) 초과분은 단기채(`153130.KRX`) 또는 현금으로 축소 | 단일 종목 상한 `333_300` 적용 시 50만 원 상한 유지, `450_000` 적용 시 67.5만 원 이상 필요 | 기존 KIS 읽기 전용 API만 사용. 정책 충돌 0건 |
| `vaa_g4_single_kr` (비교용) | 원형 VAA-G4(최고 1종목 100% 집중) | `1_000_000`. 100만 원 소액 실계좌 상한 초과. 연구 비교 및 VTS(1,000만 원) 전용 | 기존 KIS 읽기 전용 API만 사용 |

팩 A 착수 시 첫 단계로 후보 국내 상장 ETF 종목들의 KRX 상장일과 거래대금을 확인해 최소 5년 이상(가능하면 10년) 공통 거래 구간을 확보하는 종목 집합을 확정하고, 신규 등록 ETF 전용 최초 5~10년 과거 일봉·KSD 일괄 백필 경로를 실행한다.

#### 팩 B, 한국 개별주 매직포뮬러 및 멀티팩터 (2차 구현, 선행 정책·자본 게이트 필요)

이익수익률(EBIT/EV)과 자본수익률(ROIC) 기반의 매직포뮬러 또는 밸류·퀄리티·모멘텀 멀티팩터 전략군이다. 착수 전 아래 3가지 선행 게이트를 명시적으로 해결해야 한다.

1. **`AGENTS.md` OpenDART 자동 호출 금지 개정.** 현재 [AGENTS.md](../../AGENTS.md)는 OpenDART 자동 호출을 금지한다. Owner의 정책 개정 승인 후 공시 접수일(`rcept_dt`) 기준 Point-in-Time 재무 수집기를 별도 격리 모듈로 설계해야 룩어헤드 편향을 막을 수 있다.
2. **수정주가(`adjusted_bars.parquet`) 및 생존편향 경계.** 현재 `Stock V2`는 무수정 원주가(`FID_ORG_ADJ_PRC=1`) 스크리닝 전용이다. 개별주 백테스트와 자동매매를 위해서는 권리락·액면분할·감자가 반영된 수정주가와 상장폐지·관리종목 필터가 선행되어야 한다.
3. **100만 원 시드 및 3종목 가드 충돌.** 매직포뮬러는 통상 20~30종목에 분산한다. 100만 원에서 종목당 3~5만 원이면 고가 개별주를 0주 매수하는 극심한 단주 오차가 발생하며, 500만 원 미만 3종목 단주 가드(`LotQuantizationGuardBlocked`)에 걸린다. 따라서 팩 B는 전략 연구소 비교 및 VTS(1,000만 원) 또는 향후 시드 증액 구간을 대상으로 한다.

---

## 4. 아랫층 설계, 전략 독립형 자동실행 엔진

### 4.1 계좌별 활성 전략 바인딩, 실행기 독립 화이트리스트, 안전한 전략 교체

`vts_control`과 향후 `live_control`은 계좌당 1개의 활성 전략과 실행기 독립 종목 화이트리스트(`allowed_symbols_json`)를 함께 보관한다. 기존 `0001_init.sql`의 DB Role 격리 원칙을 유지하기 위해 `vts_*` 및 `live_*` 테이블에서 `strategy_registry`로 외부 FK를 걸지 않는다. 실행기는 `*_order_intents`에 담긴 종목 목록을 맹신하지 않고 `*_control.allowed_symbols_json`으로 모든 보유 종목과 목표 종목을 독립 재검증한다.

- **바인딩 및 화이트리스트 컬럼 (`vts_control`, `live_control` 공통).**
	- `active_strategy_id TEXT NOT NULL DEFAULT 'relative_momentum'` (`app` TOTP Step-up 전용, 실행기 `SELECT` 전용)
	- `allowed_symbols_json JSONB NOT NULL` (초기값 ETF11 11종목 배열, `app` TOTP Step-up 전용, 실행기 `SELECT` 전용)
	- `execution_mode TEXT NOT NULL DEFAULT 'MANUAL_OTP' CHECK (execution_mode IN ('MANUAL_OTP', 'SCHEDULED_AUTO'))` (`app` TOTP Step-up 전용, 실행기 `SELECT` 전용)
	- `last_auto_propose_date DATE`, `last_auto_propose_outcome TEXT`, `last_auto_propose_at TIMESTAMPTZ` (`app` `auto-propose` 기록, 실행기 `SELECT` 전용)
	- `last_auto_propose_notified_at TIMESTAMPTZ` (실행기 `UPDATE` 전용, 웹훅 중복 발송 방지)
- **전략 교체(Hot-Swap) 안전 규칙.**
	1. `active_strategy_id` 또는 `allowed_symbols_json` 변경은 웹 **TOTP Step-up**을 필수로 요구하며, `CLAIMED`, `SELLING`, `BUYING`, `UNKNOWN_LOCKED` 상태 의도가 0건일 때만 허용한다.
	2. 대상 전략 상태가 VTS는 `VTS_ELIGIBLE` 또는 `LIVE_ELIGIBLE`, Live는 `LIVE_ELIGIBLE`이어야 한다. Live 계좌는 `max_account_nav_krw * max_single_weight_ppm / 1_000_000 <= max_single_order_krw` 정합성을 함께 검사한다.
	3. **이종 유니버스 전환 핸드오프.** 전략 교체 시 `allowed_symbols_json`을 `새 전략 allowed_universe ∪ 현재 보유 중인 등록 플랫폼 종목`으로 갱신한다. 기존 보유 등록 종목은 전환 의도의 `targets_json`에 `weight_ppm = 0`으로 포함해 매도 우선 청산하고, 청산 완료 후 `allowed_symbols_json`을 새 전략 단독 유니버스로 축소한다. `allowed_symbols_json` 밖의 보유 종목이나 목표 종목은 실행기가 즉시 `UnknownHoldingSymbol` 또는 `InvalidSignal`로 fail-closed 차단한다.

### 4.2 전략 독립형 리밸런싱 계획기 (`plan_rebalance`)

[execution.rs](../../crates/lagrange-core/src/execution.rs#L1021-L1372)의 `plan_vts_rebalance`를 전략·종목 독립형 `plan_rebalance`로 일반화한다.

- `is_etf11()` 및 `KR_ETF_CORE_INSTRUMENTS.len()` 하드코딩을 제거하고, `*_control.allowed_symbols_json`에서 파싱한 독립 화이트리스트(`allowed_symbols: &BTreeSet<InstrumentId>`)를 입력받아 모든 보유 종목과 목표 종목이 화이트리스트에 속하는지 검증한다.
- 실행 정책 열거형 `SafetyLimitsPolicy`를 도입한다.
	- `SafetyLimitsPolicy::Vts`는 선택적 상한(`Option<i64>`)을 허용해 기존 VTS 동작과 호환한다.
	- `SafetyLimitsPolicy::LiveStrict`는 5개 상한(`max_account_nav_krw`, `max_single_order_krw`, `max_daily_turnover_bps`, `max_daily_orders`, `max_reference_gap_bps`) 중 하나라도 `None`이면 즉시 차단한다.
- 매도 우선 정렬, KRX 호가 스냅, 500만 원 미만 3종목 단주 가드, 기준가 괴리 3% 가드, `VTTC8908R`/`TTTC8908R` 지정가 매수가능 15bp 여유 및 5%·1주 말미 조정 규칙은 모의계좌와 실계좌가 동일하게 공유한다.

### 4.3 일일 수집 및 자동 리밸런싱 스케줄러

시세 수집(장 마감 후)과 자동 주문 의도 제안(장 시작 전)을 두 개의 독립된 멱등 단발성 `systemd` 타이머로 분리한다. `lagrange-collector`에는 웹훅 시크릿을 마운트하지 않는다.

| 타이머 | 실행 시각 (KST) | 실행 명령 | 책임 및 멱등성 규칙 |
| --- | --- | --- | --- |
| `lagrange-v2-collector.timer` | 평일 `16:45` | `lagrange-collector catch-up` | `SHADOW`, `VTS_ELIGIBLE`, `LIVE_ELIGIBLE` 중 `RUST_BUILTIN` 전략의 `allowed_universe` 합집합에 대해 거래일 달력·일봉·KSD(1 req/s, `tr_cont=F`·100행 fail-closed)를 수집하고 `strategy_publications`에 일괄 발행. `flock -n` 단일 실행 및 `UNIQUE (as_of, strategy_id, target_snapshot_sha256)` 멱등 보장 |
| `lagrange-v2-auto-propose.timer` | 평일 `08:40` | `lagrange-collector auto-propose --target vts` (Phase 4 이후 `--target live` 추가) | 아래 7개 사전 게이트를 모두 통과할 때만 `approval_mode = 'SCHEDULED_AUTO'`, `status = 'APPROVED'` 의도를 1건 삽입. 차단 시 웹훅을 직접 보내지 않고 `*_control.last_auto_propose_date`, `last_auto_propose_outcome`, `last_auto_propose_at`과 `audit_events`만 기록한다. 당일 재실행 시 기존 의도 또는 당일 성공 기록을 확인해 중복 삽입 없이 종료한다 |

**`auto-propose` 7개 fail-closed 사전 게이트.** 하나라도 실패하면 의도를 생성하지 않고 사유 코드를 `audit_events`와 `*_control.last_auto_propose_*`에 기록한다. 실행기(`kis-vts-executor`, `kis-live-executor`)가 다음 틱에서 `last_auto_propose_at > COALESCE(last_auto_propose_notified_at, '-infinity')`이고 결과가 차단 코드(`BLOCKED_*`)임을 감지하면 `AUTO_PROPOSE_BLOCKED` 웹훅을 1회 발송하고 `last_auto_propose_notified_at`을 갱신한다.

1. `kill_switch = false`이며 `.kill` 파일이 없다.
2. `execution_mode = 'SCHEDULED_AUTO'`이며 `active_strategy_id`가 해당 계좌 유형에 허용된 상태(`VTS_ELIGIBLE`/`LIVE_ELIGIBLE`)다.
3. `trading_calendar` 기준 오늘이 KRX 개장일이며, 오늘이 바인딩된 전략의 리밸런싱 발동일(월말 다음 첫 개장일, 주간 리밸런싱일, 비중 변경일, 또는 100% 현금 초기 진입일)에 해당한다.
4. `strategy_publications`의 현재 발행(`is_current = true`) `as_of`가 직전 KRX 개장일(T-1)과 일치한다.
5. `CLAIMED`, `SELLING`, `BUYING`, `UNKNOWN_LOCKED` 상태 의도가 0건이며, 오늘(`execution_date`) 동일 계좌에 비취소 의도가 0건이다.
6. 최신 `*_account_snapshots`가 신선(`read_state = 'current'`)하며 `plan_rebalance` 사전 점검이 차단 사유 없이 통과한다. `NoTrade`이면 주문 의도를 만들지 않고 `NO_TRADE_SKIPPED`로 종료한다.
7. 생성 직후 `kis-vts-executor`(또는 `kis-live-executor`)는 `09:00~15:20 KST` KRX 정규장 창에 도달할 때까지 대기(`OUTSIDE_MARKET_HOURS`)했다가 매도 우선으로 자동 집행한다.

### 4.4 격리 실계좌 실행기 (`kis-live-executor`) 및 안전 경계

실계좌 실행기는 기존 `kis-vts-executor`에 플래그를 추가하지 않고 별도 크레이트·바이너리·컨테이너·DB Role·시크릿으로 영구 격리한다.

1. **컴파일 타임 격리.** 워크스페이스 6번째 크레이트 `crates/kis-live-executor`에 실전 호스트 `https://openapi.koreainvestment.com:9443`과 5개 `TTTC*` 채널(`TTTC8434R`, `TTTC8908R`, `TTTC0081R`, `TTTC0012U`, `TTTC0011U`)만 닫힌 열거형으로 하드코딩한다. `crates/kis-vts-executor`는 `openapivts.koreainvestment.com:29443`과 `VTTC*` 전용으로 영구 보존한다.
2. **Cargo 의존성 CI 강제.** `cargo tree` 검사에서 `lagrange-api`와 `lagrange-collector`가 `kis-vts-executor`나 `kis-live-executor`를 의존하지 않고, `lagrange-api`가 `reqwest`를 의존하지 않으며, 두 실행기가 `lagrange-store`, `arrow`, `parquet` 및 서로를 의존하지 않음을 강제한다.
3. **컨테이너·UID·시크릿 격리.** [compose.yml](../../deploy/compose.yml)에 `profiles: ["live"]` 서비스 `kis-live-executor`를 추가한다. UID는 `10003:10003`(`lagrange-api` `10001`, `kis-vts-executor` `10002`)으로 분리한다. `/var/lib/lagrange/data`는 마운트하지 않으며 `kis_live_*`, `db_live_password`, `live_webhook_url` 시크릿만 마운트한다.
4. **DB Role 격리 (`0004_live_execution.sql`).** `live_control`, `live_account_snapshots`, `live_order_intents`, `live_order_legs` 4개 테이블과 전용 Role `live_executor`를 생성한다. `live_executor`는 4개 `live_*` 테이블 외 접근 불가이며 `kill_switch`, `active_strategy_id`, `execution_mode`, 5개 안전 상한을 변경할 수 없다.
5. **실계좌 기본 한도 (`NOT NULL` fail-closed).**

| 안전 장치 | 초기 기본값 | 동작 규칙 |
| --- | --- | --- |
| `kill_switch` 및 `.kill` 파일 | `TRUE` | 둘 중 하나라도 활성이면 즉시 차단. TOTP Step-up으로만 해제 |
| `max_account_nav_krw` | `1,500,000` | 초기 투입 100만 원 + 수익 여유. 초과 시 전체 리밸런싱 차단 |
| `max_single_order_krw` | `500,000` (3종목 전략 기본) 또는 `750,000` (2종목 전략 바인딩 시) | 단일 종목 주문 금액 초과 시 전체 리밸런싱 차단. 전략 바인딩 시 `max_account_nav_krw * max_single_weight_ppm / 1_000_000 <= max_single_order_krw` 확인 |
| `min_dispersed_nav_krw` / `max_concentrated_positions` | `5,000,000` / `3` | 500만 원 미만에서 활성 목표 종목 3개 초과 시 단주 가드 차단 |
| `max_daily_turnover_bps` | `20,500` | [execution.rs](../../crates/lagrange-core/src/execution.rs#L1354-L1359) 매도·매수 합산 회전율 기준, 전액 교체(200%) + 버퍼 |
| `max_daily_orders` | `10` | 당일 누적 주문 건수 초과 시 차단 |
| `max_reference_gap_bps` | `300` | 기준 종가 대비 현재가 괴리 3% 초과 시 차단 |
| 응답 유실 잠금 | `UNKNOWN_LOCKED` | 주문 응답 불명 시 자동 재전송 금지. 단일 활성 인덱스(`uq_live_single_active_intent`)로 계좌 잠금 |

### 4.5 Discord 및 Slack 비식별 웹훅 알림 계약

`lagrange-api`의 외부 인터넷 차단(`networks: [internal]`, `reqwest` 금지)과 `lagrange-collector`의 시크릿 최소화를 유지하기 위해, 모든 웹훅 발송은 실행기(`kis-live-executor` 필수, `kis-vts-executor` 선택) 내부의 비차단 후처리 훅으로 단일화한다. `lagrange-collector`는 웹훅 시크릿을 마운트하지 않으며, `auto-propose` 차단 결과를 `*_control.last_auto_propose_*`에 기록하면 실행기가 다음 틱에서 변화(`last_auto_propose_at > last_auto_propose_notified_at`)를 감지해 `AUTO_PROPOSE_BLOCKED` 웹훅을 발송한다.

- **시크릿 보호.** URL은 `/run/secrets/live_webhook_url`(VTS는 선택적 `/run/secrets/vts_webhook_url`)에서 `Secret<String>`으로 읽으며 로그, DB, 에러, HTTP 응답에 출력하지 않는다.
- **비차단 발송.** 타임아웃 5초 고정. 웹훅 전송 실패는 주문 체결 조회, DB 저장, 킬스위치 동작을 중단시키지 않는다.
- **이벤트 코드.** `INTENT_CLAIMED`, `COMPLETED`, `NO_TRADE`, `HALTED`, `UNKNOWN_LOCKED`, `KILL_SWITCH_ACTIVE`, `AUTO_PROPOSE_BLOCKED`, `WORKER_ERROR`.
- **비식별 페이로드.** 계좌 유형(`VTS` 또는 `LIVE`), 이벤트 코드, 전략 ID, 실행일, 매도·매수 레그 수, 체결·미체결 건수, 총 체결 금액(원), 정적 `error_code`만 포함한다. `CANO`, `ACNT_PRDT_CD`, 앱 키, 토큰, 브로커 주문번호, 브로커 원시 응답 본문은 절대 포함하지 않는다.

---

## 5. DB 마이그레이션 및 스키마 이행 계획

현재 [bootstrap-db-roles.sh](../../deploy/scripts/bootstrap-db-roles.sh#L113-L121)은 `0001_init.sql` 1개만 감지·적용한다. 플랫폼 확장에 맞춰 멱등 마이그레이션 추적 테이블(`schema_migrations`)과 순차 적용 러너를 도입하고 마이그레이션을 2단계로 분리한다.

1. **`0002_strategy_platform.sql` (Phase 1, 모의계좌·플랫폼 계층).**
	- `schema_migrations (version TEXT PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT now())` 생성.
	- `instrument_catalog`, `strategy_registry`(`engine_kind`, `max_single_weight_ppm` 포함) 테이블 생성 및 기존 ETF11 11종목·6개 전략 초기 시드 삽입.
	- `etf11_publications`를 `strategy_publications`로 이름 변경하고, 하드코딩된 6전략 `CHECK`를 제거한 뒤 `strategy_id REFERENCES strategy_registry(strategy_id)`, `signal_source`, `allowed_universe_sha256` 컬럼을 추가(기존 발행 데이터 무손실 보존, `live_journal_entries` FK 자동 유지).
	- `vts_control`에 `active_strategy_id`, `allowed_symbols_json`(초기값 ETF11 11종목), `execution_mode`, `last_auto_propose_date`, `last_auto_propose_outcome`, `last_auto_propose_at`, `last_auto_propose_notified_at` 추가.
	- `vts_order_intents`에서 하드코딩된 6전략 `CHECK` 제거 및 `signal_source`, `approval_mode`, `allowed_universe_sha256` 추가.
	- `app`과 `vts_executor`의 최소 권한 GRANT 갱신(`vts_executor`는 `vts_*` 4테이블 외 접근 불가 유지, `vts_control`에서는 `account_fingerprint`, `last_auto_propose_notified_at`, `updated_at`만 `UPDATE` 허용하고 `allowed_symbols_json`·`active_strategy_id`·`kill_switch`는 `SELECT` 전용 유지).
2. **`0003_global_daa_pack.sql` (Phase 2, 팩 A 글로벌 동적 자산배분 ETF 시드).**
	- `instrument_catalog`에 신규 글로벌 ETF 4종(`195980`, `261240`, `305080`, `304660`)을 추가하고 `114260.KRX`, `143850.KRX`, `195930.KRX` 표시명을 공식 KRX 종목명으로 정정하며, `strategy_registry`에 팩 A 5전략(`SHADOW` 4종, `RESEARCH` 1종)을 등록한다. 상세 설계는 [2026-12-25-phase2-global-daa-pack-design.md](2026-12-25-phase2-global-daa-pack-design.md)를 따른다.
3. **`0004_live_execution.sql` (Phase 3, Owner 실거래 승인 후).**
	- `live_control`(`allowed_symbols_json`, `active_strategy_id`, `execution_mode`, `last_auto_propose_*`, 5개 `NOT NULL` 상한 포함), `live_account_snapshots`, `live_order_intents`, `live_order_legs` 4개 테이블 및 `live_executor` Role 생성과 최소 권한 GRANT 적용.

---

## 6. 단계별 작업계획서 및 검증 게이트

각 PR은 단위 테스트, 실제 아티팩트 실행 검증, `cargo tree` 격리 검사를 모두 통과해야 다음 단계로 넘어간다. 호스트 Docker·릴리스 빌드는 항상 `COMPOSE_PARALLEL_LIMIT=1`, `CARGO_BUILD_JOBS=2`를 지킨다.

### Phase 0. 잔여 운영 확인 및 실거래 승인 게이트

- [x] 10년 ETF11 `curated/bars` 복구 및 6개 전략 정상 발행 (`69f491a`).
- [x] KRX 정규장 대기 가드 (`4e1914b`) 및 `VTTC8908R` 지정가 매수가능·말미 현금 맞춤 (`1ce6efb`, PR #7).
- [ ] **2026-12-28(월) VTS 1회 완주 최종 확인.** 12/24 미매수 `102110` 매수 의도(`1f06af2c-9464-4c2f-8418-9787504b1c67`, `APPROVED`) 예약 완료. 12/28 `09:00 KST` 이후 `COMPLETED` 및 잔고 대사 일치 확인 대기.
- [x] **한투 중개형 ISA API 실확인.** 중개형 ISA 연동 전용 실전 앱키 발급 및 `TTTC8434R`·`TTTC8908R` 정상 응답 확인, `/etc/lagrange-v2/secrets/kis_live_*` (`0600`) 배치 완료 (2026-12-25).
- [x] **Discord 또는 Slack 웹훅 URL 준비.** Discord 비식별 웹훅 테스트 성공 및 `/etc/lagrange-v2/secrets/live_webhook_url` (`0600`) 배치 완료 (2026-12-25).
- [ ] **Owner 실거래 코드 작성 승인 및 `AGENTS.md` 개정.** Phase 3 착수 전 선행 커밋으로 반영.

Phase 1과 Phase 2(모의계좌 플랫폼·신규 전략 팩)는 실거래 코드를 작성하지 않으므로 ISA 확인 전에도 즉시 착수할 수 있다.

### Phase 1. 모의계좌 기준 전략 플러그인 플랫폼 및 자동 스케줄러 구현 (완료, PR #8 `c7d7b34`)

Phase 1은 **전략 등록소(`RUST_BUILTIN` 및 `EXTERNAL_SIGNAL` CLI) + 계좌 활성 전략 바인딩 및 독립 종목 화이트리스트 + 자동 수집·`auto-propose` 스케줄러 + VTS 검증**에만 집중한다. 전진 검증(Walk-Forward) 리포트와 웹 비교 UI는 Phase 2로 넘겨 Phase 1 범위를 간결하게 유지한다.

| PR ID | 의존성 | 주요 수정 대상 | 구현 내용 | 완료 검증 게이트 |
| --- | --- | --- | --- | --- |
| `PR-1A` | 없음 | `crates/lagrange-core` | `InstrumentSpec`, `TaxClass`, `StrategyEngineKind`(`RustBuiltin`, `ExternalSignal`), `StrategyDefinition`, `StrategyStatus`, `RebalanceCadence`, `StrategyPlugin` 등록소 구축. `simulate_portfolio`(종목별 `TaxClass` 과세 지원)와 `plan_rebalance`(실행기 독립 `allowed_symbols` 화이트리스트·`SafetyLimitsPolicy`·단일 주문 상한 정합성 검증) 일반화. 기존 ETF11 6전략 등록 | `cargo test -p lagrange-core` 전체 통과, 기존 `alpha_parity` 100% 수치 동치 유지 |
| `PR-1B` | `PR-1A` | `crates/lagrange-store`, `deploy/scripts/` | `0002_strategy_platform.sql` 및 `schema_migrations` 순차 러너 구현. `instrument_catalog`, `strategy_registry`, `strategy_publications`, `vts_control`(`active_strategy_id`, `allowed_symbols_json`, `execution_mode`, `last_auto_propose_*`)·`vts_order_intents` 확장, Role 권한 갱신 | PG 18 통합 테스트로 기존 `0001` DB 업그레이드 멱등성 및 `vts_executor`의 타 테이블·`kill_switch`·`allowed_symbols_json`·`active_strategy_id` 수정 거부 검증 |
| `PR-1C` | `PR-1B` | `crates/lagrange-collector`, `crates/kis-vts-executor`, `deploy/systemd/` | `catch-up`이 등록소 활성 `RUST_BUILTIN` 전략 합집합 종목을 수집·발행하도록 일반화. `EXTERNAL_SIGNAL`용 `publish-signal --file` CLI와 `auto-propose --target vts`(7개 게이트, 웹훅 시크릿 미마운트) 및 `lagrange-v2-auto-propose.timer`(`08:40 KST`) 추가. `kis-vts-executor`가 `vts_control.allowed_symbols_json`으로 독립 화이트리스트 검증 및 선택적 웹훅(`AUTO_PROPOSE_BLOCKED` 틱 감지 포함) 발송하도록 갱신 | Mock KIS·Mock VTS 테스트로 휴장일 스킵·구 발행일 차단·킬스위치 차단·화이트리스트 외 종목 거부·`publish-signal` 검증·웹훅 비식별 및 `AUTO_PROPOSE_BLOCKED` 중복 방지 검증, `cargo tree` 격리 통과 |
| `PR-1D` | `PR-1C` | `crates/lagrange-api`, `apps/web` | `/api/v1/strategies` 목록·상세 조회 및 `/api/v1/vts/control`에 TOTP Step-up 기반 `active_strategy_id`·`allowed_symbols`·`execution_mode` 변경 추가. 웹 VTS 패널에 활성 전략 바인딩, 화이트리스트 표시, `MANUAL_OTP`·`SCHEDULED_AUTO` 토글과 최근 `auto-propose` 결과 표시 추가 | API 라우터 테스트, `npm run test` 및 `npm run build` 통과, 브라우저에서 VTS 활성 전략 바인딩 및 `auto-propose` 상태 표시 확인 |

### Phase 2. 첫 번째 새 전략 팩 추가, 최초 5~10년 백필 및 전진 검증 비교 (팩 A 완료, PR #8 `c7d7b34` 및 PR #9 `bc2e558`)

상세 종목 선정, 수학 명세, `backfill-etf` CLI, 전진 검증·비교 API 및 PR 단위 체크리스트는 [2026-12-25-phase2-global-daa-pack-design.md](2026-12-25-phase2-global-daa-pack-design.md)에 정의한다. 팩 A 5전략, 신규 글로벌 ETF 4종 8~11년 백필, 전략 비교 UI 및 연 회전율 표기 수정까지 완료되었다. 후속 다중 모델 검증, `SHADOW` 전진 추적, 모델 비중 점진 확대(전략 믹스) 및 `lagrange-alpha` 연구 도구 도입은 [2026-12-26-multi-model-validation-and-allocation-roadmap.md](2026-12-26-multi-model-validation-and-allocation-roadmap.md)에서 이어간다.

- **1차 구현, 팩 A 글로벌 동적 자산배분 ETF 전략군 + 연구 비교 도구.**
	1. **신규 등록 ETF 최초 5~10년 과거 일봉·KSD 일괄 백필 경로 추가.** 현재 `lagrange-collector catch-up`은 Curated Parquet 이력이 없는 신규 ETF에 대해 직전 1일치만 수집하는 한계가 있다. `lagrange-collector backfill-etf --symbol <XXXXXX> --from <YYYY-MM-DD>`(또는 신규 종목 최초 `catch-up` 시 지정 시작일부터 100일 창 분할 수집 + KSD 6종 전수 검증) 경로를 구현한다.
	2. KRX 상장 글로벌 ETF 후보 종목의 상장일·거래대금·KSD 이력을 확인해 `instrument_catalog`에 등록하고 5~10년 과거 데이터를 일괄 백필한다.
	3. `vaa_g4_top2_kr`, `baa_g4_top3_kr`, `baa_g4_top2_kr`, `vol_target_global_kr`(및 연구 비교용 `vaa_g4_single_kr`) 플러그인을 구현한다.
	4. 전진 검증(Walk-Forward) 리포트, `153130.KRX` 대비 초과수익 Sharpe, 100만 원 시드 민감도 비교 API(`/api/v1/strategies/compare`)와 웹 비교 UI를 구현해 기존 ETF11 6전략과 팩 A 전략군을 동일 기준으로 비교한다.
	5. 최상위 전략을 VTS `active_strategy_id`에 바인딩하고 `auto-propose` 스케줄러로 실전 모의 검증을 완료한다.
- **2차 구현, 팩 B 한국 개별주 매직포뮬러 및 멀티팩터.**
	1. Owner의 `AGENTS.md` OpenDART 허용 개정 승인 후, 접수일(`rcept_dt`) 기반 PIT OpenDART 수집기와 수정주가 파이프라인을 별도 설계·구현한다.
	2. 초기에는 `EXTERNAL_SIGNAL`(`lagrange-alpha` Python 생성 + `publish-signal` CLI 발행)로 빠르게 튜닝·비교한 뒤, 검증된 전략만 `RUST_BUILTIN`으로 승격한다(100만 원 실계좌 소액 가드와 분리 운용).

### Phase 3. 격리 실계좌 실행기(`kis-live-executor`) 및 1단계 OTP 반자동

Phase 0의 ISA 확인, Owner 실거래 승인, `AGENTS.md` 개정 완료 후 착수한다.

1. `0004_live_execution.sql` 및 `live_executor` DB Role 추가, 권한 격리 통합 테스트 통과.
2. `crates/kis-live-executor`(`openapi.koreainvestment.com:9443`, `TTTC*` 5채널, `SafetyLimitsPolicy::LiveStrict`, 필수 Discord/Slack 비식별 웹훅) 구현.
3. `lagrange-api` `/api/v1/live/*` 및 웹 `/execution` **Live (ISA)** 탭 추가.
4. [compose.yml](../../deploy/compose.yml) `profiles: ["live"]` 추가, CI `cargo tree` 검사 갱신, 14 GiB 호스트 순차 빌드.
5. `kill_switch = TRUE` 상태에서 읽기 전용 잔고·웹훅을 점검한 뒤 1주 스모크 테스트를 통과하고, 100만 원 시드(상한 150만 원, 1회 50만 원)로 VTS 검증 완료 전략(`relative_momentum` 또는 승격된 팩 A 전략)을 **1단계 `MANUAL_OTP`** 방식으로 최소 2회 무사고 완주한다.

### Phase 4. 2단계 실계좌 완전 무인 자동매매 (`SCHEDULED_AUTO`)

1. Phase 3 실계좌 리밸런싱 2회 이상 무사고, `UNKNOWN_LOCKED`·중복 주문·잔고 불일치 0건, 웹훅 100% 수신 확인.
2. 웹 `/execution` Live 탭에서 TOTP Step-up으로 `live_control.execution_mode = 'SCHEDULED_AUTO'` 활성화 및 `lagrange-v2-auto-propose.timer`에 `--target live` 연결.
3. 사람 개입 없이 리밸런싱 거래일 `08:40 KST` 자동 제안부터 `09:00 KST` 이후 매도 우선 체결·매수·잔고 대사·웹훅 완료 알림까지 1회 이상 무사고 완주한다.

### Phase 5. 향후 2순위 AI 자동매매 플러그인 (별도 후속 스펙)

1. AI 모듈을 별도 프로세스로 분리하고 KIS 키·DB 주문 테이블 쓰기 권한을 부여하지 않는다.
2. AI 모듈은 `strategy_registry`의 허용 종목 범위 안에서 `SignalV2Input`(`signal_source = 'AI_PROPOSAL'`)만 산출해 `RESEARCH`, `SHADOW`, `VTS_ELIGIBLE`, `LIVE_ELIGIBLE` 순으로 승격 사다리를 거친다.
