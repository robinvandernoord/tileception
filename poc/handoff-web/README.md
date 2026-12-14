# Handoff in a browser: research

What was learned before the browser client was built, kept while the work
goes on. The client itself is `crates/tileception-handoff-web` (see its
README); the machine's side is in `crates/tileception-handoff` (`bridge.rs`,
`cert.rs`, `web.rs`). The plan and decisions are in [PLAN.md](PLAN.md), the
research and test findings in [FINDINGS.md](FINDINGS.md), and the design
mockups in [design/](design/README.md).

The proof of concept checked whether a browser client for handoff can work
under these conditions:

- the page is static files on a public HTTPS origin (`web.tileception.space`),
  so it is a secure context and WebCodecs is available;
- the browser connects straight to the Tileception machine on the LAN, with
  no relay or tunnel;
- the user installs nothing, changes no DNS, router or certificate settings,
  and scans no QR code.

It had a small server of its own that sent H.264 of a synthetic moving
picture from Tileception's encoder over WebTransport, with the derived
certificate, and a page that decoded it with `VideoDecoder` and measured
round trips and throughput. Both were removed once the real client existed;
they are in the git history under `poc/handoff-web/` (`src/`, `public/`),
together with the Firefox test tools (`firefox-test/`).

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
