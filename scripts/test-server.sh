#!/usr/bin/env bash
# Start/stop a local Mattermost 11.4 test server with seeded test users.
# Test-only credentials; never use against a real server.
set -euo pipefail

NAME=mm-test
IMAGE=mattermost/mattermost-preview:11.4.0
URL=http://localhost:8065
ADMIN_USER=admin
ADMIN_PASS='Admin-Passw0rd!'
ALICE_USER=alice
ALICE_PASS='Alice-Passw0rd!'
MFA_USER=mfauser
MFA_PASS='Mfa-Passw0rd!!'
TEAM=test
API="$URL/api/v4"

mmctl() { docker exec "$NAME" mmctl --local "$@"; }

# Seed a user with TOTP MFA active (used by the live MFA-required test).
seed_mfa() {
  mmctl config set ServiceSettings.EnableMultifactorAuthentication true >/dev/null
  mmctl user create --username "$MFA_USER" --email mfa@example.com \
    --password "$MFA_PASS" >/dev/null 2>&1 || true
  mmctl team users add "$TEAM" "$MFA_USER" >/dev/null 2>&1 || true
  local resp token uid secret code
  resp=$(curl -si -X POST "$API/users/login" \
    -d "{\"login_id\":\"$MFA_USER\",\"password\":\"$MFA_PASS\"}")
  # Already active: login without a token is rejected, so there is nothing to do.
  case "$resp" in HTTP/*" 200"*) ;; *) return 0 ;; esac
  token=$(printf '%s' "$resp" | grep -i '^token:' | tr -d '\r' | awk '{print $2}')
  uid=$(printf '%s' "$resp" | tail -1 | python3 -c 'import sys,json;print(json.load(sys.stdin)["id"])')
  secret=$(curl -s -X POST "$API/users/$uid/mfa/generate" -H "Authorization: Bearer $token" \
    | python3 -c 'import sys,json;print(json.load(sys.stdin)["secret"])')
  code=$(python3 -I - "$secret" <<'PY'
import sys, base64, hmac, hashlib, struct, time
k = base64.b32decode(sys.argv[1].upper() + "=" * (-len(sys.argv[1]) % 8))
h = hmac.new(k, struct.pack(">Q", int(time.time()) // 30), hashlib.sha1).digest()
o = h[-1] & 15
print("%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 10**6))
PY
)
  curl -s -X PUT "$API/users/$uid/mfa" -H "Authorization: Bearer $token" \
    -d "{\"activate\":true,\"code\":\"$code\"}" >/dev/null
}

up() {
  if ! docker ps -a --format '{{.Names}}' | grep -qx "$NAME"; then
    docker run -d --name "$NAME" -p 8065:8065 \
      -e MM_SERVICESETTINGS_ENABLELOCALMODE=true \
      "$IMAGE" >/dev/null
  elif ! docker ps --format '{{.Names}}' | grep -qx "$NAME"; then
    docker start "$NAME" >/dev/null
  fi

  echo "waiting for $URL ..."
  for _ in $(seq 1 120); do
    if [ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/v4/system/ping" || true)" = 200 ]; then
      break
    fi
    sleep 3
  done
  [ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/v4/system/ping" || true)" = 200 ] \
    || { echo "server did not become ready" >&2; exit 1; }

  # Idempotent seeding: ignore "already exists" failures.
  mmctl user create --username "$ADMIN_USER" --email admin@example.com \
    --password "$ADMIN_PASS" --system-admin >/dev/null 2>&1 || true
  mmctl user create --username "$ALICE_USER" --email alice@example.com \
    --password "$ALICE_PASS" >/dev/null 2>&1 || true
  mmctl team create --name "$TEAM" --display-name "Test" >/dev/null 2>&1 || true
  mmctl team users add "$TEAM" "$ADMIN_USER" "$ALICE_USER" >/dev/null 2>&1 || true
  seed_mfa
  echo "ready: $URL (users: $ADMIN_USER, $ALICE_USER, $MFA_USER; team: $TEAM)"
}

down() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
}

case "${1:-}" in
  up) up ;;
  down) down ;;
  *) echo "usage: $0 up|down" >&2; exit 2 ;;
esac
