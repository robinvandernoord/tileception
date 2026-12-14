# Firefox test

Why Firefox desktop could not connect from `web.tileception.space`, and the
tools that showed it. The findings are in [FINDINGS.md](../FINDINGS.md)
under "Firefox"; this folder lets you repeat them.

Start the server first (`./target/release/handoff-web-poc serve` from the
folder above). Everything here uses throwaway Firefox profiles and never
touches your own.

- `index.html` tries WebTransport with the derived certificate to the
  addresses in its `#hosts=` fragment (comma separated) and reports each
  outcome to the server that served it. With `&fetch=1` it first fetches
  from a web server on port 8767 of each address (start one with
  `python3 -m http.server 8767 --bind 0.0.0.0`), to see whether a local
  network grant for fetch carries over to WebTransport.
- `run.sh` serves the page on `127.0.0.1:8766`, runs headless Firefox once
  with extra preferences or permission rows, and prints the reports. A page
  on `127.0.0.1` counts as local; to make it count as a public site (as
  `web.tileception.space` is), pass
  `user_pref("network.lna.address_space.public.override", "127.0.0.1:8766");`.
- `marionette.py` drives the real `web.tileception.space` page instead, so no
  override is involved.

The tests that settled it, with the page counted as public:

```sh
# Rejected at once: Local Network Access denies the private address.
./run.sh 127.0.0.1,192.168.1.20 'user_pref("network.lna.address_space.public.override", "127.0.0.1:8766");'

# Still rejected with the permissions granted (loopback then works).
./run.sh 127.0.0.1,192.168.1.20 'user_pref("network.lna.address_space.public.override", "127.0.0.1:8766");' \
  "INSERT INTO moz_perms (origin,type,permission,expireType,expireTime,modificationTime) VALUES ('http://127.0.0.1:8766','local-network',1,0,0,0),('http://127.0.0.1:8766','loopback-network',1,0,0,0);"

# Connects: the deferred check no longer closes the session first.
./run.sh 192.168.1.20 'user_pref("network.lna.address_space.public.override", "127.0.0.1:8766"); user_pref("network.lna.defer_https_check", false);' \
  "INSERT INTO moz_perms (origin,type,permission,expireType,expireTime,modificationTime) VALUES ('http://127.0.0.1:8766','local-network',1,0,0,0);"
```

Results on Firefox 162, Linux, 2026-12-14, with the page counted as public
(`192.168.178.69` is the machine's LAN address):

| Test | 127.0.0.1 | LAN address |
| --- | --- | --- |
| defaults | waits for a prompt | rejected after 29 ms |
| permissions granted | connects | rejected after 14 ms |
| permissions granted, `defer_https_check` false | | connects after 63 ms |
| permissions granted, fetch first | | fetch answered, WebTransport rejected after 11 ms |
| no permissions, fetch first | | the fetch waits for a prompt |
| global IPv6, stable and temporary address | | both connect (17 and 9 ms) |

With the page local (no override) both addresses connect.

For Firefox's own HTTP log, prefix the Firefox call in `run.sh` with
`MOZ_LOG="nsHttp:5,timestamp" MOZ_LOG_FILE=<file>`: it shows the handshake
completing (`servCertHashesSucceeded=1`) before
`HttpConnectionUDP::OnConnected` denies the connection.
