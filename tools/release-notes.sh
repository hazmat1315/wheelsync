#!/usr/bin/env bash
# Print the patch notes (Markdown) for a Wheelsync prerelease.
#
#   tools/release-notes.sh <ipa|desktop> [<commit>]       (commit defaults to HEAD)
#
# "## Changes" lists the commit subjects since the previous tag of the same kind (ipa-* or
# desktop-*) that is an ancestor of <commit>. Only commits that touch that kind's app are listed
# (ipad/ for ipa, desktop/ for desktop, plus the kind's release workflow). Subjects are cleaned up:
# "[skip ci]" and "Session X: " / "Bug session X: " prefixes are removed, CI:/Tests: commits are left out, duplicates are
# dropped, and the list stops at 10 with "+N more". A fixed footer follows: install links, signing
# notes and the automated pre-release line.
#
# Needs bash, git and the tags (CI checks out with fetch-depth: 0; locally run `git fetch --tags`).
# The repository for links comes from $GH_REPO, else `gh repo view`, else the origin URL.
set -euo pipefail

usage() { echo "usage: $0 <ipa|desktop> [<commit>]" >&2; exit 2; }
[ $# -ge 1 ] && [ $# -le 2 ] || usage
kind=$1
rev=${2:-HEAD}
max=10

case "$kind" in
  ipa) paths=(ipad .github/workflows/ipa-release.yml); app="iPad app" ;;
  desktop) paths=(desktop .github/workflows/desktop-release.yml); app="desktop app" ;;
  *) usage ;;
esac

cd "$(git rev-parse --show-toplevel)"  # the paths above are relative to the top
sha=$(git rev-parse --verify --quiet "$rev^{commit}") || { echo "unknown commit: $rev" >&2; exit 1; }

repo=${GH_REPO:-}
if [ -z "$repo" ] && command -v gh >/dev/null 2>&1; then
  repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner 2>/dev/null || true)
fi
if [ -z "$repo" ]; then
  repo=$(git remote get-url origin 2>/dev/null | sed -E 's#^.*github\.com[:/]##; s#\.git$##' || true)
fi
[ -n "$repo" ] || repo=hazmat1315/wheelsync
url="https://github.com/$repo"

# The previous release of this kind: the nearest tag below this commit (so the commit's own tag,
# if it already exists, is skipped).
prev=""
if git rev-parse --verify --quiet "$sha^" >/dev/null; then
  prev=$(git describe --tags --abbrev=0 --match "$kind-*" "$sha^" 2>/dev/null || true)
fi
range=$sha
[ -z "$prev" ] || range="$prev..$sha"

# Plain strings rather than arrays: macOS ships bash 3.2 (no mapfile, set -u trips on empty arrays).
subjects=$(
  git log --no-merges --format=%s "$range" -- "${paths[@]}" |
    sed -E 's/[[:space:]]*\[skip ci\]//g; s/^([A-Za-z]+ )?[Ss]ession [A-Z0-9]+: *//; s/[[:space:]]+$//' |
    { grep -Ev '^(CI|Tests?):|^$' || true; } |
    awk '/^[a-z][^A-Z]/ { $0 = toupper(substr($0, 1, 1)) substr($0, 2) } !seen[$0]++'
)
count=0
[ -z "$subjects" ] || count=$(printf '%s\n' "$subjects" | wc -l | tr -d ' ')

echo "## Changes"
echo
if [ -n "$prev" ]; then
  echo "Since [$prev]($url/compare/$prev...${sha:0:7}):"
else
  echo "First $app release. Highlights so far:"
fi
echo
if [ "$count" -eq 0 ]; then
  echo "- No changes to the $app in this build. It was rebuilt because other parts of the project changed."
else
  printf '%s\n' "$subjects" | awk -v max="$max" 'NR <= max { print "- " $0 }'
  if [ "$count" -gt "$max" ]; then
    echo "- +$((count - max)) more ([full history]($url/commits/${sha:0:7}))"
  fi
fi
echo
echo "## Install"
echo
if [ "$kind" = ipa ]; then
  echo "Download the \`.ipa\` below and sideload it onto your iPad. The IPA is ad-hoc signed only, so your sideloading tool re-signs it with your Apple ID. See the [iPad app README]($url/blob/main/ipad/README.md)."
else
  echo "Download the file for your computer from **Assets** below: \`Wheelsync-macos.zip\` (Mac with Apple silicon), \`Wheelsync-windows.zip\` (Windows 10/11, 64-bit) or \`Wheelsync-linux.tar.gz\` (Linux, x86_64). Step-by-step instructions: [Install]($url#install)."
  echo
  echo "**macOS:** the app is ad-hoc signed, not signed or notarized with an Apple developer certificate, so macOS blocks it the first time. Allow it once in **System Settings → Privacy & Security → Open Anyway** (macOS 15+) or with right-click → **Open** (macOS 14 and older). See [macOS]($url#macos)."
fi
echo
echo "---"
echo "_This is an automated pre-release build of commit [\`${sha:0:7}\`]($url/commit/$sha)._"
