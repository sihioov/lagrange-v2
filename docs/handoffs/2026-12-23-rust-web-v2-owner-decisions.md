# Lagrange Rust + Web v2 Owner 확정 설계 결정서

작성일 2026-12-23. 이 문서는 [2026-12-23-rust-web-v2-design-brief.md](2026-12-23-rust-web-v2-design-brief.md)의 7대 산출물과 미결 질문을 기준으로 Owner와 인터뷰를 거쳐 최종 확정한 설계 결정을 기록합니다. 다음 설계 세션은 이 문서의 결정을 다시 묻지 말고 상세 아키텍처 설계안 작성에 바로 반영합니다.

## 기준 문서와 코드 대조 근거

- 목표서와 제약 조건 원문은 `docs/handoffs/2026-12-23-rust-web-v2-design-brief.md`입니다.
- 워크스페이스 Polars 병목은 `Cargo.toml` 40행부터 68행과 `crates/factor-engine/Cargo.toml` 15행에서 확인했습니다. `crates/market-data/Cargo.toml`은 이미 `arrow`와 `parquet` 크레이트만 직접 사용하며 `polars`에 의존하지 않습니다.
- 현행 배포와 백업 비대화는 `scripts/ops/lib/release-image-manifest.sh`의 13개 고정 이미지 목록, `deploy/compose/compose.yml`의 24개 서비스 선언, `docs/diagrams/r2_daily_and_backup.puml`의 `daily-producer`와 `daily-admitter` 이중 V3 사본 및 6종 파일 백업 구조에서 확인했습니다.
- KIS EOD 일괄 사후 백필 가능성은 `docs/decisions/0006-etf11-ten-year-historical-coverage.md`와 `docs/runbooks/owner-beta-daily-input.md` 53행부터 84행의 과거 23거래일 사후 복구 기록에서 확인했습니다.
- VTS 다종목 리밸런싱과 안전 가드는 `/data/workspace/lagrange-vts` `origin/main` `c035ce3`의 PR #17 커밋 `953e625`에서 확인했습니다.
- 현실 계좌 프로필과 2026-12-20 1회용 `evaluation` 잠금 소비 결과(`promoted_candidates=none`)는 `/data/research/lagrange-alpha/src/lagrange_alpha/profiles.py`와 `docs/ROADMAP.md` 상단 표에서 확인했습니다.

## 확정 의사결정 요약표

| 번호 | 결정 항목 | 확정 선택 | 핵심 이유와 폐기 대상 |
| --- | --- | --- | --- |
| D1 | 전환 구조 | C안(신규 단일 Rust + Web v2 워크스페이스 추출) | 138.6만 줄, 152개 마이그레이션, 13개 이미지 고정 매니페스트, `grep -Fq` 정적 검사 족쇄 즉시 탈피 |
| D2 | 저장소 위치 | 신규 독립 저장소 `/data/workspace/lagrange-v2` (`sihioov/lagrange-v2`) | 기존 CI와 브랜치 충돌 제거, 전환 후 구 3개 저장소 아카이브 |
| D3 | 제품 도메인 | ETF11 코어 + 경량 개별 종목 EOD 모니터링(`Stock V2`, WS 제외) | `R3` 실시간 WebSocket, `R5` 내부 Paper, `nt/`, `/candidates`, `/screener` 영구 폐기 |
| D4 | 주문 실행 범위 | 격리된 Rust `kis-vts-executor` + 무자격증명 수동 `live_journal` 모두 통합 | Python `lagrange-vts` 서버와 SQLite 및 교차 연결 코드 8,426줄 폐기 |
| D5 | 사용자와 인증 | 단일 Owner 로컬 인증(Argon2id + RFC 6238 TOTP MFA 및 Step-up) | Auth0 OIDC, 초대장, `member` 역할, 7개 DB Role, 다중 테넌트 PG RLS 폐기 |
| D6 | `lagrange-alpha` 거취 | 전략·원장·세금·주문표는 Rust 단일 출처로 이관, `lagrange-alpha`는 오프라인 연구 스크래치패드 한정 | Python 복제 전략, 원장, `live_journal` 제거해 이중 유지 비용 해소 |
| D7 | 파일 데이터 저장소 | `/var/lib/lagrange/data` Raw 및 Curated Parquet 포맷 무복사 재사용 | 10년치 재수집 제거, `producer`/`admitter` 이중 V3 사본과 `owner-equity-v2-artifacts` 폐기 |
| D8 | PostgreSQL 스키마 | 신규 `lagrange_v2` DB에 `0001_init.sql` 단일 초기 스키마와 3개 Role(`migrator`, `app`, `vts_executor`) | 152개 구 마이그레이션과 RLS 청산, 등록 종목·전략 설정·핵심 발행 요약만 1회 이관 |
| D9 | 단일 Rust 원장 계약 | ETF11 5개 기준 전략(+ `equal_weight`) 및 Stock V2 EOD 신호, `AccountProfile`로 현실 프로필과 R4 기준선 동시 계산 | 백테스트, VTS 수량 산정, 수동 `live_journal`이 한 크레이트의 동일 함수 공유 |
| D10 | VTS 격리와 통신 | 크레이트·바이너리·컨테이너·시크릿 완전 분리, CI 역의존 차단, PG 전용 주문 의도·대사 테이블 연결 | PR #17 다종목 sell-first, `VTTC8908R` 가드, 500만 원 및 3종목 상한, `.kill` 스위치, 지정가 버퍼 계승 |
| D11 | 프론트엔드 스택 | 기존 `apps/web` React 19 UI와 `lightweight-charts` 재사용, Vite 정적 SPA 빌드 후 `nginx` 서빙 | Node 24 상주 컨테이너, Next.js SSR, RSC 복잡도 제거 |
| D12 | 웹 화면 범위 | 6개 화면(`/`, `/recommendations`, `/simulations`, `/execution`, `/stocks`, `/ops`) | 구형 5개 화면(`/candidates`, `/screener`, `/paper`, `/live`, 다중 사용자 `/admin`) 폐기 |
| D13 | 상시 컨테이너 구성 | 상시 3개(`nginx`, `postgres`, `lagrange-api`), 선택적 opt-in `kis-vts-executor` | `lagrange-api`는 `/var/lib/lagrange/data` 읽기 전용, KIS 키 미마운트 |
| D14 | 수집기 실행 모델 | `lagrange-collector`는 상주 데몬이 아닌 단발성 멱등 Catch-up 잡 | 실행 시 마지막 저장 거래일 다음 날부터 최신 확정 거래일까지 빈 구간 일괄 백필 및 발행 후 즉시 종료 |
| D15 | 야간 백업 구조 | 2계층 경량 백업(`02:15 KST`): PG 암호화 덤프 + 격리 복원 검증, 파일 증분 동기화 + SHA-256 대조 | 매일 3.3 GB 전체 재압축과 온라인 코호트 quiesce 폐기, 80 GiB 상한과 14일 및 최소 7세트 자동 `prune` |
| D16 | 전환과 배포 방식 | 상시 무중단 서비스 전제 없음, 단순 Cold Cutover 및 정지-교체 배포 | `:8443` 병행 Shadow 서버, 롤링 배포, 매니페스트 다중 버전 호환 제거, 개발 중 `v0.1.0` 조기 정지 허용 |

## 7대 산출물별 상세 확정 경계

### 1. 구조 선택 근거와 저장소 전략

- **C안 신규 저장소 확정.** 새 워크스페이스는 `/data/workspace/lagrange-v2`(`sihioov/lagrange-v2`)에서 시작합니다. 기존 `Lagrange` 본체는 전환 완료 시점까지 `v0.1.0` 참조본으로 보존한 뒤 읽기 전용으로 아카이브합니다.
- **폐기 대상.** `nt/`(Nautilus Python), `crates/market-stream`(`R3`), `crates/r5-close-custody`와 내부 Paper(`R5`), `recommendation-runner`, `candidate-runner`, `nt-backtest-worker-1`, `nt-backtest-worker-2`, `scripts/ops/lib/release-image-manifest.sh` 기반 13개 이미지 고정 체계, 셸 문자열을 `grep -Fq`로 묶는 정적 검사 스크립트를 새 저장소에 옮기지 않습니다.

### 2. Rust 워크스페이스 크레이트 DAG와 컴파일·런타임 격리

- **Polars 완전 제거.** 새 워크스페이스 전체에서 `polars` 의존성을 배제합니다. Parquet 입출력은 `arrow`와 `parquet` 크레이트만 직접 사용합니다.
- **단방향 8개 크레이트 구성.**
  1. `lagrange-domain`은 `TradingDate`, 고정소수점 금액과 ppm 비중, 종목 ID, SHA-256 해시, 출력 시 자동 마스킹되는 `Secret` 타입을 정의합니다.
  2. `lagrange-storage`는 `/var/lib/lagrange/data`의 Raw 배치, SHA-256 매니페스트, Curated Parquet 읽기 및 쓰기를 담당합니다.
  3. `lagrange-engine`은 I/O와 네트워크가 전혀 없는 순수 Rust 크레이트로, 지표, ETF11 전략, Stock V2 스크리닝 신호, 시뮬레이션 원장, 세금, 호가 스냅, 단주 오차, `live_journal` 수동 주문표와 체결 대사를 단일 출처로 구현합니다.
  4. `lagrange-db`는 `sqlx` 기반 `lagrange_v2` 스키마 마이그레이션과 리포지토리를 제공합니다.
  5. `kis-market-data`는 `POST /oauth2/tokenP`와 허용 9개 `GET` 경로만 포함하는 읽기 전용 KIS 시세 클라이언트입니다. 초당 1회 상한, KSD 종목별 `SHT_CD` 조회, `tr_cont=F` 또는 `output1` 100행 이상 fail-closed 규칙을 유지하며 계좌나 주문 타입을 포함하지 않습니다.
  6. `lagrange-collector`는 `kis-market-data`, `lagrange-storage`, `lagrange-engine`, `lagrange-db`를 연결하는 단발성 배치 바이너리입니다. ETF11과 Stock V2 T-1 확정 EOD 수집, Parquet 갱신, 추천 및 신호 DB 발행, `correct-generation` 세대 정정 CLI를 한 파이프라인에서 수행합니다.
  7. `lagrange-api`는 `lagrange-storage`, `lagrange-engine`, `lagrange-db`만 의존하는 Axum HTTP 서버입니다. `kis-market-data`와 `kis-vts-executor` 모두 의존하지 않으며 KIS 자격증명을 마운트하지 않습니다.
  8. `kis-vts-executor`는 VTS 전용 호스트(`openapivts.koreainvestment.com:29443`)를 상수로 고정한 독립 실행 바이너리입니다. 별도 컨테이너와 별도 VTS 시크릿 및 계좌 지문을 사용합니다.
- **컴파일 타임 격리 강제.** CI는 `lagrange-api`, `lagrange-collector`, `kis-market-data` 가운데 어느 하나라도 `kis-vts-executor`에 직간접 의존하면 `cargo tree` 검사에서 즉시 빌드를 실패시킵니다.

### 3. 순수 Rust 지표, 전략, 원장 단일 엔진 계약

- **출하 전략 범위.** ETF11(`PRICE_RETURN_ONLY` 유지)은 검증된 5개 기준 전략(`buy_and_hold`, `inverse_volatility`, `trend_following`, `relative_momentum`, `dual_momentum`)과 `equal_weight` 비교선을 출하합니다. 2026-12-20 1회용 held-out `evaluation` 잠금 소비 결과(`promoted_candidates=none`)를 반영해 미승격 Track A 후보는 프로덕션 엔진에 넣지 않으며, 잠금은 Owner 재승인 없이 재실행하지 않습니다. Stock V2는 `FID_ORG_ADJ_PRC=1` 무수정 원주가 기반 참고용 일일 가격·거래량 스크리닝 신호만 계산합니다.
- **통합 `AccountProfile` 원장.**
  - 현실 프로필(`isa_15bp_buf200`, `kr_individual_buf200`)은 편도 15bp 비용, 국내주식형 ETF 3종(`069500`, `102110`, `229200`) 비과세 및 비주식형 8종 매도 실현차익 15.4% 과세(ISA 전 종목 비과세), 전일 종가 버퍼 지정가의 KRX 호가 단위 스냅, 매도 우선 및 매도 미체결 시 매수 중단(`halt_all_buys_until_all_sells_fill`), 월 적립금, 정수주 단주 오차(`lot_quantization_l1_drag`, 6% 경고)를 계산합니다.
  - R4 기준선 프로필(`illustrative_10bp`, `zero_cost`)은 다음 날 시가 체결, 10bp와 0bp 비용, 무세금 조건으로 기존 인수 결과와 대조합니다.
- **수동 주문표와 VTS 계산 공유.** 백테스트, VTS 모의주문 수량 산정, 실계좌 MTS 수동 집행용 `live_journal`(`plan`과 `reconcile`)은 모두 `lagrange-engine`의 동일 계산 함수를 호출합니다.
- **VTS 집행 규칙.** `lagrange-vts` PR #17의 ETF11 다종목 sell-first 리밸런싱, `nass_amt` 순자산 기준 산정, `VTTC8908R` T+2 당일 매도 대금 매수가능 조회 가드, 500만 원 및 3종목 상한, `.kill` 킬스위치, 지정가 버퍼 옵션(0bp 전일종가 또는 버퍼 호가 스냅)을 계승합니다. 교차 CLI와 HTTP 래퍼 8,426줄 및 별도 SQLite는 폐기하고 PostgreSQL의 전용 주문 의도·대사 테이블로 연결합니다. 실계좌 실거래 주문은 범위 밖으로 유지합니다.

### 4. 데이터 저장소와 PostgreSQL 스키마 전략

- **기존 파일 데이터 무복사 재사용.** `/var/lib/lagrange/data`(`root:lagrange 0750`)의 Raw 배치와 Curated Parquet 포맷 호환을 유지해 10년치 데이터를 복사나 재수집 없이 그대로 사용합니다. `daily/historical-base/{producer,admitter}` 이중 V3 사본과 별도 `owner-equity-v2-artifacts` 트리는 폐기합니다.
- **PostgreSQL 신규 DB 초기화.** 기존 DB의 152개 마이그레이션, 7개 Role, 다중 테넌트 RLS를 계승하지 않습니다. 신규 `lagrange_v2` DB에 `0001_init.sql` 단일 초기 스키마와 3개 Role을 구성합니다.
  - `migrator`는 스키마 변경 전용입니다.
  - `app`은 `lagrange-api`와 `lagrange-collector`가 사용하는 애플리케이션 및 데이터 테이블 권한을 갖습니다.
  - `vts_executor`는 `vts_order_intents` 읽기와 `vts_reconciliations` 및 주문 상태 쓰기 권한만 갖습니다.
- **메타데이터 1회 이관.** 구 DB에서는 Owner 등록 개별 종목 목록, 전략 설정, 핵심 발행 요약만 단발성 이관 스크립트로 옮깁니다.

### 5. 통합 웹 UI 화면 범위, 프론트엔드 스택 및 인증

- **프론트엔드 스택.** 기존 `apps/web`의 React 19 UI 컴포넌트, `lightweight-charts`, 한영 다국어 자산을 재사용하되 Vite 정적 SPA 빌드로 전환합니다. `nginx` 컨테이너가 정적 자산과 `/api/*` 프록시를 함께 서빙해 Node 24 상주 컨테이너와 Next.js SSR을 제거합니다.
- **단일 Owner 로컬 인증.** Auth0 OIDC, 초대장, `member` 역할을 폐기합니다. 시크릿 파일에 저장한 Argon2id 비밀번호 해시와 RFC 6238 TOTP 앱 코드로 로그인해 `__Host-` 세션 쿠키와 CSRF 토큰을 발급합니다. VTS 주문 승인, 킬스위치 해제 등 민감한 변경 요청은 TOTP 재입력(Step-up)과 CSRF 검증을 요구합니다.
- **확정 6개 화면.**
  1. `/` 대시보드. 당일 수집과 발행 최신성, 서비스와 백업 상태, 최신 ETF11 추천 요약, VTS 계좌 요약.
  2. `/recommendations` ETF11 추천과 전략. 5개 기준 전략 및 비교선 목표 비중, 사유 코드, 기준일 이력.
  3. `/simulations` 성과 시뮬레이션. 현실 프로필(ISA 및 일반계좌 15.4% 과세, 버퍼 지정가)과 R4 기준선 비교, 단주 오차와 세금.
  4. `/execution` 주문 집행과 대사. 첫째 탭은 한투 VTS 모의계좌 잔고, 미리보기, TOTP 승인, 체결 대사, 킬스위치. 둘째 탭은 실계좌 MTS 수동 집행용 `live_journal` 주문표 생성과 사후 체결 대사.
  5. `/stocks` 종목 모니터링. Owner 등록 최대 100종목 관리, 세대 정정 상태, 무수정 원주가 경고 배너, 일봉 차트, 가격·거래량 스크리닝 신호.
  6. `/ops` 운영과 수집 상태. KIS EOD 수집 실행 이력, KSD 기업행동 감지 및 중단 내역, 야간 백업 상태.
- **폐기 5개 화면.** `/candidates`, `/screener`, `/paper`, `/live`, 다중 사용자 `/admin` 초대 관리 화면은 새 UI에 넣지 않습니다.

### 6. 14 GiB 단일 호스트 배포, 빌드, 야간 백업

- **상시 무중단 서비스 전제 배제.** 단일 Owner 일일 EOD 시스템이므로 점검과 배포 시 다운타임을 허용합니다. 롤링 배포, 긴 드레인 대기, 구버전 매니페스트 동시 호환, 온라인 백업 코호트 정지 스크립트를 만들지 않습니다. 배포는 `docker compose down`, 마이그레이션 또는 이미지 교체, `docker compose up` 순서의 단순 정지-교체로 수행합니다.
- **최소 런타임 구성.**
  - 상시 구동 컨테이너는 `nginx`, `postgres`, `lagrange-api` 3개만 유지합니다. `lagrange-api`는 `/var/lib/lagrange/data`를 읽기 전용(`:ro`)으로 마운트하고 KIS 키를 갖지 않습니다.
  - `lagrange-collector`는 상주 데몬이 아니라 일 1회 systemd 타이머 또는 수동 실행으로 켜지는 단발성 멱등 Catch-up 잡입니다. 실행 시 마지막 저장 거래일 다음 날부터 최신 확정 거래일까지 빈 구간을 KIS API로 일괄 수집해 Parquet와 DB를 갱신하고 즉시 종료합니다.
  - `kis-vts-executor`는 모의주문을 사용할 때만 별도 opt-in으로 기동합니다.
- **14 GiB 호스트 빌드 정책.** Polars 제거로 로컬 `cargo check`, `cargo test`, Docker 이미지 빌드가 OOM 없이 완주하도록 유지하며, 호스트 빌드 시 `COMPOSE_PARALLEL_LIMIT=1`과 `CARGO_BUILD_JOBS=2` 순차 빌드 원칙을 유지합니다.
- **2계층 경량 야간 백업(`02:15 KST`).**
  - 가변 상태인 `lagrange_v2` PostgreSQL은 매일 암호화 `pg_dump` 생성 후 일회용 격리 PG 컨테이너에서 복원 검증을 수행합니다.
  - 대용량 `/var/lib/lagrange/data`는 매일 통째 압축하지 않고 증분 동기화와 SHA-256 매니페스트 무결성 대조로 보관합니다.
  - 총량 80 GiB 상한, 최근 14일 보관, 최소 7세트 유지, 디스크 여유 공간 30 GiB 안전 바닥 기준의 자동 순환 삭제(`prune`)를 적용합니다.

### 7. 기존 저장소 거취와 단순 Cold Cutover 이행 계획

- **저장소 정리.** 전환 완료 후 `Lagrange`와 `lagrange-vts`는 읽기 전용 아카이브로 동결합니다. `lagrange-alpha`는 중복 전략·원장·`live_journal` 코드를 제거하고 오프라인 탐색 연구 스크래치패드로만 유지합니다.
- **이행 순서(병행 `:8443` 서버 없음).**
  1. **M1 코어 구축과 수치 동치 검증.** `/data/workspace/lagrange-v2`에 Polars 없는 순수 Rust 엔진과 스토리지 리더를 구축합니다. 기존 실데이터 Parquet를 읽기 전용으로 읽어 ETF11 5개 전략 비중, R4 원장, `lagrange-alpha` 현실 원장(15.4% 세금, 단주 오차)의 100% 수치 동치를 CLI와 테스트로 검증합니다.
  2. **M2 Cold Cutover와 Catch-up 수집.** 개발 중 `v0.1.0` 수집 타이머를 유지하거나 호스트 자원 확보를 위해 미리 정지해도 무방합니다. 전환 시점에 `v0.1.0` 컨테이너와 타이머를 완전히 정지(구 이미지와 구 DB는 롤백용으로 보존)한 뒤 `v2`를 `:443`으로 기동하고 `lagrange-collector`를 실행해 누락된 거래일 구간을 자동 Catch-up하고 추천 및 신호 발행을 확인합니다. 이상 시 `v2`를 정지하고 보존된 `v0.1.0`을 재기동해 복귀합니다.
  3. **M3 VTS opt-in 가동과 구 저장소 아카이브.** 일일 EOD 수집과 웹 화면 안정화 후 격리 `kis-vts-executor`를 활성화하고 기존 3개 저장소 정리를 마무리합니다.

## 변하지 않는 안전 경계

- KIS 읽기 전용 시세 허용 목록(`POST /oauth2/tokenP`와 9개 `GET`), 초당 1회 제한, KSD `SHT_CD` 종목별 조회, `tr_cont=F` 또는 100행 이상 fail-closed 규칙은 그대로 유지합니다.
- App Key, App Secret, 토큰, 계좌번호, 원시 응답 본문, 브로커 자유 문자열 메시지는 로그, DB, Git, 진단에 절대 남기지 않습니다.
- OpenDART, `data.go.kr`, KRX, SEIBro 자동 호출 금지와 KIND 수동 1일 캡처 한정 규칙을 유지합니다.
- 2026-12-20 소비된 1회용 held-out `evaluation` 잠금은 Owner 명시 재승인 없이 재실행하지 않습니다.
- 실계좌 실거래 주문은 별도 Owner 승인 전까지 범위 밖입니다.

## 다음 설계 세션 시작용 프롬프트

```text
아래 두 문서를 먼저 끝까지 읽고, 목표서에 적힌 참조 경로 코드들을 직접 대조한 뒤 Lagrange Rust + Web v2 상세 아키텍처 설계서를 작성해줘.

- 목표서: /data/workspace/lagrange-v2/docs/handoffs/2026-12-23-rust-web-v2-design-brief.md
- Owner 확정 결정서: /data/workspace/lagrange-v2/docs/handoffs/2026-12-23-rust-web-v2-owner-decisions.md
- 기존 코드 참조 경로: /data/worktrees/3puw275b/scrawny-beaver (`Lagrange` `origin/develop` `fbbbe33`), /data/workspace/lagrange-vts (`origin/main` `c035ce3`), /data/research/lagrange-alpha (`origin/main` `eb9ad40`)

규칙:
- 이번 단계는 설계 전용이야. 코드는 수정하지 마.
- Owner 확정 결정서의 D1~D16 결정 사항은 이미 최종 합의된 내용이므로 다시 묻지 말고, 이를 전제로 7대 산출물(8개 크레이트 DAG와 핵심 타입·트레이트 시그니처, 0001_init.sql DDL과 3개 Role 권한, API 엔드포인트와 TOTP 인증 계약, 3개 상시 컨테이너 + 단발성 Catch-up 수집기 Compose·야간 백업·Cold Cutover 체크리스트)을 구체적으로 작성해줘.
- 모든 크레이트, 컨테이너, 화면 결정에 "왜 이 경계가 필요한지"와 "무엇을 버리는지"를 근거와 함께 적어줘.
- 14 GiB 단일 호스트에서 Rust polars 없이 로컬 cargo build가 가볍게 돌고, KIS 읽기 전용과 주문 실행기 격리가 컴파일 타임에 강제되는 구조로 작성해줘.
```
