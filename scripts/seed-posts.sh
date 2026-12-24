#!/usr/bin/env bash
# Post N mixed messages (plain, Markdown, code, emoji) as admin to a channel
# of the `test` team on the local test server. Test-only credentials.
# Usage: scripts/seed-posts.sh <channel-name> <n>
set -euo pipefail

CHANNEL=${1:?usage: seed-posts.sh <channel-name> <n>}
COUNT=${2:?usage: seed-posts.sh <channel-name> <n>}

# Reuse the test credentials and endpoint defined in test-server.sh.
eval "$(sed -n '/^URL=/p;/^ADMIN_USER=/p;/^ADMIN_PASS=/p;/^TEAM=/p;/^API=/p' "$(dirname "$0")/test-server.sh")"

json_field() { python3 -I -c 'import sys,json;print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }

token=$(curl -si -X POST "$API/users/login" \
  -d "$(python3 -I -c 'import json,sys;print(json.dumps({"login_id":sys.argv[1],"password":sys.argv[2]}))' "$ADMIN_USER" "$ADMIN_PASS")" \
  | grep -i '^token:' | tr -d '\r' | awk '{print $2}')
[ -n "$token" ] || { echo "login failed" >&2; exit 1; }
auth=(-H "Authorization: Bearer $token")

channel_id=$(curl -sf "${auth[@]}" "$API/teams/name/$TEAM/channels/name/$CHANNEL" | json_field id)

python3 -I - "$COUNT" <<'PY' | while IFS= read -r body; do
import json, sys
n = int(sys.argv[1])
kinds = [
    "Plain message number {i}: nothing fancy here, just some words to wrap around.",
    "**Bold {i}**, _italic_, ~~struck~~ and `inline code`.\nA second line with a [link](https://example.com).",
    "Some code ({i}):\n```rust\nfn main() {{\n    let x = {i};\n    println!(\"{{x}}\");\n}}\n```",
    "Emoji time :smile: :tada: :rocket: {i}",
    "> quoted text {i}\n\n- one\n- two\n- three",
    ":smile: :tada:",
]
for i in range(1, n + 1):
    print(json.dumps(kinds[i % len(kinds)].format(i=i)))
PY
  # `body` is a JSON string; wrap it with the channel id.
  payload=$(python3 -I -c 'import json,sys;print(json.dumps({"channel_id":sys.argv[1],"message":json.loads(sys.argv[2])}))' "$channel_id" "$body")
  curl -sf -o /dev/null -X POST "${auth[@]}" "$API/posts" -d "$payload"
done
echo "seeded $COUNT posts into $CHANNEL"
