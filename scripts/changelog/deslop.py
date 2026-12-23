# /// script
# requires-python = ">=3.11"
# dependencies = ["tomlkit==0.15.3"]
# ///
"""Rewrite a changelog entry with the deslop skill.

    uv run scripts/changelog/deslop.py 0.19.0     (make deslop VERSION=0.19.0)

Claude Code chooses what to include in website/changelog/v<version>.toml
(see prompt.md). This script revises the wording of the lede, titles, body
text, captions and alt text. It sends them to the skill's rewrite.py along
with the "How to write" section of prompt.md and the release's commit messages.
It accepts a rewrite only if it passes the skill's checks, uses only ASCII,
and preserves the backtick spans, glyphs and emphasised words.

The default skill directory is ~/.agents/skills/deslop. Set DESLOP_SKILL to
use a different directory. Set DESLOP_MODEL to choose a tool and model. The
skill defaults to codex:gpt-6.2-sol. Other choices include claude:opus and
agy:gemini-4-neon-high.

The script saves the original entry to
target/changelog/v<version>-before-deslop.toml for comparison.
"""

import difflib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

import tomlkit

ROOT = Path(__file__).resolve().parents[2]
SKILL = Path(os.environ.get("DESLOP_SKILL") or "~/.agents/skills/deslop").expanduser()
# Tileception's changelog rules for the rewrite model.
CONTEXT = """\
These texts form one changelog entry for Tileception, a Wayland desktop.
Write for people who use the desktop. Describe what they do, what they see and what they can now do.
Keep "now" where it marks what changed.

The last part of each ID identifies the field. A `title` states what changed in a few plain words.
A `caption` describes what a picture shows. An `alt` describes the picture for someone who can't see it.

Keep every `backtick` span and :glyph: token exactly as it is. Use backticks and emphasis only where
they already appear. Use ASCII characters only.
"""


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


def context(version):
    rules = (ROOT / "scripts/changelog/prompt.md").read_text()
    match = re.search(r"^## How to write\n(.*?)^## ", rules, re.S | re.M)
    if match is None:
        sys.exit('scripts/changelog/prompt.md has no "How to write" section')
    parts = [CONTEXT, "## How we write changelog entries\n\n" + match.group(1).strip()]
    log = commits(version)
    if log:
        parts.append(f"## The commit messages of the release\n\n{log}")
    return "\n\n".join(parts)


def rewrite(items, background):
    script = SKILL / "scripts/rewrite.py"
    if not script.exists():
        sys.exit(f"Could not find {script}. Set DESLOP_SKILL to the deslop skill directory.")
    result = subprocess.run(["uv", "run", "-q", str(script), "-"], stdout=subprocess.PIPE, text=True,
                            input=json.dumps({"context": background, "items": items}))
    if result.returncode != 0:
        sys.exit("Changelog rewrite failed.")
    return json.loads(result.stdout)


def marks(text):
    """What a rewrite must keep: code spans, glyphs and emphasised words."""
    code = re.findall(r"`[^`]+`", text)
    rest = re.sub(r"`[^`]+`", "", text)
    glyphs = re.findall(r":[a-z0-9-]+:", rest)
    emphasis = re.findall(r"\*\*([^*]+)\*\*|\*([^*]+)\*", rest)
    return sorted(code), sorted(glyphs), sorted(a or b for a, b in emphasis)


def problem(old, new):
    """Return an error message if the rewrite fails the changelog's additional checks."""
    if not new.isascii():
        return "non-ASCII characters: " + "".join(sorted({c for c in new if not c.isascii()}))
    if marks(old) != marks(new):
        return "changed code spans, glyphs or emphasis"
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
    items = [{"id": id, "mode": "docs", "text": str(c[k])} for id, (c, k) in places.items()]
    if not items:
        print("nothing to rewrite", file=sys.stderr)
        return

    print(f"Rewriting {len(items)} texts for {version} with the deslop skill.", file=sys.stderr)
    kept = changed = 0
    for result in rewrite(items, context(version)):
        id, old, new = result["id"], result["before"], result["after"]
        if result["flag"]:
            print(f"  {id}: Review this text. {result['flag']}", file=sys.stderr)
        reason = "; ".join(result["errors"]) or problem(old, new)
        if reason:
            print(f"  {id}: Kept the original text. {reason}", file=sys.stderr)
            kept += 1
        elif new != old:
            container, key = places[id]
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
    print(f"\n{changed} texts rewritten, {kept} rewrites rejected. "
          f"Original entry saved to {backup.relative_to(ROOT)}.", file=sys.stderr)


if __name__ == "__main__":
    main()
