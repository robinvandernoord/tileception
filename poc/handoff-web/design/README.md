# Web client designs

Mockups for `web.tileception.space`, made in rounds with the owner's
feedback. Open [index.html](index.html) in a browser to compare them at
desktop and phone size; the theme buttons there pass a host theme to every
mockup, the way a connected machine would (each mockup also takes theme
tokens from its URL, for example `1-tide.html?accent=f2b04c&accent_end=f0646a`,
and the later ones `?posture=touch` or `?posture=mouse`). Every mockup is one
self-contained HTML file; in each, "Robin's desktop" connects and every other
address fails. 3-de-stijl.html loads its fonts from `website/public/assets/fonts`.

All share the same content: the remembered machines, an address and
passphrase form, the local network hint, the "No answer" error, the
connected view with windows from the machine (with Tileception's guest
border), quick actions (Full screen, Paste to machine, Keyboard,
Disconnect), and settings for machines, video decoder, input, clipboard and
appearance (including "Follow the machine's theme").

## Round 1: five directions

| File | Idea | Feedback |
| --- | --- | --- |
| 1-tide.html | a piece of the Tileception desktop: one card on graphite | fits the desktop best |
| 2-edge.html | this device is a screen, machines wait at its edge | liked the machine cards joined to the main card; poor on mobile (sideways strip), connected handle too hard to find |
| 3-de-stijl.html | the website's De Stijl blocks | best transition animations (blocks move between layouts) |
| 4-tiles.html | the page is a tiling workspace | liked settings opening as a tile; the tiled home page does not feel natural |
| 5-pocket.html | phone and tablet first, bottom sheet | most modern, sheet feels Android native; settings button location disliked |

## Round 2: combinations

| File | Combination | Feedback |
| --- | --- | --- |
| 6-tide-desktop.html | Tide, Edge's joined machines, settings as a tile with De Stijl's motion | good contestant, but the settings button moves and behaves differently on the home and connected screens; categories wrapping into rows is "kinda cursed"; on mobile Your machines should come first |
| 7-modern.html | Pocket's feel on Tide's colours | does not quite match the design language; liked the settings button and panels |
| 8-adaptive.html | Tide with a tile for mouse, Pocket's sheet for touch | good combination, same settings feedback as 6 |

## Round 3: finalists

Both: strictly Tide; machines joined to the card, first on phones; one
settings button (a pill at the top right) in the same place with the same
behaviour on every screen and posture; one panel with quick actions on top
while connected and a vertical category list (never wrapping).

| File | Panel |
| --- | --- |
| 9-sheet.html | side sheet on wide screens with a mouse, bottom sheet otherwise; the page shifts aside with FLIP motion |
| 10-tile.html | on wide screens the panel splits the workspace as a focused tile, at home and over the windows; bottom sheet on narrow screens and touch |

Feedback on the finalists: both almost perfect. 10 has the better quick
actions in its panel, 9 the better home screen. Changes asked for, and made
in both: the settings button is the gear alone, without the word
"Settings"; no status dots (in the button or the panel). Animation fixes:
in 9 the side sheet reserved its space at once and then slid in (the layout
made room before the block motion measured where the blocks started); in 10
the tile faded in while the rest moved (it now slides in from the right edge
on the same curve and timing, and out the same way).

Text pass on both finalists (by Gemini 4 Neon): every label, help text,
error and screen-reader label made clearer and consistent between the two,
plus the message that the connection is always local. On the home screen:
"This device connects straight to your machine on your own network: your
windows, typing, clipboard, files and passphrase never pass through
Tileception's servers. Your browser asks once for access to devices on your
local network; allow it, or the browser blocks the connection." In Settings,
Machines: "Connections go straight to your machines on your local network,
never through Tileception's servers." The page's files do come from
web.tileception.space, so the text claims only that the connection stays
local.

Decision: not made yet. Preferred so far: the home screen of 9 and the
quick actions in the panel of 10.
