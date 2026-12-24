-- migrations/0002_strategy_platform.sql
-- 실행 주체: migrator
-- 0001_init.sql 위에서 전략 플러그인 플랫폼 스키마로 업그레이드한다.

-- =====================================================================
-- 1. 마이그레이션 추적 테이블
-- =====================================================================

CREATE TABLE IF NOT EXISTS schema_migrations (
	version TEXT PRIMARY KEY,
	applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO schema_migrations (version) VALUES ('0001_init')
ON CONFLICT (version) DO NOTHING;

INSERT INTO schema_migrations (version) VALUES ('0002_strategy_platform')
ON CONFLICT (version) DO NOTHING;

-- =====================================================================
-- 2. 종목 카탈로그
-- =====================================================================

CREATE TABLE instrument_catalog (
	instrument_id TEXT PRIMARY KEY CHECK (instrument_id ~ '^[0-9]{6}\.KRX$'),
	display_name TEXT NOT NULL,
	asset_class TEXT NOT NULL CHECK (asset_class IN (
		'KR_EQUITY_ETF', 'GLOBAL_EQUITY_ETF', 'BOND_ETF', 'COMMODITY_ETF',
		'FX_ETF', 'CASH_EQUIV_ETF', 'KR_COMMON_STOCK'
	)),
	tax_class TEXT NOT NULL CHECK (tax_class IN (
		'EXEMPT_DOMESTIC_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'KR_COMMON_STOCK'
	)),
	return_basis TEXT NOT NULL CHECK (return_basis IN (
		'PRICE_RETURN_ONLY', 'TR_ETF', 'UNADJUSTED_SCREENING_ONLY'
	)),
	data_source TEXT NOT NULL CHECK (data_source IN (
		'KIS_READ_DAILY_KSD', 'KIS_PLUS_OPENDART'
	)),
	is_active BOOLEAN NOT NULL DEFAULT TRUE,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO instrument_catalog (
	instrument_id, display_name, asset_class, tax_class, return_basis, data_source
) VALUES
	('069500.KRX', 'KODEX 200', 'KR_EQUITY_ETF', 'EXEMPT_DOMESTIC_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('102110.KRX', 'TIGER 200', 'KR_EQUITY_ETF', 'EXEMPT_DOMESTIC_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('114260.KRX', 'KODEX 국고채10년', 'BOND_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('132030.KRX', 'KODEX 골드선물(H)', 'COMMODITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('133690.KRX', 'TIGER 미국나스닥100', 'GLOBAL_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('143850.KRX', 'TIGER 미국S&P500', 'GLOBAL_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('148070.KRX', 'KOSEF 국고채10년', 'BOND_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('153130.KRX', 'KODEX 단기채권', 'CASH_EQUIV_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('192090.KRX', 'TIGER 차이나CSI300', 'GLOBAL_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('195930.KRX', 'TIGER 유로스탁스50(합성)', 'GLOBAL_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('229200.KRX', 'KODEX 코스닥150', 'KR_EQUITY_ETF', 'EXEMPT_DOMESTIC_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD')
ON CONFLICT (instrument_id) DO NOTHING;

-- =====================================================================
-- 3. 전략 등록소
-- =====================================================================

CREATE TABLE strategy_registry (
	strategy_id TEXT PRIMARY KEY CHECK (strategy_id ~ '^[a-z][a-z0-9_]{1,63}$'),
	engine_kind TEXT NOT NULL CHECK (engine_kind IN ('RUST_BUILTIN', 'EXTERNAL_SIGNAL')),
	strategy_family TEXT NOT NULL CHECK (strategy_family IN (
		'ETF11_BASELINE', 'GLOBAL_DAA_ETF', 'FUNDAMENTAL_FACTOR', 'AI_SIGNAL'
	)),
	strategy_version TEXT NOT NULL,
	display_name_ko TEXT NOT NULL,
	display_name_en TEXT NOT NULL,
	status TEXT NOT NULL CHECK (status IN (
		'RESEARCH', 'SHADOW', 'VTS_ELIGIBLE', 'LIVE_ELIGIBLE', 'DEPRECATED'
	)),
	rebalance_cadence TEXT NOT NULL CHECK (rebalance_cadence IN (
		'MONTHLY_LAST_BDAY', 'WEEKLY_LAST_BDAY', 'DAILY_SIGNAL_CHANGE', 'MANUAL_ONLY'
	)),
	allowed_universe_json JSONB NOT NULL,
	allowed_universe_sha256 TEXT NOT NULL CHECK (allowed_universe_sha256 ~ '^sha256:[0-9a-f]{64}$'),
	max_active_positions INT NOT NULL CHECK (max_active_positions > 0),
	max_single_weight_ppm INT NOT NULL CHECK (max_single_weight_ppm BETWEEN 1 AND 1000000),
	min_recommended_nav_krw BIGINT NOT NULL CHECK (min_recommended_nav_krw > 0),
	return_basis TEXT NOT NULL CHECK (return_basis IN (
		'PRICE_RETURN_ONLY', 'TR_ETF', 'UNADJUSTED_SCREENING_ONLY'
	)),
	params_json JSONB NOT NULL DEFAULT '{}'::jsonb,
	created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
	updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO strategy_registry (
	strategy_id, engine_kind, strategy_family, strategy_version,
	display_name_ko, display_name_en, status, rebalance_cadence,
	allowed_universe_json, allowed_universe_sha256,
	max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
	return_basis, params_json
) VALUES
	(
		'buy_and_hold', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'매수 후 보유', 'Buy & Hold', 'VTS_ELIGIBLE', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		1, 1000000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'inverse_volatility', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'역변동성', 'Inverse Volatility', 'VTS_ELIGIBLE', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		11, 300000, 5000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'trend_following', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'추세 추종', 'Trend Following', 'VTS_ELIGIBLE', 'DAILY_SIGNAL_CHANGE',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		1, 1000000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'relative_momentum', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'상대 모멘텀', 'Relative Momentum', 'VTS_ELIGIBLE', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		3, 333300, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'dual_momentum', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'듀얼 모멘텀', 'Dual Momentum', 'VTS_ELIGIBLE', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		1, 1000000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'equal_weight', 'RUST_BUILTIN', 'ETF11_BASELINE', '1.0.0',
		'동일가중 (비교선)', 'Equal Weight (baseline)', 'VTS_ELIGIBLE', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]', 'UTF8')), 'hex'),
		11, 90900, 5000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	)
ON CONFLICT (strategy_id) DO NOTHING;

-- =====================================================================
-- 4. 발행 테이블 확장 (etf11_publications -> strategy_publications)
-- =====================================================================

ALTER TABLE etf11_publications RENAME TO strategy_publications;

DO $$
DECLARE
	constraint_row RECORD;
BEGIN
	FOR constraint_row IN
		SELECT conname
		FROM pg_constraint
		WHERE conrelid = 'strategy_publications'::regclass
			AND contype = 'c'
			AND pg_get_constraintdef(oid) LIKE '%buy_and_hold%'
	LOOP
		EXECUTE format(
			'ALTER TABLE strategy_publications DROP CONSTRAINT %I',
			constraint_row.conname
		);
	END LOOP;
END
$$;

ALTER TABLE strategy_publications
	ADD CONSTRAINT fk_strategy_publications_registry
	FOREIGN KEY (strategy_id) REFERENCES strategy_registry (strategy_id);

ALTER TABLE strategy_publications
	ADD COLUMN signal_source TEXT NOT NULL DEFAULT 'RULE_ENGINE'
		CHECK (signal_source IN ('RULE_ENGINE', 'EXTERNAL_SIGNAL', 'AI_PROPOSAL'));

ALTER TABLE strategy_publications
	ADD COLUMN allowed_universe_sha256 TEXT
		CHECK (allowed_universe_sha256 IS NULL OR allowed_universe_sha256 ~ '^sha256:[0-9a-f]{64}$');

UPDATE strategy_publications AS publication
SET allowed_universe_sha256 = registry.allowed_universe_sha256
FROM strategy_registry AS registry
WHERE publication.strategy_id = registry.strategy_id
	AND publication.allowed_universe_sha256 IS NULL;

-- =====================================================================
-- 5. VTS 경계 테이블 확장 (vts_executor는 vts_* 4개 테이블 외 접근 불가)
-- =====================================================================

ALTER TABLE vts_control
	ADD COLUMN active_strategy_id TEXT NOT NULL DEFAULT 'relative_momentum'
		CHECK (active_strategy_id ~ '^[a-z][a-z0-9_]{1,63}$');

ALTER TABLE vts_control
	ADD COLUMN allowed_symbols_json JSONB NOT NULL
		DEFAULT '["069500.KRX","102110.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","148070.KRX","153130.KRX","192090.KRX","195930.KRX","229200.KRX"]'::jsonb
		CHECK (jsonb_typeof(allowed_symbols_json) = 'array');

ALTER TABLE vts_control
	ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'MANUAL_OTP'
		CHECK (execution_mode IN ('MANUAL_OTP', 'SCHEDULED_AUTO'));

ALTER TABLE vts_control ADD COLUMN last_auto_propose_date DATE;

ALTER TABLE vts_control
	ADD COLUMN last_auto_propose_outcome TEXT
		CHECK (
			last_auto_propose_outcome IS NULL
			OR last_auto_propose_outcome ~ '^[A-Z][A-Z0-9_]{0,63}$'
		);

ALTER TABLE vts_control ADD COLUMN last_auto_propose_at TIMESTAMPTZ;

ALTER TABLE vts_control ADD COLUMN last_auto_propose_notified_at TIMESTAMPTZ;

DO $$
DECLARE
	constraint_row RECORD;
BEGIN
	FOR constraint_row IN
		SELECT conname
		FROM pg_constraint
		WHERE conrelid = 'vts_order_intents'::regclass
			AND contype = 'c'
			AND pg_get_constraintdef(oid) LIKE '%buy_and_hold%'
	LOOP
		EXECUTE format(
			'ALTER TABLE vts_order_intents DROP CONSTRAINT %I',
			constraint_row.conname
		);
	END LOOP;
END
$$;

ALTER TABLE vts_order_intents
	ADD CONSTRAINT vts_order_intents_strategy_id_format
	CHECK (strategy_id ~ '^[a-z][a-z0-9_]{1,63}$');

ALTER TABLE vts_order_intents
	ADD COLUMN signal_source TEXT NOT NULL DEFAULT 'RULE_ENGINE'
		CHECK (signal_source IN ('RULE_ENGINE', 'EXTERNAL_SIGNAL', 'AI_PROPOSAL'));

ALTER TABLE vts_order_intents
	ADD COLUMN approval_mode TEXT NOT NULL DEFAULT 'MANUAL_OTP'
		CHECK (approval_mode IN ('MANUAL_OTP', 'SCHEDULED_AUTO'));

ALTER TABLE vts_order_intents
	ADD COLUMN allowed_universe_sha256 TEXT
		CHECK (allowed_universe_sha256 IS NULL OR allowed_universe_sha256 ~ '^sha256:[0-9a-f]{64}$');

-- =====================================================================
-- 6. 최소 권한 GRANT 갱신
-- =====================================================================

REVOKE ALL ON schema_migrations, instrument_catalog, strategy_registry FROM PUBLIC;

GRANT SELECT ON schema_migrations TO app;

GRANT SELECT, INSERT, UPDATE, DELETE ON
	instrument_catalog, strategy_registry, strategy_publications
TO app;

GRANT UPDATE (
	active_strategy_id, allowed_symbols_json, execution_mode,
	last_auto_propose_date, last_auto_propose_outcome, last_auto_propose_at
) ON vts_control TO app;

GRANT INSERT (
	signal_source, approval_mode, allowed_universe_sha256
) ON vts_order_intents TO app;

-- 실행기는 웹훅 중복 발송 방지용 타임스탬프 컬럼만 갱신할 수 있다.
GRANT UPDATE (last_auto_propose_notified_at) ON vts_control TO vts_executor;
