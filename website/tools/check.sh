#!/bin/sh
# Sanity checks for the static site. Run from the repository root: website/tools/check.sh
set -eu
cd "$(dirname "$0")/../public"
fail() { echo "check: $*" >&2; exit 1; }

for f in index.html 404.html install setup robots.txt sitemap.xml site.webmanifest \
         favicon.svg favicon.ico apple-touch-icon.png icon-192.png icon-512.png og.png \
         assets/site.css assets/zoom.js assets/changelog.css assets/changelog.js \
         assets/download.css changelog/index.html download/index.html; do
  [ -s "$f" ] || fail "missing $f"
done

# Every local asset the pages reference must exist.
for page in index.html 404.html; do
  grep -o '\(href\|src\)="/[^"]*"' "$page" | sed 's/.*="\/\([^"#?]*\).*/\1/' | while read -r ref; do
    [ -z "$ref" ] || [ -e "$ref" ] || fail "$page references missing /$ref"
  done
done
grep -o 'url("[^"]*")' assets/site.css | sed 's/url("\(.*\)")/\1/' | while read -r ref; do
  [ -e "assets/$ref" ] || fail "site.css references missing $ref"
done

# Metadata that link previews and search engines read.
for tag in 'rel="canonical"' 'name="description"' 'property="og:title"' 'property="og:image"' \
           'name="twitter:card"' 'application/ld+json'; do
  grep -q "$tag" index.html || fail "index.html lacks $tag"
done
[ "$(grep -c '<h1' index.html)" = 1 ] || fail "index.html needs exactly one h1"

python3 - <<'PY'
import json, re, sys, xml.dom.minidom
html = open('index.html', encoding='utf-8').read()
for block in re.findall(r'<script type="application/ld\+json">(.*?)</script>', html, re.S):
    json.loads(block)
# The changelog page uses relative paths; each must exist.
import os
changelog = open('changelog/index.html', encoding='utf-8').read()
for ref in re.findall(r'(?:href|src|poster)="([^"#?]+)"', changelog):
    if re.match(r'[a-z]+:', ref):
        continue
    if not os.path.exists(os.path.normpath(os.path.join('changelog', ref))):
        sys.exit(f'check: changelog/index.html references missing {ref}')
# Its link preview picture is one of the site's own files.
for image in re.findall(r'property="og:image" content="https://tileception.space/([^"]+)"', changelog):
    if not os.path.exists(image):
        sys.exit(f'check: changelog/index.html previews missing {image}')
# External links open in a new tab.
for page in ('index.html', '404.html', 'changelog/index.html', 'download/index.html'):
    for tag in re.findall(r'<a\b[^>]*>', open(page, encoding='utf-8').read()):
        if re.search(r'\bhref="https?://', tag) and not (
                'target="_blank"' in tag and 'rel="noopener"' in tag):
            sys.exit(f'check: external link in {page} needs target="_blank" rel="noopener": {" ".join(tag.split())}')
json.load(open('site.webmanifest'))
xml.dom.minidom.parse('sitemap.xml')
PY

sh -n install
# The installer fetches setup from the site; it must be the script the packages
# ship, so it is a link to it (the Dockerfile copies the file it points to).
[ "$(readlink setup)" = ../../resources/tileception-setup ] \
  || fail "setup must be a symlink to ../../resources/tileception-setup"
sh -n setup
uv run ../tools/changelog.py --check
# The download page is made from the ISOs' manifest when the image is built;
# it must render.
sample=$(mktemp)
python3 ../tools/downloads.py --manifest ../tools/downloads-sample.json --out "$sample" >/dev/null
grep -q 'tileception-ubuntu-26.04.1-amd64.iso' "$sample" || fail "the download page lists no ISO from the sample"
rm -f "$sample"
LC_ALL=C grep -n '[^ -~]' ../tools/download.html && fail "tools/download.html has characters outside plain ASCII"
if command -v node >/dev/null 2>&1; then
  node --check assets/zoom.js
  node --check assets/changelog.js
fi
echo "check: ok"
