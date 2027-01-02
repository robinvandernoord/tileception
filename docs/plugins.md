# Plugins

Plugins are programs that speak MCP over stdio. A plugin can add:

- a source in the launcher, reached by a prefix such as `timer`;
- cards under the launcher;
- a block in the notification panel;
- chips in the bar;
- readings on the [lock screen](#lock-screen);
- [on-screen display](#on-screen-display) cards, such as a lamp's brightness
  after a key binding runs;
- [alarms](#alarms) that ring until dismissed;
- items on the [dashboard](#dashboard), including surfaces it draws itself;
- a [page in Settings](#settings-page) to configure the plugin;
- tools that scripts call with `tileception msg plugin`;
- tools for [the Wizard's agent](#wizard-tools).

Plugins run as the session user, with the session's environment and
permissions. Installing or enabling one lets it run, so only install plugins
you trust.

## Bundled plugins

These plugins ship inside the `tileception` binary and need no installation:

- `folders`: `z` in the launcher, for often visited folders.
- `timers`: `timer` in the launcher, with a card under the launcher for each
  timer. It also [answers](#answers-without-a-prefix) queries such as "set
  a timer for 10 minutes" without a prefix. See [Using
  Tileception](usage.md#launcher-and-notifications).
- `bluetooth`: the Bluetooth block and its bar chip, `bt` in the launcher,
  and tools such as `status`, `connect` and `power` for
  `tileception msg plugin bluetooth`.

They are ordinary plugins: Tileception starts each as `tileception plugin <id>`,
which speaks MCP over stdio like any other plugin. Configure or disable
them in `[plugins.<id>]` like any other plugin. A manifest with the same ID
replaces the bundled plugin.

## The smart home plugin

The [smart home](configuration.md#smart-home) plugin is a separate package,
`tileception-home`, in the same apt repository. It adds a panel block, `home`
in the launcher, a bar chip, the indoor temperature on the
[lock screen](#lock-screen), a page in Settings and tools for the Wizard's
agent, all through the protocol described here. It is also an example of a
system-wide plugin: the package installs the binary and a manifest at
`/usr/share/tileception/plugins/home.toml`. Its source is in
[crates/tileception-home](../crates/tileception-home).

## Installing from GitHub

Type `plugins add owner/repo` in the launcher, for example
`plugins add robinvandernoord/tileception-2fas`. A full GitHub URL works too,
and `owner/repo@v0.2.0` picks a tag, branch or full commit hash. `git` and
[uvenv](https://github.com/robinvandernoord/uvenv) must be installed. The
installers put uvenv and [uv](https://docs.astral.sh/uv/) in `~/.local/bin`;
when they are missing, `tileception setup` installs them.

A private repository is reached over ssh, as
`ssh://git@github.com/owner/repo.git`, when GitHub does not let it be read
without signing in. That needs a key GitHub accepts that ssh can use without
asking anything, such as one in your ssh agent: check with
`ssh -T git@github.com`. Your own ssh settings apply; git config is not
changed, and nothing waits for a passphrase or a host key question.

The first Enter finds the commit to install (the default branch's, unless you
named another), reads `pyproject.toml` at that commit and shows the package,
version, description, what it needs on your machine and the commit. Nothing
is installed yet. The second Enter installs exactly that commit, even if the
repository has changed since:

```sh
uvenv install --python '>=3.14' 'tileception-2fas[security-key] @ git+https://github.com/robinvandernoord/tileception-2fas@fb54a60c53c20be83553d78bedd8093f44332e0d'
```

Each plugin gets its own environment in `~/.local/uvenv/venvs`, with its
script linked into `~/.local/bin`, and uv downloads a suitable Python when the
system has none. If a program with the same name already exists there,
installation stops with an error. Plugins installed before Tileception used
uvenv move to it at their next update. The plugin then sets itself up without asking anything
(`install --non-interactive`) and plugins are reloaded. You'll get a
notification when it finishes; while it runs, typing `plugins` in the launcher
shows the current step. If the plugin still needs something from you, such as an API key or a
login, Tileception asks for it: in the launcher when the plugin offers a setup
prompt, otherwise in a terminal that runs its `configure` step. Plugins are
reloaded again when setup ends.

Only one install, update or removal runs at a time. A plugin ID belongs to one
repository: installing a different repository with the same plugin ID or
Python package is refused until you remove the installed one. Installing the
same repository again is allowed.

### Managing installed plugins

| Launcher                 | Does                                                                                      |
| ------------------------ | ----------------------------------------------------------------------------------------- |
| `plugins`                | Lists rows to add, configure and update plugins, then loaded sources and discovery errors |
| `plugins list`           | Shows where each installed plugin came from and at which commit                           |
| `plugins configure [id]` | Opens a plugin's [page in Settings](#settings-page) or reruns setup if it has no page            |
| `plugins update [id]`    | Updates one plugin, or all of them                                                        |
| `plugins remove [id]`    | Removes a plugin                                                                          |

`[id]` can be the start of a plugin ID; the launcher lists the installed
plugins that match. The same works from a shell or a key binding:

```sh
tileception msg plugins add robinvandernoord/tileception-odoo
tileception msg plugins list
tileception msg plugins configure odoo
tileception msg plugins update        # every installed plugin, or name one
tileception msg plugins remove odoo
```

`tileception msg plugins add` installs without showing the package first. These
commands return as soon as the work has started; a notification reports the
result.

Updating is the only step that moves a plugin to a newer commit. It looks up
where the default branch, or the tag or branch you installed, is now, and
installs that commit. A notification lists each plugin as updated, up to date
or failed; one failure does not stop the others.

Removing runs the plugin's own `uninstall` first, so it can stop its timers,
then removes the package. It deletes the manifest only if installing created
it; a manifest you wrote before installing stays. The plugin's configuration
and cache stay unless its `uninstall` removes them.

Installed plugins are recorded in
`$XDG_DATA_HOME/tileception/installed-plugins.toml`. Manually configured
plugins keep working, but `update` and `remove` only manage plugins listed in
this file. `configure` also opens the Settings page of any other plugin that
has one. A plugin installed as a system package, such as the
[smart home](#the-smart-home-plugin) plugin, is updated and removed with apt.

## Adding a plugin by hand

### Manifests and configuration

Tileception reads one TOML manifest per plugin from
`/usr/share/tileception/plugins/` and `$XDG_DATA_HOME/tileception/plugins/`
(normally `~/.local/share/tileception/plugins/`). The file name without
`.toml` is the plugin ID. A user manifest replaces a system manifest with the
same ID.

A manifest and a `[plugins.<id>]` table in `config.toml` take the same fields:

```toml
command = "/path/to/executable"
args = ["--stdio"]
# enabled = false
[launcher]
# prefixes = ["weather", "w"]
# cards = false
# answers = false
[bar]
# enabled = false
[dashboard]
# enabled = false
# surface = true
# confined = true

[lock]
# enabled = false

[doctor]
# enabled = false
# tools = ["status"]
```

`command` is one executable, not a shell command line: put each argument in
`args`. It must be on the compositor's `PATH` or an absolute path. Plugins do
not start in any particular folder, so give scripts by absolute path.

Config fields overlay the manifest with the same ID. To disable an installed
plugin, set `[plugins.<id>] enabled = false`; to hide only its bar chips, set
`[plugins.<id>.bar] enabled = false`. The older `[launcher.plugins.<id>]` table
and a top-level `prefixes` still work, with a warning.

Each block switches on a place:

- The panel block shows whenever the plugin offers one.
- Cards under the launcher show unless `[launcher]` says `cards = false`.
  A plugin with [answers](#answers-without-a-prefix) receives queries without
  its prefix unless you set `answers = false` under `[launcher]`.
- Bar chips show only with a `[bar]` block.
- Dashboard items show only with a `[dashboard]` block.
  `surface = true` lets the plugin [draw its own items](#dashboard-surfaces).
  `confined = true` starts the plugin [without the user's files or the
  network](#confined-plugins).
- Readings on the lock screen show only with a `[lock]` block;
  `[plugins.home.lock] enabled = false` takes the indoor temperature off it.
- The Wizard's agent gets the tools a plugin offers it unless `[doctor]` says
  `enabled = false`; `tools` keeps only the tools it names.

Without `prefixes`, the plugin's own from `launcher_info` apply. An empty list
switches its launcher source off. A prefix is a nonempty word other than
`plugin` and `plugins`, matched case-sensitively at the start of the query and followed by
whitespace: `echo` alone still searches apps, while `echo hello` asks the
plugin. Only plugins with [answers](#answers-without-a-prefix) can receive queries
without their prefix.

Config overrides win over user manifests, which win over system manifests,
which win over bundled plugins. Within one level, plugin IDs sort
alphabetically. This order decides which plugin gets a prefix that two of them
claim, and orders panel blocks, bar chips, launcher cards and dashboard items
until the user [drags the blocks](#panel-block) into another order. A plugin
prefix takes precedence over a built-in one such as `timer`. Rejected prefixes
are logged; the plugin keeps its other prefixes.

### Reloading and diagnostics

Changes to `config.toml` apply when the config reloads. After installing,
changing or removing a manifest, run:

```sh
tileception msg plugins reload
```

This rescans manifests and restarts plugins without restarting Tileception.
It returns once discovery has started. Manifests are also read at startup and
whenever plugin configuration changes. Wizard can run it for you.

Type `plugins` in the launcher to see the loaded sources with their prefixes,
and discovery errors such as a broken manifest, a rejected prefix or a plugin
that failed to start. The same errors go to the session log, along with
anything a plugin writes to stderr.

### Adding from the command line

`tileception msg plugin add <command> [args...]` writes a `[plugins.<id>]`
entry for that command to `config.toml`, keeping the rest of the file as it
is. The config reload that follows starts the plugin:

```sh
tileception msg plugin add python3 ~/plugins/weather.py
tileception msg plugin add --bar --id lamps /opt/lamps/bin/lamps-mcp --stdio
```

The ID comes from the executable's name, without its extension or a
`tileception-` prefix. For an interpreter or runner such as `python3`, `node`,
`bash`, `deno`, `npx` or `uvx`, it comes from the script or package instead:
`python3 ~/plugins/weather.py` and `deno run -A ~/plugins/weather.ts` both
become `weather`. Tileception does not start the plugin to ask for a name.

Options go before the command:

- `--id <id>` sets another ID: lowercase letters, digits, `-` and `_`.
- `--bar` adds a `[bar]` block, so the plugin's chips show.

Adding is refused when:

- the ID is already in `config.toml`, used by a manifest or a bundled plugin,
  or reserved (`plugin`, `plugins`, and their management subcommands such as
  `add`, `install`, `remove`, `update`, and `list`);
- the same command and arguments are already set up under another ID;
- the command is not on the compositor's `PATH` and not an absolute path;
- a relative script path does not exist (the shell expands `~/`, so use that
  or an absolute path);
- an argument is empty or contains whitespace. Edit `config.toml` for such an
  argument.

Wizard can run this command for you once you approve it.

### Try the example

The Rust example plugin needs no credentials, services or interpreter:

```sh
cargo plane build -p tileception-launcher-example
mkdir -p ~/.local/bin ~/.local/share/tileception/plugins
install -m755 target/debug/tileception-launcher-example ~/.local/bin/
cp resources/plugins/example.toml ~/.local/share/tileception/plugins/
tileception msg plugins reload
```

If `~/.local/bin` is not on the compositor's `PATH`, put the executable's
absolute path in the manifest's `command`.

Open the launcher and type `echo hello`. Press **Enter** to see the row's
actions, pick one with **Up**/**Down** and **Enter**, or press **Escape** to
return to the results. "Call
remember tool" keeps the text on a [card under the launcher](#launcher-cards),
with buttons to copy and forget it. "Try a prompt" opens a [prompt](#prompts)
that pretends to wait for a security key, then asks for a name and a secret
and marks the copy as sensitive. The [Settings page](#settings-page),
**Echo example**, includes each field type, a switch
and buttons. Open it with `tileception msg plugins configure example`.
Leave the greeting empty or enter `wrong` as the token, then click
**Apply changes** to see an error below the corresponding field.

Its source,
[`tileception-launcher-example`](../crates/tileception-launcher-example/src/main.rs),
is a complete server in one file.

## Writing a plugin

### MCP basics

Tileception follows the [MCP 2025-06-18 lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)
and [stdio transport](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports):
newline-delimited UTF-8 JSON-RPC 2.0 on stdin and stdout. Write diagnostics
to stderr, never stdout.

1. Tileception sends `initialize` with an empty capability set. Answer with
   `protocolVersion` `"2025-06-18"` and a `tools` capability; anything else is
   refused.
2. Tileception sends `notifications/initialized`, then calls `tools/list`.
   A plugin with a `launcher_info` tool is a launcher source.
3. If the plugin declares the `resources` capability with `subscribe: true`,
   Tileception calls `resources/list`, subscribes to every `tileception://`
   resource listed, reads each one, and reads it again after each
   `notifications/resources/updated`.

| Resource                  | Shows                             |
| ------------------------- | --------------------------------- |
| `tileception://panel`     | [Panel block](#panel-block)       |
| `tileception://bar`       | [Bar chips](#bar-chips)           |
| `tileception://launcher`  | [Launcher cards](#launcher-cards) |
| `tileception://dashboard` | [Dashboard items](#dashboard)     |
| `tileception://settings`  | [Settings page](#settings-page)   |

A plugin that offers neither a launcher source nor a resource is stopped.

Return tool results as `structuredContent`. A JSON object in a text content
block is also accepted. Set `isError: true` for failures; the text content is
shown as the error. Resources are JSON text in `contents[0].text`. A resource
that does not parse is logged and hides that place until a valid version
arrives. Of requests from the plugin to Tileception, only `ping` is answered;
others, such as sampling, get a "method not found" error.

### Icons

An `icon` is an icon name from the desktop icon theme, an absolute path to a
local image such as PNG or SVG, or `glyph:<name>` for one of Tileception's own
symbols: `folder`, `file`, `globe`, `terminal`, `copy`, `home`, `search`,
`bulb`, `drop`, `thermometer`, `snowflake`, `flame`, `fan`, `wifi_off`,
`bluetooth`, `headphones`, `headset`, `speaker`, `mouse`, `keyboard`,
`gamepad`, `phone`, `laptop`, `monitor`, `camera`, `bell`, `lock`, `clock`,
`play`, `pause`, `stop`, `next`, `previous`, `plus`, `minus`, `check`,
`calculator`, `close`, `sun`, `mic`, `mic_off`, `volume_off`, `volume_none`,
`volume_low`, `volume_high`, `alert`, `restart`, `update`, `at`, `chat` (the
Wizard's), `message`, `external`, `calendar`, `wifi`, `wifi-0` to `wifi-3`
(signal strength, drawn over a dimmed `wifi`) and `ethernet`. Panel blocks, cards, bar
chips and lock screen readings only draw `glyph:` icons.

### Launcher

Implement two [MCP tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools):

- `launcher_info({})` returns the source's `name`, `description` and
  `prefixes`, all required, and an optional default `icon`:

  ```json
  {
    "name": "Echo",
    "description": "Echo text",
    "icon": "edit-copy",
    "prefixes": ["echo"]
  }
  ```

  Set `"ranked": true` to [rank rows by use](#ranking-by-use) and
  `"answers": true` to [receive queries without a
  prefix](#answers-without-a-prefix). An answer-only plugin can omit prefixes.

- `launcher_search({"prefix":"echo","query":"hello"})` gets the matched prefix
  and the rest of the query separately, and returns rows:

  ```json
  {
    "rows": [
      {
        "title": "hello",
        "detail": "Copy this text",
        "icon": "edit-copy",
        "actions": [{ "title": "Copy", "type": "copy", "text": "hello" }]
      }
    ]
  }
  ```

A row needs a `title`. Its optional fields:

- `detail`: a second line.
- `icon`: overrides the source's icon; without either, a generic icon shows.
- `actions`: runs when you press **Enter** (a single action runs directly;
  multiple actions open a picker). Rows without actions are informational.
- `completion`: text inserted into the search field when you press **Tab**.
- `alternate`: an action for Ctrl+Enter.
- `id`: stable across searches, for [ranking by use](#ranking-by-use).
- `shortcut`: a key combination such as `Super+Enter`, displayed as a keycap
  at the right, like a command shortcut. Displaying it creates no binding.
- `swatch`: a colour in `#rrggbb` format to show in place of the icon,
  as in colour answers.
- `character`: up to four characters on a tile in place of the icon,
  as in character answers. Put the character's name in `title`.
- `large`: shows the title in larger, bold text, as in answers.

The launcher's built-in answers use the same row format. A sum uses
`{"title":"4","detail":"2 + 2","icon":"glyph:calculator","large":true}`
with a copy action. Colour answers use `swatch`, and character answers
use `character`.

The footer shows Tab and Ctrl+Enter when a row has them. Tileception keeps up
to 64 rows and 16 actions per row, and skips invalid rows and actions,
including unknown action types, while showing the rest.

Every action has a `title` and a `type`:

```json
{"title":"Copy","type":"copy","text":"hello"}
{"title":"Open","type":"open","target":"https://example.org"}
{"title":"Run","type":"run","command":"printf","args":["%s\\n","hello"]}
{"title":"Remember","type":"tool","name":"remember","arguments":{"text":"hello"}}
{"title":"Terminal","type":"terminal","directory":"/home/me/src"}
{"title":"Set up","type":"settings","page":"Smart home"}
{"title":"Unlock","type":"prompt","prompt":{"title":"Unlock vault","steps":[]}}
```

| Type       | Does                                                                                    |
| ---------- | --------------------------------------------------------------------------------------- |
| `copy`     | Copies `text` to the clipboard and leaves the launcher open                             |
| `open`     | Opens a path or URL with `xdg-open`                                                     |
| `run`      | Starts an executable with literal arguments and closes the launcher                     |
| `tool`     | Calls a tool on the same plugin, keeps the launcher open and shows success or the error |
| `terminal` | Opens the user's terminal in a folder                                                   |
| `settings` | Opens the Settings page with that title                                                 |
| `prompt`   | Asks for input in the launcher; see [Prompts](#prompts)                                 |

A `tool` action's result cannot trigger further actions.

Add `"sensitive": true` to a copy of a password or one-time code. The copy
then carries `x-kde-passwordManagerHint: secret`, which clipboard managers
following KDE's convention skip. [Clipboard
persistence](configuration.md#clipboard) does not keep it, and handoff does
not offer it to linked machines, which then hold nothing from this machine's
clipboard until the next copy. Pasting on this machine works as usual.

#### Ranking by use

Set `"ranked": true` in `launcher_info` to rank a source's rows like apps.
The launcher sorts by title match against the query after the prefix, then
by how often and how recently each row was used. Ties keep the plugin's
order.

Tileception counts a selection when a row's action runs. It tracks use by
plugin ID and row `id`, so reuse the same `id` for the same result across
searches. Tileception skips rows without an ID when counting selections.
Rows appended later stay below the ranked results.
`$XDG_STATE_HOME/tileception/launcher-row-usage.toml` stores up to 500 rows
across all plugins and drops the least recently used rows first.

#### Answers without a prefix

Set `"answers": true` in `launcher_info` to receive queries without a prefix,
such as "set a timer for 10 minutes" for Timers.

* `launcher_answer({"query":"set a timer for 10 minutes"})` returns
  `{"rows":[...]}` in the same format as `launcher_search`. Most queries
  should return no rows.

Once a query reaches three characters, the launcher sends it on each
keystroke, except for `>` commands, `:` character queries, paths and
`plugins`. Each new keystroke cancels the previous request, as with search.
Respond quickly and return rows only for queries clearly meant for your plugin.

The launcher shows its own results immediately. It inserts answers that
arrive within 100 milliseconds above those results in plugin order, with
up to two rows per plugin and three total. It drops late answers and stops
sending queries to a plugin after three consecutive late responses. The
plugin can receive queries again after plugins reload. Enable answers only
if your plugin needs access to what users type in the launcher.

#### Prompts

A `prompt` action replaces the plugin's results with a small dialog, for
example to unlock a vault. It works in rows, action lists and `alternate`, not
in panel blocks, bar chips or cards.

```json
{
  "title": "Unlock",
  "type": "prompt",
  "prompt": {
    "title": "Unlock vault",
    "detail": "optional subtitle",
    "icon": "glyph:lock",
    "steps": [
      {
        "id": "key",
        "kind": "wait",
        "text": "Touch your security key",
        "tool": "unlock_key",
        "arguments": {},
        "timeout": 30,
        "alternate": { "title": "Use passphrase instead", "step": "password" }
      },
      {
        "id": "password",
        "kind": "fields",
        "text": "optional explanation",
        "fields": [
          { "name": "passphrase", "label": "Passphrase", "secret": true }
        ],
        "submit": "Unlock",
        "tool": "unlock_password",
        "arguments": {}
      }
    ]
  }
}
```

The prompt opens on its first step; Escape returns to the results. A prompt
has at most eight steps. Each step has a unique `id`, optional `text`, and a
`tool` on the same plugin with optional `arguments`. There are two kinds:

- `fields`: one to four inputs. Tab and Up/Down move between them. Enter on
  the last one, or the `submit` button (default "Continue"), calls the tool
  with `arguments` plus each field's `name` and value. A field's optional
  `value` fills it when the step opens, such as a default or the current
  setting. `secret` fields always start empty, are masked, cannot be copied,
  are never logged and are wiped once sent. A step with one field and no
  `alternate` shows the button beside the input.
- `wait`: calls the tool as soon as the step opens and shows `text` meanwhile.

`timeout` is 3 to 60 seconds; the default is 30 for a wait and 3 for fields.
A plugin that misses its timeout is ended like any other, so answer with an
error shortly before it. `alternate` switches to another step, by its button
or Ctrl+Enter. Leaving a step during a call sends `notifications/cancelled`;
the plugin keeps running and may skip the answer.

The tool's answer decides what happens next:

- `isError: true`: the step shows the error and empties its secret fields.
  Press **Enter** to retry a wait step.
- `{"step":"<id>","text":"..."}`: switches to that step and shows the text.
- `{"action":{...}}`: closes the prompt and runs a `copy`, `open`, `run`,
  `terminal` or `settings` action, as if chosen from the row.
- Anything else: closes the prompt and searches again.

Text and messages are cut to two lines. Invalid prompts are skipped like
other invalid actions.

#### Progressive results

Each `launcher_search` call carries `_meta: {"tileception/generation": 123}`
in its arguments. A plugin can answer at once with what it has, then append
rows as background work finishes:

```json
{
  "jsonrpc": "2.0",
  "method": "notifications/tileception/launcher_append",
  "params": {
    "generation": 123,
    "rows": [
      {
        "title": "Later result",
        "actions": [
          { "title": "Open", "type": "open", "target": "https://example.org" }
        ]
      }
    ]
  }
}
```

Echo the generation unchanged, and send additions only after the initial
answer. Appended rows go below the others, in the order they arrive, up to 64
in total, and are validated like the initial rows. The selection and scroll
position stay where they are, and duplicate rows are ignored. Tileception
ignores additions for an older query, even one with the same text, and while
the launcher is closed or an action list is open.

The initial answer still has the three-second deadline; background work does
not extend it. Drop pending work when a new search arrives, and do not put
private query text in diagnostics.

### Panel block

The `tileception://panel` resource is the plugin's block in the notification
panel. The plugin describes it; Tileception lays it out, draws it, and keeps
folding, the chosen view and the selected row across updates.

```json
{
  "title": "Home",
  "icon": "glyph:home",
  "summary": "all off",
  "summary_open": "2 on",
  "active": 2,
  "views": [
    {
      "title": "Rooms",
      "items": [
        {
          "type": "group",
          "title": "Living room",
          "detail": "21°",
          "items": [
            {
              "type": "row",
              "id": "lamp",
              "title": "Lamp",
              "detail": "80%",
              "icon": "glyph:bulb",
              "tint": "warm",
              "enabled": true,
              "switch": {
                "on": true,
                "action": {
                  "type": "tool",
                  "name": "toggle",
                  "arguments": { "device": "lamp" }
                }
              },
              "levels": [
                {
                  "title": "Brightness",
                  "value": 80,
                  "unit": "%",
                  "action": {
                    "type": "tool",
                    "name": "set",
                    "arguments": { "device": "lamp" }
                  }
                }
              ]
            }
          ]
        }
      ]
    }
  ],
  "footer": {
    "text": "2 of 3 reachable",
    "good": true,
    "actions": [
      {
        "title": "All off",
        "enabled": true,
        "action": { "type": "tool", "name": "all_off" }
      }
    ]
  }
}
```

`enabled` defaults to `false` on rows, cards, buttons and footer actions, and
a disabled one is drawn faded and ignores clicks. Set `"enabled": true` on
everything the user should be able to use.

- The header shows `title` and `summary`, or `summary_open` while the block is
  unfolded. The block starts folded while `active` is 0 and unfolds when
  `active` changes; folding by hand holds until it changes again.
- `notice` (`{"text","action"}`) replaces the items, for example with a setup
  hint. Clicking the block runs its action.
- `buttons` sit in the header, before the chevron: each with a `title` or
  `icon`, `primary`, `warning`, `enabled` and `action`. A `switch` (`on`,
  `pending`, `action`) goes after them. A block without a `title`, `icon` or
  `buttons` has no header.
- With more than one entry in `views`, the header gets a switch between them.
- `footer` has a `text`, `good` (lights the dot before the text) and
  `actions`, each with a `title`, `enabled` and `action`.
- Items are `group`, `row`, `card`, `banner`, `month`, `field`, `rule`,
  `space`, `text`, `progress` and `buttons`. A group
  is a heading that folds its `items` when clicked, with an optional
  `detail`; with `visible`, it shows that many rows at a time, with a thin
  bar for where they are, and in a popover the wheel scrolls through the
  rest.
- A row has an `id` (unique in the block, so the selection survives updates),
  `title`, `detail`, `icon`, `tint`, `dim` (dimmer title, for something
  switched off), `alert` (detail in the danger colour), `enabled`, an optional
  `switch` (`on`, `pending`, `action`), `levels`, and a `trend` like a card's,
  drawn small at the right of a row without a switch. Clicking a row with
  levels selects it and shows them.
  A row can also have a `value` (a short reading at the right), an `action`
  run when the row is clicked, `buttons` at the right, like a card's, and a
  `mark`, a small `glyph:` icon at the right such as `glyph:lock`. In a
  popover, a row with a `tag` is a compact line (the word in an outlined tag
  in the row's tint, the detail after it, the value at the right), and a row
  with `stripe` has a thin bar in its tint instead of the icon, as events do.
- A level is a bar from 0 to 100 with `title`, `value`, and `unit` or `steps`
  (words spread over the range, such as Warm, Neutral and Cool), and `look`
  (`plain` or `warmth`). Dragging sends its tool action with `value` added to
  the arguments, up to eight times a second and once more on release. The
  scroll wheel adjusts a level just like a sound slider. Each wheel step
  adjusts the level by 5 or moves to the next label in `steps`. Tileception
  sends the new `value`.
- A card is a larger tile with:
  - `id`, `title`, `detail`, `icon`, `tint` and `enabled`;
  - `image`, an absolute path or a `data:image/...;base64,` URI for an image
    such as cover art or an avatar. The [dashboard image](#dashboard) limits
    apply (8 MiB and 4096 pixels per side). Tileception scales the decoded
    image to at most 128 pixels per side and shows the icon while loading or
    if loading fails;
  - `value`, a big reading such as a temperature. Without it, the title takes
    its place;
  - `lit`, which makes the stepper's value and chosen options stand out while
    the thing is on;
  - `title_action`, run when the title is clicked;
  - `buttons`, right of the title. Each has a `title`, `icon`, `primary`
    (filled with the accent, for the main button), `enabled` and `action`,
    and shows its `glyph:` icon, or its title without one. With `hover`, a
    button shows only while the pointer is over the card or the keyboard is
    on it;
  - `stepper` (`value`, `minus`, `plus` actions) and `switch`, after the
    buttons;
  - `choices`: rows with a `title` and `options`, each with `title`,
    `selected` and `action`;
  - `trend`: `span` in seconds and `lines`, each with `points` as
    `[seconds ago, value]` pairs. `dashed` draws a target; `secondary` draws a
    second kind of reading, such as humidity beside temperature, in the
    second accent colour on its own scale;
  - `progress`: a bar along the bottom, `{"value": 0 to 100}`.
- A `banner` is a large `title` over a `detail`, such as the time over the
  date.
- A `month` shows a month of days, Monday first, with week numbers: `year`,
  `month` (1 to 12), and dates as `YYYY-MM-DD` for `today`, `selected` (ringed)
  and `marked` (dotted). `previous` and `next` are the arrows, which the wheel
  over the month also sends; `title_action` runs when the month's name is
  clicked, and `day` when a day is: a `tool` action gets `date` added to its
  arguments.
- A `field` uses Tileception's single-line editing controls. It
  has `id`, `label`, `placeholder`, `value` (the initial text) and
  `secret`. A secret field starts empty and masks text with dots. Use
  **Show** or **Hide** to toggle the mask. `submit` and `cancel` use the
  same format as footer buttons. Press **Enter** to run `submit` and
  **Escape** to run `cancel`. Tileception keeps the text, and
  a `tool` submit gets it as `text` in its arguments; it is then forgotten, and
  so is anything typed when the popover closes. A field has the keyboard while
  its popover is open.
- A `rule` is a line across; a `space` is `height` pixels of room; a `text`
  is a `note` (small), a `message` (centred, where a list would be) or a
  `caption` (small, centred, under buttons), chosen by `look`, in the danger
  colour with `alert`; a `progress` is a bold `title`, a `detail` and a bar to
  `value` (0 to 100); `buttons` are footer-like actions side by side, sharing
  the width.
- Footer actions can be `primary` (filled with the accent) or `warning`, and
  are as wide as their titles.
- Tints are `accent`, `cool`, `warm`, `danger`, `muted` (the default) and
  `faded`.
- Actions take the launcher's action shapes, except `prompt`. Panel tool calls
  never cancel each other.

Use `tileception msg plugin <id> panel` in scripts and key bindings to fold
a plugin block, switch views or select a row without clicking.

```sh
tileception msg plugin home panel fold          # or unfold
tileception msg plugin home panel view All      # a view by its title
tileception msg plugin home panel select lamp   # a row by id or title
```

Select a row to show its level bars. While a plugin's [chip
popover](#bar-chips) is open, `view` and `select` act on the popover.
`fold` and `unfold` always act on the panel block, since popovers cannot
fold. The commands return an error if the plugin has no block or the
requested view or row does not exist.

Users can drag blocks into another order (see [Using
Tileception](usage.md#arranging-the-panels-blocks)). The order is saved in
`$XDG_STATE_HOME/tileception/plugin-order.toml` (normally
`~/.local/state/tileception/plugin-order.toml`) and also orders bar chips,
launcher cards and dashboard items. Plugins missing from the file, such as new
ones, follow in priority order. Delete the file to go back to the priority
order.

### Bar chips

The `tileception://bar` resource holds the plugin's chips. They show left of
the clock for plugins with a `[bar]` block, among Tileception's own chips:
after them, in the panel's order, until the user drags chips elsewhere. That
order is kept in `$XDG_STATE_HOME/tileception/bar-order.toml`, nearest the
clock first, with `network`, `updates`, `event` and `media` for Tileception's
chips and `plugin:<id>` for all of a plugin's chips:

```json
{ "chips": [{ "label": "Floor lamp", "icon": "glyph:bulb", "tint": "warm" }] }
```

A chip has a `label`, an `icon` and a `tint`, and optionally:

- `icon_only`: only the icon, without the pill and its label, like the bell.
  The label then shows as the tooltip's title.
- `badge`: a count over the icon's corner, like the bell's unread count.
  Zero shows none, and counts past 99 show as 99+.
- `tooltip`: `{"title","text"}`, shown while the pointer is over the chip.
- `action`: what clicking it does.
- `popover`: a block that opens under the chip when it is clicked.

Clicking a chip runs its `action`. Without one, it opens its `popover`, or
else the notification panel with the plugin's block unfolded. Return an
empty list to show nothing.

A popover is a [panel block](#panel-block) in the same format: header,
views, groups, rows, cards, levels and footer, laid out and drawn by the same
code as in the panel. It is never folded and cannot be dragged elsewhere.
Clicking beside it, clicking its chip again or Escape closes it; an action
that leaves for something else, such as `open`, closes it too, while `tool`
and `copy` keep it open. It is as tall as its content, up to the screen's
edge; items that do not fit are left out above the footer, so keep it short.
To update it, send `notifications/resources/updated` for
`tileception://bar`.

```json
{
  "chips": [
    {
      "label": "Odoo",
      "icon": "glyph:bell",
      "icon_only": true,
      "badge": 2,
      "tooltip": { "title": "Odoo", "text": "1 mention, 1 unread chat" },
      "popover": {
        "title": "Odoo",
        "icon": "glyph:bell",
        "summary": "3 unread",
        "views": [
          {
            "title": "Unread",
            "items": [
              {
                "type": "card",
                "id": "chat/210",
                "title": "Rien Everts",
                "detail": "test · 13:52",
                "enabled": true,
                "buttons": [
                  {
                    "title": "Open",
                    "enabled": true,
                    "action": {
                      "type": "open",
                      "target": "https://odoo.example/odoo/discuss"
                    }
                  }
                ]
              }
            ]
          }
        ],
        "footer": {
          "text": "Checked 14:07",
          "good": true,
          "actions": [
            {
              "title": "Refresh",
              "enabled": true,
              "action": { "type": "tool", "name": "refresh" }
            }
          ]
        }
      }
    }
  ]
}
```

Built-in chips are drawn by the same code: the network chip is an icon-only
chip, and the bell's count is drawn as a chip's badge is. The Updates,
Network and calendar cards are popovers too, blocks in this format: anything
they show, a plugin's popover can show.

A popover's block can also set `width` (360 by default), `inset` from the edge
(14), `min_height`, and `rule`. Setting `rule` draws a line under the header,
styling it as a list heading with a smaller title and the switch beside it.
A popover draws its header, rows and footer as the built-in cards do: a
larger title, rows with `tint: "accent"` highlighted (bold title, accent
detail), plain buttons, and the footer at the bottom under a line.

In a popover, press **Tab**, **Shift+Tab** or the arrow keys to move between
controls (header buttons, interactive rows, row switches, row and card buttons,
month arrows and footer actions). Press **Enter** to run the selected control
(or the `primary` control before anything is selected), and press **Space** to
run the selected control. A group with `visible` acts as a single tab stop,
with its first row selected and highlighted when the popover opens. Use the
arrow keys, **Page Up**, **Page Down**, **Home** and **End** to scroll through
the list, and press **Enter** to run the selected row's action (or its first
button). With multiple scrollable groups, the first receives keyboard focus and
**Tab** moves to the next. Give rows an `id` so the selection persists if their
order changes. When the block updates, focus stays on the selected control
while its `action` matches; month arrows and rows with an `id` (and their
switches) keep focus even when their `action` changes. Without a `primary`
control, press **Enter** to run the first button in a `buttons` row. While a
field is visible, it holds keyboard focus.

### Settings page

Define a Settings page in the `tileception://settings` resource. Settings
lists plugin pages in panel order after the built-in pages. The sidebar
shows the block's `icon` and `title`. The page shows `summary` below the
title. Open the page with `tileception msg plugins configure <id>` or
a `settings` action with the page title or plugin ID.

Use the [panel block](#panel-block) format. Settings draws a single column
of cards, like its built-in pages. Each `group` gets a titled card. Items
outside groups go in separate untitled cards, and each `rule` starts a
new card.

```json
{"title":"Lamps","icon":"glyph:bulb","summary":"Your Hue bridge",
 "views":[{"items":[
   {"type":"text","text":"Press the bridge's button, then click Connect."},
   {"type":"field","id":"host","label":"Bridge","detail":"Address of the bridge on your network",
    "placeholder":"192.168.1.2","value":"192.168.1.20"},
   {"type":"field","id":"room","label":"Room","value":"living",
    "options":[{"title":"Living room","value":"living"},{"title":"Kitchen","value":"kitchen"}]},
   {"type":"group","title":"Account","items":[
     {"type":"field","id":"key","label":"API key","secret":true,"saved":true,"placeholder":"Not set"},
     {"type":"row","id":"sensors","title":"Read sensors","detail":"Every minute","enabled":true,
      "switch":{"on":true}},
     {"type":"buttons","buttons":[{"title":"Test","enabled":true,"action":{"type":"tool","name":"test"}}]}]}]}],
 "footer":{"text":"Connected to 12 lamps","good":true,
   "actions":[{"title":"Connect","primary":true,"enabled":true,"action":{"type":"tool","name":"connect"}}]}}
```

Settings supports these items and skips unsupported ones.

- `field`: a text or secret field with the standard Tileception editing
  controls. Add `options` for a choice field. Each option has a `title`.
  Its `value` defaults to the title. The field's `value` sets the initial
  text or selection. `detail` appears below the label.
- `row`: a `title` and `detail`, with a `switch`, `buttons` or a `value` on
  the right. Give every row with a switch an `id`.
- `buttons`: side-by-side buttons sized to their titles.
- `text`: a note. Set `alert` to draw it in the danger colour.
- `space`: a gap between items.

Set `"folded": true` on a group to show only its title until the user clicks
it, for example for a setup guide. The card stays as the user left it while the
page is open, and an [error](#applying-changes) on one of its fields unfolds
it. Panel blocks fold groups the same way.

The footer's `actions` appear as buttons below the cards on the right.
The footer's `text` supplies the status line below the page title. Set
`good` to false to use the danger colour. To update the footer while
connecting, for example, send `notifications/resources/updated` for
`tileception://settings`.

#### Applying changes

When you edit a field, choice or switch, a dot appears next to the page
in the sidebar. Tileception keeps the draft as you move between pages.
Use **Apply changes** or **Discard** to apply or discard edits alongside
built-in settings. Closing Settings clears the draft. Settings pages use
the shared controls in place of a separate Save button and ignore field
`submit` and switch `action` properties.

When you click **Apply changes**, Tileception calls the plugin's
`settings_apply` tool for each changed page. It passes every field's
string value and every switch's `true` or `false` under its `id`. The plugin
validates and saves the values, then sends `notifications/resources/updated`
for `tileception://settings` to refresh the page.

```json
{"host":"192.168.1.20","room":"kitchen","key":"","sensors":false}
```

The plugin can return field errors and a status:

```json
{"errors":{"key":"This key was refused"},"status":"Not connected","good":false}
```

- If the response has no `errors`, Tileception clears the draft and shows the
  plugin's values again.
- If the response contains field `errors`, Tileception keeps the draft
  so you can correct it. Each error appears in the danger colour below
  the field with the matching `id` until you edit that field or the next
  response arrives.
- `status` replaces the status line until the footer text changes. `good`
  defaults to true.
- Tileception treats `isError: true`, a missing `settings_apply` tool or
  no response within the usual three seconds as a failed submission.
  It keeps the draft and shows the error in the status line.

Buttons such as **Test** and **Connect** run their actions immediately and
wait for the response. A `tool` action receives the current field and switch
values, including unapplied edits, alongside its own arguments. It can
return `errors` and `status` just like `settings_apply`. If the button saved
those values, return `"applied": true` to clear the page's draft. Start longer
work,
such as connecting, in the background and report progress through the
status line.

A field shows the plugin's `value` until the user edits it. Secret fields
start empty. Keep the saved value when you receive an empty secret, and never
send the stored secret back. Set `"saved": true` to show **Saved** in place of
the placeholder when the plugin has a saved secret. **Saved** also appears
when the user submits a secret with Apply changes and the plugin returns no
error for that field. The label stays until Settings closes, or until the
plugin returns `"saved": false` because it did not keep the secret.
Tileception wipes typed secrets after the plugin accepts changes, when the
user clicks Discard or when Settings closes.

The format supports one column and one live status line. The plugin
supplies field validation.

### Launcher cards

The `tileception://launcher` resource holds cards shown under the launcher
while it is open, such as the timers plugin's card for each timer:

```json
{
  "cards": [
    {
      "id": "tea",
      "title": "Tea",
      "detail": "Timer running",
      "value": "2:41",
      "icon": "glyph:clock",
      "tint": "accent",
      "enabled": true,
      "buttons": [
        {
          "title": "Pause",
          "icon": "glyph:pause",
          "primary": true,
          "enabled": true,
          "action": {
            "type": "tool",
            "name": "pause",
            "arguments": { "timer": "tea" }
          }
        },
        {
          "title": "Stop",
          "enabled": true,
          "action": {
            "type": "tool",
            "name": "stop",
            "arguments": { "timer": "tea" }
          }
        }
      ],
      "progress": { "value": 35 }
    }
  ]
}
```

These are the panel block's cards, drawn the same way, up to four per plugin.
They stack under the built-in media card, in plugin order. Cards that do not
fit above the bottom of the screen are left out, last ones first, so a long
list of results can hide them all.

Cards respond to the pointer only. Tool and copy actions leave the launcher
open with the query and results as they were; `open`, `run`, `terminal` and
`settings` close it. To animate a card, such as a countdown, send
`notifications/resources/updated` each time it changes.

### Dashboard

The dashboard shows beside the welcome screen when the desk is clear or empty,
and behind the windows while Super+D is held. [Using
Tileception](usage.md#the-dashboard) describes how users arrange, remove and
add items.

Plugins with a `[dashboard]` block put items on it from the
`tileception://dashboard` resource:

```json
{
  "items": [
    {
      "type": "card",
      "id": "tea",
      "title": "Tea",
      "value": "2:41",
      "icon": "glyph:clock"
    },
    {
      "type": "image",
      "id": "radar",
      "title": "Rain radar",
      "size": "medium",
      "src": "/home/me/.cache/radar.png",
      "action": { "type": "open", "target": "https://example.org/radar" }
    },
    { "type": "surface", "id": "lamp", "title": "Lava lamp", "size": "large" }
  ]
}
```

- `card` is the panel block's card, drawn the same way and as tall as its
  content.
- `image` is a PNG, JPEG, WebP or SVG: an absolute path to a regular file of
  at most 8 MiB, or a `data:image/...;base64,` URI. Files are read again after
  each `notifications/resources/updated`, so any program that can write an
  image file can draw on the dashboard. Clicking the image runs its optional
  `action`.
- `surface` is drawn by the plugin itself; see [Dashboard
  surfaces](#dashboard-surfaces).

A plugin shows up to 64 cards, and up to six images and surfaces together.
Items past either limit are left out. Images and surfaces have the lower
limit because each holds a picture of up to 4096 pixels a side in memory, so
the limit keeps one plugin from taking a large share of it. A seventh
surface's `get_item` is a `too_many` protocol error.

`size` sets the initial height of an image or surface: `small`, `medium` or
`large` (3, 6 or 9 cells on the dashboard's 44-pixel grid). Every item starts
one dashboard column wide, up to eight cells. Users can resize items a cell at
a time, overriding `size`; surfaces receive the new size in a `configure`
event. Tileception frames images and surfaces with their `title` and the
plugin's name.

An invalid item, such as one with an unknown `size`, is skipped with a warning
in the log; the plugin's other items still show.

Give each item a stable, unique `id`. Tileception remembers where the user
put an item, and whether they removed it, by `<plugin id>/<item id>`, which is
also the name `tileception msg dashboard` uses. New items fill the first free
spaces down the left of the welcome screen, then down the right and above
the clock. Tileception skips items that do not fit. Notifications come
first. By default, media comes next, followed by plugins in panel order.
If the user reorders their bar chips, media and plugins follow that order.

An installed plugin whose `[dashboard]` block is switched off, or which is
itself switched off, is offered under the **+** in the welcome screen's
footer. Choosing it switches it on in `config.toml`.

#### Dashboard surfaces

With `surface = true` in its `[dashboard]` block, a plugin is started with
`WAYLAND_SOCKET`, one end of a Wayland connection made for it alone. Wayland
client libraries (libwayland in C, pywayland, wayland-rs and others) use it in
place of `WAYLAND_DISPLAY` without extra code. The connection offers
`wl_compositor`, `wl_subcompositor`, `wl_shm`, `zwp_linux_dmabuf_v1` (where
Tileception runs on a GPU, so not in a nested or software-rendered instance),
`wp_viewporter`, `wp_fractional_scale_manager_v1`, a `wl_seat` with a pointer
and no keyboard, and
[`tileception_dashboard_v1`](../resources/protocols/tileception-dashboard-v1.xml),
installed as `/usr/share/tileception/protocols/tileception-dashboard-v1.xml`.
It has no windows, outputs, clipboard or screen capture.

To draw an item:

1. List it as a `surface` item in the dashboard resource.
2. Create a `wl_surface` and pass it to `tileception_dashboard_v1.get_item`
   with the item's `id`.
3. Draw at the size and buffer scale from the item's `configure` event, in
   buffers of at most 4096 pixels a side. A size of 0 by 0 means the item is
   not on screen; keep the last buffer.

A toolkit that draws on the GPU (EGL or Vulkan) finds `zwp_linux_dmabuf_v1`
and passes its buffers without copying them through shared memory. The
buffer scale in `configure` is the screen's scale rounded up, so at a scale of
1.5 such a buffer is drawn smaller than it is. To stay sharp there, take a
`wp_fractional_scale_v1` for the surface, draw the configured size times its
`preferred_scale`, and give the buffer the configured size with
`wp_viewport.set_destination`; GTK, Qt and SDL do this by themselves.

Buffers have limits too: a `wl_shm_pool` of at most 64 MiB (one buffer of
the largest size), at most 24 pools, and at most 48 buffers at a time,
shared memory and dmabuf together. Destroy a buffer of a size the item no
longer has once its `release` event says Tileception is done with it. A
plugin that goes over a limit, with shared memory or a dmabuf, loses its
connection, with the reason in the protocol error.

Tileception clips what is drawn to the item's size. Frame callbacks arrive
only while the item is on screen, so a plugin that draws on each callback
uses no CPU while the dashboard is hidden. The surface gets pointer motion,
buttons and scroll while the pointer is over it.

The protocol limits what the plugin can do to the desktop, not what its
process can do: it still runs as the session user, unless its manifest
[confines it](#confined-plugins).

[`resources/plugins/lava-lamp`](../resources/plugins/lava-lamp) is a complete
example in Python with pywayland: a lava lamp that changes colour when
clicked, and a card whose Shake button calls the plugin's tool. Install
pywayland, copy `lava-lamp.toml` to `~/.local/share/tileception/plugins/` and
set its `command` to the absolute path of `lava-lamp.py`.

#### Confined plugins

A plugin that only draws and answers needs neither the user's files nor the
network. With `confined = true` in its `[dashboard]` block, its process, and
whatever that process starts, gets only:

- the system folders to read and run programs from: `/usr`, `/bin`, `/sbin`,
  `/lib*`, `/etc`, `/opt`, `/nix/store`, `/sys` and the font cache;
- the place it is installed, to read and run: its Python environment and the
  Python that environment was made from, or the folder its program lies in.
  A program in a shared `bin` such as `~/.local/bin`, directly in the home
  folder, or in a folder the home folder lies in (`/home`) gets only its own
  file. Arguments never open anything, with one exception: the script that
  a system interpreter (`python3`, `node`, `ruby`, `perl`, `lua`, `bash`,
  `sh`) gets as its first argument is readable, as that one file. Modules
  beside such a script are not, so a plugin added by hand as
  `command = "python3"` with a script must be a single file to run confined;
  install it instead, or make the script the `command`, to open its folder.
  Python packages from `pip install --user` live in `~/.local/lib`, which a
  confined plugin cannot read: the [lava lamp](#dashboard-surfaces) runs
  confined only with pywayland installed system-wide or in its own
  environment;
- one private folder to write, `$XDG_STATE_HOME/tileception/plugins/<id>`
  (`~/.local/state/tileception/plugins/<id>`), kept between runs and named in
  `TILECEPTION_PLUGIN_DATA`. `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR` and `TMPDIR`
  point into it, so caches, temporary files and the buffer files Wayland
  libraries create land there. A program written there cannot be started,
  though an interpreter can still read a script from it;
- `/dev/null`, `/dev/zero`, `/dev/full`, `/dev/random`, `/dev/urandom` and
  the GPU in `/dev/dri`;
- what it was started with: its pipes to Tileception and, with
  `surface = true`, its dashboard connection;
- a small environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`,
  `LANGUAGE`, `LC_*`, `TZ`, `XDG_DATA_DIRS`, `XDG_CONFIG_DIRS`, `PYTHON*`
  and `TILECEPTION_PROTOCOLS` from the session, and the variables above.
  The addresses of the session's bus, displays and SSH agent, and whatever
  tokens the session's environment holds, stay behind.

Everything else is refused: the home folder, `/tmp`, the session's runtime
folder, other disks. The plugin can still see that a file exists and how big
it is, never what is in it.

It cannot make a socket that reaches anything: `socket`, `connect`, `bind`
and `io_uring_setup` are refused, and of socket pairs only stream and
sequenced-packet ones are left, which talk to each other alone. So it has no
network (TCP, UDP or anything else, the local machine included), no D-Bus,
and no way to the desktop's own Wayland or X11 display or to other programs'
sockets. What is not covered: a socket that another program hands it over a
connection it already has. Tileception hands it none.

Linux's Landlock and seccomp do this, applied by Tileception before the
plugin's program starts; the plugin needs no code for it and cannot undo it.
Landlock needs Linux 5.13 or later. From Linux 6.12 the plugin also cannot
send signals to programs outside itself; before that it can, as the session
user. On a kernel without Landlock a plugin that asks for confinement is not
started, and the log says why, instead of running unconfined.

Confinement starts when Tileception runs the plugin. Installing does not have
it: `plugins add`, updating and removing run the package's installer and the
plugin's own `install`, `status` and `uninstall` as the session user with
everything that user can reach, as any installed program does. Confinement
protects against what a plugin does while it runs, not against a package you
should not have installed.

The option belongs to the plugin's one process, so it also holds for the
plugin's launcher rows, bar chips and panel block, and when its dashboard
items are switched off. `[plugins.<id>.dashboard] confined = false` in
`config.toml` lifts it for a plugin you trust, and `confined = true` there
confines a plugin whose manifest does not ask; a plugin that needs the
network or your files then fails where it uses them.

### Wizard tools

A `tileception://doctor` resource names the tools the [Wizard](wizard.md)'s agent
may use, from the plugin's `tools/list`, and what to tell the agent about
them:

```json
{
  "tools": ["status", "why", "set", "toggle"],
  "instructions": "The user's smart home devices. `status` lists them."
}
```

The Wizard gives its agent one MCP server per plugin, named after the plugin ID,
when an agent conversation starts: a plugin installed later reaches the agent
from the next conversation (`/clear`) or restart (`/restart`). The server is
`tileception doctor-mcp <id>`, which the agent starts. It lists the tools with
their `tools/list` entries (without `outputSchema`) and passes each call to
Tileception, which applies [the Wizard's permission mode](wizard.md#plugin-tools)
and then calls the running plugin, like any other tool action. The agent never
starts the plugin itself, and tools the plugin does not name here are refused.

Mark tools that only read with the MCP annotation `"readOnlyHint": true`. The
Wizard's Tweak mode lets bundled plugins' marked tools go ahead without asking;
an installed plugin's tools still ask, since the mark is its own claim. Answer with
`structuredContent`; the agent reads its `text` field when it has one, else
the JSON. The Wizard's calls have the usual three-second deadline once allowed.

### Lock screen

A `tileception://lock` resource provides readings for Tileception's own lock
screen when the plugin has a `[lock]` block. Without that block, nothing from
the plugin appears on the lock screen regardless of what it returns. The smart
home plugin provides the indoor temperature:

```json
{
  "readings": [
    { "title": "Indoors", "value": "21.5°", "icon": "glyph:thermometer" }
  ]
}
```

Readings are read-only: anyone at the locked screen can see them, so they take
no input and have no actions, and a reading should not name people, devices or
rooms. Actions on readings would let anyone at the locked screen run plugin
code with the session user's permissions without unlocking. The only
controls on the lock screen are play and pause in the media strip. The
clock tile shows each reading as a pill with a `glyph:` icon before its
text. Up to two readings per plugin appear in panel order if they fit.
Tileception cuts labels after 32 characters. Return no readings to hide them.

They follow the lock screen's privacy: when its `[lock]` settings in
[`greeter.toml`](greeter.md#settings) show neither media nor the notification
count, the lock screen shows nothing of the session until unlocked, readings
included. They never show on the login screen, nor on the screen of an external
locker such as swaylock, which draws only itself. Launcher sources never reach
the lock screen; only this resource does.

### On-screen display

Send a notification to show a card at the bottom of the screen, where
Tileception shows volume and brightness changes.

```json
{"jsonrpc":"2.0","method":"notifications/tileception/osd",
 "params":{"title":"Desk lamp","icon":"glyph:bulb","value":40,"unit":"%"}}
```

Send the notification in response to a user action, such as a key binding
that calls a tool with `tileception msg plugin`. Plugins and built-in levels
use the same card format.

- `title`: bold text beside the `icon`, which uses a `glyph:` name.
- `value`: a level from 0 to 100. Tileception draws a bar below the title
  and a label on the right, using `unit` or `steps` as in a
  [panel level](#panel-block). Set `label` to text such as `Off` to
  override the label.
- `text`: a short message in place of the bar. It appears below the title
  if you provide one. For example,
  `{"title":"Living room","text":"Scene: Evening"}`.
- `dim`: mutes the icon and bar to show that something is off.
- `alert`: draws the icon and label in the warning colour to show a problem.

Include a `title` or `text`. Tileception truncates each at 64 characters.
A new card from the same plugin replaces its current card without fading
in again, just like holding a volume key. Cards stay visible for
`osd_timeout_ms`. `[media] osd = false` disables them, and Tileception hides
plugin cards while the screen is locked.

### Alarms

Notifications in the `x-tileception.alarm` category play the selected
notification family's alarm sound until dismissed or two minutes pass.
Timers uses this category. Alarms ring in Silent mode if the user
enables `alarms_in_silent`. Do not disturb silences them. Use critical
urgency, as Timers does, to keep the banner visible and show it even in
Do not disturb.

```sh
notify-send --app-name=Tea --urgency=critical --category=x-tileception.alarm "Tea is ready"
```

Any program can send an alarm through `org.freedesktop.Notifications`
without a manifest block. Use this category for audible alarms or reminders
the user has requested. Use ordinary notifications for other alerts.

### Commands

`tileception msg plugin <id> <tool> [json]` calls a plugin's tool with a JSON
object of arguments, for scripts and key bindings. It prints the result's
`text` field, or the whole JSON without one, and waits up to five seconds. A
plugin cannot use the reserved ID `add` with this command. The tool name
`panel` is reserved for `tileception msg plugin <id> panel ...`, which
controls the plugin's [panel block](#panel-block).

The shortcuts editor uses the tool's `description` from `tools/list`,
followed by its argument values. For example, it labels
`plugin home toggle {"device": "Desk lamp"}` as "Switch a device on or off
(Desk lamp)". Keep tool descriptions short so they fit as labels.

## Making a plugin installable

`plugins add` installs Python packages. The repository needs a
`pyproject.toml` with a `[project]` table and one console script, such as
`tileception-odoo`. With several scripts, Tileception uses the one named like
the package, or the one `[tool.tileception] script` names. The script takes
these subcommands:

| Subcommand                  | Does                                                                                                           | Required                |
| --------------------------- | -------------------------------------------------------------------------------------------------------------- | ----------------------- |
| `serve`                     | Speaks MCP on stdin and stdout; the manifest runs this                                                         | yes                     |
| `install --non-interactive` | Writes the manifest and anything else it needs, such as systemd units, and asks nothing                        | yes                     |
| `configure`                 | Asks what it needs in the terminal, then finishes what `install` could not                                     | when it has questions   |
| `status`                    | Prints JSON with `"configured"` (`true` or `false`), `"detail"` and an optional `"setup"` prompt               | when it has `configure` |
| `uninstall`                 | Undoes `install`: stops timers, removes units and the manifest. `--purge` also removes configuration and cache | yes                     |

`install --non-interactive` runs after every install and update, so it must be
safe to run again. It has no terminal and must not wait for input. When it
cannot finish without answers, it does what it can and makes `status` report
`"configured": false`; Tileception then starts setup as described below. Keep
it quick: no other install, update or removal can run until it ends, and it is
stopped after 30 minutes. Start long work, such as a first sync, in the
background without waiting for it, for example with
`systemctl --user start --no-block` on a `Type=oneshot` service.

`status` must answer within a minute. Output that is not JSON, or a missing
`"configured"`, counts as configured.

`configure` may use `input`, `getpass`, a full-screen picker or another
program's login, such as `gh auth login`. Exit with 0 once the plugin works.

When `install` writes no manifest, Tileception writes
`~/.local/share/tileception/plugins/<id>.toml` with the script's absolute path
and `args = ["serve"]`. It adds a block for each location listed in
`[tool.tileception] places` and gets prefixes from `launcher_info`. Provide
a manifest if your plugin needs any other settings.

The manifest's `[bar]`, `[lock]` and `[dashboard]` blocks enable those
locations by default, as they do for bundled plugins. Tileception adds
the corresponding blocks from `places` to the generated manifest.
Users can disable a location with a setting such as
`[plugins.<id>.bar] enabled = false`.

An optional `[tool.tileception]` table in `pyproject.toml` adds details:

```toml
[tool.tileception]
id = "2fas"                      # plugin ID; default: the package name without tileception-
script = "tileception-2fas"      # needed when [project.scripts] has several scripts
extras = ["security-key"]        # installed with the package
needs = ["the 2fas CLI"]         # shown before installing
places = ["bar", "lock"]         # Enable bar, lock or dashboard by default.
```

A plugin ID may contain letters, digits, `-` and `_`, and cannot be
`plugins`. `requires-python` is passed to uvenv, whose uv finds or downloads a
Python that fits.

### Setting up in the launcher

A plugin whose questions fit in a few fields can ask them in the launcher
instead of a terminal. Add a `"setup"` key to the `status` output, holding a
[prompt](#prompts) in the same shape a `prompt` action takes:

```json
{
  "configured": false,
  "detail": "No API key yet",
  "setup": {
    "title": "Set up Odoo",
    "icon": "glyph:globe",
    "steps": [
      {
        "id": "connect",
        "kind": "fields",
        "tool": "setup",
        "timeout": 30,
        "submit": "Connect",
        "fields": [
          {
            "name": "web_url",
            "label": "Web URL",
            "value": "https://example.com"
          },
          { "name": "api_key", "label": "API key", "secret": true }
        ]
      }
    ]
  }
}
```

After an install or update with `"configured": false`, Tileception opens this
prompt in the launcher. `plugins configure` opens it whenever `status` offers
one, so it also works for changing settings later: fill each field's `value`
with the current setting. The prompt's tools run in the plugin's `serve`
process, which saves what the fields send.

The tool answers like any prompt step: an error stays on the step and
`{"step": ...}` moves to another. Any other response finishes setup: the
launcher closes, plugins reload, and you'll get a notification that the plugin
is ready. Escape cancels setup.

Start with a `fields` step rather than a `wait`, since the plugin has only
just started when the prompt opens. Ask only what fits in fields, and keep
`configure` for everything else, such as choosing from a long list.
Tileception also runs `configure` when the screen is locked, when another
program is the launcher, when another prompt is open, or when the setup
prompt is invalid.

While it is not configured, a plugin can also answer every search with a
"Set up" row whose action is the same prompt.

For longer setups or settings users may change later, provide a
[page in Settings](#settings-page). If the running plugin provides a
page, `plugins configure` opens it in place of the setup prompt.

## Lifecycle and limits

Each plugin runs on its own worker thread, outside the compositor's event
loop, so a slow plugin only delays itself. Every request has a three-second
deadline, unless a prompt step sets another, and messages are limited to
1 MiB. An idle worker keeps reading, so notifications arrive at once and a
crash shows up without a request.

Editing or closing the launcher cancels its pending search: queued searches
are skipped, an in-flight request gets `notifications/cancelled`, and late
answers are ignored. The plugin keeps running.

A plugin that misses a deadline, closes its pipes or breaks the protocol is
stopped, along with its process group. The next request starts it again after
a one-second pause; a plugin with resources restarts by itself after that
pause, subscribes again and is read anew. A tool error does not restart the
plugin. A failed start or `launcher_info` call shows under `plugins` and is
retried after the next configuration change or reload.

Plugins get `DISPLAY` once Xwayland is ready; plugins already running are
restarted then. All plugin processes are stopped when the configuration
replaces them and when Tileception exits.
