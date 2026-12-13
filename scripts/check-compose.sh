#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
unset TRON_HTTP_URL BASE_RPC_URL TRONVIA_API_KEY COINGECKO_DEMO_API_KEY \
  BASE_RPC_FALLBACKS TRON_RPC_FALLBACKS TRON_NETWORK USDT_CONTRACT_ADDRESS \
  CRABPAY_IMAGE CRABPAY_HTTP_BIND PUBLIC_BASE_URL APP_ENV COMPOSE_ENV_FILES

compose() { docker compose --env-file /dev/null -p "$project" -f "$manifest" "$@"; }
postgres() { compose exec -T postgres "$@"; }
sql() { postgres psql -X -U gateway -v ON_ERROR_STOP=1 -d "$@"; }

restore_upgrade() {
  local files=(migrations/*.sql)
  postgres createdb -U gateway baseline
  sql baseline -1 -f - < "${files[0]}"
  sql baseline -c "INSERT INTO merchants(id,name) VALUES ('fixture','Before upgrade')"
  postgres createdb -U gateway restored
  postgres pg_dump -U gateway -Fc baseline |
    postgres pg_restore -U gateway --exit-on-error --no-owner -d restored
  for file in "${files[@]:1}"; do
    sql restored -1 -f - < "$file"
  done
  test "$(sql restored -Atc "SELECT name FROM merchants WHERE id='fixture'")" = "Before upgrade"
  local tables="SELECT tablename FROM pg_tables WHERE schemaname='public' AND tablename <> '_sqlx_migrations' ORDER BY 1"
  local expected
  expected=$(sql gateway -Atc "$tables")
  test -n "$expected"
  test "$(sql restored -Atc "$tables")" = "$expected"
}

for manifest in docker-compose.sqlite.yml docker-compose.yml; do
  project="crabpay-check-$(python3 -c 'import secrets; print(secrets.token_hex(8))')"
  trap 'compose down --volumes' EXIT
  compose up --no-build -d --wait --wait-timeout 150
  curl -fsS http://127.0.0.1:8080/ready
  compose exec -T worker curl -fsS http://127.0.0.1:8081/ready
  curl -fsS http://127.0.0.1:8080/v1/pricing_currencies |
    python3 -c 'import json, sys; sys.exit(len(json.load(sys.stdin)["data"]) != 79)'
  if [[ "$manifest" == docker-compose.yml ]]; then restore_upgrade; fi
  compose down --volumes
  trap - EXIT
done
