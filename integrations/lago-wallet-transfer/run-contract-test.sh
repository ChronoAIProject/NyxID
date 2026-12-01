#!/usr/bin/env bash
set -euo pipefail

# The image is pinned in Dockerfile.test. This runner creates a fresh,
# non-published PostgreSQL and Redis fixture on a private Docker network.
cd "$(dirname "$0")"
fixture="nyxid-wallet-contract-$(openssl rand -hex 5)"
image="${fixture}:local"
database="${fixture}-db"
redis="${fixture}-redis"
server="${fixture}-api"
bridge_dir=""
secret="$(openssl rand -hex 24)"
rsa="$(openssl genrsa 2048 2>/dev/null | base64 | tr -d '\n')"
secret_key_base="$(openssl rand -hex 64)"
primary_key="$(openssl rand -hex 32)"
deterministic_key="$(openssl rand -hex 32)"
salt="$(openssl rand -hex 32)"
cleanup() {
  docker rm -f "$database" "$redis" "$server" >/dev/null 2>&1 || true
  docker network rm "$fixture" >/dev/null 2>&1 || true
  docker image rm "$image" >/dev/null 2>&1 || true
  if [[ -n "$bridge_dir" ]]; then rm -rf "$bridge_dir"; fi
}
trap cleanup EXIT

docker build -f Dockerfile.test -t "$image" .
docker network create "$fixture" >/dev/null
docker run -d --rm --name "$database" --network "$fixture" \
  -e POSTGRES_USER=fixture -e POSTGRES_DB=fixture -e "POSTGRES_PASSWORD=$secret" \
  getlago/postgres-partman:15.0-alpine >/dev/null
docker run -d --rm --name "$redis" --network "$fixture" redis:7-alpine >/dev/null
for _ in $(seq 1 60); do
  if docker exec "$database" pg_isready -U fixture -d fixture >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
docker exec "$database" pg_isready -U fixture -d fixture

lago_fixture() {
  docker run --rm --network "$fixture" \
    -e "DATABASE_URL=postgresql://fixture:$secret@$database:5432/fixture" \
    -e "REDIS_URL=redis://$redis:6379" -e "LAGO_REDIS_CACHE_URL=redis://$redis:6379" \
    -e RAILS_ENV=production -e LAGO_DISABLE_SEGMENT=true -e LAGO_DISABLE_SCHEMA_DUMP=true \
    -e "LAGO_RSA_PRIVATE_KEY=$rsa" -e "SECRET_KEY_BASE=$secret_key_base" \
    -e "LAGO_ENCRYPTION_PRIMARY_KEY=$primary_key" \
    -e "LAGO_ENCRYPTION_DETERMINISTIC_KEY=$deterministic_key" \
    -e "LAGO_ENCRYPTION_KEY_DERIVATION_SALT=$salt" \
    "$image" "$@"
}
lago_fixture bundle exec rails db:migrate
lago_fixture bundle exec rails runner /app/contract_test.rb

# Pass an already compiled NyxID server test executable to exercise the real
# Rust HTTP adapter against a localhost-only Rails server in this fixture.
if [[ -n "${NYXID_PROVIDER_BRIDGE_BINARY:-}" ]]; then
  bridge_dir="$(mktemp -d "${TMPDIR:-/tmp}/nyxid-wallet-contract.XXXXXX")"
  chmod 700 "$bridge_dir"
  docker run --rm --network "$fixture" \
    -v "$bridge_dir:/bridge" -v "$PWD/bridge_fixture.rb:/app/bridge_fixture.rb:ro" \
    -e "DATABASE_URL=postgresql://fixture:$secret@$database:5432/fixture" \
    -e "REDIS_URL=redis://$redis:6379" -e "LAGO_REDIS_CACHE_URL=redis://$redis:6379" \
    -e RAILS_ENV=production -e LAGO_DISABLE_SEGMENT=true \
    -e "LAGO_RSA_PRIVATE_KEY=$rsa" -e "SECRET_KEY_BASE=$secret_key_base" \
    -e "LAGO_ENCRYPTION_PRIMARY_KEY=$primary_key" -e "LAGO_ENCRYPTION_DETERMINISTIC_KEY=$deterministic_key" \
    -e "LAGO_ENCRYPTION_KEY_DERIVATION_SALT=$salt" \
    "$image" bundle exec rails runner /app/bridge_fixture.rb
  docker run --rm -d --name "$server" --network "$fixture" -p 127.0.0.1::3000 \
    -e "DATABASE_URL=postgresql://fixture:$secret@$database:5432/fixture" \
    -e "REDIS_URL=redis://$redis:6379" -e "LAGO_REDIS_CACHE_URL=redis://$redis:6379" \
    -e RAILS_ENV=production -e LAGO_DISABLE_SEGMENT=true \
    -e "LAGO_RSA_PRIVATE_KEY=$rsa" -e "SECRET_KEY_BASE=$secret_key_base" \
    -e "LAGO_ENCRYPTION_PRIMARY_KEY=$primary_key" -e "LAGO_ENCRYPTION_DETERMINISTIC_KEY=$deterministic_key" \
    -e "LAGO_ENCRYPTION_KEY_DERIVATION_SALT=$salt" \
    "$image" bundle exec rails server -b 0.0.0.0 -p 3000 >/dev/null
  port="$(docker port "$server" 3000/tcp | awk -F: 'NR == 1 {print $NF}')"
  for _ in $(seq 1 60); do
    if curl -s -o /dev/null "http://127.0.0.1:$port/api/v1/wallet_transfers"; then break; fi
    sleep 1
  done
  bridge_output="$(NYXID_PROVIDER_BRIDGE_FIXTURE="$bridge_dir/fixture.json" \
  NYXID_PROVIDER_BRIDGE_URL="http://127.0.0.1:$port" \
  "$NYXID_PROVIDER_BRIDGE_BINARY" services::billing::lago_client::tests::real_provider_bridge --ignored --exact 2>&1)" || {
    printf '%s\n' "$bridge_output"
    exit 1
  }
  printf '%s\n' "$bridge_output"
  if [[ "$bridge_output" != *"test result: ok. 1 passed;"* ]]; then
    printf '%s\n' 'Expected exactly one passing Rust provider bridge test' >&2
    exit 1
  fi
fi
