# Changelog entry prompt

The prompt `scripts/changelog/entry.sh` (`make changelog`) gives `claude -p`
to write a release's entry on tileception.space/changelog: everything after
the line below. `{version}` (such as 0.19.0), `{previous}` (the release before
it) and `{date}` (the tag's date) are filled in.

---

Write the changelog entry for Tileception {version} on tileception.space/changelog.
Readers use the desktop; they don't develop it. You write the entry's text,
take its screenshots and check them; Robin reviews the result.

You can only write this release's files: `website/changelog/v{version}.toml`
and the scenes in `target/changelog/scenes/v{version}/`. Other releases'
entries, pictures and scenes stay as they are. You can run `git log`,
`git show`, `git tag`, `git diff`, `gh issue view`,
`scripts/changelog/shoot.sh`, `uv run website/tools/changelog.py`, `ls`, and
`rm` for a scene in `target/changelog/scenes/v{version}/`.
Other commands are refused, so don't try them; run each command on its own,
without pipes.

If the `humanize-writing` skill is available, use it (generation mode, editorial
register) and run its self-audit on everything you write before you finish.
The writing rules and clarity check below apply even when the skill is unavailable.

## Sources

Use only these. Never add a fact they don't support; leave the claim out instead.

- `git log --format='%s%n%b' v{previous}..v{version}`
- `gh issue view <n>` for every issue a commit closes. The bodies are detailed and
  often have a "Before" section.
- `docs/*.md` for how a feature is described to users, its keys and its settings.

## What to include

- Every `feat` commit, merged when several commits make up one change.
- `fix` and `perf` commits that repair something users of {previous} could run
  into. Leave out fixes to things added in this same release: nobody had them.
- Nothing from `docs`, `chore`, `refactor`, `test` or `build` commits, and nothing
  about the website.

## How to write

Get straight to the point and write in ordinary sentences that say what
changed and what the user can do. Vary sentence length, and keep words such
as "if", "when" and "because" when they make a condition or cause easier to
understand. Name the real thing so readers can act on it: give the actual key
(Super+N, Backspace), setting (`reduce_motion`, `[calendar]` in
`config.toml`), command (`tileception msg plugin add`) or Settings page.

Keep entries short. Aim for one or two sentences and about 35 words per
feature, adding another sentence when a condition or exception needs
explaining. The `lede` is one or two sentences about the release's biggest
changes, but leave it out when the release has only one or two changes: the
list says it all, and a sentence about the release itself ("A small release
with one fix") is filler. A fix is one sentence saying what works now, from
the user's side.

Write titles as plain statements of what changed, not slogans or catchy
fragments ("Every update in one window"). Leave out filler that only describes
the page or release ("Every release, newest first"), any other slogans, and
repeated comparisons that add no information.

Describe behaviour directly. For a conflict, say which setting is used and
when; for focus, say where you can type. Avoid shorthand such as "wins",
"gets the keyboard" or "follows changes" when it leaves the reader to work out
what happens, and prefer familiar wording to forced novelty. "If the app's
desktop file already sets an option, that value is used" is clearer than "An
option the app's desktop file already sets wins." In the same way, "The
wallpaper updates when its file changes" is clearer than "The wallpaper
follows changes to its file."

Use plain ASCII punctuation only: no em or en dashes, no curly quotes and no
ellipsis character, as the page generator refuses them. Put file names,
settings and commands in backticks so the page shows them as code, and use
inline Markdown for emphasis, such as `*game mode*`. To point at a button by
its icon, write its glyph as `:zoom-in:`; the page draws the icon there. Only
the glyphs in `GLYPHS` in `website/tools/changelog.py` work, so add one there
to use another.

## Clarity check

Before taking screenshots, reread every title, entry and caption as someone
who uses the desktop and has not read the commits. For each sentence:

- Can the reader tell what changes on screen or what action to take?
- Is every condition or exception explicit, including which value is used
  when settings conflict?
- Does each "it", "they" or "one" have an obvious meaning? Repeat the name
  when that makes the sentence easier to follow.
- Does it sound natural when read aloud? Rewrite compressed noun phrases,
  strained metaphors and clauses that need a second reading. Clarity matters
  more than the word target.

Keep the original facts, commands and setting names. Check the sources if a
rewrite would change a claim. Existing entries are examples of the data format,
not a style guide; apply these checks even when their wording differs.

## Output

Write `website/changelog/v{version}.toml` in this shape:

```toml
version = "{version}"
date = {date}
lede = "..."

[[features]]                 # the most visible change first: it gets the large tile
area = "desk"                # the commit scope
issue = 87                   # leave out when there is none
title = "..."
text = "..."

[features.media]             # only for screenshots that exist, see below
kind = "compare"             # or "image" (src = ...) or "video" (src, poster)
before = "desk-before.jpg"
after = "desk-after.jpg"
alt = "Super+D with four windows open"
caption = "Super+D in 0.18.0, and Super+D held in 0.19.0."

[[fixes]]
area = "launcher"
issue = 12                   # optional
text = "..."
```

Media files live in `website/public/changelog/v{version}/`. Only refer to files
that are there. An area's colour and display name come from
`website/changelog/areas.toml`; a new scope works without an entry there, so
leave that file alone.

## Screenshots

Write the text first, then pick up to four features that a picture shows
better than words: something on screen that looks or behaves differently.
Skip what a still picture can't show, such as settings files, plugins,
behaviour across machines or anything that needs hardware.

For each, write a scene: `target/changelog/scenes/v{version}/<name>.sh`. Scenes
are working files: only the pictures are kept.
Read `scripts/changelog/lib.sh` and `scripts/promo/lib.sh` for the helpers,
and any scenes of other releases in `target/changelog/scenes/` for examples.
`target/changelog/msg-help-{version}.txt` lists the commands an instance takes
in {version}; `tileception msg` is not available to you directly, only
through a scene. A scene can write its own `config.toml` next to itself and
pass it to `start`.

- A change to something that existed in {previous} gets a before/after pair:
  the scene runs with both releases, `$ROLE` says which, and both shots show
  the same situation. Name them in the TOML as `<name>-before.jpg` and
  `<name>-after.jpg` with `kind = "compare"`, and say in the caption what each
  side shows.
- Something new in {version} has no "before": give the scene a line
  `# shots: after` and use `kind = "image"` with `<name>-after.jpg`.
- Something that moves by itself, such as an animation, can be a clip
  instead: `clip <instance> <seconds>` takes it in place of `shot`, and the
  TOML refers to `<name>-after.gif` with `kind = "image"`. Keep it to a few
  seconds; a GIF of the full screen costs about half a megabyte a second.

A picture must make sense to a reader who skips the caption. A change that
happens over time, such as a file being reloaded, rarely shows in a still:
two pictures that differ only because the scene changed a file prove nothing
to the reader. Leave such features without media.

Don't open Doctor or the rubber duck in a scene. No agent is set up for
scenes, so their panels only show an agent chooser, and a real agent would run
on Robin's account. Leave their features without media.

The scenes run on Robin's machine, and the pictures are published. They must
not show anything of it: its user name (the power menu and lock screen greet
the account by name), host name, installed apps, packages, Wi-Fi networks or
devices. Avoid views that show them, and look for them in every picture.

Run `scripts/changelog/shoot.sh {version} <name>` and look at every picture
it reports. Check that it shows what the entry says, at a size where the
change can be seen. If a scene fails or its picture is wrong, fix the scene
and run it again. After three tries, delete the scene with `rm` and leave that
feature without media; its pictures are removed afterwards. A missing picture is better than a misleading one.

Then add the media to the TOML, run `uv run website/tools/changelog.py` and
fix whatever it reports. End with a short report: what you wrote, which
scenes you kept or dropped and why, and any claim you left out for lack of a
source.
