"""Measures an agent's own screen, for prototype.sh, which runs this.

It drives the agent's instance as an agent would, through `tileception
computer-mcp`, and reads what the programs on it use from /proc: PSS for
memory, so that shared pages count once, and the DRM fdinfo counters for the
GPU where the driver has them. Only the standard library is needed.
"""

import argparse
import datetime
import json
import os
import pathlib
import platform
import re
import select
import shlex
import signal
import socket
import statistics
import subprocess
import sys
import time

TICKS = os.sysconf("SC_CLK_TCK")
PARTS = ["compositor", "Xwayland", "browser", "other"]
STATES = [
    ("idle", "Idle, not shown"),
    ("idle_shown", "Idle, shown"),
    ("browser", "Browser, still page, not shown"),
    ("browser_shown", "Browser, still page, shown"),
    ("moving", "Browser, moving page, not shown"),
    ("moving_shown", "Browser, moving page, shown"),
]

STILL_PAGE = """<!doctype html><meta charset=utf-8><title>Still page</title>
<body style="font: 20px sans-serif; margin: 3em; max-width: 40em">
<h1>Still page</h1><p>Nothing on this page moves by itself.</p>
<p><button onclick="document.title = 'Pressed page'">Press me</button></p>
""" + "<p>The quick brown fox jumps over the lazy dog, then rests for a while.</p>" * 12

# A picture the size of a small video, all of which changes each frame.
MOVING_PAGE = """<!doctype html><meta charset=utf-8><title>Moving page</title>
<body style="font: 20px sans-serif; margin: 3em"><h1>Moving page</h1>
<canvas width=640 height=360></canvas><script>
const canvas = document.querySelector("canvas"), context = canvas.getContext("2d");
function draw(now) {
  const fill = context.createLinearGradient(0, 0, 640, 360);
  for (let stop = 0; stop <= 6; stop++) fill.addColorStop(stop / 6, `hsl(${now / 10 + stop * 60} 80% 50%)`);
  context.fillStyle = fill;
  context.fillRect(0, 0, 640, 360);
  context.fillStyle = "white";
  context.fillRect(280 + 240 * Math.sin(now / 500), 140, 80, 80);
  requestAnimationFrame(draw);
}
requestAnimationFrame(draw);
</script>"""


# Processes


def read(path):
    try:
        return pathlib.Path(path).read_bytes()
    except OSError:
        return b""


def parents():
    found = {}
    for entry in os.scandir("/proc"):
        if entry.name.isdigit():
            # The name between the brackets may hold spaces and brackets.
            fields = read(f"{entry.path}/stat").rpartition(b")")[2].split()
            if fields and fields[0] != b"Z":
                found[int(entry.name)] = int(fields[1])
    return found


def tagged(tag):
    """The processes started in the instances whose tag starts with `tag`.

    A process can leave its parent, and Chromium's overwrite their
    environment, so either one, the tag or a tagged ancestor, is enough.
    """
    tree = parents()
    mark = f"AGENT_SCREEN_TAG={tag}".encode()
    found = {pid for pid in tree if any(line.startswith(mark) for line in read(f"/proc/{pid}/environ").split(b"\0"))}
    while more := {pid for pid, parent in tree.items() if parent in found} - found:
        found |= more
    return found


def stop(tag):
    """Ends everything tagged. Whether nothing is left."""
    known = set()
    for number, seconds in [(signal.SIGTERM, 5), (signal.SIGKILL, 5)]:
        deadline = time.monotonic() + seconds
        told = set()
        while time.monotonic() < deadline:
            # A child whose tagged parent just ended is only known from before.
            known = (known & parents().keys()) | tagged(tag)
            if not known:
                return True
            for pid in known - told:
                try:
                    os.kill(pid, number)
                except ProcessLookupError:
                    pass
            told |= known
            time.sleep(0.05)
    print(f"Still running: {sorted(known)}", file=sys.stderr)
    return False


def part(pid):
    name = os.path.basename(read(f"/proc/{pid}/cmdline").split(b"\0")[0].decode(errors="replace").split(" ")[0])
    if name == "tileception":
        return "compositor"
    if name == "Xwayland":
        return "Xwayland"
    if re.match(r"chrom|google-chrome|brave|vivaldi|microsoft-edge|msedge", name):
        return "browser"
    return "other"


# Figures


def pss(pid):
    found = re.search(rb"^Pss:\s+(\d+) kB", read(f"/proc/{pid}/smaps_rollup"), re.M)
    return int(found[1]) * 1024 if found else None


def cpu_seconds(pid):
    fields = read(f"/proc/{pid}/stat").rpartition(b")")[2].split()
    return (int(fields[11]) + int(fields[12])) / TICKS if fields else 0.0


def gpu(pids):
    """Driver, busy seconds, bytes and part of each DRM client.

    The seconds or the bytes are None where the descriptor does not have them.
    """
    clients = {}
    for pid in pids:
        try:
            files = os.listdir(f"/proc/{pid}/fdinfo")
        except OSError:
            continue
        for file in files:
            text = read(f"/proc/{pid}/fdinfo/{file}").decode(errors="replace")
            values = dict(line.split(":", 1) for line in text.splitlines() if line.startswith("drm-"))
            # Several descriptors, and several processes, can share a client.
            client = values.get("drm-client-id", "").strip()
            if not client:
                continue
            engines = [int(v.split()[0]) for k, v in values.items() if re.match(r"drm-engine-(?!capacity)", k)]
            busy = sum(engines) / 1e9 if engines else None
            # Drivers give either name; drm-memory is the older one.
            units = {"KiB": 1024, "MiB": 1024**2}
            memory = {}
            for key, value in values.items():
                if found := re.match(r"drm-(memory|resident)-(.+)", key):
                    number, unit = (value.split() + [""])[:2]
                    memory.setdefault(found[2], {})[found[1]] = int(number) * units.get(unit, 1)
            held = sum(kinds.get("resident", kinds.get("memory")) for kinds in memory.values()) if memory else None
            driver = values.get("drm-driver", "").strip()
            clients[values.get("drm-pdev", ""), client] = (driver, busy, held, part(pid))
    return clients


def counted(clients, field):
    """Whether every driver in use has this figure, so that its sum is whole.

    One client that has it is enough: amdgpu leaves out the engines that a
    client did not use yet.
    """
    drivers = {client[0] for client in clients.values()}
    return bool(drivers) and drivers == {client[0] for client in clients.values() if client[field] is not None}


def scope_memory(unit):
    if not unit:
        return None
    shown = subprocess.run(
        ["systemctl", "--user", "show", "-p", "ControlGroup", "--value", unit], capture_output=True, text=True
    )
    value = read(f"/sys/fs/cgroup{shown.stdout.strip()}/memory.current").strip()
    return int(value) if value and shown.stdout.strip() else None


def sent_bytes(ports):
    """What the two instances have sent each other over handoff."""
    # Either one may have made the connection, to the port of the other.
    filters = " or ".join(f"sport = :{port} or dport = :{port}" for port in ports)
    try:
        listing = subprocess.run(
            ["ss", "-tinH", "state", "established", f"( {filters} )"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    # Each connection is listed from both of its ends, both of them here, so
    # all that was sent is all traffic between the two, in both directions.
    return sum(int(number) for number in re.findall(r"bytes_sent:(\d+)", listing))


def usage(tag):
    """What an instance has used until now: CPU seconds and GPU clients."""
    pids = tagged(tag)
    return {pid: cpu_seconds(pid) for pid in pids}, gpu(pids)


def sample(tags, unit, ports, seconds):
    """What each instance uses over the same seconds."""
    before = {side: usage(tag) for side, tag in tags.items()}
    traffic, begun = sent_bytes(ports), time.monotonic()
    time.sleep(seconds)
    spent, traffic_after = time.monotonic() - begun, sent_bytes(ports)
    after = {side: usage(tag) for side, tag in tags.items()}
    result = {side: compare(before[side], after[side], spent) for side in tags}
    result["traffic"] = None if traffic is None or traffic_after is None else (traffic_after - traffic) / spent
    result["scope_memory"] = scope_memory(unit)
    return result


def compare(before, after, spent):
    (cpu, drawing), (cpu_after, drawing_after) = before, after
    result = {
        "memory": dict.fromkeys(PARTS, 0),
        "cpu": dict.fromkeys(PARTS, 0.0),
        "gpu": None,
        "gpu_memory": None,
        "processes": len(cpu_after),
        "unread": 0,
    }
    for pid, used in cpu_after.items():
        name, memory = part(pid), pss(pid)
        if memory is None:
            # Chromium's sandboxed processes may hide it.
            result["unread"] += 1
        result["memory"][name] += memory or 0
        result["cpu"][name] += (used - cpu.get(pid, 0.0)) / spent * 100
    if counted(drawing_after, 1):
        result["gpu"] = dict.fromkeys(PARTS, 0.0)
        for client, (_, busy, _, name) in drawing_after.items():
            busy_before = drawing[client][1] if client in drawing else None
            result["gpu"][name] += ((busy or 0.0) - (busy_before or 0.0)) / spent * 100
    if counted(drawing_after, 2):
        result["gpu_memory"] = dict.fromkeys(PARTS, 0)
        for _, _, held, name in drawing_after.values():
            result["gpu_memory"][name] += held or 0
    return result


# Driving it


class Mcp:
    """An agent's side of `tileception computer-mcp`."""

    def __init__(self, binary, environment):
        self.process = subprocess.Popen(
            [binary, "computer-mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=os.environ | environment
        )
        self.count = 0
        self.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "measure"}})

    def ask(self, method, params, limit=60):
        self.count += 1
        request = {"jsonrpc": "2.0", "id": self.count, "method": method, "params": params}
        self.process.stdin.write(json.dumps(request).encode() + b"\n")
        self.process.stdin.flush()
        if not select.select([self.process.stdout], [], [], limit)[0]:
            raise TimeoutError(f"computer-mcp did not answer {method} within {limit} s")
        answer = json.loads(self.process.stdout.readline())
        if "error" in answer:
            raise RuntimeError(answer["error"])
        return answer["result"]

    def tool(self, name, **arguments):
        """The text of a tool's answer."""
        result = self.ask("tools/call", {"name": name, "arguments": arguments})
        text = "\n".join(item["text"] for item in result["content"] if item["type"] == "text")
        if result.get("isError"):
            raise RuntimeError(f"{name}: {text}")
        return text

    def act(self, *actions):
        text = self.tool("act", actions=list(actions))
        if not text.startswith(f"Ran {len(actions)} of {len(actions)} actions"):
            raise RuntimeError(f"act: {text}")
        return text

    def close(self):
        self.process.stdin.close()
        self.process.wait(10)


def wait_until(what, check, limit=30):
    deadline = time.monotonic() + limit
    while not (found := check()):
        if time.monotonic() > deadline:
            raise TimeoutError(f"{what}: not within {limit} s")
        time.sleep(0.02)
    return found


def logged(path, pattern):
    """When the instance logged a line with this pattern, in seconds since 1970."""
    for line in path.read_text(errors="replace").splitlines():
        if re.search(pattern, line) and (stamp := re.search(r"\d{4}-\d\d-\d\dT[\d:.]+Z", line)):
            return datetime.datetime.fromisoformat(stamp[0].replace("Z", "+00:00")).timestamp()
    return None


def msg(binary, target, *words):
    """`tileception msg` to that instance only."""
    done = subprocess.run(
        [binary, "msg", *words],
        env=os.environ | {"TILECEPTION_SOCKET": target},
        capture_output=True,
        text=True,
        check=False,
    )
    if done.returncode or done.stdout.startswith("error: "):
        raise RuntimeError(f"msg {' '.join(words)}: {done.stdout}{done.stderr}")
    return done.stdout


def link(binary, desktop, agent):
    """Waits until the two found each other. Their screens are not placed side
    by side: the card that asks where the other is would cover both, and the
    agent's pointer could leave its screen. Mirroring works without."""
    ends = [(desktop, "agent"), (agent, "desktop")]
    wait_until(
        "the link between the two",
        lambda: all(re.search(f"^{peer} ", msg(binary, end, "handoff"), re.M) for end, peer in ends),
    )
    for end, peer in ends:
        msg(binary, end, "handoff", "dismiss", peer)


def run(options):
    folder = pathlib.Path(options.dir)
    agent_tag, desktop_tag = f"{options.tag}-agent", f"{options.tag}-desktop"
    started = float((folder / "agent/started").read_text())
    log = folder / "agent/log"
    seconds = float(os.environ.get("AGENT_SCREEN_SECONDS", "5"))
    x11 = os.environ.get("AGENT_SCREEN_X11", "xterm")
    browser = os.environ.get("AGENT_SCREEN_BROWSER", "chromium")
    ports = [
        re.search(r"^port = (\d+)", (folder / side / "config/tileception/config.toml").read_text(), re.M)[1]
        for side in ["agent", "desktop"]
    ]

    agent = Mcp(
        options.bin,
        {"TILECEPTION_SOCKET": options.agent, "DBUS_SESSION_BUS_ADDRESS": (folder / "agent/bus").read_text()},
    )
    agent.tool("observe")
    startup = {"First observe answered": time.time() - started}
    for what, pattern in [("Command socket", "TILECEPTION_SOCKET="), ("Xwayland ready", "Xwayland ready on")]:
        startup[what] = wait_until(what, lambda pattern=pattern: logged(log, pattern)) - started

    link(options.bin, options.desktop, options.agent)
    # The person's own work, which must keep its focus.
    msg(options.bin, options.desktop, "spawn", x11)

    def focused():
        """The id of the desktop's focused window, or None."""
        found = re.search(r"focus (\d+)", msg(options.bin, options.desktop, "tree"))
        return found and found[1]

    own = wait_until(f"{x11} on the desktop", focused)

    def focus_own():
        """Gives the keyboard back to the person's own window."""
        if focused() != own:
            msg(options.bin, options.desktop, "cycle")
        return focused() == own

    def show():
        """Shows the agent's screen; how long until its first picture."""
        begun = time.monotonic()
        msg(options.bin, options.desktop, "handoff", "mirror", "agent")
        # The agent's instance counts a picture once the desktop showed it.
        wait_until("the first picture", lambda: re.search(r"; [1-9]\d* pictures", msg(options.bin, options.agent, "handoff")))
        return time.monotonic() - begun

    def hide():
        msg(options.bin, options.desktop, "handoff", "unmirror", "agent")
        wait_until("the tile to close", lambda: "watches" not in msg(options.bin, options.agent, "handoff"))

    def measure():
        # What opening and closing things left behind settles first.
        time.sleep(2)
        return sample({"agent": agent_tag, "desktop": desktop_tag}, options.unit, ports, seconds)

    states = {"idle": measure()}
    first_picture = show()
    startup["First picture in the tile, from the request"] = first_picture
    # A new window takes the focus, the tile too. The person goes back to work.
    wait_until(f"the focus back on {x11}", focus_own, 5)
    states["idle_shown"] = measure()

    def undisturbed():
        """The desktop's focused window and pointer."""
        return re.findall(r"focus \w+|pointer \S+", msg(options.bin, options.desktop, "tree"))

    before = undisturbed()
    # An X11 program, typed into: it must have got the text.
    proof = folder / "typed"
    msg(options.bin, options.agent, "spawn", x11)
    agent.act({"wait_for": {"window": x11}}, {"type": f"touch {shlex.quote(str(proof))}"}, {"key": "Return"})
    typed = wait_until("the text typed into the X11 program", proof.exists, 10)
    agent.act({"type": "exit"})
    try:
        agent.act({"key": "Return"}, {"wait": 1000})
    except RuntimeError:
        # The window closing stops the actions, as it should.
        pass

    (folder / "still.html").write_text(STILL_PAGE)
    (folder / "moving.html").write_text(MOVING_PAGE)
    profile = folder / "browser"
    begun = time.monotonic()
    command = [browser, "--ozone-platform=wayland", f"--user-data-dir={profile}", "--no-first-run"]
    command += ["--no-default-browser-check", "--password-store=basic", f"file://{folder}/still.html"]
    msg(options.bin, options.agent, "spawn", shlex.join(command))
    agent.act({"wait_for": {"window": "Still page", "timeout": 30000}})
    startup["Browser window, from its start"] = time.monotonic() - begun
    states["browser_shown"] = measure()

    def go(name, title):
        agent.act(
            {"key": "ctrl+l"}, {"type": f"file://{folder}/{name}"}, {"key": "Return"}, {"wait_for": {"window": title}}
        )

    go("moving.html", "Moving page")
    states["moving_shown"] = measure()
    after = undisturbed()
    kept = before == after and focused() == own
    hide()
    states["moving"] = measure()
    go("still.html", "Still page")
    states["browser"] = measure()
    agent.close()

    renderer = re.search(r"headless on (.+)", log.read_text())
    result = {
        "startup": startup,
        "states": states,
        "typed": typed,
        "desktop_kept_focus": kept,
        "desktop_before_after": [before, after],
        "renderer": renderer[1].strip() if renderer else "unknown",
        "driver": gpu_driver(tagged(agent_tag)),
        "size": os.environ.get("AGENT_SCREEN_SIZE", "1920x1080"),
        "video": re.search(r"^video: (.*)", msg(options.bin, options.agent, "handoff"), re.M)[1],
    }
    pathlib.Path(options.out).write_text(json.dumps(result, indent=1))


def gpu_driver(pids):
    for pid in pids:
        try:
            files = os.listdir(f"/proc/{pid}/fdinfo")
        except OSError:
            continue
        for file in files:
            if found := re.search(rb"^drm-driver:\s*(\S+)", read(f"/proc/{pid}/fdinfo/{file}"), re.M):
                return found[1].decode()
    return None


# The report


def report(paths):
    runs = [json.loads(pathlib.Path(path).read_text()) for path in paths]

    def median(pick):
        values = [pick(run) for run in runs]
        return None if any(value is None for value in values) else statistics.median(values)

    def shown(value, scale=1.0, digits=0):
        return "-" if value is None else f"{value / scale:.{digits}f}"

    def table(head, rows):
        print("| " + " | ".join(head) + " |")
        print("| --- |" + " ---: |" * (len(head) - 1))
        for row in rows:
            print("| " + " | ".join(row) + " |")
        print()

    first = runs[0]
    processor = re.search(r"^model name\s*:\s*(.+)", read("/proc/cpuinfo").decode(), re.M)
    print(f"Median of {len(runs)} run(s). {processor[1] if processor else platform.machine()}, ", end="")
    print(f"{first['renderer']} ({first['driver'] or 'no GPU counters'}), agent's screen {first['size']}, ", end="")
    print(f"video {first['video']}.\n")

    table(
        ["Startup", "Seconds"],
        [[what, shown(median(lambda run: run["startup"][what]), digits=2)] for what in first["startup"]],
    )

    for side, title in [("agent", "The agent's screen"), ("desktop", "The desktop")]:
        parts = [p for p in PARTS if any(run["states"][s][side]["memory"][p] for run in runs for s, _ in STATES)]

        def total(state, what):
            def pick(run):
                values = run["states"][state][side][what]
                return None if values is None else sum(values.values())

            return median(pick)

        rows = []
        for state, label in STATES:
            memory = [median(lambda run: run["states"][state][side]["memory"][p]) for p in parts]
            rows.append(
                [label]
                + [shown(value, 1e6) for value in memory]
                + [shown(total(state, "memory"), 1e6)]
                + ([shown(median(lambda run: run["states"][state]["scope_memory"]), 1e6)] if side == "agent" else [])
                + [shown(total(state, "gpu_memory"), 1e6)]
                + [shown(median(lambda run: run["states"][state][side]["cpu"]["compositor"]), digits=1)]
                + [shown(total(state, "cpu"), digits=1), shown(total(state, "gpu"), digits=1)]
            )
        head = [title, *(f"{p} MB" for p in parts), "Total MB"] + (["Scope MB"] if side == "agent" else [])
        table([*head, "GPU MB", "Compositor CPU %", "All CPU %", "GPU %"], rows)

    table(
        ["Handoff traffic", "kB/s"],
        [
            [label, shown(median(lambda run: run["states"][state]["traffic"]), 1e3, 1)]
            for state, label in STATES
        ],
    )
    unread = max(run["states"][state]["agent"]["unread"] for run in runs for state, _ in STATES)
    if unread:
        print(f"Memory of up to {unread} processes could not be read and is not counted.\n")
    print("Memory is PSS. CPU and GPU are percentages of one core and of one GPU engine.")
    print("A dash is a figure that this machine does not provide.")
    print(f"Typing into the X11 program arrived in {sum(run['typed'] for run in runs)} of {len(runs)} runs. ", end="")
    print(f"The desktop kept its focus and pointer in {sum(run['desktop_kept_focus'] for run in runs)} of {len(runs)}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("ports", help="two free ports")
    commands.add_parser("stop", help="end everything with this tag").add_argument("tag")
    config = commands.add_parser("mcp-config", help="an MCP configuration for an agent")
    for name in ["bin", "socket", "bus"]:
        config.add_argument(name)
    pair = commands.add_parser("link", help="wait for two instances to find each other")
    for name in ["bin", "desktop", "agent"]:
        pair.add_argument(name)
    one = commands.add_parser("run", help="measure two running instances")
    for name in ["bin", "dir", "tag", "unit", "desktop", "agent", "out"]:
        one.add_argument(f"--{name}", required=True)
    commands.add_parser("report", help="medians of several runs").add_argument("paths", nargs="+")
    options = parser.parse_args()
    if options.command == "ports":
        with socket.create_server(("127.0.0.1", 0)) as left, socket.create_server(("127.0.0.1", 0)) as right:
            print(left.getsockname()[1], right.getsockname()[1])
    elif options.command == "stop":
        sys.exit(0 if stop(options.tag) else 1)
    elif options.command == "mcp-config":
        # With the agent's bus too: computer-mcp finds the controls of
        # programs there, and would otherwise look at your own programs.
        environment = {"TILECEPTION_SOCKET": options.socket, "DBUS_SESSION_BUS_ADDRESS": options.bus}
        server = {"command": options.bin, "args": ["computer-mcp"], "env": environment}
        print(json.dumps({"mcpServers": {"agent-screen": server}}, indent=2))
    elif options.command == "link":
        link(options.bin, options.desktop, options.agent)
    elif options.command == "run":
        run(options)
    else:
        report(options.paths)


if __name__ == "__main__":
    main()
