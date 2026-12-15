#!/usr/bin/env bash
# Waits until this workflow run has an artifact called NAME, then downloads
# it and unpacks it into DIR. Two jobs of one run that run at the same time
# exchange small files this way: an artifact can be listed and downloaded
# through the REST API as soon as its job uploaded it, before the run ends.
#
# Usage: harness/relay-test/wait-artifact.sh NAME DIR TIMEOUT_S
#
# Needs GH_TOKEN (a token with actions: read) and the variables GitHub
# Actions sets: GITHUB_API_URL, GITHUB_REPOSITORY, GITHUB_RUN_ID. Asks the
# API every 5 s; gives up after TIMEOUT_S seconds (exit code 1). With
# RT_OUT set, a failure is also appended to $RT_OUT/errors.txt.
set -euo pipefail

if [ $# -ne 3 ]; then
  echo "usage: $0 NAME DIR TIMEOUT_S" >&2
  exit 2
fi
name=$1 dir=$2 timeout_s=$3
: "${GH_TOKEN:?}" "${GITHUB_API_URL:?}" "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}"

fail() {
  echo "::error::$1"
  if [ -n "${RT_OUT:-}" ]; then
    mkdir -p "$RT_OUT"
    echo "$1" >> "$RT_OUT/errors.txt"
  fi
  exit 1
}

api="$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions"
get() {
  curl --proto '=https' --tlsv1.2 -fsS --max-time 30 \
    -H "Authorization: Bearer $GH_TOKEN" \
    -H "Accept: application/vnd.github+json" \
    -H "X-GitHub-Api-Version: 2022-11-28" "$@"
}

deadline=$((SECONDS + timeout_s))
id=
while :; do
  if list=$(get "$api/runs/$GITHUB_RUN_ID/artifacts?name=$name&per_page=10"); then
    id=$(jq -r '[.artifacts[] | select(.expired | not)][0].id // empty' <<< "$list")
    [ -n "$id" ] && break
  fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    fail "artifact $name did not appear within $timeout_s s"
  fi
  sleep 5
done
echo "artifact $name found after $SECONDS s"

zip=$(mktemp)
trap 'rm -f "$zip"' EXIT
# The API answers with a redirect to the storage; curl does not send the
# Authorization header to another host.
# An artifact can be listed a moment before its content can be fetched (the
# download then answers 404): try again for up to a minute.
tries=0
until get -L -o "$zip" "$api/artifacts/$id/zip"; do
  tries=$((tries + 1))
  if [ "$tries" -ge 12 ]; then
    fail "artifact $name could not be downloaded"
  fi
  sleep 5
done
mkdir -p "$dir"
unzip -o -q "$zip" -d "$dir" || fail "artifact $name could not be unpacked"
