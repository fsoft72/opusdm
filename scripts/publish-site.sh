#!/bin/sh
# Copy the website (site/) into a checkout of the gh-pages branch, next to the
# apt repository. Usage: publish-site.sh <gh-pages-dir>
# The site owns index.html and assets/; dists/, pool/ and opusdm.gpg are not
# touched, so the apt repository URL keeps working.
set -eu
SITE=$(cd "$(dirname "$0")/.." && pwd)/site

[ $# -eq 1 ] || { sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
[ -d "$1" ] || { echo "publish-site: '$1' is not a directory" >&2; exit 1; }
[ -f "$SITE/index.html" ] || { echo "publish-site: $SITE/index.html is missing" >&2; exit 1; }

# Drop the old assets first, so renamed pictures do not pile up
rm -rf "$1/assets"
cp -R "$SITE/." "$1/"
touch "$1/.nojekyll"
echo "publish-site: $SITE copied to $1"
