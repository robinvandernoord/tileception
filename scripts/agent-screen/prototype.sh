#!/usr/bin/env bash
# Prototype: gives one agent a screen of its own, a headless Tileception, and
# shows it as a tile on a desktop through handoff's mirroring on localhost.
#
#   scripts/agent-screen/prototype.sh             start it and keep it running
#   scripts/agent-screen/prototype.sh --nested    the same, with the desktop in a window of your session
#   scripts/agent-screen/prototype.sh measure [RUNS]   measure it (3 runs) and print a table
#
# The desktop is a stand-in, not your real one: mirroring also shares the
# clipboard. This separates screens, it is not a sandbox: programs on the
# agent's screen still have your files and network access.
#
# TILECEPTION_BIN      the compositor (target/release/tileception, see `make build`)
# AGENT_SCREEN_SIZE    the agent's screen, 1920x1080 by default; the desktop is always 1920x1080
# AGENT_SCREEN_X11     an X11 program that accepts typing (xterm)
# AGENT_SCREEN_BROWSER a Chromium-based browser (chromium)
# AGENT_SCREEN_SECONDS how long each measurement lasts (5)
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
OUT=$ROOT/target/agent-screen
BIN=${TILECEPTION_BIN:-$ROOT/target/release/tileception}
export LC_NUMERIC=C

usage() {
    sed -n '2,/^set -euo/{/^set/d;s/^# \{0,1\}//;p}' "${BASH_SOURCE[0]}"
}

mode=show desktop=--headless runs=3
case "${1:-}" in
    "") ;;
    --nested) desktop=--nested ;;
    measure) mode=measure runs=${2:-3} ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
[[ $runs =~ ^[1-9][0-9]*$ ]] || { echo "RUNS must be a number of 1 or more, not $runs" >&2; exit 2; }
[ -x "$BIN" ] || { echo "$BIN is missing: run make build, or set TILECEPTION_BIN" >&2; exit 1; }
if [ $desktop = --nested ] && [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    echo "--nested needs a graphical session" >&2
    exit 1
fi

declare -A SOCKET
RUN="" TAG="" UNIT="" MEASURING=""

helper() {
    python3 "$HERE/measure.py" "$@"
}

# Ends both instances and everything started in them, and removes their files.
stop_all() {
    [ -n "$RUN" ] || return 0
    local left=0 number holder
    [ -z "$MEASURING" ] || kill "$MEASURING" 2>/dev/null || true
    # Xwayland's displays, whose sockets outlive an instance that is ended.
    local displays
    displays=$(sed -n 's/.*Xwayland ready on DISPLAY=:\([0-9]*\).*/\1/p' "$RUN"/*/log 2>/dev/null || true)
    [ -z "$UNIT" ] || systemctl --user stop "$UNIT" 2>/dev/null || true
    helper stop "$TAG" || left=1
    for number in $displays; do
        holder=$(tr -d ' ' <"/tmp/.X$number-lock" 2>/dev/null || true)
        if [ -n "$holder" ] && ! kill -0 "$holder" 2>/dev/null; then
            rm -f "/tmp/.X$number-lock" "/tmp/.X11-unix/X$number"
        fi
    done
    # The documents portal mounts a folder in here whose files are real ones.
    rm -rf --one-file-system "$RUN"
    SOCKET=() RUN="" UNIT=""
    return $left
}
trap stop_all EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

# launch <name> <port> <peer's port> <passphrase> <flag>: an instance with its
# own config, state, session bus and runtime directory. The accessibility bus
# and documents portal have fixed paths in that directory, so the two cannot
# share one, nor use your session's. The agent's gets a systemd scope when there
# is a user systemd, for its memory and for stopping it as a whole.
launch() {
    local name=$1 port=$2 peer=$3 phrase=$4 flag=$5
    local dir=$RUN/$name scope=() display=()
    mkdir -p "$dir/config/tileception" "$dir/state" "$dir/runtime"
    cat >"$dir/config/tileception/config.toml" <<TOML
[general]
welcome = false

[handoff]
enabled = true
passphrase = "$phrase"
name = "$name"
port = $port
discovery = false
peers = ["127.0.0.1:$peer"]
TOML
    if [ "$name" = agent ] && systemd-run --user --scope --quiet --collect -- true 2>/dev/null; then
        UNIT=$TAG.scope
        scope=(systemd-run --user --scope --quiet --collect --unit="$UNIT" --)
    fi
    # Programs that D-Bus starts take the display from here: only a nested
    # desktop knows your session's, by its full path as it gets another
    # runtime directory.
    if [ "$flag" = --headless ]; then
        display=(-u WAYLAND_DISPLAY -u DISPLAY)
    elif [[ ${WAYLAND_DISPLAY:-} = [!/]* ]]; then
        display=(WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY")
    fi
    date +%s.%N >"$dir/started"
    # The tag finds whatever is started here, wherever it ends up.
    # shellcheck disable=SC2016 # The inner shell expands these.
    setsid "${scope[@]}" env -u DBUS_SESSION_BUS_ADDRESS "${display[@]}" XDG_RUNTIME_DIR="$dir/runtime" \
        XDG_CONFIG_HOME="$dir/config" XDG_STATE_HOME="$dir/state" \
        TILECEPTION_HEADLESS_SIZE="$([ "$name" = agent ] && echo "$SIZE" || echo 1920x1080)" \
        AGENT_SCREEN_TAG="$TAG-$name" RUST_LOG=info,smithay=error NO_COLOR=1 \
        dbus-run-session -- sh -c '
            printf %s "$DBUS_SESSION_BUS_ADDRESS" >"$0/bus"
            export TILECEPTION_NOTIFICATION_BUS=$DBUS_SESSION_BUS_ADDRESS
            exec "$@"' "$dir" "$BIN" "$flag" >"$dir/log" 2>&1 </dev/null &
    local tries=0
    until SOCKET[$name]=$(sed -n 's/.*TILECEPTION_SOCKET=\([^ ]*\).*/\1/p' "$dir/log" 2>/dev/null) && [ -n "${SOCKET[$name]}" ]; do
        tries=$((tries + 1))
        if [ $tries -gt 1000 ] || ! kill -0 $! 2>/dev/null; then
            unset "SOCKET[$name]"
            echo "The $name did not start; its log:" >&2
            cat "$dir/log" >&2
            return 1
        fi
        sleep 0.01
    done
}

msg() {
    local name=$1
    shift
    TILECEPTION_SOCKET=${SOCKET[$name]} "$BIN" msg "$@"
}

start_all() {
    SIZE=${AGENT_SCREEN_SIZE:-1920x1080}
    # Only this user can read what is in here: it holds the passphrase. Not in
    # TMPDIR, whose path can be too long for a socket.
    umask 077
    RUN=$(mktemp -d /tmp/agent-screen.XXXXXX)
    TAG=$(basename "$RUN" | tr . -)
    local ports phrase
    ports=$(helper ports)
    phrase=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
    launch desktop "${ports% *}" "${ports#* }" "$phrase" "$desktop"
    launch agent "${ports#* }" "${ports% *}" "$phrase" --headless
}

if [ $mode = measure ]; then
    mkdir -p "$OUT"
    rm -f "$OUT"/run-*.json
    for ((number = 1; number <= runs; number++)); do
        echo "Run $number of $runs" >&2
        start_all
        # In the background, so that a signal is not held up until it is done,
        # and not through helper, whose subshell would take the kill instead.
        python3 "$HERE/measure.py" run --bin "$BIN" --dir "$RUN" --tag "$TAG" --unit "$UNIT" \
            --desktop "${SOCKET[desktop]}" --agent "${SOCKET[agent]}" --out "$OUT/run-$number.json" &
        MEASURING=$!
        wait "$MEASURING"
        MEASURING=""
        stop_all
    done
    helper report "$OUT"/run-*.json | tee "$OUT/report.md"
    exit
fi

start_all
helper link "$BIN" "${SOCKET[desktop]}" "${SOCKET[agent]}"
msg desktop handoff mirror agent >/dev/null
agent_display=${SOCKET[agent]##*/tileception-}
agent_x11=""
for _ in $(seq 100); do
    agent_x11=$(sed -n 's/.*Xwayland ready on DISPLAY=\(:[0-9]*\).*/\1/p' "$RUN/agent/log")
    [ -z "$agent_x11" ] || break
    sleep 0.1
done
cat <<INFO
The agent's screen is running and shown as a tile on the stand-in desktop.

MCP server for the agent (also in $RUN/mcp.json):

$(helper mcp-config "$BIN" "${SOCKET[agent]}" "$(cat "$RUN/agent/bus")" | tee "$RUN/mcp.json")

Programs the agent starts from its own shell open on its screen with:

  export WAYLAND_DISPLAY=${agent_display%.sock} DISPLAY=$agent_x11 XDG_RUNTIME_DIR='$RUN/agent/runtime' DBUS_SESSION_BUS_ADDRESS='$(cat "$RUN/agent/bus")'

Programs started that way are not in the agent's scope and are not stopped
with it. These are:

  TILECEPTION_SOCKET=${SOCKET[agent]} $BIN msg spawn xterm

Look at either screen with:

  TILECEPTION_SOCKET=${SOCKET[desktop]} $BIN msg screenshot desktop.png
  TILECEPTION_SOCKET=${SOCKET[agent]} $BIN msg screenshot agent.png

Ctrl+C stops everything and removes its files.
INFO
# Until Ctrl+C, or until either instance ends.
while msg desktop handoff >/dev/null 2>&1 && msg agent handoff >/dev/null 2>&1; do
    sleep 2 &
    wait $!
done
echo "An instance stopped." >&2
exit 1
