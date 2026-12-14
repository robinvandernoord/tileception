# tileception.space: public/ served by Caddy, as the root docker-compose.yml
# builds it from the checkout. The context is website/; /setup comes from
# the `resources` context, because public/setup is a link out of website/.
#
# The download page lists the premade ISOs from their manifest, as the OVH
# deploy did. Docker fetches the manifest on every build and redoes the page
# only when it changed, so an `up` after the ISO workflow publishes shows
# the new ISOs.

FROM python:3.15-alpine AS downloads
WORKDIR /website
COPY tools/downloads.py tools/download.html tools/
COPY public public
ADD https://iso.su6.nl/manifest.json /manifest.json
RUN python3 tools/downloads.py --manifest /manifest.json

FROM caddy:2-alpine
COPY Caddyfile /etc/caddy/Caddyfile
COPY public /srv
COPY --from=resources tileception-setup /srv/setup
COPY --from=downloads /website/public/download/index.html /srv/download/index.html
