#!/usr/bin/env bash
# One-off: replace the notes of the existing ipa-* and desktop-* releases on GitHub with the patch
# notes tools/release-notes.sh generates for them (the same notes CI now publishes).
#
#   tools/backfill-notes.sh [--dry-run]
#
# --dry-run prints each release's notes instead of editing it. Running it again is harmless: every
# release gets the same notes again. For one release by hand:
#
#   tools/release-notes.sh desktop <sha> | gh release edit desktop-<sha> --notes-file -
#
# Needs git, gh (logged in, with write access) and a checkout of the repository.
set -euo pipefail

dry_run=false
case "${1:-}" in
  "") ;;
  --dry-run) dry_run=true ;;
  *) echo "usage: $0 [--dry-run]" >&2; exit 2 ;;
esac

cd "$(git rev-parse --show-toplevel)"
notes=tools/release-notes.sh
repo=${GH_REPO:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}
export GH_REPO=$repo

# Releases can be newer than this checkout, and the notes need their tags and commits.
git fetch --quiet --tags origin

gh release list --repo "$repo" --limit 200 --json tagName --jq '.[].tagName' |
  { grep -E '^(ipa|desktop)-[0-9a-f]+$' || true; } |
  while read -r tag; do
    kind=${tag%%-*}
    sha=$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}") || {
      echo "$tag: tag not found locally, skipped" >&2
      continue
    }
    if $dry_run; then
      echo "===== $tag"
      "$notes" "$kind" "$sha"
    else
      "$notes" "$kind" "$sha" | gh release edit "$tag" --repo "$repo" --notes-file - >/dev/null
      echo "$tag: notes updated"
    fi
  done
