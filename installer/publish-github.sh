#!/usr/bin/env bash
# Publishes the draft release that the "Build packages" workflow made for a tag, adding the
# title and release notes. Pushing the tag starts that workflow; it builds the Windows
# installer, the .deb, the .rpm, the Arch package and the macOS .dmg and puts them on the
# draft with their checksums (SHA256SUMS). This script refuses to publish until all six are
# there.
#
# Uses GitHub's API with the sign-in saved in Git Credential Manager (the one `git push` uses).
# The token is never printed or put on a command line.
#
#   bash installer/publish-github.sh --check                         # check the sign-in
#   bash installer/publish-github.sh v0.1.0 notes.md "SWftp 0.1.0"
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

TAG="$1"; NOTES="$2"; TITLE="$3"
[ -f "$NOTES" ] || { echo "Missing notes file"; exit 1; }

# The draft for this tag. Drafts aren't returned by /releases/tags/, so look through the list.
api "$API/releases?per_page=50" > "$WORK/list.json"
ID="$(python -c "import sys,json; print(next((str(r['id']) for r in json.load(open(sys.argv[1])) if r['tag_name']==sys.argv[2]), ''))" "$WORK/list.json" "$TAG")"
[ -n "$ID" ] || { echo "No release for $TAG yet: the Build packages workflow makes it (check its run under Actions)"; exit 1; }
python - "$WORK/list.json" "$ID" <<'PY' || exit 1
import sys, json
r = next(r for r in json.load(open(sys.argv[1])) if str(r['id']) == sys.argv[2])
names = [a['name'] for a in r['assets']]
for n in names:
    print("  " + n)
wanted = (
    ("Windows installer", lambda n: n.endswith(".exe")),
    (".deb", lambda n: n.endswith(".deb")),
    (".rpm", lambda n: n.endswith(".rpm")),
    ("Arch package", lambda n: n.endswith(".pkg.tar.zst")),
    ("macOS .dmg", lambda n: n.endswith("-mac.dmg")),
    ("SHA256SUMS", lambda n: n == "SHA256SUMS"),
)
missing = [k for k, ok in wanted if not any(ok(n) for n in names)]
if missing:
    print("Not published: missing " + ", ".join(missing) + " (the Build packages workflow may still be running)")
    sys.exit(1)
if not r['draft']:
    print("Already published; updating the title and notes")
PY

python -c "import sys,json; json.dump({'name':sys.argv[1],'body':open(sys.argv[2],encoding='utf-8').read(),'draft':False,'prerelease':False}, open(sys.argv[3],'w',encoding='utf-8'))" \
  "$TITLE" "$NOTES" "$WORK/release.json"
api -X PATCH --data-binary "@$WORK/release.json" "$API/releases/$ID" > "$WORK/published.json"
[ "$(field draft < "$WORK/published.json")" = "False" ] || { echo "Publishing failed: $(field message < "$WORK/published.json")"; exit 1; }
echo "Release $TAG published: $(field html_url < "$WORK/published.json")"
