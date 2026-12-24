#!/usr/bin/env bash
# Post N mixed messages (plain, Markdown, code, emoji) as admin to a channel
# of the `test` team on the local test server, then optionally K posts that
# each carry one generated PNG attachment (sizes cycle through 1600x1200,
# 800x600, 1200x1600 and 640x480). Test-only credentials.
# Usage: scripts/seed-posts.sh <channel-name> <n> [--images <k>]
set -euo pipefail

usage="usage: seed-posts.sh <channel-name> <n> [--images <k>]"
CHANNEL=${1:?$usage}
COUNT=${2:?$usage}
IMAGES=0
if [ $# -gt 2 ]; then
  [ "$3" = "--images" ] && [ $# -eq 4 ] || { echo "$usage" >&2; exit 2; }
  IMAGES=$4
fi
case "$COUNT$IMAGES" in *[!0-9]*) echo "$usage" >&2; exit 2 ;; esac

# Reuse the test credentials and endpoint defined in test-server.sh.
eval "$(sed -n '/^URL=/p;/^ADMIN_USER=/p;/^ADMIN_PASS=/p;/^TEAM=/p;/^API=/p' "$(dirname "$0")/test-server.sh")"

json_field() { python3 -I -c 'import sys,json;print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }

# Secrets stay out of every argv (visible to all users in `ps`): the login
# body goes to curl on stdin, the token header through a mode-600 file.
umask 077
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

login=$(ADMIN_USER=$ADMIN_USER ADMIN_PASS=$ADMIN_PASS python3 -I -c \
  'import json,os;print(json.dumps({"login_id":os.environ["ADMIN_USER"],"password":os.environ["ADMIN_PASS"]}))' \
  | curl -sS -i -X POST "$API/users/login" --data @-) \
  || { echo "login failed: could not reach $API" >&2; exit 1; }
token=$(printf '%s\n' "$login" | { grep -i '^token:' || true; } | tr -d '\r' | awk '{print $2}')
unset login
[ -n "$token" ] || { echo "login failed: no token in the response" >&2; exit 1; }
printf 'Authorization: Bearer %s\n' "$token" > "$tmp/auth"
auth=(-H "@$tmp/auth")

channel_id=$(curl -sSf "${auth[@]}" "$API/teams/name/$TEAM/channels/name/$CHANNEL" | json_field id)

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
  curl -sSf -o /dev/null -X POST "${auth[@]}" "$API/posts" -d "$payload"
done
echo "seeded $COUNT posts into $CHANNEL"

[ "$IMAGES" -gt 0 ] || exit 0
# Writes img<i>.png files with a colour gradient (stdlib only: zlib + struct).
python3 -I - "$IMAGES" "$tmp" <<'PY' || { echo "PNG generation failed" >&2; exit 1; }
import os, struct, sys, zlib
k, out = int(sys.argv[1]), sys.argv[2]
sizes = [(1600, 1200), (800, 600), (1200, 1600), (640, 480)]
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
for i in range(1, k + 1):
    w, h = sizes[(i - 1) % len(sizes)]
    rows = bytearray()
    for y in range(h):
        g = (y * 255 // h + i * 40) % 256
        row = bytes(v for x in range(w) for v in (x * 255 // w, g, (x + y) % 256))
        rows += b"\x00" + row
    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(bytes(rows), 6))
           + chunk(b"IEND", b""))
    with open(os.path.join(out, f"img{i}.png"), "wb") as f:
        f.write(png)
PY
for i in $(seq 1 "$IMAGES"); do
  [ -s "$tmp/img$i.png" ] || { echo "PNG generation failed: img$i.png missing" >&2; exit 1; }
  file_id=$(curl -sSf "${auth[@]}" -X POST "$API/files" \
    --form-string "channel_id=$channel_id" -F "files=@$tmp/img$i.png" \
    | python3 -I -c 'import sys,json;print(json.load(sys.stdin)["file_infos"][0]["id"])')
  payload=$(python3 -I -c 'import json,sys;print(json.dumps({"channel_id":sys.argv[1],"message":"Image post "+sys.argv[3],"file_ids":[sys.argv[2]]}))' "$channel_id" "$file_id" "$i")
  curl -sSf -o /dev/null -X POST "${auth[@]}" "$API/posts" -d "$payload"
done
echo "seeded $IMAGES image posts into $CHANNEL"
