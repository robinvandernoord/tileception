# Configuration

Edit `~/.config/tileception/config.toml`, or
`$XDG_CONFIG_HOME/tileception/config.toml` if you set `XDG_CONFIG_HOME`.
Tileception creates a commented config on first run and reloads changes when
you save it.

The examples below are partial configs. Merge them into the matching sections
of your file instead of adding duplicate section headings. The
[default configuration](../crates/tileception/src/default-config.toml) lists all
non-plugin settings, including defaults and what leaving optional values unset
means. Commented examples may use different values from the defaults.
[Plugins](plugins.md) documents plugin settings separately.

## Shortcuts

Bindings map key combinations to the same commands used by `tileception msg`:

```toml
[binds]
"Super+Return" = "terminal"
"Super+H" = "none"
"Super+Shift+R" = ["reload", "spawn notify-send 'Tileception' 'Config reloaded'"]
```

This adds another terminal shortcut, disables Super+H, and binds Super+Shift+R
to reload the config and show a notification. Lists of commands run in order.

Modifiers are `Super`, `Alt`, `Ctrl` and `Shift`. Keys use XKB names such as
`Return`, `Left`, `bracketleft` and `Page_Up`. Mouse-wheel bindings use `WheelUp`,
`WheelDown`, `WheelLeft` or `WheelRight`. Super on its own is also a valid binding.
In a nested window, Alt stands in for Super in your bindings too.

A wheel binding keeps that direction of scrolling from the window, while the
other direction still scrolls it. `send-key` and `send-scroll` turn the wheel
into a key or into a longer scroll for the window. The window doesn't see the
held modifiers, so Shift doesn't extend a selection and Alt doesn't go back in
a browser:

```toml
[binds]
"Alt+WheelDown" = "send-key Page_Down"
"Alt+WheelUp" = "send-key Page_Up"
"Ctrl+Shift+WheelDown" = "send-scroll 5"
"Ctrl+Shift+WheelUp" = "send-scroll -5"
```

Many programs scroll sideways with Shift and the wheel, so binding
`Shift+WheelDown` takes that away from them.

Your bindings add to or override the defaults. To use only the bindings listed
in your file, set:

```toml
[general]
default_binds = false
```

Run `tileception msg --help` for the available commands. Use `spawn` before a
shell command, such as `"spawn firefox --private-window"`.

## Appearance

Layout spacing and animation timing live under `[general]`; colours, fonts and
wallpaper live under `[theme]`:

```toml
[general]
gap = 8
animation_ms = 200

[theme]
accent = "#e5b567"
accent_end = "#d4945f"
font_size = 14
wallpaper = "~/Pictures/wallpaper.jpg"
wallpaper_fit = "fill"
```

`gap` sets the spacing between windows and around the screen edge.
`animation_ms` sets the duration of zoom and move animations in milliseconds.
At `0`, the lock screen holds still too, as with the login screen's
[`reduce_motion`](greeter.md#settings).

Colours accept `#rrggbb` or `#rrggbbaa`. Buttons, switches and other
filled controls use `accent`. Thin lines, such as the shown tab's underline, and
the focused window's border run from `accent` to `accent_end`. Set both to the
same colour for a solid accent.
`guest` (violet by default) borders windows that come from another computer
through handoff, brighter and glowing when they have the keyboard.

Use an existing PNG, JPEG or WebP image for the wallpaper. It also appears on
the built-in lock screen. `wallpaper_fit` accepts `fill`, `fit`, `stretch` or
`center`.

Set `theme.colour_scheme` to `"dark"` or `"light"` to tell applications which
appearance you prefer, or `"default"` for no preference. The compositor's own
colours are controlled by the other theme settings.

In a Tileception session, GTK3 apps such as Thunar follow `theme.colour_scheme`
through the GTK theme name. `"dark"` switches `Adwaita` to `Adwaita-dark` (from
`gnome-themes-extra`) and themes such as `Yaru-blue` to `Yaru-blue-dark`, if
the dark variant is installed. Themes without one stay as they are. Because the
GTK theme is an account setting, Tileception restores the previous theme when
you choose `"default"` or log out.

Set `theme.frost = true` for frosted panels: the bar, launcher, notifications,
power menu, cards and lock screen turn translucent and blur what is behind
them. Windows stay solid. The login screen has its own `[theme]` in
[its settings](greeter.md#settings), where `frost = true` does the same. Frost
shows best over a colourful wallpaper. It costs a little GPU time when
something changes behind a panel; a still screen costs nothing extra.

### Fastfetch logo

In a Tileception session, [fastfetch](https://github.com/fastfetch-cli/fastfetch)
shows Tileception's tiles instead of your distribution's logo. The session adds
a fastfetch config installed with Tileception to `XDG_CONFIG_DIRS`, so nothing
is written to your home configuration and other desktops keep the usual logo.
A config of your own in `~/.config/fastfetch` takes precedence; to keep the
tiles there, copy the `logo` block from
`/usr/share/tileception/xdg/fastfetch/config.jsonc` (or
`~/.local/share/tileception/xdg/...` for a source installation).

## Windows larger than their tiles

A window whose minimum size exceeds its tile is scaled down to fit. Once the
camera settles, it remains interactive when its scale is at least
`general.min_live_scale`:

```toml
[general]
min_live_scale = 0.5
```

The default is `0.5`; finite values from `0.1` through `1.0` are accepted.
Lower values keep smaller windows interactive. Below the threshold, and while
the camera moves or Overview is open, windows use previews without direct
pointer input. Display scaling is a separate setting.

The legacy `general.sole_float_takes_desktop` option is still accepted so old
configs load, but is ignored. Its stored default is `true`; floating windows
always hang above the layout.

## Display scaling

The default `"auto"` scale is chosen from the screen's physical size and
resolution. To set a fixed scale:

```toml
[outputs."*"]
scale = 2
```

`"*"` applies to any output without its own entry. To configure a particular
connector, use its name from the session log, for example:

```toml
[outputs."eDP-1"]
scale = 2
```

Scales from 0.5 to 4 are accepted. Larger values make text and interface elements
bigger. Use `scale = "auto"` to return to automatic selection.

Some applications may lag at non-integer scales such as 1.25 or 1.5. Try 1 or 2
if that happens. X11 applications running through Xwayland are enlarged from
scale 1 and may look less sharp.

For a temporary override when starting Tileception, set `TILECEPTION_SCALE`:

```sh
TILECEPTION_SCALE=2 tileception --nested
```

This overrides the output settings for that instance.

## Display modes, rotation and arrangement

Configure each monitor by its connector name or monitor identity from
`tileception msg outputs` (see [Per-monitor settings](#per-monitor-settings)):

```toml
[outputs."DP-2"]
enabled = true
transform = "90"
mode = "1920x1080@59.94"
scale = "auto"
position = [0, 0]
```

`enabled` defaults to `true`. `transform` defaults to `"normal"` and accepts
`"90"`, `"180"`, `"270"`, `"flipped"`, `"flipped-90"`, `"flipped-180"` and
`"flipped-270"`. `mode` defaults to `"preferred"`; explicit modes use
`WIDTHxHEIGHT@HZ`, with refresh rate in hertz. Physical monitors must advertise
the requested mode. Unsupported modes are rejected; startup falls back to a
working configuration when the requested configuration cannot be applied.

`position` is the top-left corner in global logical pixels. Without explicit
positions, enabled monitors form a horizontal row using their rotated sizes
and scales. When saved positions make monitors overlap or leave one apart, for
example after a scale or resolution change, the monitors are placed edge to
edge in their saved order instead: stacked if they were stacked, otherwise in
a row. Disabled connected monitors remain available for re-enabling.
Disabling every connected monitor is rejected.

Display changes made through Settings preview at runtime before saving.
Choose **Keep changes** within 15 seconds to persist them, or **Revert** to
restore the previous configuration. An expired preview or a failed save also
restores the previous runtime state. Reloading configuration or changing the
connected monitor set invalidates a pending preview. Nested mode explicitly
rejects mode, rotation and enable/disable changes it cannot support.

### Per-monitor settings

A connector entry such as `[outputs."DP-1"]` applies to whatever is plugged
into that port. To match a specific monitor on any port, use the quoted
identity from `tileception msg outputs`:

```text
DP-1 active 3840x2160 at 0,0 scale 2 monitor "DEL DELL U2720Q 8XYZ123"
eDP-1 1920x1200 at 1920,0 scale 1.25 monitor "BOE 0x0BCA"
```

```toml
# Matches this monitor on any port.
[outputs."DEL DELL U2720Q 8XYZ123"]
scale = 2
position = [0, 0]

# Fallback for any other display plugged into DP-1 (e.g. a projector).
[outputs."DP-1"]
scale = 1
```

An identity is `<make> <model>[ <serial>]`, parsed from the monitor's EDID.
The make is the three-letter PNP manufacturer ID (`DEL`, `GSM`, `SAM`), not
the full vendor name used by sway or niri; copy the identity from
`tileception msg outputs`. The model is the EDID display name, or the hex
product code (such as `0x0BCA`) if absent. The serial is the EDID serial
string, or the hex numeric serial (such as `0x0000ABCD`), and is omitted if
the monitor reports neither.

Tileception picks the first matching entry in order: monitor identity,
connector name, then `[outputs."*"]`. Entries do not merge, so a monitor entry
without `scale` uses automatic scaling even if the connector entry or `"*"`
sets one.

If two connected monitors share an identity (such as identical models without
serial numbers), Tileception ignores it and both fall back to connector
entries until one is unplugged.

In **Settings > Displays**, a connected monitor with a unique identity has a
**Settings apply to** selector to switch between **This monitor: `<identity>`**
and **Any monitor on `<port>`**. The selector is hidden while the monitor
already has both an identity entry and a connector entry. When a port's active monitor has its own entry,
the port row is labelled **For other monitors**.

`mirror` and `[touchscreens.*].output` also accept monitor identities. If a
monitor disconnects while another stays active, its windows return to it when
it reconnects on any port, rather than to a different monitor on the old port.
Identical monitors without serial numbers only restore their windows when
reconnected to the same port; on a different port they cannot be distinguished.

### Full-edge pointer crossing

To map the whole edge proportionally when the pointer crosses to an adjacent
screen, including between screens of different sizes:

```toml
[general]
stretch_screen_edges = true
```

The default is `false`, which uses the screens' positions in the desktop
arrangement. Settings calls this **Full-edge pointer crossing**. With handoff,
the setting of the machine the pointer leaves also decides how its edge meets
the other machine's: off, the two edges meet centred, pixel for pixel, and the
pointer crosses only where they face each other; on, each edge spans the whole
of the other. Only the part of an edge that no other screen of the same
machine lies beyond is shared. It applies
when you save and does not require a special build.

### File actions while dragging

To get conversions, tools and file actions beside files you drag:

```toml
[general]
file_actions = true
```

It is off by default, also for config files written before the setting
existed. With it on, tapping **Shift** (Convert), **Ctrl** (Tools) or **Alt**
(Actions) while dragging local files from a program opens a panel beside the
drag's card with what that key holds for those files. Only actions that fit
the kind of file and the number of files are listed. Until a key is tapped,
the drag looks as it always does.

Set `file_actions_preview = true` under `[general]` to also see a small
preview of the three groups as soon as the drag starts, before any key is
tapped. It is off by default.

Tap one of those keys to open its list, and tap it again to step through it.
Once the panel is visible, start typing to search all three groups by action
or format. For example, type `webp` or `copy path`. Use the wheel or **Up** and
**Down** to choose a result, then release. A search with no matches leaves
the normal drop available.
When browsing a group, the wheel and arrow keys stay in it and go around from
its last action to its first; tap another key for another group. Holding a key still reaches the program you drag
from, so its own copy or move choice keeps working, and Super shortcuts are
left alone. **Esc** closes the list again; releasing then drops as usual.

With an action chosen, releasing the button calls the drop off and carries the
action out instead. The original files are never changed.

A conversion or tool runs in the background. If it takes more than a moment,
a notification appears with a **Cancel** button. Where you let go decides
where the result goes:

- Over a program's window, the result is dropped on that window once it is
  ready, as if you had dragged the finished file there: a file manager copies
  it into the open folder, a chat or mail window attaches it. Until a program
  takes it away, the dropped file lives under `~/.cache/tileception/file-actions`
  and is cleared after a day.
- Over the desktop, or when the program does not take files (X11 programs
  included), or its window closed meanwhile, the result is saved beside the
  original: `photo.webp`, or `photo 2.webp` if that name is taken. The
  notification then has **Show in folder** and **Open** buttons.

Tools that would need a setting come as a few fixed choices instead, such as
**Rotate left** and **Rotate right**, **Resize to half**, or **Compress to
720p**. Type part of a name to find one.

The actions run helper programs, which are optional. An action whose helper is
missing stays in the list, dimmed, and says what it needs; releasing on it
changes nothing and drops nothing. On Debian, Ubuntu and Mint the
`tileception-files` package suggests them, and `make deps` offers them:

| For | Install |
| --- | --- |
| Audio, video, subtitles | `ffmpeg` |
| Images, collages | `imagemagick` |
| PDF pages, text, merge, split | `poppler-utils` |
| PDF rotation, lossless compression | `qpdf` |
| PDF compression | `ghostscript` |
| Documents, spreadsheets, slides | `libreoffice-writer`, `libreoffice-calc`, `libreoffice-impress` |
| Documents, Markdown, HTML, e-books | `pandoc` |
| Text from pictures, searchable PDFs | `tesseract-ocr`, `ocrmypdf` |
| Removing metadata | `libimage-exiftool-perl` (and `qpdf` for PDFs) |
| Pictures into one PDF | `img2pdf`, or `imagemagick` |
| Archives | `zip`, `unzip`, `tar`, `p7zip-full` for RAR and 7z |
| Removing a picture's background | [`rembg`](https://github.com/danielgatis/rembg), installed with `pip` |
| Moving to the Trash | `libglib2.0-bin` |
| Sending to and receiving from LocalSend | `openssl`, for this machine's certificate |

Formats also depend on how a helper was built: an FFmpeg without `libx264`
cannot make MP4, and an ImageMagick without HEIC support cannot write HEIC.
Those rows say so too.

**Crop**, **Annotate** and **Redact parts** open the picture in the
[area screenshot](usage.md#screenshots)'s editor, with its handles, drawing tools and
pixelating redaction. **Save** there drops `photo edited.png` on the window
you let the picture go of over, or puts it beside the original, like any other
result; **Copy** puts it on the clipboard. It takes one picture at a time.
PNG, JPEG and WebP open directly, and other formats such as TIFF or HEIC open
through ImageMagick. A picture larger than the screen is
shown at the size that fits and saved at its own size. The editor shows
see-through parts on a dark backdrop, but PNG and WebP keep them see-through,
with drawings over them as solid as they are on screen. A redacted area is
always solid, in the colour it is shown in, so nothing under it shows. JPG has
no transparency, so see-through parts are saved on white.

A video's **Crop** and **Redact** open the same picker on a still frame of
the video, taken a tenth of the way in (at most five seconds), since the
first frames are often black. For **Crop**, all of the frame is selected:
drag its handles or a new area, and **Crop video** (or Enter) keeps that
area. For **Redact**, drag a box over each part to hide, and **Hide areas**
(or Enter) covers them with pixelated blocks of their average colour, as
the picture editor's redaction does; Ctrl+Z takes a box back. Esc cancels.
The other drawing tools, Copy, Save and Record are not offered there. The
copy is made by FFmpeg, `clip cropped.mp4` or `clip redacted.mp4`, and goes
where other results go. An area stays where it was put for the whole video
and does not follow anything that moves, so check that what you hide stays
inside its box. The video is re-encoded with its format's usual encoder;
the sound is copied as it is, and other streams, such as subtitles, are
left out of a redacted copy. It takes one video at a time.

**Protect with a password** and **Remove the password** ask in Tileception's
password prompt and need `qpdf`. The password reaches qpdf through a file only
you can read, removed when the copy is made, and is never stored. The copy
goes where other results go: onto the window you let the PDF go of over, or
beside the original.

PDF page presets under **Ctrl** each make a copy and need `qpdf`: **Remove the
first page**, **Remove the last page**, **Reverse the page order**, **Keep odd
pages** and **Keep even pages**. A one-page PDF is refused with a reason where
nothing would be left. For any other order, use the command line:
`tileception-files run tools:pages --order 3,1,2 file.pdf` copies the pages in
that order (qpdf's page ranges: numbers, `z` for the last page, `r2` for the
second last, `5-8`, `z-1` to count down, `:odd` and `:even`; a page may be
repeated).

**Trim** (video and audio), **Bleep a part** and **Silence a part** (audio)
open a range selector over the screen. It shows a strip of frames, or a
picture of the sound, with a handle at each end of the part: drag a handle,
press on the strip to bring the nearer handle there, or type the times in the
**Start** and **End** fields, as `90`, `1:30`, `1:02:03.5` or `1m30s`. Tab
goes from the handles to the fields and the buttons; the arrow keys move the
chosen handle by a second, with Shift by a tenth, Page Up and Page Down by
ten seconds. Enter makes the copy and Escape closes the selector. Trimming
keeps the part; bleeping covers its sound with a tone and silencing with
silence. The copy, such as `clip trimmed.mp4`, goes where other results go.
It takes one file at a time and needs `ffmpeg`, with its `ffprobe`. A part
that starts at the beginning, and any part of a sound file, is copied without
being encoded again; a video part that starts later is encoded again, so it
starts on the frame chosen rather than on the keyframe before it.

Light and colour are presets under **Ctrl**: **Brighter**, **Darker**, **More
contrast**, **Fix light automatically**, **More colour** and **Less colour**.
Each makes a copy; run one on its result for a stronger effect.

Some limits to know about. Text taken from a PDF keeps its words but not its
layout, tables or pictures. **Spreadsheet** and **CSV** from a PDF look for
tables by where the words sit, with no ruling lines and no recognition of
scanned pages: they suit invoices, statements and simple reports, put every
page in one sheet with a blank row between pages, and for anything that is not
a table give one row per line, split at wide gaps. A PDF without text stops
with a message to make it searchable first. Numbers become numeric cells
when they are written the English way (1,234.50). **Join clips** expects clips
of the same size and kind, such as from one camera. Apple's Pages, Keynote and
Numbers files can be converted from, through LibreOffice, but not to.

Under **Alt**, **Copy path** (one path per line for several files), **Show in
file manager**, **Open a terminal here**, **Copy to the clipboard** (paste the
files in a file manager), **Move to a folder** (asks where through the desktop
portal's file chooser) and **Move to Trash** work.

**Keep on a shelf** puts what you drag on the file shelf, as one item: a file,
or a stack of several. The shelf keeps where the files are, not copies of
them. It sits at the right edge of the screen, folded to a small tab with the
number of items, and opens when the pointer is over that tab. Each item shows
a thumbnail or an icon and its name, or how many files it holds. Press an item
and drag it onto any program that takes files to drop them there, as a copy;
the item stays on the shelf, so it can be dropped again. Its **×** takes it
off the shelf, and **Clear all** empties it; the files themselves are left
alone. The shelf keeps 12 items, letting the oldest go, and is kept between
sessions in `~/.local/state/tileception/shelf`. Files that were moved or
deleted are left out of it. It is hidden while a window is fullscreen.
`tileception msg shelf` lists the items, and `shelf add <file>...`,
`shelf remove <n>`, `shelf clear` and `shelf drop <n> <x> <y>` change it or
drop an item on the window at a point.

**Send to a nearby device** sends the files to a phone, tablet or computer
that has [LocalSend](https://localsend.org/) open on the same network.
Tileception looks for devices for two seconds, then a notification asks which
one, with a button for each. The device asks its own user whether to accept;
after that the files go over, and the notification's **Cancel** stops them. A
folder is sent as the files in it. A device with a PIN set makes Tileception's
password prompt ask for it, and again when it was wrong. Devices are found by multicast, which guest networks and some
VPNs block. The files go straight to the device over HTTPS, past any proxy
set for the desktop. As in LocalSend itself, the device signs its own
certificate, and Tileception sends only to a device that shows the
certificate whose fingerprint it announced. This machine shows its own
certificate too, which current LocalSend asks every sender for; without
`openssl` there is none, and only older LocalSend versions take the files.

### Receiving from LocalSend

Tileception takes files from LocalSend devices only while you ask it to:

```sh
tileception msg localsend-receive                  # into Downloads
tileception msg localsend-receive /home/you/Inbox  # into this folder
tileception msg localsend-stop
```

Bind the first one to a key to have it at hand; running it again stops it.
While it listens, this machine is listed in LocalSend on nearby devices under
its hostname, and a notification with a **Stop** button says so. Whatever a
device sends is taken without asking and lands in the folder, a folder sent
as a folder; a name that is taken gets a number, as in `photo 2.jpg`, and
nothing is ever overwritten. A notification shows what arrived. Listening
stops by itself after 10 minutes without a transfer.

```toml
[localsend]
folder = "~/Inbox"   # where files go when the command names none
idle_minutes = 30    # how long without a transfer before it stops
```

Because nothing is asked, anyone on the same network can send while it
listens: start it when you expect something, on a network you trust. Names
that devices give cannot leave the folder, and a leading dot is dropped, so
no hidden file can be planted. Transfers are encrypted with a certificate
made on first use by `openssl`, kept in `~/.local/state/tileception/localsend`,
which is what devices check this machine by. It listens on port 53317, or on
another when LocalSend itself is running here; a firewall has to let that
port and multicast through.

The actions themselves are carried out by a separate program,
`tileception-files`, from the package of that name, which Tileception starts
for each one. Without the package, the actions it would carry out are dimmed
and say that they need it. It also works by
itself, on any desktop, for scripts and file manager menus:

```sh
tileception-files list photo.png              # what can be done, and what is missing
tileception-files run convert:webp photo.png  # prints the path of the result
tileception-files run actions:move --to ~/Pictures photo.png
echo secret | tileception-files run tools:password --password-stdin report.pdf
tileception-files frame clip.mp4 still.png    # a still, and its size in pixels
tileception-files run tools:video_crop --region 20,10,640,360 clip.mp4
tileception-files run tools:video_redact --region 40,40,200,80 --region 600,20,120,60 clip.mp4
tileception-files run tools:trim --start 0:05 --end 0:12 clip.mp4
tileception-files run tools:bleep --start 1:02.5 --end 1:04 talk.mp3
tileception-files probe clip.mp4              # its length, as JSON
tileception-files devices                     # nearby LocalSend devices
tileception-files send --to "Pixel 8" photo.png
tileception-files receive --folder ~/Inbox
```

Results go beside the originals. A video's areas are given as `--region
left,top,width,height` in the video's pixels, as the still from `frame`
shows them; they are rounded to even numbers and cut to the video. Trim,
Bleep a part and Silence a part take the part with `--start` and `--end`
(`--start` can be left out for the beginning) instead of the selector.
`probe --preview strip.png` also writes the strip of frames or the waveform
the selector shows. A picture's Crop, Annotate and Redact need the desktop's
editor and are not offered there.

The same actions also run through `tileception msg`, which shows the
notifications a drag would. Results are saved beside the originals:

```sh
tileception msg file-action list /home/you/photo.png
tileception msg file-action convert:webp /home/you/photo.png
tileception msg file-action tools:rotate_left /home/you/photo.png
tileception msg file-actions          # what is running
tileception msg file-action-cancel 3
tileception msg file-action actions:send /home/you/photo.png
tileception msg file-send-to 4 0      # search 4's first device
```

Completed browser downloads work when the browser offers their saved local
paths. A webpage link or image offered as a URL does not have a local file
path for these actions.

### Touchscreen mapping

Map an exact touchscreen device name from **Settings > Displays** to a connector
name or monitor identity from `tileception msg outputs`:

```toml
[touchscreens."Example touchscreen"]
output = "eDP-1"
```

There are no mappings by default; unmapped touches use the currently active
screen. An explicit mapping activates that output for touch input. If its
screen is disconnected, touches from that device are ignored until it returns.
Mappings apply when you save.

## Splitting a wide screen

On an ultrawide monitor, one layout across the whole width can be awkward:
zooming to one window leaves it very wide. Split the screen into side-by-side
areas instead. Each area has its own windows, zoom, overview, minimized windows
and selection, as if it were a screen of its own:

```toml
[outputs."DP-2"]
split = 2
```

`split` takes a number of equal areas, from 1 to 8, or their relative widths,
such as `split = [0.6, 0.4]` or `split = [2, 1]`. Use the connector name or
monitor identity from `tileception msg outputs`; `"*"` cannot be split. Areas are named from the
left, such as `DP-2.1` and `DP-2.2`, in `tileception msg outputs`,
`focus-output` and `move-output`.

Applications still see one screen, so screen sharing, screenshots and external
lockers and bars cover the whole monitor. There is one built-in bar across it.

Reducing the number of areas combines their windows side by side in the last
area that remains, each keeping its layout. Setting `split = 1` or removing it
puts everything back into one layout. Widths dragged by hand (see
[Using Tileception](usage.md#split-screens)) last until Tileception restarts or
`split` is changed; they are not written to the config.

While any screen is split, `general.restore_layout` does not save or restore
layouts.

## Mirroring a screen

For a presentation on a projector, TV or second monitor, a screen can show
another one instead of a desktop of its own:

```toml
[outputs."HDMI-A-1"]
mirror = "eDP-1"
```

The mirror shows everything on the other screen, including the pointer, the
bar and the lock screen. Each screen keeps its own mode, by default its best
resolution, and the picture is scaled to fit the mirror with its shape kept,
centred between black bars where the shapes differ. Mirror the smaller screen
from the larger one, so the larger one is used at full resolution and the
smaller one shows it scaled down; mirroring the other way enlarges the
smaller desktop instead.

A mirror has no desktop: windows on it move to the other screens, programs
do not see it (so it is not offered for screen sharing), and the pointer
never moves onto it. `tileception msg outputs` lists it as mirroring its
source, and `tileception msg screenshot --output HDMI-A-1 file.png` saves
what it shows. The screen it mirrors must not mirror another itself, and
`"*"` neither mirrors nor is mirrored. While the source is disabled or
unplugged, the mirror is a desktop of its own again, as a newly connected
screen would be. A touchscreen mapped to a mirror touches what it shows: a
touch lands on the same spot of the source, and one on the black bars lands
on the nearest edge of the picture.
In **Settings > Displays**, choose **Mirror** for the screen that shows the
other one.

## Desktop components

Each `[shell]` entry uses `"builtin"` for Tileception's own component or `"none"`
to disable it. The launcher, bar, notifications, power menu and lock screen also
accept a replacement command. Install replacement programs separately.

```toml
[shell]
launcher = "fuzzel"
bar = "waybar"
power_menu = "wlogout"
lock = "swaylock -f"
```

The launcher, power menu and lock commands run when invoked by their usual
shortcuts or actions. The bar starts automatically; changing its setting stops
the old bar and starts the new one. Do not also start that bar through autostart.
Set an entry back to `"builtin"` to restore Tileception's version.

The built-in bar is at the top by default. To move it to the bottom:

```toml
[shell]
bar_position = "bottom"
```

This applies when you save the config. The minimized-window strip stays at the
bottom, above the bar, and bar menus and previews open upwards. Use `"top"` to
restore the default.
External bars such as Waybar use their own position settings.

While one window fills the screen (Super+M, or zoomed in on a single window),
the built-in bar folds to a thin line along its edge and slides open when the
pointer touches that edge. To keep it from folding:

```toml
[shell]
bar_autohide = false
```

The bar then stays fully shown and keeps its space. Fullscreen windows (Super+F)
still cover it.

The built-in bar shows a small minimap of the whole layout next to the back and
forward buttons; [Using Tileception](usage.md#minimap) describes it. To hide it:

```toml
[shell]
bar_minimap = false
```

With NetworkManager running, the bar also shows a network chip that opens a
card for joining Wi-Fi networks ([Using Tileception](usage.md#network)). Settings
has the same switch on its Network page. To hide it:

```toml
[shell]
bar_network = false
```

Tileception acts as the polkit agent when a program requests administrator
privileges, such as installing updates
([Using Tileception](usage.md#administrator-rights)). `shell.polkit` accepts
only `"builtin"` or `"none"`; with `"none"`, start another polkit agent through
autostart.

`shell.media` accepts only `"builtin"` or `"none"`. To replace the media controls,
set it to `"none"` and bind volume, brightness and playback keys to your own
commands under `[binds]`.

### Plugins

Plugins are executables that speak MCP over stdio. They add launcher sources,
cards under the launcher, panel blocks, bar chips, dashboard items and readings
on the lock screen. The smart home, Bluetooth, `z` folders and timers are
bundled plugins. Each plugin has a `[plugins.<id>]` table:

```toml
[plugins.bluetooth]
enabled = false        # switch a plugin off

[plugins.home.bar]
enabled = false        # hide its bar chips

[plugins.timers.launcher]
cards = false          # hide its cards under the launcher

[plugins.home.lock]
enabled = false        # hide its indoor temperature on the lock screen

[plugins.home.doctor]
enabled = false        # keep its tools from the Wizard's agent
```

See [the Wizard's plugin tools](wizard.md#plugin-tools) for what the agent gets.

Type `plugins add owner/repo` in the launcher to install a plugin from GitHub.
[Plugins](plugins.md) covers installing, manifests, every `[plugins.<id>]`
field and writing your own. Only install plugins you trust, as with autostart
commands.

### System tray

Set the number of tray slots in the built-in bar:

```toml
[shell]
tray_max_icons = 3
```

The default is 3 and the minimum is 1. If there are more applications than
slots, the final slot becomes an overflow button. For example, with five
applications and a limit of 3, the bar shows two icons and **…** for the other
three. Changes apply when you save the config.

See [System tray](usage.md#system-tray) for icon actions and overflow controls.

### Notifications

Set notification sounds, the morning and evening times and sounds per app on
the **Notifications** page in Settings, where each family's sounds can be
played to hear them, or in `config.toml`.

```toml
[notifications]
sounds = "vibes"
volume = 70
alarms_in_silent = false
morning = "09:00"
evening = "18:00"

# Optional sound choices for individual apps
[notifications.app_sounds]
"org.mozilla.Thunderbird" = "knock"
```

`sounds` selects Vibes (`"vibes"`, the default), Knock (`"knock"`) or
Breath (`"breath"`). Each family has a sound for low, normal and critical
urgency, plus a looping alarm for Timers. `volume` runs from 0 to 100 percent.
Set `alarms_in_silent = true` to let Timers alarms ring in Silent mode.
`morning` and `evening` set the times used by the panel's morning and evening
presets.

In `[notifications.app_sounds]`, use the app's desktop entry or the name its
notifications carry. Pick a sound family or use `"off"` to silence that app.
The bell button on a notification card saves the choice here.

The [notification panel](usage.md#launcher-and-notifications) sets the current
mode. Tileception saves it in `$XDG_STATE_HOME/tileception/notification-mode.toml`
(`~/.local/state/tileception/notification-mode.toml` by default).

#### Replacement notification services

A replacement notification service needs both a daemon and a command to open
its interface. For example, with swaync installed:

```toml
[general]
autostart = ["swaync"]

[shell]
notifications = "swaync-client -t"
```

Saving this stops Tileception's notification service. Log out and back in (or
run `tileception msg restart`) to start swaync through autostart. Super+N then opens swaync's interface.

Set `notifications = "none"` under `[shell]` to disable Tileception's
notification service and keep the built-in sound controls on Super+N.

### Calendar events

The built-in bar can show events from calendars in iCalendar (.ics) format:
files, and `https://`, `http://` or `webcal://` addresses, such as the secret
address a calendar service gives for sharing a calendar.

```toml
[calendar]
sources = ["~/Calendars/family.ics", "https://example.org/team.ics"]
# refresh_minutes = 15
```

Next to the clock, a chip shows the current event and its end time, such as
"until 14:30 Review", or today's next upcoming event, such as "15:00 Standup".
For overlapping events, it shows the one that started most recently (breaking
ties by earliest end time), then advances when it ends. All-day events and
events lasting 24 hours or longer are excluded from the chip. Clicking it, or the
clock, opens the calendar, which lists today's events and those of the coming
week that have not ended. A dot marks each day with events, from a year back
to a year ahead; clicking a day lists its events instead, and clicking it
again, or the month's name, goes back to what is coming. Sources are read again every `refresh_minutes`, and
when the config changes. A source that cannot be read is named in the
calendar and the session log, a URL by its host only, since a calendar's
address is often secret; its events from the last time it could be read
still show, and it is tried again after a minute. Without
sources, which is the default, nothing is read and nothing shows.

Recurring events repeat daily, weekly (also on several weekdays), monthly or
yearly, with an interval, a count or an end date, skipping excluded dates and
showing moved or changed occurrences in their place. A rule that also picks
days in other ways, such as "the last Friday of the month", shows only its
first occurrence. Times are UTC, local, or in a named zone (`TZID`) looked up
in the system's time zone database; an unknown zone name, such as a Windows
one, is taken as local time. Cancelled events are left out.

## Window rules

Rules decide how newly opened windows are placed. Each `[[rules]]` entry adds
another rule:

```toml
[[rules]]
app_id = "pavucontrol"
float = true
size = [720, 480]

[[rules]]
title = "*Picture-in-Picture*"
float = true
```

`app_id` matches the Wayland app ID or X11 window class; `title` matches the
window title. If both are present, both must match. Patterns ignore case and
accept `*` for any sequence of characters and `?` for one character.

Use `tileception msg tree` to find application IDs for open windows.
`float = true` makes a matching window float; `false` makes it tiled. `size`
sets a floating window's width and height. You can also set `fullscreen = true`
or `minimized = true` to open a window in that state.

`game = true` marks a window as a game for [game mode](usage.md#game-mode),
which then comes on by itself while the window is fullscreen or holds the
pointer. `game = false` keeps game mode from coming on by itself for that
window. Some games set no app ID, so match their `title` instead:

```toml
[[rules]]
title = "Horizon"
game = true
```

Every rule field is unset by default. A rule must specify `app_id` or `title`;
leaving both unset is rejected. Unset `float`, `size` and `game` leave the
application's request (or Tileception's own guess) unchanged unless an earlier
matching rule sets them. Unset `fullscreen` and `minimized` keep earlier
matching rules' values; otherwise both are false. Set either explicitly to
`false` to override an earlier matching rule.

All matching rules apply in file order, with later values overriding earlier
ones. Editing a rule affects newly opened windows; `game` also applies to
windows that are already open.

## Clipboard

Keep copied content available after the source application closes:

```toml
[clipboard]
persist = true
```

The default is `false`. Session installs and Debian packages include a pinned
[wl-clip-persist](https://github.com/Linus789/wl-clip-persist) helper as
`tileception-clip-persist`, next to the compositor. `make build` and `make nested`
build it too; a bare Cargo build can use a separately installed `wl-clip-persist`
on `PATH` instead.
Tileception starts or stops its own helper when you save the config, including
in nested and headless instances. It stops the helper on exit or restart.
Do not also start it through autostart when using this setting.

Only the latest regular copy/paste clipboard is held in memory. This adds no
history or disk storage and leaves the middle-click selection alone. Copies
marked as passwords (offering `x-kde-passwordManagerHint`, as password managers
and sensitive plugin copies do) are not held. Switching
persistence off discards the helper's retained clipboard. If the helper cannot
start or exits, Tileception logs an error; reload the config after resolving
the problem to retry.

## Area screenshots

The menus beside **Copy** and **Save** in the area screenshot offer a JPG
button for each quality (1 to 100) and a switch between sizes:

```toml
[capture]
jpg_qualities = [100, 95, 85]
sizes = ["100%", "50%", "400px"]
```

A size is a percentage of the picture, or a thumbnail at most that many pixels
on its longest side. The first size is chosen when the menu opens. WebP is
always lossless.

## Autostart

Use `general.autostart` for shell commands to run once when Tileception starts:

```toml
[general]
autostart = ["firefox"]
```

Add commands to your existing list if it already starts other programs, such as
the notification daemon above. Saving changes does not run the list again;
they take effect the next time Tileception starts. These commands also run in
nested instances.

Desktop sessions also run enabled XDG autostart entries, normally from
`~/.config/autostart` and `/etc/xdg/autostart`. User entries take precedence over
system entries with the same filename. To disable a system entry, put a file
with the same name in your user autostart directory and set `Hidden=true` under
`[Desktop Entry]`.

XDG autostart entries are skipped in nested instances. Avoid adding a program
to `general.autostart` if an XDG entry already starts it.

## Keyboard, touchpad and pointer

### Keyboard

The default layout is US international with AltGr accents (`us`, `altgr-intl`),
so apostrophes and quotation marks type immediately instead of acting as dead
keys. For a plain US layout with Right Alt as a Compose key:

```toml
[keyboard]
layout = "us"
variant = ""
options = "compose:ralt"
repeat_delay = 400
repeat_rate = 30
```

Use XKB layout, variant and option names. Without an explicit layout, `variant`
defaults to `"altgr-intl"`; with a layout, it defaults to `""`. No extra XKB
options are set unless specified. `model` is also accepted if you need to
specify a keyboard model; unset or `model = ""` uses XKB's default model.
The example's repeat settings are the defaults:
wait 400 milliseconds before repeating, then repeat 30 times per second.

Repeat settings apply when you save. Changes to `layout`, `variant`, `options`
or `model` currently require `tileception msg restart` (which closes open
windows), logging out and back in, or restarting a nested instance.

### Touchpad

These are the defaults:

```toml
[touchpad]
tap = true
natural_scroll = false
disable_while_typing = true
disable_on_external_mouse = false
speed = 0
swipe_distance = 60
follow_fingers = true
```

With tap-to-click enabled, one finger clicks left, two click right and three
click middle. Set `natural_scroll = true` to move content in the direction your
fingers move. `disable_while_typing` suppresses touchpad input while typing.
Set `disable_on_external_mouse = true` to turn the touchpad off while an
external mouse is plugged in; it comes back when the mouse is unplugged.

`speed` accepts values from -1 to 1; positive values make the pointer faster.
`swipe_distance` is the distance in pixels before a swipe binding triggers and
must be greater than zero. Navigation swipes and pinches track your fingers live
and cancel if released early. Swipes bound to `resize` drag the divider in step
with your fingers, using the binding's amount only for direction. Set
`follow_fingers = false` to trigger gestures all at once instead, with `resize`
moving the divider by the configured amount.

For physical clicks, set `click_method = "areas"` to use button areas, or
`click_method = "clickfinger"` to choose the button by finger count. Leaving it
unset uses the touchpad's default. Hardware support determines which options
can be applied.

These touchpad settings apply on save in desktop sessions. In nested mode, the
host desktop controls the physical device settings.

Gesture shortcuts belong under `[binds]`. For example, to open the launcher
with a four-finger upward swipe:

```toml
[binds]
"Swipe4Up" = "launcher"
```

See [Gestures](usage.md#gestures) for the default touchpad and touchscreen
controls and the commented default config for more binding names.

### Shake to find the pointer

Shake the mouse to make the pointer grow. Off by default.

```toml
[pointer]
shake_to_find = true
```

## Power and battery

### Idle timers and locking

The defaults are:

```toml
[idle]
lock_after = 0
off_after = 600
lock_before_sleep = true
```

Times are in seconds; `0` disables that timer. Automatic idle locking is off by
default, and the display turns off after ten minutes. Set `lock_after = 300`,
for example, to lock after five minutes.

`off_after` turns off the display without suspending the computer. The first
input after that, such as a key press, pointer movement or touch, only wakes the
display and is not passed to applications. Visible applications using Wayland
idle inhibition, such as video players, can pause both timers. So can
applications that ask over D-Bus (`org.freedesktop.ScreenSaver`), such as VLC
and other X11 players, whether or not their window is visible. These idle timers
do not run in nested mode.

Unless `shell.lock` is `"none"`, `lock_before_sleep` locks before suspend or
hibernation, including sleep requested by closing the lid or by another program.
Set it to `false` to disable that behaviour.

### Lock screen notifications

Tileception's own lock screen counts the notifications that came in while it
was locked. `[lock]` decides how much more it shows, for every app and as
exceptions per app:

```toml
[lock]
notifications = "count"   # "none" | "count" | "apps" | "full"

[lock.notification_apps]
"org.gnome.Calendar" = "full"
```

- `none` leaves an app out, even of the count.
- `count` only counts it. This is the default.
- `apps` lists the app's name and icon with the time, the content hidden.
- `full` shows the full notification: summary, body, and any popup image.

Exceptions name an app by its desktop entry (`.desktop` may be left off) or by
the name its notifications carry. A low default with `full` exceptions opts
apps in; `notifications = "full"` with lower exceptions opts them out. The
eye button on a card in the notification panel writes these exceptions.

The lock screen never shows a notification's buttons or close button, so
nothing an app offers runs before unlocking. Tileception's own notifications
always show. With Do not disturb on, the lock screen shows only the count. When
`show_notification_count = false` in the login screen's
[`greeter.toml`](greeter.md#settings), it shows nothing of notifications at all,
whatever `[lock]` says. External lockers (`shell.lock` or
`general.lock_command`) draw only themselves.

### Lock screen backdrop

Behind its tiles, Tileception's own lock screen shows the `[theme]` wallpaper,
dimmed. For digital rain instead:

```toml
[lock]
backdrop = "rain"   # "wallpaper" | "rain"
```

Tile glyphs then fall in your accent colours, the clock is drawn in the rain as
large tiles, and the password goes in a card under it. What came in while you
were away is a strip under the card, there only when there is something to
show: the number of notifications, those `[lock] notifications` lets it list,
and the player. A wrong password turns the rain the danger colour for a moment. With
`animation_ms = 0`, or `reduce_motion` in the login screen's `greeter.toml`,
the rain holds still.

Suspend is available in the power menu by default. To disable that menu action:

```toml
[general]
suspend_enabled = false
```

### Updates

On systems with APT, the bar shows a chip while updates wait; see
[Updates](usage.md#updates). These are the defaults:

```toml
[updates]
enabled = true
notify = true
check_hours = 4
remind_after_days = 0
remind_security_only = false
firmware = false
```

`enabled = false` switches the update manager off: no chip, no launcher rows
and no `tileception msg updates`. `notify = false` keeps the chip and drops the
one notification when new updates arrive. `check_hours` is how often
Tileception refreshes the package lists, as `apt-get update` does. That
needs no password and is left out on a metered connection and below 30% on
battery; **Check** in the Updates window refreshes them at once.

`remind_after_days` delays notifications until updates have been pending for
that many days (`0` notifies immediately). `remind_security_only = true` notifies
for security updates only. The chip in the bar shows every update either way.
The notification never comes over a fullscreen window or during Do not
disturb: it follows within a minute of leaving those.

`firmware = true` also lists firmware from fwupd beside the other updates,
where `fwupdmgr` is installed. It is off by default because a failed flash can
leave a device unusable. When on, firmware counts in the chip, but it is never
ticked for an install by itself: each device is chosen on purpose. The same
switch is under **Firmware** on the Settings page of the Updates window.

### Battery

On computers with a battery, the bar shows its charge; hover for the estimated
time remaining. These features are enabled by default:

```toml
[battery]
border = true
alerts = true
hibernate_at = 5
power_profiles = true
power_saver_at = 20
```

The focus border is green while charging and changes colour at 35%, 25% and
15% on battery. Set `border = false` to keep the normal theme accent, or
customize `charging` and `levels` as shown in the
[default config](../crates/tileception/src/default-config.toml).

Alerts appear at 20%, 15% and 10%; the last remains until dismissed.
`alerts = false` disables them. At `hibernate_at`, Tileception requests
hibernation once per discharge; this requires working system hibernation.
Set `hibernate_at = 0` to disable it.

With power-profiles-daemon available, `power_profiles` selects performance
while plugged in when supported, balanced on battery, and power saver at or
below `power_saver_at`. A manually chosen profile stays until the charger or
low-battery state changes. Set `power_profiles = false` to leave profile
selection to other tools.

These battery actions are inactive on computers without a battery. Run
`tileception msg battery` to inspect the charge and current border colour.

### Bluetooth

Devices that were connected before the computer slept or Bluetooth was switched
off reconnect a few seconds after it is back. Set `reconnect = false` under
`[bluetooth]` to turn this off.

## Smart home

The notification panel can show Tuya lights, plugs and air conditioners (sold
under many brands and used with the Smart Life or Tuya app). They are controlled
on your local network, so they respond quickly and keep working without internet.

Devices behind a gateway, including Zigbee and Bluetooth sub-devices, are not
supported yet and show as unavailable. Gateway support is deferred to a future
update.

Controlling a device locally needs its local key, which only Tuya's cloud hands
out. Fetch the keys once with a free project on the
[Tuya IoT Platform](https://iot.tuya.com): create a Smart Home cloud project in
your app account's data center, and link your app account under **Devices**,
**Link App Account**.

**Settings > Smart home** walks through this in three steps, with a how-to and
fixes for the usual problems. Enter the project's Access ID and Access Secret,
choose its data center and import: your devices are saved with their homes,
rooms and local keys to `~/.config/tileception/home-devices.json`, readable by
you only, and `[home] enabled` is switched on. After that the page lists the
devices and whether they answer. **Refresh devices** fetches the list again,
for example after adding a light in the app; with a saved Access Secret it needs
no typing. The **Smart home in the panel** switch turns `[home] enabled` on
and off.

Two uses of the cloud keep the Access Secret in the device file, and the import
asks about each:

- **Read cloud-only sensors**: battery sensors only report to the cloud, so
  they are read from there every 10 minutes.
- **Refresh devices at startup**: devices, names, homes and rooms are fetched
  again in the background when the compositor starts. Cached devices remain
  usable during the refresh and if a request fails.

With the secret saved, the **Cloud sensors** and **Startup refresh** buttons on
the page switch either use on or off without importing again.

The same import runs in a terminal:

```sh
tileception home import
```

It asks for the Access ID, data center and Access Secret. `--client-id`,
`--region` and `--secret-file` make it unattended;
`--cloud-sensors`/`--no-cloud-sensors` and
`--startup-refresh`/`--no-startup-refresh` choose the cloud uses without
asking. Existing imports with saved credentials keep both uses on. Then switch
it on:

```toml
[home]
enabled = true
```

`tileception msg home enable` writes `enabled = true`. This starts the bundled
`home` plugin, which shows the panel block, `home` in the launcher and a bar
chip while something is on. It connects again when the device file changes, so
a new import needs no restart.

If your account has several homes, the panel shows the one whose devices answer
on the network you are on. `devices` points to a different device file; see the
[default config](../crates/tileception/src/default-config.toml).
`tileception home status` lists the imported devices and whether they answer,
and `tileception msg home why <name>` explains why one is unreachable and what
to check. The climate widget draws a trend line of the last six hours of room
temperature and target under itself, and each temperature or humidity sensor
one of its readings beside its name. The readings are sampled locally (cloud
sensors as they are polled) and kept in
`~/.local/state/tileception/home-history.json`. For a device that reports
both temperature and humidity, **History** on the Smart home page in Settings
chooses which of them the trend shows; the choice is kept with the device in
the device file and survives imports and refreshes.

## Wizard

Wizard's agent, model and permission mode are managed in its panel, separately
from `config.toml`. See the [Wizard guide](wizard.md) for setup and permissions.

Wizard uses an agent already installed on your computer when it finds one. To
run a particular program for an agent, give its command under
`[wizard.agents]`, by registry id: the program, then its arguments. It is run
directly, not through a shell; `~/` at the start of the program is your home
folder.

```toml
[wizard.agents]
opencode = ["~/.opencode/bin/opencode", "acp"]
gemini = ["/usr/local/bin/gemini", "--acp"]
```
