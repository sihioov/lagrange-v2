#!/usr/bin/env bash
# Lagrange v2 — idempotent database role bootstrap and initial migration.
#
# Creates/updates the three least-privilege roles (migrator, app, vts_executor)
# with passwords read from Docker secret files, makes migrator the owner of the
# public schema, then applies crates/lagrange-store/migrations/0001_init.sql as
# migrator (skipped if the schema is already present).
#
# Passwords are read from files and streamed to psql over stdin; they are never
# printed, logged, or placed in a process argument list.
#
# Prerequisites:
#   docker compose -f deploy/compose.yml up -d postgres
#   Secret files under ${LAGRANGE_SECRETS_DIR:-/etc/lagrange-v2/secrets}:
#     pg_superuser_password (consumed by postgres),
#     db_migrator_password, db_app_password, db_vts_password.
#
# Usage:
#   deploy/scripts/bootstrap-db-roles.sh

set -Eeuo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"

COMPOSE_FILE="${COMPOSE_FILE:-$REPO_ROOT/deploy/compose.yml}"
SECRETS_DIR="${LAGRANGE_SECRETS_DIR:-/etc/lagrange-v2/secrets}"
MIGRATION_FILE="${MIGRATION_FILE:-$REPO_ROOT/crates/lagrange-store/migrations/0001_init.sql}"
DB_NAME="lagrange_v2"

die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

[ -f "$COMPOSE_FILE" ] || die "compose file not found: $COMPOSE_FILE"
[ -f "$MIGRATION_FILE" ] || die "migration file not found: $MIGRATION_FILE"

read_secret() {
    local name="$1"
    local path="$SECRETS_DIR/$name"
    [ -r "$path" ] || die "secret file not readable: $path"
    local value
    value="$(<"$path")"
    value="${value%$'\r'}"
    [ -n "$value" ] || die "secret file is empty: $path"
    case "$value" in
        *$'\n'*|*$'\r'*) die "secret file contains a newline: $path" ;;
    esac
    printf '%s' "$value"
}

sql_literal() {
    # Escape single quotes for a standard SQL string literal.
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/''/g")"
}

MIGRATOR_PW="$(read_secret db_migrator_password)"
APP_PW="$(read_secret db_app_password)"
VTS_PW="$(read_secret db_vts_password)"

MIGRATOR_LIT="$(sql_literal "$MIGRATOR_PW")"
APP_LIT="$(sql_literal "$APP_PW")"
VTS_LIT="$(sql_literal "$VTS_PW")"
unset MIGRATOR_PW APP_PW VTS_PW

compose_psql() {
    local user="$1"
    shift
    docker compose -f "$COMPOSE_FILE" exec -T postgres \
        psql -U "$user" -d "$DB_NAME" -X -q -v ON_ERROR_STOP=1 "$@"
}

# Wait for the postgres service to accept connections (bounded).
ready=0
for _ in $(seq 1 30); do
    if docker compose -f "$COMPOSE_FILE" exec -T postgres \
        pg_isready -U postgres -d "$DB_NAME" >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 1
done
[ "$ready" -eq 1 ] || die "postgres is not ready; start it with: docker compose -f $COMPOSE_FILE up -d postgres"

# Create or update the three roles. Passwords travel only over psql stdin.
{
    printf 'DO $bootstrap$\n'
    printf 'BEGIN\n'
    printf '  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = %s) THEN\n' "'migrator'"
    printf '    ALTER ROLE migrator WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$MIGRATOR_LIT"
    printf '  ELSE\n'
    printf '    CREATE ROLE migrator WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$MIGRATOR_LIT"
    printf '  END IF;\n'
    printf '  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = %s) THEN\n' "'app'"
    printf '    ALTER ROLE app WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$APP_LIT"
    printf '  ELSE\n'
    printf '    CREATE ROLE app WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$APP_LIT"
    printf '  END IF;\n'
    printf '  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = %s) THEN\n' "'vts_executor'"
    printf '    ALTER ROLE vts_executor WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$VTS_LIT"
    printf '  ELSE\n'
    printf '    CREATE ROLE vts_executor WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD %s;\n' "$VTS_LIT"
    printf '  END IF;\n'
    printf 'END\n'
    printf '$bootstrap$;\n'
    printf 'ALTER SCHEMA public OWNER TO migrator;\n'
    printf 'GRANT CONNECT ON DATABASE %s TO app, vts_executor;\n' "$DB_NAME"
} | compose_psql postgres

unset MIGRATOR_LIT APP_LIT VTS_LIT

applied="$(compose_psql postgres -At -c "SELECT to_regclass('public.owner_auth_state') IS NOT NULL")"
if [ "$applied" = "t" ]; then
    printf 'Schema already initialized; skipping %s\n' "$MIGRATION_FILE"
else
    # Local Unix-socket connections in the official postgres image use trust
    # auth, so migrator connects without putting a password in argv.
    compose_psql migrator -f - < "$MIGRATION_FILE"
    printf 'Applied %s as migrator\n' "$MIGRATION_FILE"
fi
