-- Lagrange v2 — one-time legacy metadata migration template (architecture §4.3).
--
-- Run ONCE during Cold Cutover against the fresh lagrange_v2 database, as the
-- migrator role (or postgres), with ON_ERROR_STOP:
--
--   psql -U migrator -d lagrange_v2 -v ON_ERROR_STOP=1 \
--        -f deploy/scripts/migrate-legacy-metadata.sql
--
-- Scope (only these two tables are migrated from the legacy database):
--   1. legacy.stock_universe  -> public.stock_universe
--   2. legacy.trading_calendar -> public.trading_calendar
--
-- etf11_publications is intentionally NOT migrated: the M2 Catch-up collector
-- regenerates the current 5+1 strategy publications from existing Curated
-- Parquet data. Legacy users, invitations, sessions, paper_*, backtest_*,
-- market_stream_*, and job_queue_* tables are never migrated.
--
-- Staging the legacy source rows (in the lagrange_v2 database, before running
-- this file). Export only the allowed columns from the legacy dump:
--
--   CREATE SCHEMA IF NOT EXISTS legacy;
--   CREATE TABLE legacy.stock_universe (
--       instrument_id      text,
--       display_name       text,
--       state              text,
--       generation         bigint,
--       last_observed_date date
--   );
--   CREATE TABLE legacy.trading_calendar (
--       trading_date date,
--       is_open      boolean
--   );
--
--   psql -d <legacy_db> -c "\copy (SELECT instrument_id, display_name, state, generation, last_observed_date FROM stock_universe) TO '/tmp/legacy_stock_universe.csv' WITH (FORMAT csv, HEADER true)"
--   psql -d <legacy_db> -c "\copy (SELECT session_date AS trading_date, (session_type = 'TRADING') AS is_open FROM trading_calendars WHERE exchange = 'KRX' ORDER BY session_date) TO '/tmp/legacy_trading_calendar.csv' WITH (FORMAT csv, HEADER true)"
--   psql -d lagrange_v2 -c "\copy legacy.stock_universe FROM '/tmp/legacy_stock_universe.csv' WITH (FORMAT csv, HEADER true)"
--   psql -d lagrange_v2 -c "\copy legacy.trading_calendar FROM '/tmp/legacy_trading_calendar.csv' WITH (FORMAT csv, HEADER true)"
--
-- The migration is idempotent (upserts on primary keys) and runs in a single
-- transaction. Remove the temporary legacy schema after verification:
--   DROP SCHEMA legacy CASCADE;

\set ON_ERROR_STOP on

BEGIN;

-- Fail loudly on malformed legacy instrument identifiers instead of silently
-- dropping rows.
DO $$
DECLARE
    bad_count integer;
BEGIN
    SELECT count(*) INTO bad_count
    FROM legacy.stock_universe
    WHERE instrument_id IS NULL
       OR instrument_id !~ '^[0-9]{6}\.KRX$'
       OR display_name IS NULL
       OR btrim(display_name) = '';

    IF bad_count > 0 THEN
        RAISE EXCEPTION 'legacy.stock_universe has % invalid rows', bad_count;
    END IF;
END
$$;

-- Map legacy stock universe rows into the v2 8-state lifecycle.
-- Legacy ACTIVE/ENABLED rows become READY; unknown states fail closed to
-- DISABLED. Existing v2 rows keep the higher generation and refresh metadata.
INSERT INTO public.stock_universe (
    instrument_id,
    display_name,
    state,
    generation,
    last_observed_date,
    observed_sessions,
    isolated_from_signals,
    failure_code,
    retryable,
    raw_manifest_sha256,
    parquet_sha256,
    created_at,
    updated_at
)
SELECT
    s.instrument_id,
    s.display_name,
    CASE upper(coalesce(s.state, ''))
        WHEN 'ACTIVE'              THEN 'READY'
        WHEN 'ENABLED'             THEN 'READY'
        WHEN 'READY'               THEN 'READY'
        WHEN 'REQUESTED'           THEN 'REQUESTED'
        WHEN 'VALIDATING'          THEN 'VALIDATING'
        WHEN 'BACKFILLING'         THEN 'BACKFILLING'
        WHEN 'MATERIALIZING'       THEN 'MATERIALIZING'
        WHEN 'INSUFFICIENT_HISTORY' THEN 'INSUFFICIENT_HISTORY'
        WHEN 'FAILED'              THEN 'FAILED'
        WHEN 'DISABLED'            THEN 'DISABLED'
        WHEN 'INACTIVE'            THEN 'DISABLED'
        ELSE 'DISABLED'
    END,
    GREATEST(coalesce(s.generation, 1), 1),
    s.last_observed_date,
    0,
    FALSE,
    NULL,
    TRUE,
    NULL,
    NULL,
    now(),
    now()
FROM legacy.stock_universe AS s
ON CONFLICT (instrument_id) DO UPDATE
SET
    display_name       = EXCLUDED.display_name,
    state              = EXCLUDED.state,
    generation         = GREATEST(public.stock_universe.generation, EXCLUDED.generation),
    last_observed_date = EXCLUDED.last_observed_date,
    updated_at         = now();

-- Migrate validated KRX trading-calendar rows. The v2 schema requires
-- provenance columns that the legacy rows do not carry, so deterministic
-- placeholders are derived from the row itself (re-running yields identical
-- values). The Catch-up collector replaces/extents calendar rows with fresh
-- KCH holiday checks when it runs.
INSERT INTO public.trading_calendar (
    trading_date,
    is_open,
    source_batch_id,
    raw_sha256,
    observed_at
)
SELECT
    c.trading_date,
    coalesce(c.is_open, FALSE),
    md5('lagrange-v2-legacy-calendar:' || c.trading_date::text)::uuid,
    'sha256:' || encode(
        sha256(convert_to('lagrange-v2-legacy-calendar:' || c.trading_date::text
                          || ':' || coalesce(c.is_open, FALSE)::text, 'UTF8')),
        'hex'
    ),
    now()
FROM legacy.trading_calendar AS c
WHERE c.trading_date IS NOT NULL
ON CONFLICT (trading_date) DO UPDATE
SET
    is_open         = EXCLUDED.is_open,
    source_batch_id = EXCLUDED.source_batch_id,
    raw_sha256      = EXCLUDED.raw_sha256,
    observed_at     = EXCLUDED.observed_at;

COMMIT;

-- Post-migration verification (read-only).
SELECT 'stock_universe' AS table_name, count(*) AS rows FROM public.stock_universe
UNION ALL
SELECT 'trading_calendar', count(*) FROM public.trading_calendar;
