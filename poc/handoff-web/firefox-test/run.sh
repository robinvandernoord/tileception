#!/bin/bash
# Runs the Firefox WebTransport test once in headless Firefox with a fresh
# profile, and prints what the page reported. See README.md in this folder.
#
#   run.sh <hosts> [extra user.js lines] [SQL to run on permissions.sqlite]
#
# Example, making the local page count as a public site:
#   run.sh 127.0.0.1,192.168.1.20 'user_pref("network.lna.address_space.public.override", "127.0.0.1:8766");'
#
# The handoff-web-poc server must already be running (UDP 4433). Port 8766 is
# used for the page. Never touches your own Firefox profile.
set -euo pipefail
hosts=${1:?usage: run.sh <hosts> [prefs] [sql]}
prefs=${2:-}
sql=${3:-}
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
profile=$work/profile
mkdir -p "$profile"
cat > "$profile/user.js" <<'EOF'
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
EOF
printf '%s\n' "$prefs" >> "$profile/user.js"

# Serve the whole proof of concept folder, so the page can import ../public/hashes.js.
python3 -m http.server 8766 --bind 127.0.0.1 --directory "$here/.." > "$work/http.log" 2>&1 &
server=$!
trap 'kill $server 2>/dev/null; rm -rf "$work"' EXIT
sleep 1

if [ -n "$sql" ]; then
    # Let Firefox create permissions.sqlite first, then change it.
    timeout 20 firefox --headless --no-remote --profile "$profile" about:blank > /dev/null 2>&1 || true
    sqlite3 "$profile/permissions.sqlite" "$sql"
fi

timeout 30 firefox --headless --no-remote --profile "$profile" "http://127.0.0.1:8766/firefox-test/#hosts=$hosts" > "$work/firefox.log" 2>&1 || true

python3 -I -c '
import sys, urllib.parse
for line in open(sys.argv[1]):
    if "/report?" in line:
        print(urllib.parse.unquote(line.split("/report?")[1].split("&")[0]))
' "$work/http.log"
