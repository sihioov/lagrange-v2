# 다중 모델 검증 및 비중 점진 확대 로드맵

작성일 2026-12-26 (`origin/main` `bc2e558` 기준). 이 문서는 `lagrange-v2` 전략 플러그인 플랫폼과 `lagrange-alpha` 연구소를 연결해 다양한 알고리즘 모델을 같은 현실 기준으로 검증하고, 효과가 입증된 모델의 자금 비중을 점진적으로 늘려가는 중장기 설계와 실행 로드맵을 정의한다.

기존 플랫폼 스펙과 실계좌 격리 규칙은 [2026-12-23-live-automated-trading-spec.md](2026-12-23-live-automated-trading-spec.md) 및 [AGENTS.md](../../AGENTS.md)를 그대로 유지한다. 실계좌 주문 코드(`kis-live-executor`)와 자동 OpenDART 호출은 Owner의 명시적 승인과 [AGENTS.md](../../AGENTS.md) 개정 커밋 이후에만 작성한다.

---

## 1. 핵심 목표와 현재 기준선

### 1.1 운영 철학

단일 전략 하나에 계좌 전체를 100% 맡기지 않는다. 아래 4단계를 반복해 검증된 모델에 자금을 점진적으로 집중하고, 성과가 무너진 모델은 비중을 줄이거나 퇴출한다.

1. 성격이 다른 여러 후보 모델을 `lagrange-alpha`에서 빠르게 설계하고 과적합 검사와 한국장 현실 원장으로 선별한다.
2. 통과한 모델을 `lagrange-v2`에 `SHADOW` 상태(비중 0%)로 등록해 등록 이후 실제 시장에서 발생하는 전진 신호와 수익을 조작 없이 누적 기록한다.
3. 실전 전진 기록이 검증된 모델을 기존 주력 모델과 가중 합산해 소액(10%에서 20%)부터 모의계좌와 실계좌에 편입한다.
4. 누적 실전 성과와 모델 간 분산 효과가 확인되면 단일 모델 상한을 지키며 비중을 단계적으로 확대하고, 기준 미달 모델은 축소하거나 제거한다.

### 1.2 2026-12-26 운영 기준선 (`bc2e558`)

| 항목 | 현재 상태 | 근거 |
| --- | --- | --- |
| 플랫폼 Phase 1 및 팩 A Phase 2 | 구현, 테스트, PR #8 머지 및 운영 배포 완료 | `c7d7b34`, [2026-12-25-phase2-global-daa-pack-design.md](2026-12-25-phase2-global-daa-pack-design.md) |
| 신규 글로벌 ETF 4종 백필 | `195980`, `261240`, `305080`, `304660` 8년에서 11년치 백필 완료, KSD 중단 0건 | PR-2D 운영 실행 |
| 전략 비교표 연 회전율 수정 | `annualized_turnover` 적용, PR #9 머지 완료 (운영 `lagrange-api` 컨테이너는 다음 배포 시 반영) | `bc2e558`, [walkforward.rs](../../crates/lagrange-core/src/walkforward.rs) |
| 한투 중개형 ISA 실전 API 및 웹훅 | 실전 전용 앱키 `TTTC8434R`·`TTTC8908R` 응답 정상 확인, Discord 비식별 웹훅 확인, 시크릿 `0600` 격리 배치 완료 | `/etc/lagrange-v2/secrets/` |
| 모의계좌(VTS) 예약 검증 | `relative_momentum` 2026-12-24 발행분 `APPROVED` 의도 예약 완료. 2026-12-28(월) `09:00 KST` 이후 `102110` 매수 및 `COMPLETED` 최종 확인 대기 | `intent_id` `1f06af2c-9464-4c2f-8418-9787504b1c67` |
| Python 연구소 (`lagrange-alpha`) | Python 3.12, `numpy`, `polars`, `scipy`, `pytest` 설치 상태. `deflated_sharpe.py`, `power_walkforward.py`, `xkrx_sessions.txt` 보유 | `/data/research/lagrange-alpha/pyproject.toml` |

### 1.3 PR-2D 실데이터 8.2년 검증 교훈 (2018-09부터 2026-12, 시드 100만 원, `PRICE_RETURN_ONLY`)

실제 한국장 데이터로 11개 전략을 비교한 결과, 향후 모델 설계와 비중 배분에 직접 반영해야 할 3가지 사실이 확인되었다.

| 전략군 | ISA 연복리 | 일반계좌 연복리 | 최대 낙폭 | 핵심 교훈 |
| --- | --- | --- | --- | --- |
| `vol_target_global_kr` (미국주식, 미국채10년, 금) | 6.4% | 5.4% | -12.6% | 11개 중 위험 대비 효율 1위, 100만 원 단주 오차 5.97% 합격. 단일 최대 비중 45%이므로 계좌 상한 150만 원에서는 1회 주문 상한 75만 원 필요 |
| `relative_momentum` (현 VTS 바인딩) | 11.0% | 9.9% | -40.0% | 수익률은 높으나 변동성과 낙폭이 커서 방어형 모델과 결합 시 분산 효과가 큼 |
| VAA 및 BAA 4개 전략 | 2.0%에서 2.8% | 0.8%에서 1.3% | 미채택 | 잦은 교체 매매로 100만 원 시드에서 수수료와 세금만 10만 원에서 27만 원 유출, 무배당 기준 채권 수익 과소 반영. 관성 버퍼 없는 고회전 전략은 소액 계좌에서 치명적 |

---

## 2. 현재 구조의 빈칸과 다중 모델 합성 설계

현재 `lagrange-v2`는 `vts_control.active_strategy_id` 1개에 계좌 자금 100%를 바인딩한다. 다양한 모델을 병행 검증하고 유효 모델 비중을 점진적으로 늘리려면 두 기능이 필요하다.

1. **실전 전진 성적표 (`Shadow Forward Tracker`).** 과거 백테스트와 별도로, 모델이 `SHADOW` 상태로 등록된 날 이후 `strategy_publications`에 발행한 실제 신호를 일봉 종가와 KRX 현실 비용·세금 원장으로 매일 평가한다. 사후 과적합이 원천 차단된 성적표를 비중 증액 근거로 삼는다.
2. **모델 비중 합성기 (`Multi-Model Blender` 및 네이티브 전략 믹스).** 여러 모델에 자금 비중을 배정했을 때 모델별로 별도 주문을 내지 않고, 목표 종목 비중을 사전에 가중 합산해 단일 주문 의도로 통합한다.

```mermaid
flowchart TD
	lab["1단계, lagrange-alpha 연구소 (skfolio, arch, statsmodels, purgedcv)"]
	gate["과적합·누출 게이트 (DSR, PBO, Walk-Forward, KRX 현실 원장)"]
	shadow["2단계, lagrange-v2 SHADOW 추적 (비중 0%, strategy_publications 누적)"]
	fwd["실전 전진 성적표 (등록 이후 수익, 낙폭, 기존 주력 모델과 상관관계)"]
	mix["3~4단계, 모델 비중 합성기 (가중 합산, 종목 상쇄, 관성 버퍼, 단주 정리)"]
	exec["격리 실행 엔진 (kis-vts-executor 및 승인 후 kis-live-executor)"]

	lab --> gate
	gate --> shadow
	shadow --> fwd
	fwd --> mix
	mix --> exec
```

### 2.1 소액 계좌(100만 원에서 150만 원)에서의 합산 및 상쇄 원칙

시드가 작을 때 여러 모델을 독립 계좌처럼 쪼개서 매매하면 한 모델이 사는 종목을 다른 모델이 파는 헛거래가 생기고, 1주 가격 때문에 목표 비중 오차가 커진다. 모든 다중 모델 조합은 실행 전에 아래 4단계를 순서대로 거친다.

1. **종목별 가중 합산 (Netting).** 모델 `m`의 배정 비중을 `alpha_m` (`sum(alpha_m) <= 1.0`), 모델 `m`이 산출한 종목 `s`의 목표 비중을 `W_m(s)`라고 할 때 통합 목표 비중을 `W_blend(s) = sum_m(alpha_m * W_m(s))`로 계산한다. 남은 비중은 현금(`cash_ppm`)으로 둔다.
2. **소액 계좌 최소 비중 정리.** 시드가 `min_dispersed_nav_krw`(500만 원) 미만일 때는 활성 종목 수가 `max_concentrated_positions`(기본 3개) 이하가 되도록 최소 임계치 미만 자투리 종목을 제거하고 현금 또는 상위 종목에 재배분한다. 통합 후 정수주 단주 오차(`lot_quantization_l1_drag`)가 6%를 넘으면 조합을 경고 또는 차단한다.
3. **리밸런싱 관성 버퍼 (`no_trade_buffer_bps`).** `pysystemtrade`의 포지션 버퍼 원칙을 도입해 현재 보유 비중과 통합 목표 비중의 차이가 설정된 밴드 미만인 종목은 매매를 건너뛴다. PR-2D에서 확인된 VAA·BAA형 고회전 수수료 누수를 직접 줄인다.
4. **단일 통합 신호 발행.** 합산 결과를 `1,000,000 ppm` 합계의 단일 목표 비중 스냅샷으로 정규화한다. 초기에는 `EXTERNAL_SIGNAL`(`publish-signal --file`)로 즉시 운용하고, 워크플로가 안정되면 `lagrange-v2` 네이티브 믹스 기능으로 승격한다.

---

## 3. 4단계 모델 승급 사다리 및 비중 조정 규칙

모델 승격과 비중 확대는 감이 아니라 아래 정량 게이트를 기준으로 단계적으로 수행한다.

| 단계 | 시스템 상태 | 계좌 비중 | 진입 조건 | 증액 또는 강등 조건 |
| --- | --- | --- | --- | --- |
| 0단계, 연구 | `RESEARCH` | 0% | 가설 및 기각 기준 사전 기록, 한국장 현실 원장 구현 | `Walk-Forward` 통과, 전체 시행 대비 `DSR >= 0.95`, `PBO` 기준 통과, 단주 오차 6% 이하 시 1단계 승격 |
| 1단계, 그림자 추적 | `SHADOW` | 0% | `strategy_registry` 등록, 매일 또는 매월 자동 신호 발행 | 최소 3회 리밸런싱 또는 60거래일 무오류 전진 추적 완료, 실전 낙폭이 역사적 전진 낙폭 범위 이내이고 기존 주력 모델과 상관관계가 낮을 때 2단계 승격 |
| 2단계, 소액 합류 | `VTS_ELIGIBLE` 또는 `LIVE_ELIGIBLE` (믹스 편입) | 10%에서 20% | 1단계 전진 검증 통과 및 화이트리스트 합집합 승인(TOTP Step-up) | VTS 최소 2회 무사고 체결 확인 후 실계좌 소량 편입. 실전 성과와 대사 일치 시 3단계 이동 |
| 3단계, 점진 확대 | `LIVE_ELIGIBLE` (핵심 편입) | 20%에서 상한 50~60% | 실전 추적 기간 누적 및 위험 조정 수익 유지 | 검토 주기당 비중 증분은 최대 `+10%p`에서 `+15%p`로 제한해 급격한 몰빵 방지 |
| 강등 및 퇴출 | `SHADOW` 또는 `RETIRED` | 0% | 아래 이상 조건 중 하나 이상 발생 시 즉시 축소 또는 제외 | 실전 전진 낙폭이 과거 전진 최대 낙폭의 1.5배 초과, 신호 파이프라인 오류 반복, 또는 장기간 벤치마크 및 기존 핵심 모델 대비 순수익 열위 지속 |

---

## 4. 외부 연구 도구 선별 결과 (`awesome-quant` 전수 감사)

`wilsonfreitas/awesome-quant` 전체 19개 섹션을 검토해 우리 2계층 구조와 [AGENTS.md](../../AGENTS.md) 제약에 맞는 도구만 선별했다.

### 4.1 1차 도입 대상 (`lagrange-alpha` Python 연구소 최소 세트)

욕심내어 수십 개 패키지를 설치하지 않고, 현재 병목을 직접 해결하는 5개만 먼저 설치한다.

| 도구 | 저장소 | 도입 위치 | 도입 목적 | 성숙도 및 비고 |
| --- | --- | --- | --- | --- |
| `skfolio` | `https://github.com/skfolio/skfolio` | `lagrange-alpha` | HRP, NCO, Risk Parity, 최소 CVaR, Ledoit-Wolf 공분산 축소 및 sklearn 호환 교차검증. 개별 ETF 배분 모델 제작과 다중 모델 비중 최적화 모두에 사용 | 성숙, 최우선 추천. `Riskfolio-Lib`·`PyPortfolioOpt`와 역할이 겹치므로 `skfolio` 하나로 통일 |
| `ARCH` | `https://github.com/bashtage/arch` | `lagrange-alpha` | GARCH·EWMA 변동성 예측으로 `vol_target_global_kr`의 단순 60일 실현변동성 개선 | 성숙 표준 |
| `statsmodels` | `https://github.com/statsmodels/statsmodels` | `lagrange-alpha` | Markov 국면 전환 모델, 공적분 검정, 시계열 통계 진단 | 성숙 표준 |
| `purgedcv` | `https://github.com/eslazarev/purged-cross-validation` | `lagrange-alpha` | Purged·Group-Purged·CPCV 교차검증 및 DSR, PSR, PBO, MinTRL 과적합 검증 | 신생 경량 패키지. 설치 시 버전 고정 및 기존 `deflated_sharpe.py`와 교차 검증 |
| `exchange_calendars` | `https://github.com/gerrymanoim/exchange_calendars` | `lagrange-alpha` | `XKRX` 거래일 캘린더 제공. 기존 정적 `xkrx_sessions.txt`의 연도 갱신 자동화 | 성숙 표준 |

팩 B(한국 개별주 매직포뮬러 및 멀티팩터) 진입 시 아래 2개를 `lagrange-alpha`에 추가한다.

- `alphalens-reloaded` (`https://github.com/stefan-jansen/alphalens-reloaded`): 백테스트 전에 팩터의 IC, 분위수 수익률, 팩터 회전율을 선별한다.
- `fincore` (`https://github.com/cloudQuant/fincore`, 구 `empyrical`·`pyfolio` 유지보수 후속) 또는 `quantstats` (`https://github.com/ranaroussi/quantstats`): 오프라인 HTML 성과 리포트를 생성한다.

### 4.2 `lagrange-core` Rust에 외부 의존성 없이 직접 이식할 패턴 2가지

1. **`pysystemtrade`의 포지션 관성 버퍼 및 예측치 결합 규칙** (`https://github.com/pst-group/pysystemtrade`). 프레임워크를 가져오지 않고, 목표 비중 편차가 밴드 이내면 거래를 생략하는 규칙과 서로 다른 전략의 가중 결합 규칙만 순수 Rust로 구현한다.
2. **DSR 및 PBO 통계량** (`https://github.com/Stochastly/stochastly-calculators` 수식 및 `lagrange-alpha/src/lagrange_alpha/deflated_sharpe.py` 기준). [walkforward.rs](../../crates/lagrange-core/src/walkforward.rs)와 웹 **전략 비교** 탭에 시행 횟수 보정 과적합 지표를 직접 표시한다.

### 4.3 후속 단계 참고 대상 (현재 미설치)

- **가설 사전 등록 및 감사**: `falsification-ledger` (`https://github.com/holdout-labs/falsification-ledger`), `backtest-audit-kit` (`https://github.com/rytjy/backtest-audit-kit`), `rulelint` (`https://github.com/momoddo/rulelint`), `Perception-XAlpha Lite` (`https://github.com/xuxingjiankr-cpu/perception-xalpha-lite`). 신생 리포이므로 필요 시 코드 검토 후 채택한다.
- **Rust·Python 지표 동치 참고**: `Wickra` (`https://github.com/wickra-lib/wickra`, Rust 코어 + Python 바인딩 O(1) 지표) 및 `TA-Lib Python` (`https://github.com/TA-Lib/ta-lib-python`). 기술적 지표 전략이 늘어날 때 비교 검증한다.
- **팩 B 공시일(PIT) 파이프라인 참고**: `canli-pit-lake` (`https://github.com/arhancanli/canli-pit-lake`), `pit-release-gate` (`https://github.com/MaxWellApexLab/pit-release-gate`), `pit-adjuster` (`https://github.com/holdout-labs/pit-adjuster`). OpenDART `rcept_dt` 공시일 정합 설계 레퍼런스로 활용한다.
- **오프라인 거시 지표 연구 전용**: `fedfred` (`https://nikhilxsunder.github.io/fedfred/`). 미국 금리·달러 등 글로벌 국면 필터 오프라인 연구에만 사용하며 자동 운영 수집기에는 연결하지 않는다.
- **Phase 5 AI 신호 계층 참고**: `Qlib` (`https://github.com/microsoft/qlib`), `Evidence Deflator` (`https://github.com/Beltran12138/evidence-deflator`), `TRA (bitra)` (`https://github.com/BijectiveLabs/bitra`), `autonomous-audit` (`https://github.com/Autonomous-Asset-Management-Agents/autonomous_/tree/main/packages/autonomous-audit`).

### 4.4 명시적 제외 대상과 이유

| 제외 분류 | 대표 도구 | 제외 이유 |
| --- | --- | --- |
| 타 백테스트·실행 모놀리스 | `backtrader`, `zipline`, `QuantConnect/Lean`, `nautilus_trader`, `vnpy`, `Lumibot`, `Barter`, `freqtrade`, `PRISM-INSIGHT` | 이미 감사된 Rust KRX 정수주·호가·15.4% 세금 원장과 격리 KIS 실행기가 존재한다. [AGENTS.md](../../AGENTS.md)는 `nt/`(Nautilus)를 금지하며, `PRISM-INSIGHT`는 LLM 에이전트와 KIS 주문이 결합되어 격리 원칙에 반한다. `vectorbt`만 필요 시 `lagrange-alpha` 내 1차 파라미터 스윕 보조로 제한 허용하되 최종 채택 판정은 `lagrange-core` 원장으로 고정한다 |
| Rust `polars` 의존 도구 | `QuantWave` | [AGENTS.md](../../AGENTS.md)가 `lagrange-v2` Rust 워크스페이스의 `polars` 의존성을 금지한다 |
| 한국 비공식 시세 스크래퍼 | `FinanceDataReader`, `Korea Stock Data`, `Korean Market Data` | [AGENTS.md](../../AGENTS.md)상 자동 운영 코드는 KIS 허용 목록 외 외부 호출을 금지한다 |
| 도메인 외 도구 | `QuantLib`, `vollib`, `FinancePy`, HFT·호가창, 코인, 예측시장, 미국 전용 브로커, R·Julia·Java·C#·Excel, 상용 SaaS, 아카이브 | KRX 현물 ETF 및 주식 일간·월간 자동매매와 무관하다 |

---

## 5. 단계별 실행 로드맵 (다른 세션 인계용)

다중 모델 연구 및 믹스 트랙(**Track R**)은 기존 실계좌 실행 트랙(**Track L**, [2026-12-23-live-automated-trading-spec.md](2026-12-23-live-automated-trading-spec.md) Phase 3~4)과 충돌 없이 병행할 수 있다.

| 트랙 및 단계 | 대상 저장소 | 선행 승인 필요 여부 | 핵심 산출물 | 완료 검증 게이트 |
| --- | --- | --- | --- | --- |
| **Track R-1.** 연구 킷 구축 및 첫 후보 모델군 검증 | `/data/research/lagrange-alpha` | 불필요 (즉시 착수 가능) | 1차 도구 5개 설치, `lagrange-v2` `publish-signal` JSON 익스포터, 오프라인 `Multi-Model Blender`(가중 합산 + 관성 버퍼 + 단주 정리), 1차 신규 후보 모델 4종 비교 리포트 | `uv run pytest -v` 통과, 익스포터 출력 JSON이 `lagrange-collector publish-signal` 검증 규칙 100% 통과, 기존 11개 전략 대비 Walk-Forward 및 DSR 비교표 생성 |
| **Track R-2.** `lagrange-core` 관성 버퍼 및 DSR·PBO 내재화 | `lagrange-v2` (`lagrange-core`, `lagrange-api`, `apps/web`) | 불필요 (실거래 코드 미포함) | `no_trade_buffer_bps` 옵션, `walkforward.rs` DSR 및 PBO 지표 계산, 웹 **전략 비교** 탭 컬럼 추가 | `lagrange-core` 단위 테스트 및 `alpha_parity` 100% 동치 유지, `lagrange-api` 및 `apps/web` 테스트·빌드 통과, VAA·BAA 회전율 개선 정량 비교 |
| **Track R-3.** 네이티브 Shadow 전진 성적표 및 멀티 모델 믹스 | `lagrange-v2` (`0005_multi_model_mix.sql`, 전체 크레이트, `apps/web`) | 불필요 (VTS 기준 선행 구현) | `strategy_publications` 기반 등록 이후 실전 전진 성적표 API·UI, 계좌별 가중 모델 믹스 테이블(`account_strategy_allocations`, TOTP Step-up으로 비중 조절), `auto-propose` 믹스 합산·화이트리스트 합집합 검증 | PG 18 마이그레이션·Role 격리 테스트, `vts_executor`가 `strategy_registry` 및 믹스 테이블 미접근 유지, VTS 2-모델 블렌드(예: `relative_momentum` + `vol_target_global_kr`) 모의 체결 검증 |
| **Track L (Phase 3~4).** 격리 실계좌 ISA 실행기 | `lagrange-v2` (`0004_live_execution.sql`, `kis-live-executor`) | **필수** (2026-12-28 VTS 완주 + Owner 승인 + `AGENTS.md` 개정) | `kis-live-executor`, `/api/v1/live/*`, 웹 Live ISA 탭, 1단계 `MANUAL_OTP` 2회 완주 후 2단계 `SCHEDULED_AUTO` | [2026-12-23-live-automated-trading-spec.md](2026-12-23-live-automated-trading-spec.md) Phase 3~4 게이트 준수 |
| **Track R-4.** 팩 B 한국 개별주 매직포뮬러 및 멀티팩터 | `lagrange-alpha` 및 `lagrange-v2` | **필수** (Owner `AGENTS.md` OpenDART 허용 개정) | `alphalens-reloaded` 1차 팩터 검증, `rcept_dt` PIT OpenDART 수집기, `EXTERNAL_SIGNAL` 초기 실험 후 검증 모델 승격 | PIT 누출 테스트 통과, 100만 원 소액 ETF 계좌 단주 가드와 분리 운용 확인 |
| **Track R-5 (Phase 5).** AI·LLM 신호 계층 | 별도 프로세스 + `EXTERNAL_SIGNAL` | 별도 스펙 승인 | `signal_source = 'AI_PROPOSAL'` 전용 입력, `Evidence Deflator` 및 SHA-256 감사 체인, 4단계 승급 사다리 동일 적용 | AI 프로세스에 KIS 키 및 DB 주문 쓰기 권한 0 보장 |

### 5.1 Track R-1에서 우선 실험할 첫 후보 모델 4종

성격이 겹치는 모멘텀 전략만 늘리지 않고, 서로 다른 수익 원천을 가진 4종을 먼저 비교한다.

1. **`vol_target_global_kr` 고도화(GARCH·EWMA 변동성 + 관성 버퍼).** 현재 위험 대비 효율 1위 전략의 60일 단순 변동성을 `ARCH` EWMA·GARCH 변동성으로 교체하고 관성 버퍼를 적용해 방어 반응 속도와 회전율을 함께 개선한다.
2. **글로벌 ETF HRP 및 Risk Parity (`skfolio`).** 현재 백필 완료된 15개 ETF 풀(한국주식, 미국주식, 신흥국, 미국채 10년·30년, 한국채, 금, 달러, 단기채)에서 상관관계 군집 기반 HRP와 최소 CVaR 배분을 비교한다.
3. **국면 필터 결합형 자산배분 (`statsmodels` 또는 변동성 레짐).** 저변동성 구간에서는 추세·모멘텀 비중을 높이고 고변동성 국면에서는 채권·금·단기채로 축소하는 혼합 모델.
4. **2-모델 블렌드 기준선 (`relative_momentum` + `vol_target_global_kr`).** 기존 최고 수익 모델과 최고 효율 방어 모델을 `50:50`, `40:60`, `30:70`으로 합산해 단일 모델 대비 낙폭 축소와 샤프 개선 폭을 확인한다.

---

## 6. `EXTERNAL_SIGNAL` (`publish-signal`) 실전 계약 레퍼런스

Track R-1에서 `lagrange-alpha`가 생성한 단일 모델 신호나 오프라인 블렌드 신호를 `lagrange-v2`에 투입할 때는 아래 계약을 정확히 따른다. 검증 로직 원본은 [registry.rs](../../crates/lagrange-core/src/registry.rs#L1165-L1310)의 `validate_external_signal_json`과 [external_signal.rs](../../crates/lagrange-collector/src/external_signal.rs)에 있다.

### 6.1 실행 명령

```bash
lagrange-collector publish-signal --file /path/to/signal.json
```

### 6.2 필수 JSON 구조 및 Fail-Closed 규칙

```json
{
	"strategy_id": "meta_blend_global_v1",
	"strategy_version": "1.0.0",
	"as_of": "2026-12-26",
	"signal_source": "EXTERNAL_SIGNAL",
	"cash_ppm": 100000,
	"targets": [
		{
			"instrument_id": "360750.KRX",
			"weight_ppm": 450000,
			"close_krw": 19500,
			"rank": 1
		},
		{
			"instrument_id": "305080.KRX",
			"weight_ppm": 450000,
			"close_krw": 11200,
			"rank": 2
		}
	]
}
```

- **파일 크기 및 시크릿 차단.** 파일 크기 상한은 `2 MiB`이며, 어느 깊이에서든 자격증명 금지 키(`app_key`, `app_secret`, `access_token`, `cano`, `acnt_prdt_cd` 등)가 포함되면 거부한다.
- **등록소 선행 조건.** `strategy_registry`에 해당 `strategy_id`와 동일한 `strategy_version`이 등록되어 있어야 하며, `engine_kind = 'EXTERNAL_SIGNAL'`이고 `status`가 수집 가능 상태(`SHADOW`, `VTS_ELIGIBLE`, `LIVE_ELIGIBLE`)여야 한다.
- **비중 및 종목 검증.** 모든 `targets[].instrument_id`는 등록소 `allowed_universe`의 부분집합이고 중복이 없어야 한다. 각 `weight_ppm`은 `max_single_weight_ppm` 이하, 양수 비중 종목 수는 `max_active_positions` 이하, `sum(weight_ppm) + cash_ppm == 1_000_000`이어야 한다.
- **가격 호가 검증.** `close_krw`는 `1` 이상 `1_000_000_000` 이하 정수이며, `2,000`원 이상은 5원 단위 KRX 호가 규칙을 만족해야 한다.
- **데이터 무결성 주의.** 신규 외부 전략이 아직 백필되지 않은 종목을 포함하면 `lagrange-collector backfill-etf --symbol <XXXXXX> --from <YYYY-MM-DD>`로 5년에서 10년 과거 일봉과 KSD 6종을 먼저 검증·적재해야 한다.

---

## 7. 다음 세션 착수 가이드

다른 세션에서 이 문서를 받아 바로 작업을 시작할 때 따를 순서다.

1. **기준 브랜치 확인.** `origin/main` 최신 커밋에서 작업 브랜치를 분기한다.
2. **필수 선행 읽기.** [AGENTS.md](../../AGENTS.md), [2026-12-23-live-automated-trading-spec.md](2026-12-23-live-automated-trading-spec.md), 그리고 이 문서를 먼저 읽는다.
3. **착수 트랙 선택.**
	- **즉시 착수 가능 (승인 불필요)**: Track R-1 (`/data/research/lagrange-alpha` 연구 킷 설치 + `publish-signal` 익스포터 + 오프라인 블렌더 + 1차 후보 모델 4종 비교), 또는 Track R-2 (`lagrange-core` 관성 버퍼 + DSR·PBO 비교 지표), 또는 Track R-3 (VTS 기준 Shadow 전진 성적표 및 네이티브 모델 믹스 설계·구현).
	- **게이트 완료 후 착수**: 2026-12-28(월) VTS `102110` 매수 및 `COMPLETED` 확인과 Owner 실거래 승인·`AGENTS.md` 개정 후 Track L (Phase 3 `kis-live-executor`).
4. **호스트 안전 규칙 유지.** 14 GiB 호스트에서 `COMPOSE_PARALLEL_LIMIT=1`, `CARGO_BUILD_JOBS=2`를 지키고, 로컬 Cargo 실행 시 `--workspace`·`--all-targets` 대신 단일 크레이트·타깃으로 실행한다. `lagrange-v2` Rust 워크스페이스에는 `polars`를 추가하지 않는다(`lagrange-alpha` Python 워크스페이스에서는 계속 사용).
