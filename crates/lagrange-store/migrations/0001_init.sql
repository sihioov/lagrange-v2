-- migrations/0001_init.sql
-- 실행 주체: migrator (신규 lagrange_v2 DB 전용, SUPERUSER·pgcrypto·RLS 불필요, PG 18 내장 gen_random_uuid() 사용)
-- Bootstrap provisions the migrator, app, and vts_executor roles before this file runs.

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
-- audit_events는 append-only로 제한해 app Role이 감사 이력을 변조/삭제하지 못하게 차단한다.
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
