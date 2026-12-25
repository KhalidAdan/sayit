#!/usr/bin/env bash
# Write the updater manifest for the release files in this directory. Every
# installed sayit reads it (src/update.rs), so its shape can't change.
#
# Usage: latest-json.sh <owner/repo> <tag> <notes> > latest.json
set -euo pipefail

repo=$1 tag=$2 notes=$3

# One platform's entry, from the one file that matches a pattern.
entry() {
  local files=($1)
  [[ ${#files[@]} == 1 && -f ${files[0]} ]] || {
    printf 'latest-json: expected one file matching %s\n' "$1" >&2
    return 1
  }
  jq -n --rawfile signature "${files[0]}.sig" \
    --arg url "https://github.com/$repo/releases/download/$tag/${files[0]}" \
    '{signature: ($signature | rtrimstr("\n")), url: $url}'
}

msi=$(entry '*.msi')
nsis=$(entry '*-setup.exe')
linux=$(entry 'sayit-linux-x86_64')

jq -n --arg version "${tag#v}" --arg notes "$notes" \
  --arg date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  --argjson msi "$msi" --argjson nsis "$nsis" --argjson linux "$linux" '{
    version: $version,
    notes: $notes,
    pub_date: $date,
    platforms: {
      "windows-x86_64": $msi,
      "windows-x86_64-msi": $msi,
      "windows-x86_64-nsis": $nsis,
      "linux-x86_64-bin": $linux
    }
  }'
