# Update check: design

Status: approved (2026-12-09). Fourth of five planned features (exclusions ✓ → folder sync ✓ → checksum verification (skipped for now) → update check → command line).

## Intent

SWftp should tell its user when a newer version has been released on the Gogs releases page, and take them to that page in one click. Installing stays a manual step: the user downloads and runs the installer, which already upgrades a running copy.

## Goals

- Notice a newer release without the user having to look.
- One click opens the releases page in the browser.
- Never get in the way: a failed check is silent, and the notice is easy to dismiss or silence for one version.

## Non-goals

- Downloading or installing the update. The installer's download link isn't in the API and would have to be read from the web page's HTML.
- Showing release notes inside SWftp. The releases page shows them.
- Pre-releases or drafts.

## Approaches

1. **Public releases API plus opening the releases page (chosen).** `GET https://git.swtechsolutions.xyz/api/v1/repos/swtech/SWftp/releases` needs no sign-in. It returns every release with `tag_name`, `draft` and `prerelease`. The button opens `https://git.swtechsolutions.xyz/swtech/SWftp/releases`, where the newest release is at the top. Gogs has no page for a single release (`/releases/tag/vX` returns 404).
2. **Reading the releases web page's HTML.** This is fragile (it depends on the page layout) and gains nothing while SWftp only links to the page. Rejected.

## Behaviour

- **When it checks:**
  - in the background, a few seconds after startup
  - only when "Check for updates at startup" is on (Settings, on by default)
  - only when the last automatic check was more than 24 hours ago

  The time of the last successful check is saved with the settings; a failed one is retried at the next start. A newer version found is remembered too, so the bar shows again at each start until that version is installed or skipped.
- **What counts as newer:**
  - Take the release with the highest version among those that are neither `draft` nor `prerelease`.
  - Read the version from `tag_name` with a leading `v` removed, and compare it numerically, part by part (`0.10.0` > `0.9.2`).
  - Ignore tags that don't parse.
  - Newer means higher than the running version (`CARGO_PKG_VERSION`).
- **The network:** the request uses the generic proxy from Settings when one is set, as other outgoing connections do. It has a short timeout of about 10 s.
- **A failed automatic check** (offline, server error, bad JSON) is silent. It's only written to the log.
- **The notice:** a thin bar under the toolbar:

  `⬆  SWftp X is available (you have Y).   [Download page]   [Skip this version]   ✕`

  - **Download page** opens the releases page in the default browser.
  - **✕** hides the bar until the next start.
  - **Skip this version** saves X as skipped. Automatic checks don't show the bar for X again; a later version shows it.
- **Help → Check for updates** checks right away, ignoring the 24-hour limit and the skipped version. It always answers:
  - "You're up to date (Y)" as a status notice,
  - the update bar, or
  - "Couldn't check for updates: <reason>" as an error notice.

## Left to the builder

- The exact settings field names, the bar's styling (following the existing theme), and the icon.
- How the background request runs (the app's existing async runtime or a thread), as long as the UI never blocks.
- Unit tests for picking the newest release and for comparing versions, without network access.
