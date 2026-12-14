#!/usr/bin/env bash
# Publishes a release with the installer attached on GitHub, through GitHub's API with the
# sign-in saved in Git Credential Manager (the one `git push` uses). The token is never
# printed or put on a command line.
#
#   bash installer/publish-github.sh --check                         # check the sign-in
#   bash installer/publish-github.sh v0.1.0 dist/SWftp-0.1.0-setup.exe notes.md "SWftp 0.1.0"
#
# The tag must already be pushed to GitHub.
set -euo pipefail

OWNER="swtechsolutions"; REPO="SWftp"
API="https://api.github.com/repos/$OWNER/$REPO"

WORK="$(mktemp -d)"
command -v cygpath >/dev/null && WORK="$(cygpath -m "$WORK")"
trap 'rm -rf "$WORK"' EXIT
printf 'protocol=https\nhost=github.com\nusername=%s\n\n' "$OWNER" \
  | GIT_TERMINAL_PROMPT=0 GCM_INTERACTIVE=never git credential fill \
  | sed -n 's/^password=/header = "Authorization: Bearer /p' | sed 's/$/"/' > "$WORK/auth.cfg"
[ -s "$WORK/auth.cfg" ] || { echo "No GitHub sign-in saved: push to GitHub once first"; exit 1; }
api() { curl -s -K "$WORK/auth.cfg" -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28" "$@"; }
field() { python -c "import sys,json; d=json.load(sys.stdin); print(d.get('$1') if isinstance(d,dict) else '')"; }

if [ "${1:-}" = "--check" ]; then
  echo "Signed in as $(api https://api.github.com/user | field login)"
  exit 0
fi

TAG="$1"; ASSET="$2"; NOTES="$3"; TITLE="$4"
[ -f "$ASSET" ] && [ -f "$NOTES" ] || { echo "Missing installer or notes file"; exit 1; }
git ls-remote --exit-code --tags origin "refs/tags/$TAG" >/dev/null || { echo "Tag $TAG is not on GitHub yet"; exit 1; }

python -c "import sys,json; json.dump({'tag_name':sys.argv[1],'name':sys.argv[2],'body':open(sys.argv[3],encoding='utf-8').read(),'draft':True,'prerelease':False}, open(sys.argv[4],'w',encoding='utf-8'))" \
  "$TAG" "$TITLE" "$NOTES" "$WORK/release.json"
# Created as a draft, so the update check doesn't see it before the installer is attached.
api -X POST --data-binary "@$WORK/release.json" "$API/releases" > "$WORK/created.json"
ID="$(field id < "$WORK/created.json")"
[ -n "$ID" ] && [ "$ID" != "None" ] || { echo "Creating the release failed: $(field message < "$WORK/created.json")"; exit 1; }
NAME="$(basename "$ASSET")"
echo "Uploading $NAME ($(wc -c < "$ASSET") bytes)..."
api -X POST -H "Content-Type: application/octet-stream" --data-binary "@$ASSET" \
  "https://uploads.github.com/repos/$OWNER/$REPO/releases/$ID/assets?name=$NAME" > "$WORK/asset.json"
[ "$(field state < "$WORK/asset.json")" = "uploaded" ] || { echo "Upload failed: $(field message < "$WORK/asset.json") (the draft is left on GitHub)"; exit 1; }
api -X PATCH --data '{"draft":false}' "$API/releases/$ID" > "$WORK/published.json"
echo "Release $TAG published: $(field html_url < "$WORK/published.json")"
