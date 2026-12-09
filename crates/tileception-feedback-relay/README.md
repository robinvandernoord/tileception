# tileception-feedback-relay

A small service that files feedback from Tileception's "Send feedback"
dialog as a GitHub issue, for people without a GitHub account. It holds the
private key of a GitHub App and files each issue as that App's bot. The key
stays on the machine that runs the relay; Tileception itself only knows the
relay's address.

It is written in Rust because the repository has no other server-side
language, and it reuses crates the compositor already builds (`ureq`, `png`,
`ring`). Like `tileception-notify` it is an independent workspace: it is not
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
   client or everybody together sent too much (`429` with `Retry-After`);
2. checks the lengths of the title, text and details;
3. runs the spam check: enough letters, not too many links, none of the
   phrases in the blocklist file, and not the same text as in the last day;
4. decodes the screenshot and writes it again as a plain PNG, so that
   metadata is dropped and nothing but a picture is ever hosted, then stores
   it under a random 128-bit name;
5. files the issue with the configured labels. `@name` mentions are defused
   with an invisible space so that nobody can use the bot to notify people.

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
| 413    | `too_long`, `screenshot_too_large`, `too_large` | Over a cap                               |
| 415    | `unsupported`                            | Not `application/json`                          |
| 422    | `spam`, `invalid_screenshot`             | Refused by the spam check, or not a PNG picture |
| 429    | `rate_limited`, `busy`                   | This client's hour, or everybody's, is used up  |
| 502    | `github`                                 | GitHub did not take the issue; see the log      |
| 507    | `storage_full`                           | No room for more screenshots                    |

`GET /s/<name>.png` serves a stored screenshot and `GET /healthz` answers
`{"status":"ok"}`.

Issues are public as soon as they are filed, and so are their screenshots.
There is no moderation queue: close what is spam, and delete its screenshot
from the volume (the file is named in the issue's link). The relay keeps no
log of addresses; the rate limit's counters live in memory for an hour.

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
mkdir -p secrets
mv ~/Downloads/your-app.private-key.pem secrets/github-app.pem
chmod 644 secrets/github-app.pem  # the container's user must be able to read it
docker compose up -d --build
docker compose ps               # shows "healthy" after a few seconds
docker compose logs -f relay
```

The container runs as an unprivileged user with a read-only root file
system and no capabilities. Screenshots live in the `screenshots` volume.
`blocklist.txt` holds the phrases that mark spam; restart the relay after
changing it. Compose publishes the relay on `127.0.0.1:8080` only.

### Behind a reverse proxy

Put a reverse proxy with HTTPS in front, and tell the relay which header
holds the client's address, or every request counts against the proxy's
address and the rate limit is shared by everybody. With Caddy:

```
feedback.example.org {
	request_body {
		max_size 16MB
	}
	reverse_proxy 127.0.0.1:8080
}
```

and in `.env`:

```sh
RELAY_PUBLIC_URL=https://feedback.example.org
RELAY_TRUSTED_PROXY_HEADER=X-Forwarded-For
```

With nginx, use `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`
and `client_max_body_size 16m;`. The relay trusts only the last address in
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
