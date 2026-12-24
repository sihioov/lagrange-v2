# Lagrange v2 Phase 2 상세 설계 및 작업계획서 (팩 A 글로벌 동적 자산배분 ETF, 일괄 백필, 전진 검증 비교)

작성일 2026-12-25 (`average-dugong` `20fca44` 기준). 이 문서는 [2026-12-23-live-automated-trading-spec.md](2026-12-23-live-automated-trading-spec.md)의 Phase 2(1차, 선택 C의 팩 A)를 구현 가능한 코드, SQL, CLI, HTTP API, 웹 UI 계약으로 구체화한 상세 설계서이자 다단계 PR 작업계획서다.

Phase 2 구현은 실거래 주문 코드를 작성하지 않는다. KIS 읽기 전용 허용 목록(`POST /oauth2/tokenP` 및 9개 `GET`), `polars` 금지, 14 GiB 순차 빌드(`COMPOSE_PARALLEL_LIMIT=1`, `CARGO_BUILD_JOBS=2`), 2026-12-20 소비된 ETF11 held-out `evaluation` 잠금 보존 규칙을 그대로 유지한다.

## 1. 변경 요약, PR 순서 및 의존성 그래프

Phase 2는 신규 등록 ETF의 5~10년 과거 데이터 일괄 백필 경로를 만들고, 글로벌 동적 자산배분 ETF 전략 5종(`vaa_g4_top2_kr`, `baa_g4_top3_kr`, `baa_g4_top2_kr`, `vol_target_global_kr`, 연구 비교용 `vaa_g4_single_kr`)을 플랫폼 등록소에 추가하며, 단기채(`153130.KRX`) 대비 초과수익 Sharpe와 롤링 전진 검증(Walk-Forward) 및 100만 원 소액 시드 비교를 제공한다.

```mermaid
flowchart LR
	p2a["PR-2A (lagrange-core) 13612W, SMA12, 팩 A 5전략, 전진 검증 엔진"]
	p2b["PR-2B (lagrange-store, collector, CI) 0003 마이그레이션, backfill-etf CLI, KSD 연도 분할"]
	p2c["PR-2C (lagrange-api, apps/web) 일반화 시뮬레이션, 전략 비교 API, 홈 비교 탭"]
	p2d["PR-2D (운영 실행) 신규 4종 ETF 실백필, 비교 리포트, VTS 승격 검증"]

	p2a --> p2b
	p2a --> p2c
	p2b --> p2d
	p2c --> p2d
```

- **머지 순서.** `PR-2A`, `PR-2B`, `PR-2C`, `PR-2D` 순서로 머지한다. `PR-2B`와 `PR-2C`는 `PR-2A` 이후 서로 겹치지 않는 파일에 대해 독립 구현이 가능하다. `PR-2C`는 웹 UI 상호작용을 바꾸므로 머지 전 Owner 리뷰 게이트를 둔다.
- **PR별 수정 파일 경계.**
	- **PR-2A.** `crates/lagrange-core/src/lib.rs`, `crates/lagrange-core/src/factors.rs`, `crates/lagrange-core/src/registry.rs`, `crates/lagrange-core/src/global_daa.rs`, `crates/lagrange-core/src/walkforward.rs`, `crates/lagrange-core/src/ledger.rs`.
	- **PR-2B.** `crates/lagrange-store/migrations/0003_global_daa_pack.sql`, `crates/lagrange-store/src/db.rs`, `crates/lagrange-collector/src/main.rs`, `crates/lagrange-collector/src/catchup.rs`, `crates/lagrange-collector/src/backfill.rs`, `.github/workflows/ci.yml`.
	- **PR-2C.** `crates/lagrange-api/src/routes.rs`, `apps/web/src/api/schemas.ts`, `apps/web/src/api/client.ts`, `apps/web/src/api/client.test.ts`, `apps/web/src/i18n.ts`, `apps/web/src/pages/HomePage.tsx`, `apps/web/src/components/StrategyComparePanel.tsx`, `apps/web/src/components/LiveJournalPanel.tsx`.
	- **PR-2D.** 코드 변경 없음. 운영 백필 실행, 실데이터 비교 결과 기록, `SHADOW`에서 `VTS_ELIGIBLE` 승격 검증만 수행한다.

---

## 2. 아키텍처 대안 비교

| 설계 축 | 채택안 | 기각안과 이유 |
| --- | --- | --- |
| 미국 S&P500 프록시 선정 | 기존 보유 `143850.KRX`(2011-07-18 상장, 환헤지)로 8.2년 공통 구간 확보 | `360750.KRX`(2020-08-07 상장, 환노출)는 2018년 4분기 하락장과 2020년 코로나 급락과 반등 구간이 통째로 빠져 전진 검증 창이 2년 줄어든다 |
| 신규 ETF 최초 백필 실행 방식 | 명시적 `lagrange-collector backfill-etf --symbol --from` CLI 추가 및 미백필 종목 `catch-up` fail-closed 차단 | `16:45 KST` 무인 `catch-up`이 자동으로 10년치 백필을 돌리면 KIS 1 req/s 할당량을 예기치 않게 점유하거나 기존처럼 1일치만 수집해 전액 현금을 발행하는 결함이 남는다 |
| 다년치 KSD 기업행동 조회 | `backfill-etf`에서 KSD 7개 클래스를 1년(연도) 창으로 분할 조회 | 10년 구간을 한 번에 조회하면 월배당 ETF(`304660.KRX` 등)가 100행 상한(`KisReadError::KsdResultTruncated`)에 걸려 정상 현금 배당인데도 백필이 중단된다 |
| 웹 전략 비교 화면 배치 | 기존 `/` 화면에 3번째 탭 **전략 비교**(`StrategyComparePanel.tsx`) 추가 | 별도 `/compare` 라우트를 신설하면 4화면 아키텍처 기준을 깨고 전략 추천과 시뮬레이션 컨텍스트가 단절된다 |

---

## 3. 검증된 KRX 글로벌 ETF 유니버스

### 3.1 기존 ETF11 재사용 종목 (10년 Curated 보유, 추가 백필 0건)

| 종목 코드 | 공식 KRX 종목명 | 상장일 | 대략 1주 가격 | 과세 분류 (`kr_individual`) | 팩 A 역할 |
| --- | --- | --- | --- | --- | --- |
| `143850.KRX` | TIGER 미국S&P500선물(H) | 2011-07-18 | 약 72,000원 | 과세 (`15.4%`) | 미국 주식 (SPY 프록시) |
| `133690.KRX` | TIGER 미국나스닥100 | 2010-10-18 | 약 164,000원 | 과세 (`15.4%`) | 미국 성장주 (QQQ 프록시) |
| `195930.KRX` | TIGER 유로스탁스50(합성 H) | 2014-04-30 | 약 24,000원 | 과세 (`15.4%`) | 선진국 ex-US (EFA 프록시) |
| `069500.KRX` | KODEX 200 | 2002-10-14 | 약 35,000원 | **비과세 (`0%`)** | 국내 주식 |
| `132030.KRX` | KODEX 골드선물(H) | 2010-10-01 | 약 20,100원 | 과세 (`15.4%`) | 금 (원자재와 방어 프록시) |
| `114260.KRX` | KODEX 국고채3년 | 2009-07-29 | 약 61,500원 | 과세 (`15.4%`) | 한국 중단기 국채 (SHY 프록시) |
| `153130.KRX` | KODEX 단기채권 | 2012-02-22 | 약 113,400원 | 과세 (`15.4%`) | 현금성 자산과 초과수익 Sharpe 무위험 벤치마크 |

기존 `instrument_catalog`와 `builtin_instrument_catalog()`의 표시명 오기 3건을 `PR-2A`와 `PR-2B`에서 함께 정정한다. `114260.KRX`는 `KODEX 국고채3년`으로, `143850.KRX`는 `TIGER 미국S&P500선물(H)`로, `195930.KRX`는 `TIGER 유로스탁스50(합성 H)`로 갱신한다.

### 3.2 신규 등록 및 백필 대상 글로벌 ETF 4종

4종만 추가하면 공통 거래 구간이 **2018-09-12부터 2026-12-24까지 약 8.2년(약 2,020거래일)**이 된다. 4종 모두 1주 가격이 `7,100원`에서 `13,900원` 수준이라 100만 원 소액 시드에서도 정수주 단주 오차가 작다.

| 종목 코드 | 공식 KRX 종목명 | 상장일 | 대략 1주 가격 | 자산군과 과세 분류 | 팩 A 역할 | 백필 시작일 | KSD 분할 실패 시 대체 후보 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `195980.KRX` | PLUS 신흥국MSCI(합성 H) | 2014-05-13 | 약 12,900원 | `GLOBAL_EQUITY_ETF`, 과세 | 신흥국 주식 (EEM 프록시) | `2016-01-01` | 기존 보유 `192090.KRX` (TIGER 차이나CSI300) |
| `261240.KRX` | KODEX 미국달러선물 | 2016-12-27 | 약 13,900원 | `FX_ETF`, 과세 | 미국 달러 방어 자산 (UUP 프록시) | `2016-12-27` | `329750.KRX` (TIGER 미국달러단기채권액티브, 2019-07-24) |
| `305080.KRX` | TIGER 미국채10년선물 | 2018-08-30 | 약 11,600원 | `BOND_ETF`, 과세 | 미국 중장기채 (IEF와 AGG 프록시) | `2018-08-30` | 기존 보유 `148070.KRX` (KOSEF 국고채10년) |
| `304660.KRX` | KODEX 미국30년국채울트라선물(H) | 2018-09-12 | 약 7,100원 | `BOND_ETF`, 과세 | 미국 초장기채 (TLT 프록시) | `2018-09-12` | `305080.KRX` 단일 채권 슬리브 축소 |

4종 ETF는 모두 `return_basis = 'PRICE_RETURN_ONLY'`, `data_source = 'KIS_READ_DAILY_KSD'`로 등록한다. `0002_strategy_platform.sql`의 `instrument_catalog`와 `strategy_registry` `CHECK` 제약은 이미 `GLOBAL_EQUITY_ETF`, `BOND_ETF`, `FX_ETF`, `GLOBAL_DAA_ETF`를 허용하므로 `0003_global_daa_pack.sql`은 제약 변경 없이 행 시드와 표시명 정정만 수행한다. `PR-2D` 실제 백필에서 특정 종목에 과거 액면분할, 병합, 감자 같은 비현금 기업행동이 감지되어 KSD가 fail-closed 중단되면, 무수정 가격을 강제 적재하지 않고 위 대체 후보로 코어 정의와 마이그레이션을 함께 갱신해 DB와 코어 유니버스 해시 정합성(`409 UNIVERSE_MISMATCH` 가드)을 유지한 뒤 전략을 승격한다.

---

## 4. 팩 A 전략 5종 수학 명세 (`lagrange-core`)

### 4.1 신규 순수 팩터 2종 (`crates/lagrange-core/src/factors.rs`)

기존 `return_months(bars, as_of, months)`(달력 월말 이하 마지막 거래일 `adj_close` 기준)를 재사용해 두 팩터를 추가한다. 입력 시계열 날짜가 엄격한 오름차순이 아니거나 필수 과거 관측치가 하나라도 결측, 비유한, 또는 `0` 이하이면 `None`을 반환한다.

1. **`momentum_13612w(bars: &[DailyBar], as_of: TradingDate) -> Option<f64>`.**
	- `r1 = return_months(bars, as_of, 1)?`, `r3 = return_months(bars, as_of, 3)?`, `r6 = return_months(bars, as_of, 6)?`, `r12 = return_months(bars, as_of, 12)?`를 계산한다.
	- 결과는 `12.0 * r1 + 4.0 * r3 + 2.0 * r6 + 1.0 * r12`다.
2. **`sma_12_momentum(bars: &[DailyBar], as_of: TradingDate) -> Option<f64>`.**
	- Keller BAA 원 논문의 13점 월간 이동평균 비율을 구현한다.
	- `p_0`는 `as_of` 당일 `adj_close`다. `p_k`(`k = 1..=12`)는 `as_of.month_end_back(k)` 이하 마지막 거래일 `adj_close`다.
	- `avg = (p_0 + p_1 + ... + p_12) / 13.0`을 구한 뒤 `p_0 / avg - 1.0`을 반환한다.

### 4.2 공통 불변식 및 반올림 규칙

- 모든 전략은 `RebalanceCadence::MonthlyLastBday`, `WEIGHT_SCALE_PPM = 1_000_000`, `WEIGHT_STEP_PPM = 100`을 따른다.
- 동률 타이브레이커는 `instrument_id.canonical()` 오름차순으로 고정한다.
- 필수 팩터가 1종목이라도 `None`이면(초기 12개월 워밍업 구간 포함) 전액 현금(`cash_weight_ppm = 1_000_000`, `ReasonCode::AllCashNoEligible` 및 `ReasonCode::ExcludedMandatoryFactorNull`)을 발행한다.
- `target_snapshot_sha256`은 기존 `Etf11TargetSnapshot::recompute_hash()`와 동일한 정규 JSON 직렬화를 사용한다.

### 4.3 전략별 상세 규칙 및 150만 원 상한 정합성

| 전략 ID | 초기 상태 | `max_active_positions` | `max_single_weight_ppm` | 150만 원 NAV 기준 필요 단일 주문 상한 | 허용 유니버스 |
| --- | --- | --- | --- | --- | --- |
| `vaa_g4_top2_kr` | `SHADOW` | `2` | `495_000` | `750,000원` (2종목 허용 시) | 7종 (`114260`, `143850`, `153130`, `195930`, `195980`, `261240`, `305080`) |
| `baa_g4_top3_kr` | `SHADOW` | `3` | `333_300` | **`500,000원` (기존 기본값 그대로 통과)** | 11종 (`069500`, `114260`, `132030`, `133690`, `143850`, `153130`, `195930`, `195980`, `261240`, `304660`, `305080`) |
| `baa_g4_top2_kr` | `SHADOW` | `2` | `495_000` | `750,000원` (2종목 허용 시) | 11종 (`baa_g4_top3_kr`과 동일) |
| `vol_target_global_kr` | `SHADOW` | `3` | `450_000` | `675,000원` (`750,000원` 권장) | 3종 (`132030`, `143850`, `305080`) |
| `vaa_g4_single_kr` | `RESEARCH` | `1` | `1_000_000` | 연구 비교 전용 (100만 원 소액 실계좌 비대상) | 7종 (`vaa_g4_top2_kr`과 동일) |

1. **`vaa_g4_top2_kr` 및 `vaa_g4_single_kr`.**
	- 공격 G4는 `143850.KRX`, `195930.KRX`, `195980.KRX`, `305080.KRX`이고 방어 C3는 `114260.KRX`, `153130.KRX`, `261240.KRX`다.
	- G4 4종 전부의 `momentum_13612w > 0.0`이면 공격 모드이고, 하나라도 `<= 0.0`이면 방어 모드다.
	- `vaa_g4_top2_kr`은 활성 슬리브에서 `momentum_13612w` 상위 2종에 각 `495_000 ppm`을 배정하고 `10_000 ppm`(1%)을 현금 여유분으로 남겨 버퍼 지정가와 수수료 여유를 확보한다. `vaa_g4_single_kr`은 상위 1종에 `1_000_000 ppm`(현금 `0`)을 배정한다.
2. **`baa_g4_top3_kr` 및 `baa_g4_top2_kr`.**
	- 카나리아 4종은 `143850.KRX`, `195930.KRX`, `195980.KRX`, `305080.KRX`다.
	- 공격 5종은 `069500.KRX`, `133690.KRX`, `143850.KRX`, `195930.KRX`, `195980.KRX`다.
	- 방어 6종은 `114260.KRX`, `132030.KRX`, `153130.KRX`, `261240.KRX`, `304660.KRX`, `305080.KRX`다.
	- 카나리아 4종 전부의 `momentum_13612w > 0.0`이면 공격 모드에서 `sma_12_momentum` 상위 `K`종을 선정한다. `top3`은 3종 각 `333_300 ppm`과 현금 `100 ppm`을 배정하고, `top2`는 2종 각 `495_000 ppm`과 현금 `10_000 ppm`을 배정한다.
	- 카나리아 중 하나라도 `<= 0.0`이면 방어 모드에서 방어 6종의 `sma_12_momentum` 상위 `K`종을 고른다. 선정된 방어 종목 중 `sma_12_momentum <= sma_12_momentum(153130.KRX)`이거나 `<= 0.0`인 슬롯은 `153130.KRX`로 집중 매수하지 않고 **현금(`cash_weight_ppm`)으로 치환**한다. 이 규칙은 방어 국면에서도 단일 종목 최대 비중 상한(`333_300` 또는 `495_000 ppm`)을 넘지 않게 보장하고 불필요한 단기채 회전 비용을 제거한다.
3. **`vol_target_global_kr`.**
	- 핵심 3자산은 미국 주식(`143850.KRX`), 미국채 10년(`305080.KRX`), 금(`132030.KRX`)이다.
	- 3자산의 최근 60거래일 연환산 로그 변동성 `vol_60`을 계산해 역변동성 가중치 `w_raw_i = (1 / vol_60_i) / sum(1 / vol_60_j)`를 구한다.
	- 같은 60거래일 동안의 가중 포트폴리오 일간 로그수익률 `r_p(t) = sum_i(w_raw_i * ln(P_{i,t} / P_{i,t-1}))`의 표본표준편차(`ddof = 1`)에 `sqrt(252)`를 곱해 상관관계가 반영된 사전 변동성 `port_vol`을 계산한다.
	- 목표 연 변동성 `TARGET_VOL = 0.10`(10%) 대비 축소 계수 `scale = (TARGET_VOL / port_vol).min(1.0)`을 적용한다.
	- 각 자산 최종 비중은 `min(0.45, w_raw_i * scale)`을 `ROUND_HALF_EVEN`으로 `100 ppm` 단위 반올림한다. 합계가 `1_000_000 ppm`을 초과하면 역순으로 `100 ppm`씩 차감하고 잔여 비중은 전부 현금(`cash_weight_ppm`)에 배정한다.

---

## 5. 신규 ETF 5~10년 최초 백필 설계 (`lagrange-collector`)

### 5.1 CLI 계약과 멱등 재개 규칙

```bash
lagrange-collector backfill-etf --symbol 305080 --from 2018-08-30 [--to 2026-12-24]
```

1. **사전 검증.** `--symbol`은 6자리 KRX 코드로 파싱하며 `instrument_catalog`에 활성 등록된 종목이어야 한다. `--from <= --to`를 검증하며 `--to` 생략 시 `confirmed_etf11_as_of(Utc::now())` 이하 최신 개장일을 사용한다.
2. **연도 단위 멱등 재개.** `--from`의 연도부터 `--to`의 연도까지 연도별로 순회한다. 이미 해당 연도의 Curated Parquet 파티션이 해당 연도 범위의 최신 거래일을 포함하면 그 연도는 KIS GET `0`건으로 건너뛴다. 중단 후 재실행하면 미완료 연도부터 이어받는다.
3. **KIS 1 req/s 준수 및 KSD 연도 분할.**
	- 일봉(`FHKST03010100`)은 각 연도 범위를 기존 100일 창(`fetch_daily_bars`)으로 분할 조회한다(연당 4 GET).
	- KSD 기업행동 7개 논리 클래스는 각 연도 `YYYY-01-01..=YYYY-12-31` 단위로 `fetch_etf11_ksd_actions`를 호출한다(연당 7 GET). 월배당 ETF도 연 최대 12행이므로 페이지당 100행 상한(`KisReadError::KsdResultTruncated`)을 넘지 않는다. 비현금 기업행동(분할, 병합, 무상, 유상, 감자, 주식배당)이 1건이라도 감지되면 즉시 `HALTED_KSD`로 fail-closed 종료해 Curated를 오염시키지 않는다.
	- 현재가 기준 조회(`FHKST01010100`)는 종목당 1 GET을 사용한다.
4. **Raw와 Curated 원자 커밋.** 연도별 KSD 검증 통과 후에만 불변 Raw 배치(`raw/provider=kis/market=kr/...`)와 새 `version=<v+1>` Curated Parquet을 원자적 rename으로 커밋한다. 기존 Curated와 겹치는 거래일의 OHLCV가 다르면 `CatchupError::OverlapChanged`로 즉시 중단한다.
5. **소요 시간 추정 (1 req/s 기준, inferred).** 1년당 약 11 GET(일봉 4건, KSD 7건)이므로 4종 신규 ETF 합계(`195980` 11년 약 122 GET, `261240` 10년 약 111 GET, `305080` 9년 약 100 GET, `304660` 9년 약 100 GET)는 총 약 433 GET이며 약 7~8분 안에 완료된다.
6. **`catch-up`의 미백필 종목 전략별 안전 차단.** `catch-up`은 `VTS_ELIGIBLE` 또는 `LIVE_ELIGIBLE`인 `RUST_BUILTIN` 전략의 유니버스에 Curated 이력이 0행인 종목이 포함되면 `CatchupError::MissingData("initial_backfill_required")`로 즉시 fail-closed 실패한다. 아직 최초 백필이 끝나지 않은 `SHADOW` 전략은 기존 ETF11과 Stock V2 일일 수집을 중단시키지 않도록 해당 `SHADOW` 전략만 건너뛰고 `skipped_unbackfilled`로 보고하며, 백필 완료 다음 실행부터 자동 편입한다.

---

## 6. 전진 검증(Walk-Forward), 초과수익 Sharpe 및 웹 비교 UI 설계

### 6.1 평가 지표 및 전진 검증 엔진 (`crates/lagrange-core/src/walkforward.rs`)

기존 `SimulationMetrics`와 `alpha_parity` 100% 수치 동치를 유지하기 위해, `walkforward.rs`에 비교 전용 평가 함수를 추가한다.

- **단기채(`153130.KRX`) 대비 초과수익 Sharpe.** 평가 구간의 각 거래일 `t >= 1`에서 전략 일간수익률 `r_p(t)`와 `153130.KRX` 일간수익률 `r_rf(t) = close_t / close_{t-1} - 1`의 차이 `e_t = r_p(t) - r_rf(t)`를 구한다. `e_t`의 표본평균을 표본표준편차(`ddof = 1`)로 나눈 뒤 `sqrt(252)`를 곱한다. 표본 2개 미만 또는 표준편차 `0`이면 `None`을 반환한다.
- **Calmar 비율.** `max_drawdown < 0.0`일 때 `cagr / max_drawdown.abs()`를 반환하고, 아니면 `None`을 반환한다.
- **롤링 전진 검증 (3년 워밍업, 1년 테스트, 1년 스텝).**
	- 비교 대상 전략들의 공통 거래일 교집합을 구한다. 기본값은 선택 전략이 공통으로 보유한 최장 구간이며, 2026-12-20 소비된 ETF11 held-out `evaluation` 잠금은 절대 호출하거나 재실행하지 않는다.
	- 각 폴드 `k`는 1년 단위 비겹침 테스트 창 `[test_start, test_end]`에 대해 폴드 시작 이전 이력을 팩터 워밍업 입력으로만 참조하고(미래 데이터 누출 0), `test_start` 시점에 초기 자본으로 새롭게 `simulate_portfolio`를 실행한다.
	- 폴드별 `cagr`, `excess_sharpe`, `max_drawdown`, `turnover`, `total_tax_paid`, `mean_lot_quantization_l1_drag`와 전체 폴드 집계(`positive_excess_sharpe_folds`, `total_folds`, `median_fold_cagr`, `worst_fold_mdd`)를 반환한다.
- **100만 원 소액 시드 민감도.** 요청 자본(기본 `10,000,000원`) 시뮬레이션과 별개로 동일 구간에서 `1,000,000원` 시드 시뮬레이션을 함께 실행해 `seed_1m_mean_lot_drag`, `seed_1m_max_lot_drag`, `seed_1m_lot_drag_warning`(6% 초과 여부), `cap_500k_compatible`(150만 원 NAV 곱하기 `max_single_weight_ppm`이 50만 원 이하인지 여부), `cap_750k_compatible`(75만 원 이하인지 여부)를 산출한다.

### 6.2 HTTP API 계약 (`crates/lagrange-api/src/routes.rs`)

1. **`POST /api/v1/etf11/simulations` 일반화.** 기존 라우트 경로와 요청 형식을 유지하되 `Etf11StrategyId` 하드코딩을 제거한다. `strategy_registry`의 `RUST_BUILTIN` 전략이면 해당 전략의 `allowed_universe` Parquet과 `instrument_catalog` `TaxClass`를 읽어 `simulate_portfolio`를 실행한다.
2. **`POST /api/v1/strategies/compare` 신규 추가 (세션 및 CSRF 보호).**
	- `profile_id`는 기존 `AccountProfile` 문자열(`"isa_15bp_buf200"`, `"kr_individual_buf200"` 등)을 받는다. `strategy_ids` 생략 시 Curated 데이터가 준비된 모든 `RUST_BUILTIN` 전략을 비교하며, 요청당 최대 12개 전략으로 제한해 14 GiB 호스트 CPU와 메모리 스파이크를 막는다.
	- 요청 JSON 계약은 아래와 같다.

```json
{
	"strategy_ids": ["relative_momentum", "vaa_g4_top2_kr", "baa_g4_top3_kr"],
	"profile_id": "isa_15bp_buf200",
	"initial_capital_krw": 10000000,
	"start_date": "2018-09-12",
	"end_date": "2026-12-24",
	"include_walk_forward": true
}
```

	- 응답 JSON 계약은 아래와 같다.

```json
{
	"common_start_date": "2018-09-12",
	"common_end_date": "2026-12-24",
	"benchmark_instrument": "153130.KRX",
	"profile_id": "isa_15bp_buf200",
	"initial_capital_krw": 10000000,
	"skipped_strategies": [
		{ "strategy_id": "baa_g4_top2_kr", "reason": "MISSING_CURATED_BARS" }
	],
	"rows": [
		{
			"strategy_id": "baa_g4_top3_kr",
			"strategy_family": "GLOBAL_DAA_ETF",
			"status": "SHADOW",
			"max_active_positions": 3,
			"max_single_weight_ppm": 333300,
			"full_period": {
				"cagr": 0.0,
				"sharpe": 0.0,
				"excess_sharpe": 0.0,
				"max_drawdown": 0.0,
				"calmar": 0.0,
				"turnover": 0.0,
				"total_costs": 0.0,
				"total_tax_paid": 0.0,
				"mean_lot_quantization_l1_drag": 0.0,
				"max_lot_quantization_l1_drag": 0.0,
				"halted_sell_rebalance_count": 0,
				"unfilled_buy_order_count": 0
			},
			"seed_1m": {
				"mean_lot_quantization_l1_drag": 0.0,
				"max_lot_quantization_l1_drag": 0.0,
				"lot_drag_warning": false,
				"cap_500k_compatible": true,
				"cap_750k_compatible": true
			},
			"walk_forward": {
				"total_folds": 5,
				"positive_excess_sharpe_folds": 4,
				"median_fold_cagr": 0.0,
				"worst_fold_mdd": 0.0,
				"folds": []
			}
		}
	]
}
```

### 6.3 웹 UI 통합 (`apps/web`)

- 기존 4화면(`/`, `/execution`, `/stocks`, `/ops`) 구조를 유지한다.
- [HomePage.tsx](../../apps/web/src/pages/HomePage.tsx)와 [LiveJournalPanel.tsx](../../apps/web/src/components/LiveJournalPanel.tsx)의 하드코딩된 6전략 `STRATEGIES` 선택기를 `fetchStrategies()` 기반으로 전환해 등록된 모든 전략(팩 A 포함)을 추천, 시뮬레이션, 수동 주문표에서 선택할 수 있게 한다.
- `/` 화면에 3번째 탭 **전략 비교**(`apps/web/src/components/StrategyComparePanel.tsx`)를 추가한다.
	- 전략군(`ETF11_BASELINE`, `GLOBAL_DAA_ETF`)별 다중 선택 체크박스, 프로필 선택(`isa_15bp_buf200`, `kr_individual_buf200`), 기준 자본 입력을 둔다.
	- 정렬 가능한 비교표에 세후 CAGR, 초과 Sharpe, MDD, Calmar, 연 회전율, 비용과 세금, 100만 원 단주 오차 6% 경고 배지, 50만 원과 75만 원 단일 주문 상한 적합 배지를 표시한다.
	- 행을 클릭하면 해당 전략의 연도별 전진 검증 폴드 표를 인라인으로 펼친다.

---

## 7. PR별 체크리스트 및 검증 기준

저장소에 프로젝트 전용 `verify` 드라이버 스킬이 없으므로 각 PR의 실동작 검증은 워크트리 안에서 실제 바이너리, PostgreSQL 컨테이너, 로컬 HTTP 서버를 직접 실행해 통과 조건을 확인한다.

### PR-2A. `lagrange-core` 팩 A 전략 5종, 팩터 및 전진 검증 엔진

- [ ] **선행 의존성.** 없음 (`average-dugong` `20fca44` 기준 분기).
- [ ] **수정 파일.** `crates/lagrange-core/src/lib.rs`, `crates/lagrange-core/src/factors.rs`, `crates/lagrange-core/src/registry.rs`, `crates/lagrange-core/src/global_daa.rs`, `crates/lagrange-core/src/walkforward.rs`, `crates/lagrange-core/src/ledger.rs`.
- [ ] **구현 단위.** `momentum_13612w`와 `sma_12_momentum` 추가, `global_daa.rs` 5종 전략 구현 및 `StrategyRegistry::builtin()` 등록, `builtin_instrument_catalog()`에 신규 4종 ETF 추가 및 `114260.KRX`, `143850.KRX`, `195930.KRX` 표시명 정정, `walkforward.rs` 초과수익 Sharpe(`153130.KRX`), Calmar, 롤링 전진 검증, 100만 원 시드 체크 구현.
- [ ] **관찰 결과.** 11개 내장 전략(`ETF11` 6종, `GLOBAL_DAA` 5종)이 동일한 `StrategyRegistry`와 `simulate_portfolio` 위에서 결정적으로 목표 비중과 전진 검증 리포트를 산출한다.
- [ ] **단위 테스트.** `ALLOW_LOCAL_CARGO=1 CARGO_BUILD_JOBS=2 cargo test -p lagrange-core --lib` 및 `--test alpha_parity` 전체 통과(13612W와 SMA12 수식, VAA 공격과 방어 전환, BAA 방어 현금 치환, Vol-Target 상관관계, 10% 스케일과 45% 캡, 결측 시 100% 현금, 초과 Sharpe 정확도, 전진 검증 미래 누출 차단).
- [ ] **실동작 검증.** 합성 9년 15종목 패널에서 11개 전략 전체 비교와 롤링 전진 검증을 실행해 모든 전략의 회계 보존 오차가 `10^-6` 이하이고 미래 데이터 주입 시 앞선 폴드 출력이 불변임을 확인한다.
- [ ] **성능 검증.** 트렁크 기준선(`20fca44`에서 실측한 `cargo test -p lagrange-core --test alpha_parity` 2건 `1.25s`)을 기준으로, `walkforward` 타이밍 테스트 프로브에서 11개 전략 × 8.2년 비교와 전진 검증 전체 소요 시간이 5초 이내임을 확인한다(실패 기준 10초 초과).

### PR-2B. `0003_global_daa_pack.sql` 마이그레이션 및 `lagrange-collector backfill-etf`

- [ ] **선행 의존성.** `PR-2A`.
- [ ] **수정 파일.** `crates/lagrange-store/migrations/0003_global_daa_pack.sql`, `crates/lagrange-store/src/db.rs`, `crates/lagrange-collector/src/main.rs`, `crates/lagrange-collector/src/catchup.rs`, `crates/lagrange-collector/src/backfill.rs`, `.github/workflows/ci.yml`.
- [ ] **구현 단위.** `0003_global_daa_pack.sql`(신규 4종 ETF 시드, `114260.KRX`, `143850.KRX`, `195930.KRX` 표시명 정정, 팩 A 5전략 등록 `SHADOW` 4종과 `RESEARCH` 1종), `apply_all_migrations` 0003 추가, `lagrange-collector backfill-etf --symbol --from [--to]`(연도별 KSD 7종 분할, 100일 일봉 분할, 연도별 멱등 재개, KSD fail-closed), `catch-up`의 미백필 종목 fail-closed 차단, CI PG 권한 계약 0003 추가.
- [ ] **관찰 결과.** `backfill-etf`가 10년치 월배당 ETF도 KSD 100행 상한 없이 수집하고, 비현금 기업행동 감지 시 Curated를 쓰지 않고 중단하며, 재실행 시 이미 완료된 연도는 KIS GET `0`건으로 건너뛴다.
- [ ] **단위 테스트.** `ALLOW_LOCAL_CARGO=1 CARGO_BUILD_JOBS=2 cargo test -p lagrange-store --lib` 및 `cargo test -p lagrange-collector --bin lagrange-collector` 통과(연도별 KSD 분할 호출 수, 월배당 12행 통과, 비현금 기업행동 중단, 2회 실행 0-GET 멱등성, 미백필 종목 `catch-up` 차단).
- [ ] **실동작 검증.** 일회용 PostgreSQL 18.4 컨테이너에서 `0001`, `0002`, `0003` 순서로 단일 트랜잭션 업그레이드를 실행해 15종목, 11전략, `vts_executor` 권한 거부, CI `cargo tree` 격리 4항목 통과를 확인한다.
- [ ] **성능 검증.** 트렁크 기준선(현재 `catch-up`은 1일치만 조회해 다년 백필 불가) 대비 Mock KIS 전송기 프로브에서 10년 1종목 최초 백필이 `125 GET` 이하(1 req/s 기준 약 2분)로 끝나고 2회차 재실행이 정확히 `0 GET`임을 확인한다(실패 기준 최초 `150 GET` 초과 또는 재실행 `1 GET` 이상).

### PR-2C. `lagrange-api` 전략 비교 API 및 웹 비교 탭 (Owner 리뷰 게이트)

- [ ] **선행 의존성.** `PR-2A` (런타임 통합은 `PR-2B` 완료 기준).
- [ ] **수정 파일.** `crates/lagrange-api/src/routes.rs`, `apps/web/src/api/schemas.ts`, `apps/web/src/api/client.ts`, `apps/web/src/api/client.test.ts`, `apps/web/src/i18n.ts`, `apps/web/src/pages/HomePage.tsx`, `apps/web/src/components/StrategyComparePanel.tsx`, `apps/web/src/components/LiveJournalPanel.tsx`.
- [ ] **구현 단위.** `POST /api/v1/etf11/simulations` 전 전략 일반화, `POST /api/v1/strategies/compare` 구현(최대 12전략 제한), `StrategyComparePanel.tsx` 비교 탭 추가, `HomePage.tsx`와 `LiveJournalPanel.tsx`의 전략 목록을 `/api/v1/strategies` 동적 조회로 전환.
- [ ] **관찰 결과.** 브라우저 `/` 화면의 **전략 비교** 탭에서 ETF11 6종과 팩 A 5종을 동일 프로필, 동일 구간, 100만 원 시드, 전진 검증 기준으로 나란히 비교할 수 있고, **오늘 추천**과 **성과 시뮬레이션**에서도 신규 전략을 선택할 수 있다.
- [ ] **단위 테스트.** `ALLOW_LOCAL_CARGO=1 CARGO_BUILD_JOBS=2 cargo test -p lagrange-api --bin lagrange-api`, `apps/web` `npm run typecheck && npm test && npm run build`, CI `cargo tree` 격리 검사 통과.
- [ ] **실동작 검증.** 로컬 테스트 서버에 로그인한 뒤 `/` 화면의 **전략 비교** 탭 조회, 정렬과 전진 검증 폴드 펼치기, 신규 전략 시뮬레이션 실행까지 UI 시나리오를 통과하고 Owner 화면 리뷰 승인을 받는다.
- [ ] **성능 검증.** 변경 전 트렁크에서 단일 시뮬레이션 API 응답 지연과 `npm run build` JS 번들 크기를 먼저 측정한 뒤, `POST /api/v1/strategies/compare`(11전략 × 8년) 응답 지연 2초 이내와 번들 증가량 확인을 통과한다(실패 기준 응답 지연 5초 초과 또는 gzip JS 번들 `100 KiB` 초과 증가).

### PR-2D. 실데이터 백필, 비교 리포트 산출 및 VTS 승격 검증 (운영 실행)

- [ ] **선행 의존성.** `PR-2B`, `PR-2C`, 및 Phase 1과 Phase 2 이미지 배포(`COMPOSE_PARALLEL_LIMIT=1`, `CARGO_BUILD_JOBS=2`).
- [ ] **작업 내용.**
	1. `lagrange-collector backfill-etf`로 `195980`, `261240`, `305080`, `304660` 4종을 실 KIS API에서 순차 백필한다(약 433 GET, 약 7~8분 추정).
	2. 비현금 KSD 기업행동 중단 종목이 있으면 3.2절 대체 후보로 교체한 뒤 재백필한다.
	3. `lagrange-collector catch-up`으로 ETF11과 팩 A 전체 `strategy_publications`를 발행하고 5영업일 무결측 발행을 관찰한다.
	4. 실데이터 기반 `POST /api/v1/strategies/compare`로 `isa_15bp_buf200`, `kr_individual_buf200`, 100만 원 시드, 전진 검증 비교표를 기록한다.
	5. 승격 게이트(현실 원장 보존 오차 `10^-6` 이하, 100만 원 단주 오차 `6%` 이하, 전진 검증 초과 Sharpe 일관성)를 통과한 1위 팩 A 전략을 `VTS_ELIGIBLE`로 승격해 VTS `active_strategy_id`에 바인딩하고 `auto-propose` 및 모의 체결을 1회 이상 검증한다.

---

## 8. 미검증 항목 (구현과 실행 단계에서 확정)

1. 신규 4종 ETF(`195980`, `261240`, `305080`, `304660`)의 실제 KIS KSD 6개 엔드포인트 과거 전체 이력 중 비현금 기업행동(분할, 병합, 감자) 유무는 실 KIS 백필(`PR-2D`) 실행 시 확정된다.
2. 각 팩 A 전략의 실제 8.2년 세후 CAGR, `153130.KRX` 대비 초과수익 Sharpe, MDD, 100만 원 시드 단주 오차는 실데이터 백필 이후 비교 실행(`PR-2D`)에서 실측된다.
3. 환헤지형 `143850.KRX`(8.2년) 대신 환노출형 `360750.KRX`(2020-08-07 상장, 6.3년) 변형을 추가로 비교할지는 `PR-2D` 1차 실측 결과를 본 뒤 Owner가 결정한다.
