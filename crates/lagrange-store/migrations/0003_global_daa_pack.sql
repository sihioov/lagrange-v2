-- migrations/0003_global_daa_pack.sql
-- 실행 주체: migrator
-- 0002_strategy_platform.sql 위에 글로벌 DAA ETF 팩 A 종목/전략 시드와 표시명 정정을 적용한다.
-- schema_migrations 기록은 트랜잭션 마이그레이션 실행기가 담당한다.

-- =====================================================================
-- 1. 기존 종목 표시명 정정
-- =====================================================================

UPDATE instrument_catalog
SET display_name = 'KODEX 국고채3년',
	updated_at = now()
WHERE instrument_id = '114260.KRX';

UPDATE instrument_catalog
SET display_name = 'TIGER 미국S&P500선물(H)',
	updated_at = now()
WHERE instrument_id = '143850.KRX';

UPDATE instrument_catalog
SET display_name = 'TIGER 유로스탁스50(합성 H)',
	updated_at = now()
WHERE instrument_id = '195930.KRX';

-- =====================================================================
-- 2. 글로벌 ETF 4종 등록
-- =====================================================================

INSERT INTO instrument_catalog (
	instrument_id, display_name, asset_class, tax_class, return_basis, data_source
) VALUES
	('195980.KRX', 'PLUS 신흥국MSCI(합성 H)', 'GLOBAL_EQUITY_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('261240.KRX', 'KODEX 미국달러선물', 'FX_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('305080.KRX', 'TIGER 미국채10년선물', 'BOND_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD'),
	('304660.KRX', 'KODEX 미국30년국채울트라선물(H)', 'BOND_ETF', 'TAXABLE_NON_EQUITY_ETF', 'PRICE_RETURN_ONLY', 'KIS_READ_DAILY_KSD')
ON CONFLICT (instrument_id) DO NOTHING;

-- =====================================================================
-- 3. 글로벌 DAA ETF 팩 A 전략 5종 등록
-- =====================================================================

INSERT INTO strategy_registry (
	strategy_id, engine_kind, strategy_family, strategy_version,
	display_name_ko, display_name_en, status, rebalance_cadence,
	allowed_universe_json, allowed_universe_sha256,
	max_active_positions, max_single_weight_ppm, min_recommended_nav_krw,
	return_basis, params_json
) VALUES
	(
		'vaa_g4_top2_kr', 'RUST_BUILTIN', 'GLOBAL_DAA_ETF', '1.0.0',
		'VAA G4 상위 2종목', 'VAA G4 Top 2', 'SHADOW', 'MONTHLY_LAST_BDAY',
		'["114260.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","305080.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["114260.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","305080.KRX"]', 'UTF8')), 'hex'),
		2, 495000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'baa_g4_top3_kr', 'RUST_BUILTIN', 'GLOBAL_DAA_ETF', '1.0.0',
		'BAA G4 상위 3종목', 'BAA G4 Top 3', 'SHADOW', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","304660.KRX","305080.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","304660.KRX","305080.KRX"]', 'UTF8')), 'hex'),
		3, 333300, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'baa_g4_top2_kr', 'RUST_BUILTIN', 'GLOBAL_DAA_ETF', '1.0.0',
		'BAA G4 상위 2종목', 'BAA G4 Top 2', 'SHADOW', 'MONTHLY_LAST_BDAY',
		'["069500.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","304660.KRX","305080.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["069500.KRX","114260.KRX","132030.KRX","133690.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","304660.KRX","305080.KRX"]', 'UTF8')), 'hex'),
		2, 495000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'vol_target_global_kr', 'RUST_BUILTIN', 'GLOBAL_DAA_ETF', '1.0.0',
		'글로벌 변동성 타겟', 'Vol Target Global', 'SHADOW', 'MONTHLY_LAST_BDAY',
		'["132030.KRX","143850.KRX","305080.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["132030.KRX","143850.KRX","305080.KRX"]', 'UTF8')), 'hex'),
		3, 450000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	),
	(
		'vaa_g4_single_kr', 'RUST_BUILTIN', 'GLOBAL_DAA_ETF', '1.0.0',
		'VAA G4 단일 종목 (연구)', 'VAA G4 Single (Research)', 'RESEARCH', 'MONTHLY_LAST_BDAY',
		'["114260.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","305080.KRX"]'::jsonb,
		'sha256:' || encode(sha256(convert_to('["114260.KRX","143850.KRX","153130.KRX","195930.KRX","195980.KRX","261240.KRX","305080.KRX"]', 'UTF8')), 'hex'),
		1, 1000000, 1000000, 'PRICE_RETURN_ONLY', '{}'::jsonb
	)
ON CONFLICT (strategy_id) DO NOTHING;
