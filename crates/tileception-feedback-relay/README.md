# tileception-feedback-relay

A small service that files feedback from Tileception's "Send feedback"
dialog as a GitHub issue, for people without a GitHub account. It holds the
private key of a GitHub App and files each issue as that App's bot. The key
stays on the machine that runs the relay; Tileception itself only knows the
relay's address.

It is written in Rust because the repository has no other server-side
language, and it reuses crates the compositor already builds (`ureq`, `png`,
`ring`). It serves HTTP with [hyper](https://hyper.rs/) 1.x on a small
`tokio` runtime, with only the features it needs: hyper is the maintained
HTTP/1.1 implementation under most Rust web servers, parses requests and
chunked bodies, and has a header read timeout. A framework such as axum would
add routing and middleware the three endpoints do not need. Like `tileception-notify` it is an independent workspace: it is not
part of the Tileception packages.

## What it does

`POST /v1/feedback` takes JSON:

```json
{
  "title": "Zoom is slow",
  "body": "It stutters when I zoom out.",
  "details": "OS: debian 13\n",
  "screenshot": "<a PNG picture in base64>",
  "website": ""
}
```

`details` and `screenshot` are optional. `website` is a trap: Tileception
leaves it empty, and a submission that fills it in is refused as spam. The
request must have `Content-Type: application/json`.

The relay then:

1. counts the attempt against the client's hour, and refuses it when that
   client or everybody together sent too much (`429` with `Retry-After`).
   This happens before the body is read, so a client that has used up its
   hour cannot make the relay wait for an upload;
2. checks the lengths of the title, text and details;
3. runs the spam check: enough letters, not too many links, none of the
   phrases in the blocklist file, and not the same text as in the last day;
4. checks the decoded screenshot against the size cap, to the byte, then
   decodes it and writes it again as a plain PNG, so that
   metadata is dropped and nothing but a picture is ever hosted, then stores
   it under a random 128-bit name;
5. files the issue with the configured labels. `@name` mentions are defused
   with an invisible space so that nobody can use the bot to notify people,
   and a code block the text leaves open is closed so that it cannot swallow
   the screenshot link. The issue ends with a hidden marker
   (`<!-- tileception-relay:... -->`).

If GitHub may have created the issue but its answer was lost (the connection
broke, timed out or GitHub failed with a 5xx), the relay answers `502`, keeps
the screenshot and remembers the submission as unconfirmed. When the same
text arrives again, the relay looks for the marker among the latest issues
with the relay's labels and answers with that issue instead of filing a
second one; only when there is none does it file the issue, linking the same
screenshot. A submission that GitHub certainly refused (a 4xx) leaves nothing
behind and can be sent again. An unconfirmed submission is remembered for a
day; its screenshot stays on the volume.

Each connection serves one request and has deadlines: the request line
and headers must arrive within `RELAY_HEAD_TIMEOUT_SECS` (10) and the whole
body within `RELAY_UPLOAD_TIMEOUT_SECS` (60), however slowly it trickles in,
or the client gets `408`. Slow uploads therefore cannot keep the health check
or other clients waiting. At most 256 connections are served at once; more
are closed unanswered. Networking runs on one async thread. Everything that
blocks (decoding and encoding pictures, calling GitHub, reading files) runs
on tokio's blocking threads, never on that one. A request hyper itself
refuses as malformed or too large (headers over 16 KiB) gets hyper's own
`400` or `431`, with no JSON body.

The answer to a filed issue is `201`:

```json
{ "url": "https://github.com/owner/name/issues/12", "number": 12, "screenshot": "https://feedback.example.org/s/<name>.png" }
```

Everything else is an error with a code and a sentence Tileception shows as
it is:

```json
{ "error": "rate_limited", "message": "You sent feedback several times just now. Try again in 42 minutes." }
```

| Status | `error`                                  | Meaning                                         |
| ------ | ---------------------------------------- | ----------------------------------------------- |
| 400    | `bad_request`, `missing_title`           | Not the JSON above, or no title                 |
| 409    | `duplicate`                              | The same text was filed in the last day         |
| 408    | `timeout`                                | The request did not arrive in time              |
| 411    | `bad_request`                            | A body without `Content-Length` or chunks       |
| 413    | `too_long`, `screenshot_too_large`, `too_large` | Over a cap                               |
| 415    | `unsupported`                            | Not `application/json`                          |
| 422    | `spam`, `invalid_screenshot`             | Refused by the spam check, or not a PNG picture |
| 429    | `rate_limited`, `busy`                   | This client's hour, or everybody's, is used up  |
| 502    | `github`                                 | GitHub did not take the issue, or did not confirm it; try again, see the log |
| 507    | `storage_full`                           | No room for more screenshots                    |

`GET /s/<name>.png` serves a stored screenshot (cached for an hour) and
`GET /healthz` answers `{"status":"ok"}`.

Issues are public as soon as they are filed, and so are their screenshots.
There is no moderation queue: close what is spam, and delete its screenshot
from the volume (the file is named in the issue's link). The relay keeps no
log of addresses; the rate limit's counters live in memory for an hour.

The relay adds up the size of the screenshots when it starts, again every
ten minutes, and again before it answers `507`, so room made by deleting
files by hand is found without a restart. A deleted screenshot stops being
served at once, but a copy someone has already fetched can stay in caches
for up to an hour, and GitHub's image proxy may keep what it fetched
longer: to take a picture down for good, edit or delete the issue too.

## Create the GitHub App

1. Open **Settings → Developer settings → GitHub Apps → New GitHub App** (for
   an organisation: its settings, then **Developer settings**).
2. Give it a name, which becomes the bot's name on the issues (for example
   "Tileception feedback"), and any homepage URL.
3. Switch **Webhook → Active** off. The relay receives nothing from GitHub.
4. Under **Repository permissions** set **Issues** to **Read and write**.
   Leave everything else at **No access** (GitHub adds read access to
   metadata by itself). The App needs no account permissions and no events.
5. Choose **Only on this account** and create the App.
6. Note the **App ID** on the App's page. Under **Private keys** choose
   **Generate a private key**; the browser downloads a `.pem` file. This is
   the only secret. Keep it out of Git and off any machine but the relay's.
7. Choose **Install App**, pick the account, then **Only select
   repositories** and the one repository issues go to.
8. In that repository, create the labels the relay sets (by default
   `feedback` and `via-relay`), so issues sent through the relay can be
   told apart and filtered.

With the key, anyone can file and edit issues in that one repository and
nothing else. If it leaks, delete it on the App's page and generate another.

## Run it

Docker with the Compose plugin is all the host needs.

```sh
cd crates/tileception-feedback-relay
cp .env.example .env            # then fill in the App ID, repository and public URL
mkdir -m 700 secrets
mv ~/Downloads/your-app.private-key.pem secrets/github-app.pem
# Only the relay's user (uid 10001 in the container) may read the key:
sudo chown 10001:10001 secrets/github-app.pem
sudo chmod 600 secrets/github-app.pem
docker compose up -d --build
docker compose ps               # shows "healthy" after a few seconds
docker compose logs -f relay
```

Never make the key readable by everybody (`chmod 644`): on a shared host
every other user could then act as the App. Compose bind-mounts the file as
it is on the host, so the file's owner and mode are what the container sees;
the relay logs a warning at start when the key can be read by others. With
rootless Docker or user namespaces, `chown` the file to the host user that
uid 10001 is mapped to instead. A Docker secret
works too, as long as only the relay's user can read it.

The container runs as an unprivileged user with a read-only root file
system and no capabilities. Screenshots live in the `screenshots` volume.
`blocklist.txt` holds the phrases that mark spam; restart the relay after
changing it. Compose publishes the relay on `127.0.0.1:8080` only.

### Behind a reverse proxy

Put a reverse proxy with HTTPS in front, and tell the relay which header
holds the client's address, or every request counts against the proxy's
address and the rate limit is shared by everybody. With Caddy:

```
{
	servers {
		timeouts {
			read_header 10s
			read_body 60s
		}
	}
}

feedback.example.org {
	request_body {
		max_size 16MB
	}
	reverse_proxy 127.0.0.1:8080
}
```

The `timeouts` in Caddy's global options are the upload time limits: without
them a client may send its body as slowly as it likes. The relay has
deadlines of its own (above), but let the proxy cut slow uploads off first.

and in `.env`:

```sh
RELAY_PUBLIC_URL=https://feedback.example.org
RELAY_TRUSTED_PROXY_HEADER=X-Forwarded-For
```

With nginx, use `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`
`client_max_body_size 16m;`, `client_header_timeout 10s;` and
`client_body_timeout 60s;` (nginx buffers the upload before it passes it on, so
a slow client never reaches the relay). The relay trusts only the last address in
the header, which is the one your proxy adds; what a client writes in front
of it is ignored. Set the header name only when the relay cannot be reached
around the proxy.

Then point Tileception at it, in `config.toml`:

```toml
[feedback]
relay = "https://feedback.example.org"
```

## Settings

All settings are environment variables; `.env.example` lists them with their
defaults. The ones without a default:

| Variable                      | Meaning                                                       |
| ----------------------------- | ------------------------------------------------------------- |
| `GITHUB_APP_ID`               | The App's ID                                                  |
| `GITHUB_APP_PRIVATE_KEY_FILE` | Path of the App's `.pem` key (Compose sets it to the secret)  |
| `GITHUB_REPOSITORY`           | `owner/name` of the repository issues are filed in            |
| `RELAY_PUBLIC_URL`            | The relay's address from outside, for screenshot links        |

`RELAY_HEAD_TIMEOUT_SECS` (default 10) and `RELAY_UPLOAD_TIMEOUT_SECS`
(default 60) are the deadlines for the headers and for the whole body.

`GITHUB_APP_PRIVATE_KEY` may hold the key itself instead of a path, with
`\n` for line breaks. `GITHUB_API_URL` points the relay at another GitHub
API, such as a GitHub Enterprise Server or the stand-in used in tests.

## Development

```sh
cargo plane exec cargo test
cargo plane fmt --check && cargo plane clippy --all-targets -- -D warnings
```

The tests start the relay and a stand-in GitHub on localhost and make their
own throwaway key with `openssl`; they never contact GitHub. To try the
relay by hand, run the stand-in and the relay side by side:

```sh
openssl genrsa -traditional -out /tmp/relay-test-key.pem 2048
cargo plane exec cargo run --example fake_github -- 127.0.0.1:8081 owner/name &
GITHUB_API_URL=http://127.0.0.1:8081 GITHUB_APP_ID=1 GITHUB_REPOSITORY=owner/name \
  GITHUB_APP_PRIVATE_KEY_FILE=/tmp/relay-test-key.pem RELAY_PUBLIC_URL=http://127.0.0.1:8080 \
  RELAY_LISTEN=127.0.0.1:8080 RELAY_DATA_DIR=/tmp/relay-data \
  cargo plane exec cargo run
curl -H 'Content-Type: application/json' \
  -d '{"title":"Zoom is slow","body":"It stutters when I zoom out."}' http://127.0.0.1:8080/v1/feedback
```

The stand-in prints each issue it receives as a line of JSON.
