#!/usr/bin/env bash
# Run a headless Tileception instance for an agent. Mirror its screen as a
# tile on a stand-in desktop using handoff over localhost.
#
#   scripts/agent-screen/prototype.sh                Start the prototype and leave it running
#   scripts/agent-screen/prototype.sh --nested       Open the stand-in desktop in a window in your session
#   scripts/agent-screen/prototype.sh measure [RUNS]  Print a table of measurements (3 runs by default)
#
# Mirroring shares the clipboard, so the prototype uses a stand-in desktop.
# Programs on the agent's screen can still access your files and the network.
#
# TILECEPTION_BIN      the compositor (target/release/tileception, see `make build`)
# AGENT_SCREEN_SIZE    agent screen size (default 1920x1080). The desktop is always 1920x1080
# AGENT_SCREEN_X11     an X11 program that accepts typing (xterm)
# AGENT_SCREEN_BROWSER a Chromium-based browser (chromium)
# AGENT_SCREEN_SECONDS seconds per measurement (default 5)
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
[[ $runs =~ ^[1-9][0-9]*$ ]] || { echo "RUNS must be a positive integer (got $runs)" >&2; exit 2; }
[ -x "$BIN" ] || { echo "Cannot execute $BIN. Run make build or set TILECEPTION_BIN." >&2; exit 1; }
if [ $desktop = --nested ] && [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    echo "--nested needs a graphical session" >&2
    exit 1
fi

declare -A SOCKET
RUN="" TAG="" UNIT="" MEASURING=""

helper() {
    python3 "$HERE/measure.py" "$@"
}

# Stops both instances and their processes, then removes their files.
stop_all() {
    [ -n "$RUN" ] || return 0
    local left=0 number holder
    [ -z "$MEASURING" ] || kill "$MEASURING" 2>/dev/null || true
    # Record the Xwayland displays so we can remove stale sockets after shutdown.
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
    # Don't cross into the documents portal mount, which contains user files.
    rm -rf --one-file-system "$RUN"
    SOCKET=() RUN="" UNIT=""
    return $left
}
trap stop_all EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

# launch <name> <port> <peer's port> <passphrase> <flag>
# Start an instance with its own config, state, session bus and runtime directory.
# The accessibility bus and documents portal use fixed paths in the runtime
# directory. Each instance needs its own, separate from the user's session.
# Use a systemd user scope when available to track agent memory and stop the
# agent's processes together.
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
    # D-Bus services inherit the display settings here. Only the nested desktop
    # gets the user's display. Use the full Wayland socket path because the
    # instance has its own runtime directory.
    if [ "$flag" = --headless ]; then
        display=(-u WAYLAND_DISPLAY -u DISPLAY)
    elif [[ ${WAYLAND_DISPLAY:-} = [!/]* ]]; then
        display=(WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY")
    fi
    date +%s.%N >"$dir/started"
    # Tag processes for cleanup even if they leave the instance's process tree.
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
            echo "The $name instance failed to start. Startup log follows." >&2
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
    # Restrict the passphrase directory to the current user. Use /tmp because
    # TMPDIR may be too long for a socket path.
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
        # Run Python directly in the background so signals can interrupt the wait
        # and cleanup can stop Python itself.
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
The stand-in desktop shows the agent's screen as a tile.

MCP server for the agent (also in $RUN/mcp.json):

$(helper mcp-config "$BIN" "${SOCKET[agent]}" "$(cat "$RUN/agent/bus")" | tee "$RUN/mcp.json")

To open programs on the agent's screen, set these variables in the agent's shell.

  export WAYLAND_DISPLAY=${agent_display%.sock} DISPLAY=$agent_x11 XDG_RUNTIME_DIR='$RUN/agent/runtime' DBUS_SESSION_BUS_ADDRESS='$(cat "$RUN/agent/bus")'

Programs started from that shell stay outside the agent's scope and keep
running when it stops. Use this command to start a program within the scope.

  TILECEPTION_SOCKET=${SOCKET[agent]} $BIN msg spawn xterm

Take a screenshot of either screen.

  TILECEPTION_SOCKET=${SOCKET[desktop]} $BIN msg screenshot desktop.png
  TILECEPTION_SOCKET=${SOCKET[agent]} $BIN msg screenshot agent.png

Press Ctrl+C to stop both instances and their processes and remove their files.
INFO
# Until Ctrl+C, or until either instance ends.
while msg desktop handoff >/dev/null 2>&1 && msg agent handoff >/dev/null 2>&1; do
    sleep 2 &
    wait $!
done
echo "An instance stopped." >&2
exit 1
