# Handoff in a browser: a proof of concept

Not part of Tileception. The plan and decisions are in [PLAN.md](PLAN.md),
the research and test findings in [FINDINGS.md](FINDINGS.md), the design
mockups in [design/](design/README.md), and the Firefox test tools in
[firefox-test/](firefox-test/README.md).

This checks whether a browser client for handoff can work under these
conditions:

- the page is static files on a public HTTPS origin (`web.tileception.space`),
  so it is a secure context and WebCodecs is available;
- the browser connects straight to the Tileception machine on the LAN, with
  no relay or tunnel;
- the user installs nothing, changes no DNS, router or certificate settings,
  and scans no QR code.

The browser reaches the machine over WebTransport with
`serverCertificateHashes`. The certificate is derived from a public seed and
the current week on both sides (`src/cert.rs`), so the page knows its hash in
advance (`public/hashes.js`, a table generated from the same code). The
certificate authenticates nothing on purpose: in a real client the handoff
passphrase handshake (SPAKE2 and Noise) runs inside the connection.

The server sends H.264 of a synthetic moving picture from Tileception's own
encoder (`tileception_handoff::video::codec`, the system's OpenH264), and the
page decodes it with `VideoDecoder`. It also measures round trips and bulk
throughput. The streams use a small format of their own, not handoff
messages (see `src/main.rs`).

## Running it

On the Tileception machine, from this directory:

```sh
cargo plane build --release
./target/release/handoff-web-poc serve          # UDP port 4433
```

The firewall must let UDP 4433 in. Then open the page on the other device,
type the machine's LAN address (or open it as `#host=<address>`) and press
Run tests. It checks the browser, connects, measures round trips, plays
1920x1080 at 60 fps of moving content and of scrolling text (and once more
in hardware and once in software, where the browser has both), and measures
throughput. "Copy results" copies the outcome to paste into the issue.

For a quick local check, serve `public/` from `localhost` (a secure context
too) and connect to `127.0.0.1`:

```sh
python3 -m http.server 8765 --bind 127.0.0.1 --directory public
```

## Hosting

`public/` is the whole site: `index.html`, `app.js` and `hashes.js`, plain
static files with no build step. `docker-compose.yml` serves it behind the
caddy-docker-proxy on the `gateway` network, as `web.tileception.space`
unless `HOSTINGDOMAIN` says otherwise:

```sh
ew -H <user>@<vps> remote.install-omgeving handoff-web -c robinvandernoord/tileception -b feature/handoff-web
# then on the VPS:
cd ~/handoff-web/poc/handoff-web && docker compose up -d
git -C ~/handoff-web pull          # to update
```

`hashes.js` covers about three years of weeks from when it was generated;
regenerate it with `./target/release/handoff-web-poc hashes > public/hashes.js`.

## Results so far

| Browser | Connects | H.264 decodes | Notes |
| --- | --- | --- | --- |
| Chromium 152, Linux, page on localhost, server on the same machine | yes | yes, software | 1920x1080 at 60 fps: 58 to 60 fps shown, 8 Mbit/s for moving content and 1.6 Mbit/s for scrolling text, capture to screen median 16 ms (moving) and 7 ms (text), bulk 2.2 Gbit/s |
| Chrome 159, Linux, page on `web.tileception.space`, server on the same machine through its LAN address | yes, 26 ms | yes, software | 1920x1080 at 60 fps: 59.8 fps for both kinds of content, 8.2 and 1.7 Mbit/s, capture to screen median 15.8 ms (moving) and 6.8 ms (text), round trip 1.2 ms, bulk 2.6 Gbit/s |
| Vivaldi (Chromium 156), Android 17 phone on Wi-Fi, page on `web.tileception.space`, server on another machine on the LAN | yes, 2.7 s with a local network prompt from Vivaldi and one from Android | yes, hardware and software | 1920x1080 at 60 fps: 59.8 to 60 fps in every test, 8.3 and 1.7 Mbit/s, capture to screen median 44 ms (moving) and 37 ms (text), of which decoding 29 ms; round trip 22.6 ms, bulk 449 Mbit/s |
| The same phone again, prompts already approved | yes, 43 ms | yes, hardware and software | every figure within 1 ms of the first run; bulk 561 Mbit/s |
| The same phone (model A069P, Vivaldi on Chromium 156.0.8078.151), with the software comparison | yes, 69 ms | yes, both | hardware: decode 29.1 ms, capture to screen 41.5 ms; software: decode 12.2 ms, capture to screen 24.3 ms; both 60 fps with 0 errors; round trip 23.6 ms, bulk 472 Mbit/s |
| Firefox, the same Android phone | not tried | no | no WebCodecs on Android, so the page stops at the first step |
| Firefox 162, Linux, page on `web.tileception.space`, server on the same machine through its LAN address | no, rejected within milliseconds and without a prompt | yes | a Firefox bug, see FINDINGS.md; through the machine's global IPv6 address it connects (9 ms, 57.8 of 60 fps, 0 errors) |

On the phone, decoding takes 29 ms a frame, most of its 44 ms. It is not
the stream: OpenH264 already declares that it reorders nothing
(`max_num_reorder_frames` 0, `max_dec_frame_buffering` 1, checked with
`handoff-web-poc frames` and ffmpeg's `trace_headers`). Android 17 has the
low-latency decoder mode (`KEY_LOW_LATENCY`), but the phone's decoder may
not offer it, or Chromium may not ask for it; the "Video in software" test
compares, and settles it: in software the same phone decodes in 12 ms and
shows a frame 17 ms sooner, still at 60 fps. The delay is in the hardware
decoder path. A real client can try both and keep the quicker one, weighed
against battery use, which software decoding costs more of. (Chromium on
Android reports every device as "Android 10; K" in its user agent; the page
reads the real version through `navigator.userAgentData`.)

Found on the way: Chromium refuses a pinned certificate without extensions
(`CERTIFICATE_VERIFY_FAILED`), so the certificate carries a subjectAltName.

The second row is the first real check of the idea: a page from a public
HTTPS origin reached a private address with the derived certificate, and
WebCodecs decoded the stream. Browser and server were still the same
machine, so the network itself is not measured yet.

Safari is left out on purpose.
