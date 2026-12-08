# /// script
# requires-python = ">=3.11"
# dependencies = ["tomlkit==0.15.3"]
# ///
"""Rewrites the prose of a changelog entry with another model.

    uv run scripts/changelog/deslop.py 0.19.0     (make deslop VERSION=0.19.0)

Claude Code picks what goes into website/changelog/v<version>.toml (see
prompt.md); this pass only rewrites its wording. It sends the entry's texts
(lede, titles, texts, captions, alts) and the release's commit messages, with
deslop.md and the "How to write" section of prompt.md, to another model. It
runs in an empty directory with no tools, so it sees nothing else of the
repository. Each rewrite is checked before it
replaces the old text: the same backtick spans, glyphs and emphasised words,
ASCII only, not much longer. A rewrite that fails a check is dropped and the
original kept.

DESLOP_MODEL chooses the tool and model:

    agy:gemini-4-neon-high          (the default; `agy models` lists them)
    opencode:ollama/qwen3.6:35b     (`opencode models` lists them)
    codex:gpt-6.2-sol               (Codex CLI, read-only)

The entry as it was is saved to target/changelog/v<version>-before-deslop.toml
for comparison.
"""

import difflib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import tomlkit

ROOT = Path(__file__).resolve().parents[2]
MODEL = os.environ.get("DESLOP_MODEL", "agy:gemini-4-neon-high")
# opencode's agent gets no tools: it only has to answer.
OPENCODE_CONFIG = {"permission": {"*": "deny"}, "tools": {"*": False}}
# A rewrite may grow this much before it counts as padding.
GROWTH = 1.3

SCHEMA = {
    "type": "object",
    "properties": {
        "items": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {"id": {"type": "string"}, "text": {"type": "string"}},
                "required": ["id", "text"],
                "additionalProperties": False,
            },
        }
    },
    "required": ["items"],
    "additionalProperties": False,
}
# Where Codex writes its last message, inside the run's empty directory.
CODEX_ANSWER = "answer.json"


def fields(doc):
    """Yields (id, container, key) for every prose string in the entry."""
    if "lede" in doc:
        yield "lede", doc, "lede"
    for group in ("features", "fixes"):
        for i, item in enumerate(doc.get(group, [])):
            for key in ("title", "text"):
                if key in item:
                    yield f"{group}.{i}.{key}", item, key
            media = item.get("media")
            if media is not None:
                for key in ("caption", "alt"):
                    if key in media:
                        yield f"{group}.{i}.media.{key}", media, key


def commits(version):
    """The subjects and bodies of the commits since the release before."""
    tags = subprocess.run(["git", "tag", "--list", "v*", "--sort=v:refname"], cwd=ROOT,
                          capture_output=True, text=True, check=True).stdout.split()
    tag = f"v{version}"
    if tag not in tags:
        return ""
    index = tags.index(tag)
    span = f"{tags[index - 1]}..{tag}" if index else tag
    return subprocess.run(["git", "log", "--format=%s%n%n%b", span], cwd=ROOT,
                          capture_output=True, text=True, check=True).stdout.strip()


def prompt(items, log=""):
    own = (ROOT / "scripts/changelog/deslop.md").read_text()
    own = own.split("\n---\n", 1)[1].strip()
    rules = (ROOT / "scripts/changelog/prompt.md").read_text()
    match = re.search(r"^## How to write\n(.*?)^## ", rules, re.S | re.M)
    rules = match.group(1).strip() if match else ""
    texts = json.dumps({"items": items}, indent=2, ensure_ascii=False)
    background = f"## The commit messages of the release\n\n```\n{log}\n```\n\n" if log else ""
    return (
        f"{own}\n\n## How we write changelog entries\n\n{rules}\n\n{background}"
        f"## The texts\n\n```json\n{texts}\n```\n\n"
        'Answer with one JSON object of the same shape, {"items": [{"id": ..., '
        '"text": ...}]}, and nothing else.\n'
    )


def command(model, text, directory):
    """The command that asks the model, run in an otherwise empty directory."""
    tool, _, name = model.partition(":")
    if tool == "agy":
        return ["agy", "-p", text, "--model", name, "--sandbox",
                "--disable-slash-commands", "--output-format", "json",
                "--json-schema", json.dumps(SCHEMA)]
    if tool == "opencode":
        # opencode's background service holds the sign-ins and keys, and reads
        # the project configuration of the directory a run starts in.
        (Path(directory) / "opencode.json").write_text(json.dumps(OPENCODE_CONFIG))
        return ["opencode", "run", "--archived", "-m", name, text]
    if tool == "codex":
        schema = Path(directory) / "schema.json"
        schema.write_text(json.dumps(SCHEMA))
        return ["codex", "exec", "-m", name, "--sandbox", "read-only", "--ephemeral",
                "--skip-git-repo-check", "-C", directory, "--output-schema", str(schema),
                "-o", str(Path(directory) / CODEX_ANSWER), text]
    raise RuntimeError(f"DESLOP_MODEL is {model!r}: use agy:<model>, "
                       "opencode:<provider>/<model> or codex:<model>")


def ask(text, model=MODEL):
    with tempfile.TemporaryDirectory(prefix="deslop-") as empty:
        argv = command(model, text, empty)
        if shutil.which(argv[0]) is None:
            raise RuntimeError(f"{argv[0]} is missing")
        result = subprocess.run(argv, cwd=empty, capture_output=True, text=True)
        answer = Path(empty) / CODEX_ANSWER
        output = answer.read_text() if answer.exists() else result.stdout
    if result.returncode != 0:
        raise RuntimeError(f"{argv[0]} exited with {result.returncode}: {result.stderr.strip()[-2000:]}")
    return parse(output)


def parse(output):
    """The items in the answer: bare JSON, JSON in other text, or in agy's result."""
    output = output.strip()
    try:
        data = json.loads(output)
    except json.JSONDecodeError:
        start, end = output.find("{"), output.rfind("}")
        if start < 0 or end < start:
            raise RuntimeError(f"the model returned no JSON:\n{output[:2000]}")
        data = json.loads(output[start : end + 1])
    for key in ("structured_output", "result", "response"):
        if isinstance(data, dict) and "items" not in data and key in data:
            data = data[key]
            if isinstance(data, str):
                data = json.loads(data)
    if not isinstance(data, dict) or not isinstance(data.get("items"), list):
        raise RuntimeError(f"the model's answer has no items:\n{output[:2000]}")
    return {item["id"]: item["text"] for item in data["items"]}


def marks(text):
    """What a rewrite must keep: code spans, glyphs and emphasised words."""
    code = re.findall(r"`[^`]+`", text)
    rest = re.sub(r"`[^`]+`", "", text)
    glyphs = re.findall(r":[a-z0-9-]+:", rest)
    emphasis = re.findall(r"\*\*([^*]+)\*\*|\*([^*]+)\*", rest)
    return sorted(code), sorted(glyphs), sorted(a or b for a, b in emphasis)


def problem(old, new):
    if not new.strip():
        return "empty"
    if not new.isascii():
        return "non-ASCII characters: " + "".join(sorted({c for c in new if not c.isascii()}))
    if marks(old) != marks(new):
        return "changed code spans, glyphs or emphasis"
    if len(new) > len(old) * GROWTH + 20:
        return f"grew from {len(old)} to {len(new)} characters"
    return None


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: deslop.py <version>")
    version = sys.argv[1].removeprefix("v")
    path = ROOT / f"website/changelog/v{version}.toml"
    if not path.exists():
        sys.exit(f"{path.relative_to(ROOT)} does not exist")

    original = path.read_text()
    doc = tomlkit.parse(original)
    places = {id: (container, key) for id, container, key in fields(doc)}
    items = [{"id": id, "text": str(c[k])} for id, (c, k) in places.items()]
    if not items:
        print("nothing to rewrite", file=sys.stderr)
        return

    print(f"rewriting {len(items)} texts of {version} with {MODEL}", file=sys.stderr)
    try:
        answers = ask(prompt(items, commits(version)))
    except (RuntimeError, json.JSONDecodeError) as error:
        sys.exit(f"the rewrite failed: {error}")

    kept = changed = 0
    for id, (container, key) in places.items():
        old = str(container[key])
        new = answers.get(id)
        if new is None:
            print(f"  {id}: missing from the answer, kept", file=sys.stderr)
            kept += 1
            continue
        new = new.strip()
        if new == old:
            continue
        reason = problem(old, new)
        if reason:
            print(f"  {id}: {reason}, kept", file=sys.stderr)
            kept += 1
            continue
        container[key] = new
        changed += 1

    if not changed:
        print("no texts changed", file=sys.stderr)
        return
    backup = ROOT / f"target/changelog/v{version}-before-deslop.toml"
    backup.parent.mkdir(parents=True, exist_ok=True)
    backup.write_text(original)
    rewritten = tomlkit.dumps(doc)
    path.write_text(rewritten)
    sys.stderr.writelines(difflib.unified_diff(
        original.splitlines(keepends=True), rewritten.splitlines(keepends=True),
        str(backup.relative_to(ROOT)), str(path.relative_to(ROOT))))
    print(f"\n{changed} texts rewritten, {kept} kept as Claude wrote them; "
          f"the original is {backup.relative_to(ROOT)}", file=sys.stderr)


if __name__ == "__main__":
    main()
