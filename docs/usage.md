# Using Tileception

These are the default controls. Your [configuration](../README.md#configuration)
can change them. Super is usually the Windows key; in a nested window, use Alt
in its place for Super shortcuts.

## The layout

The first tiled window fills the available space. Opening another splits the
focused tile along its longer side. Each split can contain more splits, so your
layout becomes a tree of windows and groups.

For example, keep a browser and notes in one group, and an editor, preview and
terminal in another. Zoom into the development group while working, then zoom
out to see both groups again. The windows stay in the same layout as you move
between views.

## Settings

Choose **Back** to return to the category and keep the draft, including
unfinished input. Choose **Continue editing** to reopen the draft. Click
**Apply changes** to save and apply the edits, or **Discard changes** to undo
the edits on that screen.

On a touchscreen, use one finger to tap Settings controls or drag a control
such as a screen in the display arrangement preview.

If you close Settings with unapplied changes, you'll be asked to **Apply**
(save and close, or press **Enter**), **Discard** (close without saving), or
**Cancel** (or press **Escape** to stay open). Drafts aren't kept after
closing, so Settings always opens with the current `config.toml`.

While Settings is open it follows `config.toml`: when the file changes on disk,
settings you have not touched show the new values. Edited settings keep your
changes; Settings warns you if the file also changed that value, and applying
overwrites the file with your version.

In Settings, use **Ctrl+Page Up/Down** to switch categories and **Alt+Up** to
go Back. **Tab** and **Shift+Tab** move between controls, **Page Up/Down**
scroll the page, and **Ctrl+S** applies the draft. On compact screens the
category sidebar scrolls independently; move the pointer over it to scroll.

### Display Settings

Open **Displays** to arrange screens, choose resolution and refresh rate,
rotate or flip a screen (**Rotation and flip**), change its scale, or split it
into workspace areas. Use **Mirror** to make a screen show another one instead
of a desktop of its own, for example on a projector (see
[Mirroring a screen](configuration.md#mirroring-a-screen)). Disabled connected
screens stay in the list so you can enable them again. At least one connected
screen must remain enabled. Rotation labels follow Wayland's counterclockwise
convention; flipping happens before rotation.

**Apply changes** previews display changes for 15 seconds without saving the
configuration. Choose **Keep changes** to save, or **Revert** to restore the
previous setup. Escape, Alt+Up, closing Settings and the countdown ending also
restore it. Your draft stays available to retry, unless you close Settings and
discard it. A display change or config
reload cancels an active preview. If saving fails, the preview reverts and the
error appears in Settings.

## Moving around

| Shortcut                | Action                                                                |
| ----------------------- | --------------------------------------------------------------------- |
| Super+Arrow keys        | Focus a neighbouring window or group                                  |
| Alt+Tab / Alt+Shift+Tab | Cycle through windows forward / backward                              |
| Super+= / Super+I       | Zoom one level in towards the focused window                          |
| Super+- / Super+U       | Zoom one level out                                                    |
| Super+Scroll up / down  | Zoom in towards the pointer / zoom out                                |
| Super+O                 | Toggle the overview                                                   |
| Super+F                 | Toggle app fullscreen; the app may hide its controls                  |
| Super+M                 | Toggle zoom to the focused window; keep app controls                  |
| Super+[ / Super+]       | Go back / forward through previous views                              |
| Super+A                 | Go to the window that [wants attention](#windows-that-want-attention) |
| Super+Shift+A           | Return to where you were before that                                  |

Each zoom step moves one level through the tree.

A program's own maximize button does what Super+M does. A program that opens
maximized because it remembers being so (Xviewer, for one) opens as a tile
instead. Closing a window you zoomed to on its own takes you back to the view
before, rather than zooming to the window that takes its place.

The overview shows the whole layout. Click a window to zoom to it, or press
Escape to leave the overview and return to your previous view.

## Saved views

Use slots 1 through 9 to return to useful parts of the layout:

1. Zoom to the window or group you want to remember.
2. Press **Super+Shift+1** to save that view in slot 1.
3. Move elsewhere, then press **Super+1** to return.

Use another number for another slot. Saving to an occupied slot replaces its
previous view. Saved slots also appear in the bar; click one to return to it.

Saved views refer to windows in the running session. Recalling one also restores
any minimized windows that belong to it. On a split screen, a slot holds the view
of every area: recalling it restores each area that has a view saved there.

## Windows that want attention

Clicking a link brings an open browser to the front, on whichever screen or
view it is. An open window takes focus only when you just did something that
leads to it: a key, click or touch in the program that asks, or a start or
notification button in Tileception, at most 10 seconds ago. Otherwise the
window is marked in the theme's warning colour and your focus stays where it
is. X11 programs that set their urgency hint are marked too. Newly opened
windows still take focus.

The mark shows wherever the window is:

- Its frame, and its tab if it is in a tab group. The group around a very
  small window gets an outline.
- The minimap, and a dot on the saved views and breadcrumbs that contain it.
  While the bar is hidden, the line at the screen's edge changes colour.
- Its card in the minimized-window strip, and a short line at the bottom edge
  while that strip is closed.

Press **Super+A** to go to the window that asked last. Focusing a window takes
its mark away, so pressing it again goes to the one before. **Super+Shift+A**
returns to where you were before you started. From a script, use
`tileception msg attention` and `tileception msg attention back`;
`tileception msg tree` lists the marked windows.

Do not disturb and [game mode](#game-mode) do not hide marks, which make no
sound. While a game in game mode has the keyboard, other windows are only
marked and never take focus. Windows on another machine are not marked.

## Minimap

The minimap in the bar shows a small overview of the full layout with the
current viewport highlighted. Hover over it to open a larger map, or click it to
pin the map open until you click it again, click elsewhere, or press **Escape**.
On the map:

- Click a window to zoom to it.
- Drag to pan to another part of the layout at the current zoom level.

The label below the map previews the view you'll land on when you release. On a split screen the
map shows every area side by side, and choosing something in another area makes
that area active. You can also open the map by typing **Minimap** in the
launcher. [Configuration](configuration.md#desktop-components) shows how to hide
it.

## Split screens

A wide screen can be [split into areas](configuration.md#splitting-a-wide-screen),
each with its own layout. Shortcuts act on the active area, except Super+Scroll,
which acts on the area under the pointer and makes it active. Click or touch
another area to make it active; moving the pointer over it lets its windows
scroll and show hover effects without taking the keyboard.

- Drag the gap between two areas to change their widths. Resizing a window on
  the side where its area meets the next one moves that gap too.
- Alt-drag a window into another area to move it there. A floating window
  belongs to the area the pointer was in when you let go, but it can reach
  over the areas beside it and stays where you put it when an area's width
  changes. Clicking it makes its area active.
- **Super+M** zooms to the focused window within its area. **Super+F** covers
  the whole monitor.
- The overview and the minimized-window strip belong to the active area.

## Managing windows

### Selecting several windows

Focus one window, then **Super+Shift+click** others to add or remove them from
the selection. You can also hold **Super+Shift** and drag a selection box, or
drag from empty space in the overview. Press **Escape** to clear the selection.

Move, close, minimize and float commands apply to the selection when one exists.
Otherwise, they act on the focused window.

With tiled windows selected, **Super+I** zooms to exactly that selection, and
**Super+J** switches just those windows between rows and columns. If the
selected windows are in different groups, they are first gathered into a new
group where the first selected window was. Use **Super+U** to zoom back out, or
**Escape** to clear the selection.

### Shortcuts

| Shortcut                    | Action                                                         |
| --------------------------- | -------------------------------------------------------------- |
| Super+Shift+Arrow keys      | Move windows in the chosen direction                           |
| Super+Alt+Arrow keys        | Resize the focused window in 40-pixel steps                    |
| Super+J                     | Switch the selection or current split between rows and columns |
| Super+G                     | Combine selected windows into tabs                             |
| Super+Tab / Super+Shift+Tab | Switch to the next / previous tab                              |
| Super+V / Super+Shift+F     | Switch windows between floating and tiled                      |
| Super+P                     | Pin windows to the screen's edge, or unpin them                |
| Super+D                     | Clear the desk, or restore the cleared windows                 |
| Super+H                     | Minimize windows                                               |
| Super+Shift+H               | Restore the most recently minimized window                     |
| Super+C                     | Close windows                                                  |

### Moving and resizing

Hold **Alt** and drag a window with the left mouse button to move it. The drop
preview shows where it will go:

- Drop at a tile's edge to place the window beside it.
- Drop at a tile's centre to combine the windows into tabs.
- Drop at the edge of the current view to place the window beside that whole
  group.

Drag a gap between tiles to resize their split. **Alt+right-drag** resizes a
window from the corner nearest the pointer. You can change Alt to another
modifier with `general.drag_modifier` in the config.

In the overview, drag windows directly without holding Alt.

### Tabs and floating windows

Click a tab or use **Super+Tab** and **Super+Shift+Tab** to switch between windows
in a tile. Drag a tab to another tile's edge to separate it into its own tile.

**Super+V** switches a window between floating above the layout and being tiled.
Floating windows can be moved and resized with the same Alt-drag controls.

### Pinning windows

**Super+P** pins the focused window, or the selected windows, to the edge of
the screen nearest to it, so a window below another pins to the bottom; press
it again to unpin. A pinned window keeps its width (at the top or bottom, its
height) and fills a strip along that edge, and the layout fills the rest of the screen, so the window
stays in view while you zoom, pan or open the overview. A pin button shows in
its top right corner; click it to unpin the window. You can also type **Pin** in the launcher, or run
`tileception msg pin`.

To move a pinned window to another edge, Alt-drag it there: it stays pinned,
to the edge nearest where you let go, which is outlined while you drag.
**Super+Shift+Arrow keys** move it past the window pinned beside it, or to
the edge the arrow points to. A window keeps the width it had at the left or
right and the height it had at the top or bottom, so moving it to the top and
back leaves it as wide as it was.

To make its strip wider or narrower, drag the gap between it and the layout,
Alt+right-drag the window, or press **Super+Alt+Arrow keys**. The strip is at
least 160 pixels wide and leaves the layout at least a third of the screen.
Windows pinned to the same edge share its strip; drag the gap between them,
or resize along the edge, to give one more of it. To pin another window
beside a pinned one, Alt-drag it onto that window: onto its top or bottom
half (at the top or bottom of the screen, its left or right half) to pin it
above or below.

Unpinning does not move the window. One that was tiled becomes a tile where
it is, beside what the screen shows and as wide (or tall) as its strip, so
the screen looks the same; one that floated floats where it floated before,
keeping the width (or height) you gave it while pinned. **Super+V** unpins a
window and leaves it floating. A pin lasts while its window is minimized and
in a restored layout.

Dialogs float by themselves. A dialog opens centred over the window it belongs
to, in that window's area on a split screen; this includes the file chooser
and other dialogs the desktop portal shows for a program, and the dialogs of
X11 programs. While a dialog that
its program marks as modal is open, focusing or clicking its window focuses
the dialog instead, until the dialog is closed. A fullscreen window returns
to the layout when that happens, so the dialog can be seen.

### Clearing the desk

**Super+D** clears the desk of the screen: every window there, tiled and
floating, goes to the minimized-window strip. On a split screen this clears
every area, each into its own strip, so the welcome screen and its dashboard
show. Press it again to bring them back exactly where they were. Windows you had minimized before stay
minimized, and windows closed in the meantime are left out.

While the desk is clear you can still open windows, or restore single ones
from the strip. While any window is on the desk, **Super+D** clears it, and
these windows join the ones waiting; once the desk is empty, **Super+D**
brings them all back together. Windows you minimize yourself with **Super+H**
stay minimized.

Hold **Super+D** instead of tapping it to peek: windows fade to outlines over
the dashboard for as long as you hold it, and come back when you let go. The desk is not
cleared. A hold lasts past the keyboard's repeat delay.

### The dashboard

When the desk is clear or empty, the welcome screen shows a dashboard beside
it: how many notifications there are (click to open them) and what
[plugins](plugins.md#dashboard) put there, such as cards, pictures and
animations. Holding **Super+D** fades the windows to outlines and shows the
dashboard behind them. The dashboard needs room beside the welcome screen; on a narrow screen it does not
show. Tap **Super** to put the welcome screen and dashboard away for a plain
desktop, and tap it again to bring them back.

Drag a dashboard item to place it anywhere beside or below the welcome screen,
or above the clock. A grid appears while you drag so items snap neatly into
alignment. If you drop an item on top of another, it moves to the nearest free
spot while the rest stay put. Drag a picture or plugin surface by its title,
and other items from anywhere except their buttons.

The dashboard keeps clear only the welcome screen's panel as it is with nothing
typed, so items can go directly below it. When typing makes the list of results
longer, the panel grows down over any items there. They hide until the list is
short again, for example when you clear the field.

By default, the media player card and plugins' cards for the launcher (such as
timers) go directly under the panel, as wide as it is, until you move them.
Other items fill beside the panel first. You can still drag those cards
elsewhere and resize them like other items, and where you put them is saved.

To resize an item, hover over it and drag the resize handle in its bottom-right
corner. It resizes one grid cell at a time, keeping its top-left corner fixed.
Pictures and plugin surfaces can be resized in both width and height;
notifications and plugin cards resize only in width, since their height adjusts
automatically to their content. Resizing stops before overlapping another item
or the welcome screen.

Item positions and sizes are saved in
`~/.local/state/tileception/dashboard-layout.toml`. Positions are stored
relative to the nearest screen corner so items stay in place across different
screen sizes. Delete this file to reset to the default layout.

To remove an item, point at it and click the round **x** on its corner. It
stays away, also after a restart, until you bring it back with the **+** beside
the settings button in the welcome screen's footer. The **+** button appears
whenever there are hidden items or disabled dashboard plugins you can add back.
Choosing a plugin there switches its
dashboard items on in `config.toml`, and the plugin too when it was off.

`tileception msg dashboard` lists the items by name (`notifications`, or a
plugin's ID and the item's, such as `lava-lamp/lamp`) and says which are removed;
`tileception msg dashboard hide <item>` removes one, and
`tileception msg dashboard show <item>` (or `show all`) brings them back.
Removed items are kept in the same file, so deleting it brings them back too.

### Minimized windows

Minimizing removes a window from the visible layout while leaving its application
running. Move the pointer to the bottom edge of the screen to reveal the
minimized-window strip. If the bar is also at the bottom, the strip appears
just above it.

Click a preview to restore the window to its previous place, or drag it out to
choose a new position. **Super+Shift+H** restores the most recently minimized
window.

### Game mode

In game mode, Tileception's own Super shortcuts step aside, so Super and
every Super combination reach the game, including Super with the mouse wheel
or a click, and dragging with Alt. A brief banner appears at the top of the
screen when game mode turns on, and a struck-through banner when it turns off.
Alt+Tab goes to the game too, and does not switch windows. Pressing Super on
its own, or Alt+Tab, shows the notice again.

Game mode comes on by itself when you play a game, whichever launcher started
it. The focused window must be a game and must be fullscreen or have taken the
mouse pointer. Tileception counts a window as a game when:

- it reports the Wayland game content type;
- it runs under Wine, as Windows games do;
- the game or its launcher (Steam, Lutris, Heroic, Bottles or the game's own
  launcher) has an application entry in the **Game** category, including
  launchers installed as Flatpaks;
- the game has loaded FMOD, the Steamworks library or the GameMode library;
- the game is registered with [Feral GameMode](https://github.com/FeralInteractive/gamemode),
  for example via `gamemoderun`. Tileception listens when the daemon is running.
  GameMode is optional.

Other applications use Unity (including walkthroughs and kiosks), SDL and
OpenAL (including video players and editors). X11 applications can also
request that the compositor be bypassed. With any combination of these weaker
signals, game mode requires a fullscreen window and a pointer lock, as with
mouse-look. Confining the pointer to the window is insufficient because remote
desktop clients do that too. A Unity program that also loads FMOD or the
Steamworks library counts as a game.

Tileception ignores weak signals for known remote desktop and virtual machine
clients such as FreeRDP, Remmina, virt-viewer and Boxes.

Any fullscreen window that locks the pointer and hides it, as games do for
mouse-look, counts too. A window rule with `game = true` or `game = false`
decides for games Tileception misses or mistakes (see
[Window rules](configuration.md#window-rules)).

Game mode stays with its game while you use another window: Super works there
as usual, and the notice shows again when you go back to the game. Game mode
ends when the game closes, and, if it came on by itself, when the game leaves
fullscreen and lets go of the pointer. While it is on, the screen does not
sleep or lock.

**Super+Caps Lock** switches game mode on or off for the focused window,
without switching Caps Lock. While a game has the keyboard, Super+Caps Lock
always leaves game mode, whatever your key bindings say. After you switch it
off, it does not come back by itself for that game until the game leaves
fullscreen and lets go of the pointer, or closes. From a script or another key
binding, use `tileception msg game-mode` with `on`, `off` or `status`.
Use `status` to see how Tileception classifies the window, even while game
mode is off. It reports `perhaps` for weak signals.
Switching consoles with **Ctrl+Alt+F1** to **F12** keeps working in game mode.

An X11 game that grabs the keyboard receives Super and all Super combinations
while its window has keyboard focus. The grab works even in a window, with
game mode off and the pointer free. Click another window to restore Tileception
shortcuts, or press **Super+Caps Lock** to restore them until the game releases
the grab and grabs the keyboard again. One press restores shortcuts even if
game mode and the grab are both active. Tap Super to see the hint. Press
Super+Caps Lock a second time to enable game mode. You can still switch consoles.
Keyboard grabs from other X11 programs, such as open menus, leave Super
shortcuts available.

The grab belongs to the game on the X server, and Tileception cannot release
it. While the grab is active, the X server sends keystrokes to the game even
after you click and type in another X11 window. Super+Caps Lock restores Super
shortcuts only. Wayland windows are unaffected. Games usually release the grab
when they lose focus.
If a game keeps the grab, switch back to it or close it before typing elsewhere.

## Desktop controls

| Shortcut        | Action                                   |
| --------------- | ---------------------------------------- |
| Super           | Open the launcher                        |
| Super+T         | Open a terminal                          |
| Super+B         | Open the default browser                 |
| Super+E         | Open your home folder                    |
| Super+N         | Open notifications and sound controls    |
| Super+Enter     | Answer a popup's buttons by keyboard     |
| Shift+Print     | Take or record an area of the screen     |
| Ctrl+Print      | Pick a colour from the screen            |
| Super+/         | Open Wizard                              |
| Super+L         | Lock the screen                          |
| Super+X         | Open the power menu                      |
| Super+Caps Lock | Switch [game mode](#game-mode) on or off |
| Super+Shift+E   | End the Tileception session              |

### Launcher and notifications

Press **Super**, type an application or window name, and press **Enter** to
open the selected result. Use the arrow keys to choose another result and
**Escape** to close the launcher.

The launcher also handles calculations, unit conversions, file paths and URLs.
Prefix a shell command with `>` to run it and see its output.

Conversions work offline for length, area, volume, mass, temperature, time,
speed, data, energy, power, pressure, angle and frequency. Write them as
`5 ft in cm`, `convert 100 f to c` or `how many ml in a cup`. Amounts can come
in parts, as in `5 ft 10 in in cm` or `1 h 30 min in s`, and so can results:
`180 cm in ft and in` shows `5 ft 10.87 in`. **Enter** copies the result.

Press **Alt+Enter** on an application to see its desktop entry: the command it
runs (including `[launch_args]`), the `.desktop` file it comes from and
whether that is a system, Flatpak or Snap entry or your own. From there you can
copy either, open the file in your text editor, or **Edit a copy**: a copy in
`~/.local/share/applications` takes precedence over the system entry, so
your changes survive package updates. **Escape** goes back to the results.

Type `z` and a space, then parts of a folder's path, to list the folders you
visit most, as [z](https://github.com/rupa/z) and
[zoxide](https://github.com/ajeetdsouza/zoxide) know them: `z proj web` finds
`~/projects/website`. **Enter** opens the folder in the file manager,
**Ctrl+Enter** opens a terminal there and **Tab** completes its path. Folders
from typed paths work the same way.

Type `timer` and a space, then how long and what for: `timer 10m tea`,
`timer 1h30m bread`, `timer 90s` or `timer 2:30 eggs`. A bare number is
minutes, and the name is optional and may come first. **Enter** starts the
timer. With `at` and a time of day it is an alarm: `timer at 15:30 call the
dentist`, `timer at 7am` or `timer at noon`. A time such as `at 3`, without am
or pm, is the next three o'clock, morning or afternoon; write `03:00` or
`15:00` to say which.

Plain sentences work too, without `timer` in front: "set a timer for 10
minutes", "10 minute timer for tea", "set an alarm at 7", "remind me at 3 to
call the dentist", "remind me to stretch in 20 minutes" or "wake me up at
6:30". The first row previews the timer or alarm and when it will go off.

Each timer shows as a card under the launcher whenever it is open, with the
time left, a bar for how far it is, and buttons to add a minute, pause or
resume, and stop. `timer` and a space also lists the timers, where **Enter**
offers the same actions. When time is up, you'll get a persistent notification
until you dismiss it; the card stays for ten minutes or until you click its
checkmark. Alarms and reminders have no pause. Timers keep running while
Tileception restarts. If one ends during a restart, its notification arrives
when Tileception is back. There can be 16 timers of up to a day;
the launcher shows the cards of the four that end first.

Scripts and key bindings use the same tools:

```sh
tileception msg plugin timers start '{"duration": "25m", "label": "focus"}'
tileception msg plugin timers start '{"at": "17:00", "label": "leave"}'
tileception msg plugin timers list
tileception msg plugin timers pause '{"timer": "focus"}'
tileception msg plugin timers stop '{"timer": "focus"}'
```

`[plugins.timers] enabled = false` switches timers off.

"Send feedback" and `tileception msg feedback [title]` open editable title and
feedback fields. Enter adds a line in the feedback field; the usual selection,
word navigation and clipboard shortcuts work. Choose **Review** to see the
exact title and issue body, including Tileception's version.
"Include system details" starts unchecked. Checking it adds OS/version,
architecture, backend and output pixel sizes/scales to the preview.
The **Screenshot** row adds a picture: **Add screenshot...** puts the dialog
away and opens the [area screenshot](#screenshots) tool, where you pick an
area or a window, draw on it and redact what is private. The action bar then
shows only **Cancel** (return to the dialog unchanged) and **Attach to
feedback** (or press **Enter**). The attached picture shows as a thumbnail
with its size; **Edit** opens the tool again on the same frozen screen, area
and drawings, and **Remove** drops it. A
GitHub link cannot carry a picture, so **Open in browser** saves the
screenshot as `tileception-feedback-screenshot-<uid>.png` in the temporary
folder (usually `/tmp`, readable only by you, replacing the last one) and puts
it on the clipboard, and the issue body gets a hidden note where it belongs:
press **Ctrl+V** there to attach it, or drag the file into the issue. Your
previous clipboard content (up to 32 MB) is restored once you paste the
screenshot or after two minutes—unless you copy something else first. (With
clipboard persistence enabled, it only restores after two minutes, and a
clipboard shared from another machine via handoff isn't restored.) Nothing is
copied
or saved before you open the issue.
Wizard's `/report` opens the same dialog over Wizard. The title is optional:
`/report` alone starts in the empty title field, `/report Wi-Fi drops` fills
it in and starts in the feedback field. The dialog has one more option,
"Include the last Wizard question and answer", also unchecked. Checking it
adds your last question and the agent's answer, shortened if long. While you
pick a screenshot, the Wizard panel is left out unless this option is checked,
since the panel shows more than the last exchange; unchecking the option
afterwards removes a screenshot that shows the panel.
**Tab** and **Shift+Tab** move between controls; arrow and page keys scroll.
**Edit** or **Escape** returns from the preview to your draft; **Cancel** or
Escape while editing closes the dialog. **Open in browser** opens the
prefilled GitHub issue, where you can edit and submit it using your GitHub
account. Tileception does not submit the issue. Anonymous feedback remains
deferred.

Popups never take the keyboard by themselves. To answer one with buttons, such
as the full-screen screenshot's Copy, Save and Save and copy, press **Super+Enter** (the
popup shows the hint): its buttons get numbers. Press a number, or choose with
the arrow keys or **Tab** and press **Enter**. **Escape**, or **Super+Enter**
again, gives the keyboard back without answering.

**Super+N** opens notification history and sound controls, and your smart home
devices once [set up](#smart-home). Use the switch in the panel to choose how
notifications arrive.

- **Sound** shows banners and plays notification sounds.
- **Silent** (the default) shows banners with sound off. Turn on **Alarms still
  ring** in the Silent menu to hear alarms, such as those from Timers.
- **Do not disturb** silences notifications and hides ordinary banners.
  Critical notifications, including Timers alarms, still show a banner.

Click the arrow on a mode to choose how long it lasts. **Until you turn it
off** keeps it across restarts. You can also choose **1 hour**, the next
evening or morning, or **Until restart**. Choose **Other time...** to type a
time such as `45m`, `1h30`, `18:00`, `6pm`, `tomorrow 9`, `evening` or
`restart`. When a temporary mode ends, the last mode chosen without an end
time comes back. The switch sits in a **Notifications** card whose header
describes the current mode and shows its end, such as **until 18:00**. Click the **x** to keep the mode and
remove its end.

The bar shows a bell for Sound, a crossed-out bell for Silent or a moon for
Do not disturb, with a badge for the notification count. Click the icon to
open the panel. Hover over it to see the mode, when it ends and the count.

The panel takes the keyboard when it opens, and again when you click in it; a
click elsewhere gives the keyboard back to your windows. While it has the
keyboard:

| Key                         | Does                                                                                                          |
| --------------------------- | ------------------------------------------------------------------------------------------------------------- |
| **Delete** or **C**         | Clear all                                                                                                     |
| **Up** / **Down**           | Scroll the history by one                                                                                     |
| **Page Up** / **Page Down** | Scroll by five                                                                                                |
| **Home** / **End**          | Jump to the newest or the oldest                                                                              |
| **Tab** / **Shift+Tab**     | Choose the next or previous button or notification: the media card's and the plugin cards' buttons come first |
| **Enter** or **Space**      | Press the chosen button, or open the chosen notification, as a click would                                    |
| **Backspace**               | Dismiss the chosen notification                                                                               |
| **D**                       | Switch to the next notification mode                                                                          |
| **T**                       | Open the duration menu for the current mode                                                                   |
| **M**                       | Mute or unmute the sound                                                                                      |
| **Escape**                  | Close the panel                                                                                               |

Super shortcuts, and keys that do not type such as volume and media keys, keep
working while the panel has the keyboard.

The bell button on each card sets the sound for that app. Choose **Like other
apps** for the default family, pick Vibes, Knock or Breath, or choose **Off**.
The panel saves the choice in [`[notifications.app_sounds]`](configuration.md#notifications).
Apps that send the `suppress-sound` hint stay quiet. Alarms from Timers or
[plugins](plugins.md#alarms) repeat for up to two minutes. Dismiss the
notification to stop the sound.

The eye button on a card in the panel decides whether that app's
notifications show in full on Tileception's own lock screen: open when they
do, crossed out when they don't. It writes the app's exception in
[`[lock.notification_apps]`](configuration.md#lock-screen-notifications), so
no config editing is needed.

The panel's actions work from scripts and key bindings too.
`tileception msg notifications clear` does what **Clear all** does.
`tileception msg notification-mode` cycles modes, as does
`tileception msg notification-mode next`. Choose `sound`, `silent` or `dnd`
to set a mode directly. Add `for <time>` or `until <time>` after the mode to
set an end, as in `tileception msg notification-mode dnd for 1h` or
`tileception msg notification-mode silent until 18:00`.

`tileception msg do-not-disturb on` still turns on Do not disturb. With no
argument it toggles. Use `tileception msg do-not-disturb off` to leave
Do not disturb. A temporary Do not disturb returns to the previous mode.
An indefinite Do not disturb returns to Silent.

In nested mode, notifications and media controls are handled by your host
desktop by default.

### System tray

The built-in bar shows application tray icons. Left-click an icon to activate
the application, or right-click for its menu. Some applications use left-click
to open their menu too. Middle-click invokes the application's secondary action,
if it provides one. Scrolling vertically over an icon sends scroll steps to the
application; smooth scrolling adds up until it reaches a whole step.

When there are more icons than fit, click **…** to see the remaining applications.
Left-click and right-click work in this list too, and vertical scrolling over an
entry reaches its application when the list fits without scrolling. Longer lists
and menus scroll instead; click outside to close them.

By default, the bar has three tray slots, including the overflow button. Change
the limit in the [tray settings](configuration.md#system-tray).

### Screenshots

**Print** captures the whole screen and asks whether to copy the image, save
it, or do both. Dismiss the prompt to discard the capture.

**Shift+Print**, or "Screenshot an area" in the launcher, freezes the screen
for picking an area. Drag one, or click a window to take all of it. A
magnifier shows the pixels under the pointer while you pick. **F** switches
between the frozen screen and the live one; over the live screen, the picture
is taken when you copy or save. **Escape** cancels.

Once picked, the area has handles to resize it; drag inside it to move it.
The arrow keys move it a pixel at a time (ten with **Ctrl**), and with
**Shift** they resize it.

The tools beside the area draw on it: pen, arrow, rectangle, highlighter,
text, numbered steps, and redact, which pixelates part of the picture so it
cannot be read. Each has a letter key, shown when you point at it. The colour
button holds the colours and line widths (also **1** to **6**, **[** and
**]**); **Ctrl+Z** and **Ctrl+Y** undo and redo.

Use the toolbar below the selection (or these shortcuts) to finish:

| Key             | Action                                 |
| --------------- | -------------------------------------- |
| Enter or Ctrl+C | Copy the area as a PNG                 |
| Ctrl+S          | Save it as a PNG                       |
| Shift+Enter     | Copy it as another format or size      |
| Ctrl+Shift+S    | Save it as another format or size      |
| D               | Send it to Wizard                      |
| Ctrl+R          | Record the area                        |
| O               | Record with system sound, or without   |
| M               | Record with the microphone, or without |
| Z               | Present the area full-screen           |

The arrows beside **Copy** and **Save** open the same menus as Shift+Enter
and Ctrl+Shift+S: choose a size (full, half or a thumbnail) at the top, then
click PNG, WebP or one of the JPG qualities, each with the size of its file.
Copying a WebP or JPG also offers a PNG, for programs that paste only PNG.
The [capture settings](configuration.md#area-screenshots) set the qualities
and sizes.

The two buttons beside **Record** toggle system audio and microphone recording.
Both are off by default, and your choices are remembered across restarts. If
both are on, they are mixed together. Audio is captured from the default
PulseAudio input and output (provided by PipeWire via `pipewire-pulse`); if
audio capture fails, recording continues silently and you'll get a
notification.

While recording, a red line marks the area and a small bar shows the time,
the sounds being recorded, and **Stop**. Click the microphone button there to
mute or unmute it mid-recording. Click **Stop**, or press **Shift+Print** again,
then copy the recording as an MP4 or GIF, or save it. A GIF has no sound.
Recording needs `ffmpeg`.

**Z**, or the magnifier button, presents the area: the screen then shows only
that area, live and as large as it fits, with dark bars beside it, for
showing detail in a call or on a projector. Programs in the area keep
working; the pointer stays inside it and moves at the enlarged scale. Screen
sharing and screenshots show the enlarged area too. **Escape** ends it.

Saved images go into `Screenshots` inside your configured Pictures folder,
usually `~/Pictures/Screenshots`, and recordings into `Screencasts` inside
your Videos folder.

### Sharing your screen

When a program such as a browser or a video call asks to share your screen,
the launcher opens with what you can share: your screens and, with
xdg-desktop-portal-wlr 0.8 or newer (Ubuntu 26.04 and later), each open
window. Type to narrow the list, then press **Enter** to share the one
chosen; **Escape** shares nothing. A shared window is sent on its own, at its
own size, without what lies around or over it. With the portal 0.7 that
Ubuntu 24.04 ships, only whole screens can be shared.

Browsers based on Chromium, such as Chrome, Vivaldi and Edge, show what you
chose in a preview before sharing it; their **Share** button then shares
that screen or window without asking again, and **Choose a different window**
asks again.

The launcher is the portal's chooser through
`/etc/xdg/xdg-desktop-portal-wlr/Tileception` (or, for a session installed
from source, `~/.config/xdg-desktop-portal-wlr/Tileception`). The portal reads
it when it starts, so log out and back in after installing or updating.

### Colour picker

**Ctrl+Print**, or "Pick a colour" in the launcher, shows a magnifier next to
the pointer. Click, or press **Enter**, to copy the colour under it as hex,
such as `#2acea2`. The arrow keys move a pixel at a time, ten with **Shift**;
**Escape** or a right click cancels. A notification then offers the RGB and
HSL notations and another pick.

The pick follows the pointer onto your other screens and, with handoff, onto
other machines: the colour is picked and copied on the machine the pointer is
on, and handoff shares that clipboard as usual.

### Video in a window on another machine

Alt-drag a window across a shared edge to move it to another Tileception
computer. The window keeps running on the computer that opened it.
If a disconnected computer still has your windows, choose **Bring back**
on its row in **Settings > Sharing** to return them to your screen.

Tileception uses lossless tiles for small changes and usually for infrequent
changes. It uses H.264 for areas with steady motion, such as a film or video
call, to save bandwidth. On a slow link, it may also send a single large change
as H.264. Once motion stops, Tileception sends lossless tiles to make the
picture sharp again. Those tiles may arrive in pieces. H.264 areas must be
opaque. Tiles preserve transparency and keep the rest of the window sharp.

H.264 handoff between Tileception computers needs OpenH264 (`libopenh264`)
on both computers. For browser handoff, the Tileception computer needs
OpenH264 and the browser needs a compatible H.264 decoder in WebCodecs.
The package recommends OpenH264, so apt installs it by default. When H.264
is unavailable, handoff uses lossless tiles.
[Troubleshooting](troubleshooting.md#video-in-a-window-on-another-machine-stutters)
has more.

### A phone or tablet as an extra screen

A tablet, phone or another computer can be an extra screen in a browser.
Browser pairing needs Tileception 0.32 or later. In **Settings > Sharing**,
turn on **Share mouse, keyboard and clipboard**, enter a **Shared passphrase**,
and click **Apply changes**. If your config has no `[handoff] web` setting,
**Allow browsers** is on by default. The browser pairs with a code and never
needs the passphrase.

On the same network, open [web.tileception.space](https://web.tileception.space)
in a Chromium-based browser (Chrome, Edge or Vivaldi, for example).
Unfortunately, Firefox and Safari aren't supported. Type your machine's
address and choose **Connect**. The first time, your machine shows a
six-digit code. Type it in the page to pair. The browser and the machine
remember each other for next time.

On your machine, drag the browser's card to the edge of your screen nearest
the device. The page shows an extra screen with its own bar and layout.
The pointer crosses onto it at that edge,
and you can drag windows there, put them side by side, resize and maximize them
as on any screen. A mouse and keyboard on the device work too. To set a fixed
scale for that screen, see [Display scaling](configuration.md#display-scaling).

In the page's **Settings > Input**, choose **Direct touch** to tap where you
want to click, or **Trackpad** to move the pointer by dragging a finger.
Choose **Full screen** in the page's panel to hide the browser controls.

On a phone or tablet, a row of keys at the bottom has what an on-screen keyboard
lacks. Tap **Super**, **Ctrl**, **Alt** or **Shift** to hold it for the next key
or touch: **Alt** and then a drag moves a window, for example. **Right-click**
makes the next tap a right click. The keyboard button opens the on-screen
keyboard, and the screen gets smaller so that nothing is hidden behind it.

The mouse never stays on a page that stopped showing your desktop. When the page
freezes, goes to the background or loses its connection, moving the mouse
returns the pointer to your own screen. Press **Ctrl+Super+Escape** to bring it
back at any time. If a page stays disconnected for 15 seconds, it loses its
screen. Its windows move back to your machine and return when the page
reconnects. Locking your machine darkens the page.

The page has two clipboard switches in **Settings > Clipboard**. **Send copied
items to the machine** (on by default) sends this device's clipboard text to
your machine when you paste in the page. **Receive copied items from the
machine** (off by default) copies text from your machine onto this device's
clipboard. **Send clipboard** in the panel works with either setting.

The page's files come from web.tileception.space, but the connection goes
straight to your machine over your network: windows, typing and the
clipboard never pass through Tileception's servers. Allow local network
access when the browser prompts you. Your machine's firewall must allow UDP
on the handoff port (24850 by default). If you changed the port,
[include it in the address](configuration.md#handoff).

**Settings > Sharing** lists the paired browsers. To unpair a browser, click
**Forget**, then **Confirm**. To disable browser access, turn off **Allow browsers**
and click **Apply changes**, or set `web = false` under `[handoff]`.

### Showing a whole screen elsewhere

Instead of adding a screen or showing separate windows, a browser or another
machine can mirror your whole screen, live, and control it with its own pointer, touch and
keyboard.

- **A browser**: check the pairing notification to see whether the browser
  will extend or mirror your screen. Choose **Mirror instead** or **Extend
  instead** before typing the code to change the mode. Change it later with the
  **Extend** and **Mirror** switch in the page's Settings panel, or with the
  **Mirror instead** or **Extend instead** button on the browser's row in
  **Settings > Sharing** on your machine.

  A paired browser can reconnect at any time. To approve a mirroring request,
  choose **Allow** in the notification. Pairing or choosing **Mirror instead**
  in **Settings > Sharing** also grants approval. An approved browser can
  reconnect and mirror without prompting you for up to 15 minutes after it
  disconnects, such as when a phone wakes from sleep.

  On a phone or tablet, pinch to zoom and drag with two fingers to move around.
  With a mouse, hold Ctrl and scroll to zoom. The machine then sends a
  sharper picture of the visible area. Swipe or pinch with three or four fingers
  to use the machine's [touchscreen gestures](#touchscreen). If a gesture has
  no touchscreen binding, Tileception uses its touchpad binding. For example,
  swipe up with four fingers for the overview.
- **Another Tileception machine** opens your screen as a window: choose **Show
  its screen** for your machine there, in **Settings > Sharing**. Close the
  window or choose **Hide its screen** to stop.

While your screen is watched, a red indicator in the bar names who is watching,
and a thin red line runs around the screen. Click the red indicator, then choose
**Stop** in the notification. A browser stopped this way shares nothing until
you allow it again, even after you log in again. Choose **Allow** in the
notification when it connects, or **Allow again** in **Settings > Sharing**
even while it's disconnected.
Another machine stopped this way can show your screen again. Nothing is sent
and no input is taken while the screen is locked. The screen mirrored is the
one in use when the mirror started.

### Handoff commands

Run these commands on your Tileception computer. Get browser names and IDs
from `tileception msg handoff browsers` and local output names from
`tileception msg outputs`. For `handoff edge`, use the ID of a connected
browser in Extend mode. `handoff mode` and `handoff forget` accept names with
spaces.

| Command                                                                      | What it does                                                                                                            |
| ---------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `tileception msg handoff browsers`                                           | List paired browsers and their modes.                                                                                   |
| `tileception msg handoff edge <browser> <output> <left\|right\|top\|bottom>` | Place the browser at an edge of a local output.                                                                         |
| `tileception msg handoff mode <browser> mirror\|extend`                      | Switch a paired browser between mirroring and extending.                                                                |
| `tileception msg handoff pairing mirror\|extend`                             | Set the mode for the browser waiting for a pairing code.                                                                |
| `tileception msg handoff forget <browser>`                                   | Unpair a browser.                                                                                                       |
| `tileception msg handoff mirror [machine]`                                   | Show another Tileception computer's screen in a window. Omit the name if exactly one Tileception computer is connected. |
| `tileception msg handoff unmirror [machine]`                                 | Close a mirror window. Give the computer's name to choose which one.                                                    |
| `tileception msg handoff unwatch [name]`                                     | Stop all mirror viewers or a named computer or browser. Name an extending browser to stop it too.                       |
| `tileception msg handoff retry [name]`                                       | Let previously stopped or declined browsers and computers share again. Give a name to allow just one.                   |

### Password manager auto-type

KeePassXC 2.8 and newer can type usernames and passwords into other windows
through the desktop portal. The first time a program wants to type, a
notification asks whether to allow it: **Deny**, **Allow once** or **Always**.
**Always** is remembered in `~/.local/state/tileception/typing.toml`; remove the
program's line there to be asked again. Programs are keyed by Flatpak or Snap
app ID, or by executable path (plus script path for interpreted programs like
Python, so other scripts using the same interpreter still prompt; invocations
without an identifiable script always prompt). Unsandboxed approvals saved by
Tileception 0.30 or earlier are not migrated and will prompt once again. Keys
go to the window you are using, and nothing is typed while the screen is locked.

For KeePassXC's global auto-type shortcut, open its settings, go to
**Auto-Type** and click **Configure** next to the global shortcut. Tileception
asks you to press the keys, such as Ctrl+Alt+A; Escape or **Skip** leaves the
shortcut unset. The keys are remembered for that program, and clicking
**Configure** again changes them. Keys Tileception already uses are refused.
On Wayland, KeePassXC cannot see window titles, so the shortcut always opens its
entry picker: search, press Enter, and it types into the window you came from.

The portal reads Tileception's portal files when it starts. After installing or
updating Tileception, log out and back in before trying auto-type.

### Sound, brightness and playback

The standard volume, microphone mute, brightness and media keys work with the
built-in controls. These alternatives are available without dedicated keys:

| Shortcut                       | Action                   |
| ------------------------------ | ------------------------ |
| Super+Ctrl+Up / Down           | Raise / lower volume     |
| Super+Ctrl+M                   | Mute or unmute sound     |
| Super+Ctrl+Space               | Play or pause media      |
| Super+Ctrl+Left / Right        | Previous / next track    |
| Super+Ctrl+Page Up / Page Down | Raise / lower brightness |

### Smart home

With [smart home devices](configuration.md#smart-home) set up, the notification
panel has a **Home** block. An air conditioner shows its room temperature, a
target you change with **-** and **+**, its mode and fan speed, and a trend
line of the last six hours of temperature and target underneath. Below it are
the lights, plugs and sensors by room, each light and plug with a switch, and
each sensor with a small trend line of its last six hours. Temperature is drawn
in the accent colour and humidity in the second accent colour, each on its own
scale. For a device that reports both, **Settings**, **Smart home**,
**History** chooses temperature, humidity or both. Click a light to show its
brightness and colour sliders. **All** lists everything in one list instead,
with what is on first, and **All off** switches off every light and plug.

The block folds to one line while nothing is on and unfolds when something
turns on; click its title to fold or unfold it yourself, or a room's name to
fold that room. Devices that are switched off at the wall show as unreachable
at the bottom of their room. When any device is on, a chip in the bar shows
what's active; click it to open the block. The built-in lock screen shows the indoor
temperature in its clock tile.

In the launcher, type `home` and a space to switch devices and rooms:
`home living` switches a room, `home airco 21` sets the air conditioner and
`home desk 40` dims a light.

`tileception msg home` lists the devices, `tileception msg home why <name>`
explains why one is unreachable, and commands such as
`tileception msg home toggle Couch` or `tileception msg home brightness Couch 40`
control them from scripts and key bindings; `tileception msg --help` lists them
all.

### Bluetooth

The notification panel's **Bluetooth** block lists paired devices with a switch
to connect each, each with a symbol for its kind (headphones, headset, speaker,
mouse, keyboard, game controller, phone, computer, display or camera) when the
device says what it is. **Pair device** searches for 30 seconds; flip a nearby
device's switch to pair it, and confirm the code when asked. Type `bt` in the
launcher to connect, disconnect or (`bt forget`) unpair devices.

### Arranging the panel's blocks

Drag a block such as Home or Bluetooth by its title to move it above or below
the others; a line shows where it will go. Tileception remembers the order and
shows the bar's chips in the same order. See [the plugin guide](plugins.md#panel-block)
for where it is kept.

The bar's chips can be moved too, Tileception's own among the plugins': drag a
chip along the bar and a line shows where it will go. A plugin's chips move
together. A click without moving opens the chip as before. See [the plugin
guide](plugins.md#bar-chips) for where the order is kept.

### Updates

On systems that use APT (Ubuntu, Debian, Mint), a chip appears in the bar
while updates wait: APT packages, Flatpaks, snaps, Python tools installed with
uvenv and, once switched on, firmware from fwupd. It counts security updates first: `3 +9` means three
security updates and nine others. While updates install it shows progress,
shows **Restart** when a reboot is needed, or displays an available Ubuntu
release upgrade. When your system is up to date, the chip is hidden.

Click the chip for a card with the updates by kind. When updates are waiting,
choose **Review** or **Install all**. **Security only** also appears when
both security and other updates are waiting. While an update task is running
or when no updates are waiting, choose **Open Updates** to open the Updates window.
**Tab**, **Shift+Tab** and the arrow keys move between the buttons.
Press **Enter** to activate the selected button or **Escape** to close the card.
The same keys work in the network card and the calendar. Enter your
administrator password in Tileception's polkit prompt to install updates.
Polkit remembers it for a few minutes. See [Administrator rights](#administrator-rights).

Tileception refreshes the package lists by itself every few hours, which
needs no password. Automatic checks are skipped on metered connections or below
30% battery, though you can still click **Check** manually.

**Review** opens the Updates window, which also opens with
`tileception msg updates open` or "Updates" in the launcher. It has five pages;
**Tab** and **Shift+Tab** switch between them, the arrow keys move through the
list, **Space** ticks a row and **Enter** runs the page's main button.
**Left** and **Right** move between the buttons at the bottom; **Enter** or
**Space** then presses the one with the ring.

| Page      | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Available | Lists every update with its versions and download size: one row per source package, with its description and the packages built from it, then the apps and the firmware. Uncheck any updates you want to skip, then click **Install**. Click **Preview** to see what `apt-get` will do for the selected APT updates. **Check** refreshes the package lists.                                                                                     |
| Kernels   | Does what [kerntop](https://github.com/robinvandernoord/kerntop) does. See below.                                                                                                                                                                                                                                                                                                                                                               |
| Release   | Checks if a newer Ubuntu release is available and lists pre-upgrade checks: disk space, pending updates, third-party sources that will be disabled, AC power, and a system snapshot. **Upgrade** runs `do-release-upgrade` in a terminal to complete the upgrade interactively. Afterwards it lists disabled sources, shows whether each supports the new release yet, and **Switch on** updates a source to the new release and re-enables it. |
| History   | Past APT activity from the log. **Ask the Wizard** sends the packages of one entry to the Wizard; **Copy list** copies them. **Last task log** opens everything the last task printed.                                                                                                                                                                                                                                                          |
| Settings  | Notifications, automatic updates, firmware updates, which releases are offered, and the Ubuntu mirror. See below.                                                                                                                                                                                                                                                                                                                               |

Flatpaks of the system and of your own installation, and snaps, are listed
under **Apps**. Asking for them uses the network, so they are listed when the
package lists are refreshed and when the window opens, not on a metered
connection or low battery; in between the last list stays. With
[`[updates] firmware`](configuration.md#updates) on (or **Firmware** switched
on in the window's Settings page), firmware from
fwupd is listed under **Firmware** and is never ticked by itself: a firmware
update is installed only when you tick it, and some devices finish it while
the computer restarts. Python tools you installed with
[uvenv](https://github.com/robinvandernoord/uvenv) are listed under **Tools**
when a newer version is on PyPI, and uvenv itself when a newer uvenv is out.
This needs uvenv 3.13 or newer, for `uvenv outdated`; tools installed from
git or a local folder, such as plugins, are left out. One **Install**
installs the APT updates first, then the Flatpaks, the snaps, the firmware
and the uvenv tools, each with its own tool.

The strip under the list acts on the highlighted row. **Notes** shows what
changed: the changelog entries since the installed version for APT
(`apt-get changelog`, which asks the archive), the commit messages of a
Flatpak's remote, what `snap info` says, the release notes of firmware, or a
uvenv tool's summary and links from PyPI (uvenv's own changelog for uvenv).
Press **N** for the same. **Skip version** leaves that version out: the row
moves to **Skipped and held**, muted, and comes back when a newer version
arrives. **Hold** keeps an APT package at its version with `apt-mark hold`
until **Release** lets it update again. Skipping is remembered by Tileception
alone; a hold is apt's own and also applies in a terminal.

Below the list, the Available page summarizes side effects of installing all
updates: packages that will be removed, updates held back by APT, and phased
updates that will roll out later automatically. When installing
everything would remove packages, **Install all** in the card and **Install**
in the window show the preview first; nothing is removed unseen.

**Housekeeping** lists unused dependencies. Click **Review** to preview what
`apt-get autoremove` will delete, then **Remove** to clean them up.

While packages are installed or removed the computer stays on: restarting,
switching off, suspending and logging out wait for the task. If you pick one in
the power menu, it runs automatically when the update finishes (pick it again
to cancel, or it cancels automatically if the task fails). On systems with
`systemd-logind`, reboot and sleep requests from other apps are also delayed
until the task finishes.

Everything the last task printed is kept, also across a restart of
Tileception. After a failure the window offers **Show log**, and **Repair**
when apt says the package system needs one. Repair shows what
`apt-get --fix-broken install` would do, then runs `dpkg --configure -a`
followed by that.

The Kernels page lists kernels by series; click a series, or press **Space**
on it, to fold it. It shows every installed kernel and every kernel apt offers
for the flavour you are running, with unsigned and debug builds left out.
**All variants** adds the other flavours and those builds, with only the series
you have kernels of unfolded.

The running kernel is protected and the newest other one is marked as the
fallback. **Install** and **Remove** put a kernel on the queue instead of acting
at once. Installing takes the matching headers along; removing takes the
modules and headers that nothing else then uses. **Preview** shows what
`apt-get` would do with the whole queue, **Apply queue** does it as one
transaction and **Clear** empties it. **Purge: on** also deletes configuration
files for removed kernels; turn it off to keep them. **Queue old kernels**
queues everything except the running kernel and the fallback. The page warns
when no fallback is installed, and when the queue would leave none.

Leftover headers, and leftover modules and tools, of kernels that are gone are
listed apart and queued per kind. Nothing on this page runs `autoremove`.

While a kernel or firmware update waits, the power menu shows **Restart and
install** (key **N**) beside **Restart**: it installs everything that waits,
firmware included, and restarts once that has succeeded.

The Settings page turns automatic updates on and off. Tileception does not
schedule anything itself: the switch turns the periodic run of
`unattended-upgrades` on or off in `/etc/apt/apt.conf.d/20auto-upgrades`, and
the row says what it covers, such as security updates or Ubuntu Pro. On
Linux Mint it switches Update Manager's automatic upgrades timer instead,
preserving its system blacklist, and covers what Update Manager installs: every update
but its blacklist, or fewer when `/etc/mintupdate-automatic-upgrades.conf`
narrows it. Where neither is installed, the row says so.

On Ubuntu, a switch below it offers every release instead of only LTS
releases: it sets `Prompt=` to `normal` or `lts` in
`/etc/update-manager/release-upgrades` and asks for a newer release at once.
Each release between two LTS releases is supported for 9 months, so the next
one has to follow. Switching back to LTS only takes effect at the next LTS
release; there is no way back to an older one. The switch does not offer
`never`, and it is left out when the file says `never`, so a system set that way by
hand stays as it is. Linux Mint has no such file and no switch.

Below that, the page shows the current Ubuntu mirror. Click **Test** to
benchmark your current mirror, the main archive, and Ubuntu mirrors for your
country, sorting reachable mirrors fastest-first by download speed and showing
latency and sync delay alongside each one.
**Use** switches to one: it rewrites the Ubuntu entries of the
package sources, leaving the security pocket alone, and refreshes the lists.
On Linux Mint these are in `official-package-repositories.list`, beside Mint's
own mirror, which stays as it is;
when that refresh fails, the old sources are put back. Once a day the mirror
in use is tested by itself, and the page and the window's sidebar warn when it
cannot be reached or is a day or more behind.

| Key         | Action on the Kernels page                             |
| ----------- | ------------------------------------------------------ |
| A           | Switch between the recommended view and all variants   |
| Q, or Space | Queue the highlighted kernel, or take it off the queue |
| I / D       | Queue the highlighted kernel to install / to remove    |
| U           | Tick or untick the leftovers                           |
| P           | Preview the queue, and go back                         |
| C           | Clear the queue                                        |
| R           | Refresh the package lists                              |
| Enter       | Apply the queue                                        |

Type `up` in the launcher for the same actions as rows. The first row always
opens Updates; below it are install everything, install the security updates,
clean up old kernels, upgrade to the next release and check now.

From scripts and key bindings:

| Command                                              | Action                                                            |
| ---------------------------------------------------- | ----------------------------------------------------------------- |
| `tileception msg updates`                            | List what is waiting                                              |
| `tileception msg updates check`                      | Refresh the package lists                                         |
| `tileception msg updates install`                    | Install every update                                              |
| `tileception msg updates install security`           | Install the security updates                                      |
| `tileception msg updates install <package>...`       | Install the named updates                                         |
| `tileception msg updates kernels`                    | List kernels: running, fallback, old, available                   |
| `tileception msg updates clean`                      | Remove old kernels and leftover kernel packages                   |
| `tileception msg updates autoremove`                 | Remove packages that are no longer needed                         |
| `tileception msg updates repair`                     | Repair the package system, when apt asks for it                   |
| `tileception msg updates log`                        | Print what the last task printed                                  |
| `tileception msg updates upgrade`                    | Start the release upgrade in a terminal                           |
| `tileception msg updates changelog <name>`           | Show what changed in an update                                    |
| `tileception msg updates hold <package>...`          | Hold APT packages at their version; `unhold` releases them        |
| `tileception msg updates skip <name>`                | Skip the waiting version of an update; `unskip` brings it back    |
| `tileception msg updates automatic [on\|off]`        | Show automatic update status, or turn automatic updates on or off |
| `tileception msg updates mirrors`                    | Test the mirrors; ask again for the results                       |
| `tileception msg updates mirror <url>`               | Use this mirror                                                   |
| `tileception msg updates history [since YYYY-MM-DD]` | What apt changed, with versions, newest first                     |

Where two sources have an update by the same name, such as a Flatpak in both
the system and your own installation, or a package and a snap, name it with
its source in front: `apt:`, `flatpak:`, `flatpak-user:`, `snap:`,
`firmware:` or `uvenv:`, as in `tileception msg updates skip snap:firefox`. A name alone
then says which to choose from.

Wizard reads the history the same way, so it can answer "what changed since
Tuesday?".

#### Administrator rights

Changes to packages are made by a small helper,
`/usr/libexec/tileception-updates-helper`, that polkit starts as root. It
takes a task such as "install these updates", never a command line, and
checks every package, Flatpak, snap, device and mirror address. Its policy has two actions: refreshing the package
lists is allowed without a password for the person at the computer, and
everything else asks for an administrator. To change who may do what, add a
polkit rule for `org.tileception.updates.refresh` or
`org.tileception.updates.change`.

Tileception acts as the session's polkit agent, so the same prompt handles
authentication requests from other programs such as `pkexec`. The password is sent
directly to polkit. To use a different agent, set `[shell] polkit = "none"` and
start that agent yourself.

If polkit or an agent is unavailable, the helper falls back to `sudo`, and
Tileception passes your password to `sudo` for that command.

Flatpaks of your own installation and uvenv tools are updated as you,
without the helper.
See [Configuration](configuration.md#updates) to switch the chip or its
notification off, or to choose when the notification comes.

### Network

With NetworkManager running, a Wi-Fi or cable icon in the bar shows how you
are connected, with the signal strength; hover it for the network's name.
Click it, or type **Network** in the launcher, to open the network card:

- The switch at the top turns Wi-Fi on or off.
- Click a network to join it. Saved and open networks join at once; for a
  secured one, type its password and press **Enter**. **Show** reveals what you
  typed; copying works only while it shows.
- **Disconnect** leaves the network you are on.

**Tab**, **Shift+Tab** and the arrow keys move through the networks and the
buttons. **Page Up** and **Page Down** move a page at a time in the list.
**Home** and **End** jump to the first and last networks. If a scan changes
the order, the same network stays selected. Press **Enter** to join the chosen
network. On a button, press **Enter** or **Space**. Scroll long lists with the
wheel. In the password field, press **Enter** to join or **Escape** to go
back. Elsewhere, press **Escape** to close the card. If the password was wrong,
enter it again. Choose **Network settings** at the bottom of the card to open
the Network page in Settings.

The Network page lists the same networks with a **Join** button next to each,
plus extra details not shown in the card. It acts on NetworkManager at once
rather than as part of the Settings draft:

- The connections that are up, with their addresses, gateway, DNS servers,
  interface and hardware address.
- Saved Wi-Fi networks. The switch decides whether one joins by itself when in
  range; **Forget**, clicked twice, removes it with its password.
- Joining a network by name: a secured one chosen above asks for its password
  here, and a name that is not in the list joins as a hidden network. Leave the
  password empty for an open network.
- **Open editor** starts `nm-connection-editor`, when it is installed, for
  static addresses, VPNs and enterprise Wi-Fi.

`tileception msg network status` prints the same information, and
`tileception msg network wifi off` switches Wi-Fi off from a script or binding.

## Gestures

### Touchpad

| Gesture                         | Action                                         |
| ------------------------------- | ---------------------------------------------- |
| Three-finger swipe left / right | Focus the window or group to the right / left  |
| Three-finger swipe up / down    | Focus the window or group below / above        |
| Three-finger pinch in / out     | Zoom one level out / in                        |
| Four-finger swipe up / down     | Show the overview / zoom to the focused window |
| Four-finger swipe left / right  | Go forward / back through previous views       |
| **Super** + three-finger swipe  | Move the focused window that way               |
| **Super** + four-finger swipe   | Drag the divider beside the focused window     |

Swipes move the layout with your fingers, so swiping left brings the window on
the right into focus. Letting go before a swipe has gone far enough goes back.

Holding **Super** manages windows instead: a three-finger swipe moves the
focused window past its neighbour, like **Super+Shift** and an arrow key, and a
four-finger swipe moves the divider next to it as far as your fingers go, like
dragging it with the pointer. The divider stays where you let go.

You can also hold **Super** and pinch with two fingers to zoom out or in.
Gestures without a Tileception binding are passed to the application, so an
ordinary two-finger pinch can zoom a web page.

### Touchscreen

Swipe in from the top edge for the overview, the bottom for minimized windows,
or the right for notifications. Three-finger swipes and pinches navigate like
their touchpad equivalents.

In the overview, a two-finger pinch out zooms into a tile; pinching in leaves
the overview. Ordinary touches on application windows are passed to the app.

Tileception adds two-finger scrolling to GNOME Terminal, Ptyxis, GNOME Console,
Tilix, Xfce Terminal, Terminator and LXTerminal. Drag with two fingers to scroll.
A one-finger drag still goes to the terminal, where it usually selects text.
This also works on a phone or tablet in **Direct touch** mode. To turn scrolling
on or off for an application, set
`touch_scroll` in a [window rule](configuration.md#window-rules).

The [default configuration](../crates/tileception/src/default-config.toml) lists
all gesture bindings and touchpad options.

## Wizard

**Super+/** opens an optional coding-agent panel for questions and changes to
your desktop setup. See the [Wizard guide](wizard.md) for agent setup, sign-in,
permissions and image attachments.
