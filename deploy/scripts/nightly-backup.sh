#!/usr/bin/env bash
# Lagrange v2 — nightly two-tier encrypted backup (architecture §6.6).
#
# Tier 1: encrypted `pg_dump -Fc` of lagrange_v2 with SHA-256 checksum and a
#         disposable `--network none` PostgreSQL 18.4 restore verification that
#         checks all 17 tables exist.
# Tier 2: hardlink-based rsync mirror of /var/lib/lagrange/data with an atomic
#         `latest` symlink swap and `lagrange-collector verify-manifest` check.
#
# Safety properties:
#   * `set -euo pipefail` with an ERR trap that records a FAILED backup_runs
#     row and cleans up partial snapshots.
#   * Never prints secrets or passes passwords on a command line; the backup
#     passphrase is read by openssl via `-pass file:"$BACKUP_PASSPHRASE_FILE"`.
#   * Refuses to start when free space is below MIN_FREE_BYTES (30 GiB).
#   * Prunes sets older than 14 days or over 80 GiB, always keeping at least
#     7 verified sets; stops with a warning code if the floor would be crossed.

set -Eeuo pipefail
umask 077

# ---------------------------------------------------------------------------
# Configuration (override via environment / /etc/lagrange-v2/backup.env)
# ---------------------------------------------------------------------------
BACKUP_ROOT="${BACKUP_ROOT:-/srv/backups/lagrange-v2}"
DATA_ROOT="${DATA_ROOT:-/var/lib/lagrange/data}"
COMPOSE_DIR="${COMPOSE_DIR:-/opt/lagrange-v2/deploy}"
COMPOSE_FILE="${COMPOSE_FILE:-$COMPOSE_DIR/compose.yml}"
SECRETS_DIR="${LAGRANGE_SECRETS_DIR:-/etc/lagrange-v2/secrets}"
BACKUP_PASSPHRASE_FILE="${BACKUP_PASSPHRASE_FILE:-$SECRETS_DIR/backup_passphrase}"

# Pinned PostgreSQL 18.4 image (same digest as deploy/compose.yml).
PG_IMAGE="${PG_IMAGE:-postgres@sha256:3a82e1f56c8f0f5616a11103ac3d47e632c3938698946a7ad26da0df1334744a}"

MIN_FREE_BYTES=32212254720   # 30 GiB
MAX_TOTAL_BYTES=85899345920  # 80 GiB
RETENTION_DAYS=14
MIN_KEEP_SETS=7

SETS_DIR="$BACKUP_ROOT/sets"
DATA_MIRROR="$BACKUP_ROOT/data-mirror"

# ---------------------------------------------------------------------------
# State used by the failure handler
# ---------------------------------------------------------------------------
STARTED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
BACKUP_DATE_KST="$(TZ=Asia/Seoul date +%F)"
SET_ID="$(TZ=Asia/Seoul date +%Y-%m-%d-%H%M%S)"

WORK_DIR=""
SET_DIR="$SETS_DIR/$SET_ID"
STAGING="$DATA_MIRROR/sets/$SET_ID"
PREV_LATEST=""
LATEST_SWAPPED=0
FINALIZED=0
PG_SHA=""
PG_RESTORE_VERIFIED=false
FILES_VERIFIED=false
FREE_BYTES=0
TOTAL_BYTES=0
PRUNED_SETS=0
PRUNE_FLOOR_HIT=0
ERROR_CODE="BACKUP_FAILED"

log() {
    printf '[%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >&2
}

die() {
    ERROR_CODE="$1"
    log "ERROR: $ERROR_CODE${2:+ — $2}"
    # Trigger the ERR trap so the failed run is recorded and cleaned up.
    false
}

psql_exec() {
    docker compose -f "$COMPOSE_FILE" exec -T postgres \
        psql -U postgres -d lagrange_v2 -X -q -At -v ON_ERROR_STOP=1 "$@"
}

record_run() {
    local status="$1"
    local pg_sha="$2"
    local pg_ok="$3"
    local files_ok="$4"
    local total_bytes="$5"
    local free_bytes="$6"
    local error_code="$7"
    local finished
    finished="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

    psql_exec \
        -v bdate="$BACKUP_DATE_KST" \
        -v status="$status" \
        -v pg_sha="$pg_sha" \
        -v pg_ok="$pg_ok" \
        -v files_ok="$files_ok" \
        -v total_bytes="$total_bytes" \
        -v free_bytes="$free_bytes" \
        -v error_code="$error_code" \
        -v started="$STARTED_AT" \
        -v finished="$finished" <<'SQL'
INSERT INTO backup_runs (
    backup_date_kst,
    status,
    pg_dump_sha256,
    pg_restore_verified,
    files_sha256_verified,
    total_backup_bytes,
    free_disk_bytes,
    pruned_sets,
    error_code,
    started_at,
    finished_at
)
VALUES (
    :'bdate'::date,
    :'status',
    NULLIF(:'pg_sha', ''),
    :'pg_ok'::boolean,
    :'files_ok'::boolean,
    :'total_bytes'::bigint,
    :'free_bytes'::bigint,
    0,
    NULLIF(:'error_code', ''),
    :'started'::timestamptz,
    :'finished'::timestamptz
)
RETURNING backup_id;
SQL
}

free_disk_bytes() {
    df -PB1 "$BACKUP_ROOT" | awk 'NR == 2 { print $4 }'
}

backup_total_bytes() {
    local total=0
    local dir size
    for dir in "$SETS_DIR" "$DATA_MIRROR"; do
        if [ -d "$dir" ]; then
            size="$(du -sb "$dir" | awk '{ print $1 }')"
            total=$(( total + size ))
        fi
    done
    printf '%s' "$total"
}

on_error() {
    local rc=$?
    trap - ERR
    set +e
    log "ERROR: backup failed (${ERROR_CODE:-BACKUP_FAILED}, rc=$rc)"

    if [ "$LATEST_SWAPPED" -eq 1 ]; then
        if [ -n "$PREV_LATEST" ]; then
            ln -sfn "$PREV_LATEST" "$DATA_MIRROR/latest.rollback"
            mv -Tf "$DATA_MIRROR/latest.rollback" "$DATA_MIRROR/latest"
        else
            rm -f "$DATA_MIRROR/latest"
        fi
    fi

    if [ "$FINALIZED" -ne 1 ]; then
        [ -n "$WORK_DIR" ] && rm -rf "$WORK_DIR"
        [ -n "$STAGING" ] && rm -rf "$STAGING"
        [ -n "$SET_DIR" ] && rm -rf "$SET_DIR"
    fi

    record_run "FAILED" "$PG_SHA" "$PG_RESTORE_VERIFIED" "$FILES_VERIFIED" \
        "$TOTAL_BYTES" "$FREE_BYTES" "${ERROR_CODE:-BACKUP_FAILED}" >/dev/null 2>&1 || true
    exit "$rc"
}

trap on_error ERR

# ---------------------------------------------------------------------------
# 0. Pre-flight: paths, free-space floor
# ---------------------------------------------------------------------------
mkdir -p "$SETS_DIR" "$DATA_MIRROR/sets"

FREE_BYTES="$(free_disk_bytes)"
if [ "$FREE_BYTES" -lt "$MIN_FREE_BYTES" ]; then
    ERROR_CODE="SPACE_BELOW_MINIMUM"
    log "ERROR: free space ${FREE_BYTES} bytes is below required ${MIN_FREE_BYTES} bytes"
    record_run "FAILED" "" false false 0 "$FREE_BYTES" "$ERROR_CODE" >/dev/null 2>&1 || true
    exit 1
fi

[ -f "$COMPOSE_FILE" ] || die COMPOSE_FILE_MISSING
[ -d "$DATA_ROOT" ] || die DATA_ROOT_MISSING
[ -r "$BACKUP_PASSPHRASE_FILE" ] || die BACKUP_PASSPHRASE_MISSING
[ -d "$DATA_MIRROR/sets" ] || mkdir -p "$DATA_MIRROR/sets"
[ ! -e "$SET_DIR" ] || die SET_ALREADY_EXISTS
[ ! -e "$STAGING" ] || die STAGING_ALREADY_EXISTS

WORK_DIR="$SETS_DIR/.inprogress-$SET_ID"
mkdir -p "$WORK_DIR"

log "starting backup set ${SET_ID} (free=${FREE_BYTES} bytes)"

# ---------------------------------------------------------------------------
# 1. Tier 1: encrypted PostgreSQL dump + checksum + isolated restore verify
# ---------------------------------------------------------------------------
ERROR_CODE=PG_DUMP_FAILED
PG_DUMP_ENC="$WORK_DIR/pg.dump.enc"
PG_DUMP_SHA="$WORK_DIR/pg.dump.sha256"

docker compose -f "$COMPOSE_FILE" exec -T postgres \
    pg_dump -U postgres -Fc lagrange_v2 \
    | openssl enc -aes-256-cbc -salt -pbkdf2 -iter 200000 \
        -pass file:"$BACKUP_PASSPHRASE_FILE" -out "$PG_DUMP_ENC"

ERROR_CODE=PG_CHECKSUM_FAILED
PG_SHA="$(sha256sum "$PG_DUMP_ENC" | awk '{ print $1 }')"
[ -n "$PG_SHA" ] || die PG_CHECKSUM_FAILED
printf 'sha256:%s  pg.dump.enc\n' "$PG_SHA" > "$PG_DUMP_SHA"

ERROR_CODE=PG_RESTORE_VERIFY_FAILED
read -r -d '' PG_VERIFY_SCRIPT <<'EOS' || true
set -euo pipefail
export PGDATA=/tmp/pgverify
rm -rf "$PGDATA" /tmp/pgsock
mkdir -p "$PGDATA" /tmp/pgsock
chown -R postgres:postgres "$PGDATA" /tmp/pgsock
gosu postgres initdb -D "$PGDATA" -U postgres --auth=trust --encoding=UTF8 --locale=C </dev/null >/dev/null
gosu postgres pg_ctl -D "$PGDATA" -l /tmp/pg.log -o "-c listen_addresses= -k /tmp/pgsock" -w start </dev/null >/dev/null
cleanup() { gosu postgres pg_ctl -D "$PGDATA" -m immediate stop >/dev/null 2>&1 || true; }
trap cleanup EXIT
gosu postgres createdb -h /tmp/pgsock -U postgres verify </dev/null
gosu postgres psql -h /tmp/pgsock -U postgres -d verify -X -q -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE migrator; CREATE ROLE app; CREATE ROLE vts_executor;" </dev/null >/dev/null
gosu postgres pg_restore -h /tmp/pgsock -U postgres -d verify \
    --no-owner --exit-on-error < /dev/stdin
tables="owner_auth_state owner_sessions audit_events trading_calendar collector_runs backup_runs schema_migrations instrument_catalog strategy_registry strategy_publications stock_universe stock_signal_snapshots live_journal_entries vts_control vts_account_snapshots vts_order_intents vts_order_legs"
for t in $tables; do
    exists="$(gosu postgres psql -h /tmp/pgsock -U postgres -d verify -X -q -At </dev/null \
        -c "SELECT to_regclass('public.$t') IS NOT NULL")"
    if [ "$exists" != "t" ]; then
        echo "missing table: $t" >&2
        exit 1
    fi
done
count="$(gosu postgres psql -h /tmp/pgsock -U postgres -d verify -X -q -At </dev/null \
    -c "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE'")"
if [ "$count" -ne 17 ]; then
    echo "expected 17 tables, found $count" >&2
    exit 1
fi
gosu postgres psql -h /tmp/pgsock -U postgres -d verify -X -q -At </dev/null \
    -c "SELECT count(*) FROM strategy_publications; SELECT count(*) FROM stock_universe; SELECT count(*) FROM vts_order_intents;" >/dev/null
EOS

openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 \
    -pass file:"$BACKUP_PASSPHRASE_FILE" -in "$PG_DUMP_ENC" \
    | docker run --rm --network none -i \
        --tmpfs /tmp:rw,mode=1777,size=512m \
        --entrypoint /bin/bash \
        "$PG_IMAGE" -c "$PG_VERIFY_SCRIPT"
PG_RESTORE_VERIFIED=true
log "tier 1 verified (pg.dump.enc sha256:${PG_SHA})"

# ---------------------------------------------------------------------------
# 2. Tier 2: hardlinked data mirror + atomic latest swap + manifest verify
# ---------------------------------------------------------------------------
ERROR_CODE=DATA_RSYNC_FAILED
mkdir -p "$STAGING"

RSYNC_ARGS=(-aH --delete)
if [ -e "$DATA_MIRROR/latest" ]; then
    PREV_LATEST="$(readlink -f "$DATA_MIRROR/latest")"
    RSYNC_ARGS+=(--link-dest="$DATA_MIRROR/latest")
fi

rsync "${RSYNC_ARGS[@]}" "$DATA_ROOT/" "$STAGING/"

ERROR_CODE=MANIFEST_VERIFY_FAILED
ln -sfn "sets/$SET_ID" "$DATA_MIRROR/latest.tmp"
mv -Tf "$DATA_MIRROR/latest.tmp" "$DATA_MIRROR/latest"
LATEST_SWAPPED=1

docker compose -f "$COMPOSE_FILE" --profile collector run --rm \
    -v "$DATA_MIRROR/latest:/verify-data:ro" \
    lagrange-collector verify-manifest --root /verify-data
FILES_VERIFIED=true
log "tier 2 verified (data-mirror/latest -> sets/${SET_ID})"

# Publish the completed backup set atomically.
touch "$WORK_DIR/.verified"
mv "$WORK_DIR" "$SET_DIR"
WORK_DIR=""
TOTAL_BYTES="$(backup_total_bytes)"

# ---------------------------------------------------------------------------
# 3. Record SUCCEEDED, then prune with a hard minimum floor of 7 verified sets
# ---------------------------------------------------------------------------
ERROR_CODE=BACKUP_RECORD_FAILED
ID_FILE="$(mktemp "$BACKUP_ROOT/.backup-id.XXXXXX")"
if ! record_run "SUCCEEDED" "sha256:$PG_SHA" true true \
    "$TOTAL_BYTES" "$FREE_BYTES" "" > "$ID_FILE"; then
    rm -f "$ID_FILE"
    die BACKUP_RECORD_FAILED
fi
BACKUP_ID="$(tr -d '\r\n' < "$ID_FILE")"
rm -f "$ID_FILE"
[ -n "$BACKUP_ID" ] || die BACKUP_RECORD_FAILED
FINALIZED=1
ERROR_CODE=""

prune_sets() {
    local now_epoch kept_verified=0 pruned=0
    local latest_target latest_set set set_path verified mtime age total_bytes
    local -a sets
    now_epoch="$(date +%s)"
    latest_target="$(readlink -f "$DATA_MIRROR/latest" 2>/dev/null || true)"
    latest_set=""
    if [ -n "$latest_target" ]; then
        latest_set="$(basename "$latest_target")"
    fi

    mapfile -t sets < <(find "$SETS_DIR" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort -r)

    for set in "${sets[@]}"; do
        case "$set" in
            [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9]) ;;
            *) continue ;;
        esac

        set_path="$SETS_DIR/$set"
        verified=0
        [ -f "$set_path/.verified" ] && verified=1

        # Always retain the newest MIN_KEEP_SETS verified sets.
        if [ "$verified" -eq 1 ] && [ "$kept_verified" -lt "$MIN_KEEP_SETS" ]; then
            kept_verified=$(( kept_verified + 1 ))
            continue
        fi

        mtime="$(stat -c %Y "$set_path")"
        age=$(( (now_epoch - mtime) / 86400 ))
        total_bytes="$(backup_total_bytes)"

        if [ "$age" -ge "$RETENTION_DAYS" ] || [ "$total_bytes" -gt "$MAX_TOTAL_BYTES" ]; then
            # Never remove the snapshot the latest symlink currently points to.
            if [ -n "$latest_set" ] && [ "$set" = "$latest_set" ]; then
                [ "$verified" -eq 1 ] && kept_verified=$(( kept_verified + 1 ))
                continue
            fi
            rm -rf "$set_path" "$DATA_MIRROR/sets/$set"
            pruned=$(( pruned + 1 ))
            continue
        fi

        [ "$verified" -eq 1 ] && kept_verified=$(( kept_verified + 1 ))
    done

    PRUNED_SETS="$pruned"
    if [ "$(backup_total_bytes)" -gt "$MAX_TOTAL_BYTES" ]; then
        PRUNE_FLOOR_HIT=1
        log "WARN: backup store still exceeds ${MAX_TOTAL_BYTES} bytes; kept minimum ${MIN_KEEP_SETS} verified sets"
    fi
}

if ! prune_sets; then
    log "WARN: prune failed; keeping existing sets"
    PRUNED_SETS=0
fi

if ! psql_exec \
    -v backup_id="$BACKUP_ID" \
    -v pruned="$PRUNED_SETS" \
    -v floor_hit="$PRUNE_FLOOR_HIT" <<'SQL'
UPDATE backup_runs
SET pruned_sets = :'pruned'::int,
    error_code = CASE
        WHEN :'floor_hit' = '1' THEN 'PRUNE_MIN_SETS_FLOOR'
        ELSE error_code
    END
WHERE backup_id = :'backup_id'::uuid;
SQL
then
    log "WARN: failed to update backup_runs prune fields for ${BACKUP_ID}"
fi

log "backup SUCCEEDED: set=${SET_ID} backup_id=${BACKUP_ID} pruned=${PRUNED_SETS} total_bytes=${TOTAL_BYTES}"
