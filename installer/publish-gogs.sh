#!/usr/bin/env bash
# Publishes a release with the installer attached on the Gogs server. Gogs has no API for
# creating releases, so this signs in to the web UI with the login saved in Git Credential
# Manager (the one `git push` uses). The password is never printed or put on a command line.
#
#   bash installer/publish-gogs.sh --check                         # sign in, inspect the form
#   bash installer/publish-gogs.sh v0.1.0 dist/SWftp-0.1.0-setup.exe notes.md "SWftp 0.1.0"
#
# The tag must already be pushed.
set -euo pipefail

BASE="https://git.swtechsolutions.xyz"
REPO="swtech/SWftp"
WORK="$(mktemp -d)"
JAR="$WORK/cookies.txt"
PWF="$WORK/pw"
trap 'rm -rf "$WORK"' EXIT

# Git Bash on Windows may run Windows' own curl.exe, which can't read /c/... style paths.
winpath() { if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else printf '%s' "$1"; fi; }

CHECK=0
if [ "${1:-}" = "--check" ]; then
  CHECK=1
else
  TAG="${1:?tag}"; FILE="${2:?installer file}"; NOTES="${3:?notes file}"; TITLE="${4:-$TAG}"
  [ -f "$FILE" ] || { echo "No such file: $FILE"; exit 1; }
  [ -f "$NOTES" ] || { echo "No such file: $NOTES"; exit 1; }
fi

# --- sign in -----------------------------------------------------------------------------
CRED="$(printf 'protocol=https\nhost=%s\n\n' "${BASE#https://}" | GIT_TERMINAL_PROMPT=0 GCM_INTERACTIVE=never git credential fill)"
USER_NAME="$(printf '%s\n' "$CRED" | sed -n 's/^username=//p')"
printf '%s' "$(printf '%s\n' "$CRED" | sed -n 's/^password=//p')" > "$PWF"
unset CRED
[ -n "$USER_NAME" ] && [ -s "$PWF" ] || { echo "No saved login for $BASE in Git Credential Manager"; exit 1; }

csrf() { grep -o 'name="_csrf" *value="[^"]*"\|content="[^"]*" *name="_csrf"' | head -1 | sed 's/.*value="\([^"]*\)".*/\1/; s/^content="\([^"]*\)".*/\1/'; }

TOKEN="$(curl -s -c "$JAR" -b "$JAR" "$BASE/user/login" | csrf)"
[ -n "$TOKEN" ] || { echo "Could not read the login form"; exit 1; }
RESULT="$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' -c "$JAR" -b "$JAR" \
  --data-urlencode "_csrf=$TOKEN" --data-urlencode "user_name=$USER_NAME" --data-urlencode "password@-" \
  "$BASE/user/login" < "$PWF")"
rm -f "$PWF"
case "$RESULT" in
  302*/user/login*|200*) echo "Sign-in failed (wrong saved password or two-factor authentication?)"; exit 1 ;;
  302*) echo "Signed in as $USER_NAME" ;;
  *) echo "Sign-in failed: HTTP $RESULT"; exit 1 ;;
esac

# --- release form ------------------------------------------------------------------------
FORM="$WORK/new.html"
curl -s -c "$JAR" -b "$JAR" "$BASE/$REPO/releases/new" > "$FORM"
TOKEN="$(csrf < "$FORM")"
UPLOAD="$(grep -o 'data-upload-url="[^"]*"' "$FORM" | head -1 | sed 's/data-upload-url="\([^"]*\)"/\1/')"
FIELDS="$(grep -oE '<(input|textarea|select)[^>]*name="[^"]*"' "$FORM" | sed -E 's/.*name="([^"]*)".*/\1/' | sort -u | tr '\n' ' ')"
echo "Release form fields: $FIELDS"
echo "Attachment upload URL: ${UPLOAD:-<none: attachments disabled on the server?>}"
[ "$CHECK" = 1 ] && exit 0
[ -n "$TOKEN" ] || { echo "Could not read the release form"; exit 1; }
[ -n "$UPLOAD" ] || { echo "The server does not accept release attachments"; exit 1; }
case "$UPLOAD" in http*) ;; *) UPLOAD="$BASE$UPLOAD" ;; esac

# --- upload the installer ----------------------------------------------------------------
echo "Uploading $(basename "$FILE") ($(wc -c < "$FILE") bytes)..."
RESP="$(curl -s -c "$JAR" -b "$JAR" -H "X-Csrf-Token: $TOKEN" -F "_csrf=$TOKEN" -F "file=@$(winpath "$FILE")" "$UPLOAD")"
UUID="$(printf '%s' "$RESP" | grep -o '"uuid":"[^"]*"' | sed 's/"uuid":"\([^"]*\)"/\1/')"
[ -n "$UUID" ] || { echo "Upload failed: $RESP"; exit 1; }
echo "Uploaded (attachment $UUID)"

# --- create the release ------------------------------------------------------------------
RESULT="$(curl -s -o "$WORK/out.html" -w '%{http_code} %{redirect_url}' -c "$JAR" -b "$JAR" \
  --data-urlencode "_csrf=$TOKEN" --data-urlencode "tag_name=$TAG" --data-urlencode "tag_target=main" \
  --data-urlencode "title=$TITLE" --data-urlencode "content@$(winpath "$NOTES")" --data-urlencode "files=$UUID" \
  "$BASE/$REPO/releases/new")"
case "$RESULT" in
  302*) echo "Release $TAG published: $BASE/$REPO/releases" ;;
  *) echo "Creating the release failed: HTTP $RESULT"; grep -o 'class="ui negative message"[^<]*<[^>]*>[^<]*' "$WORK/out.html" | head -3; exit 1 ;;
esac
