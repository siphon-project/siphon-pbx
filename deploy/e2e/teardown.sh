#!/usr/bin/env bash
# Tear an end-to-end stack down, and sweep any left behind by a run that never got to do it itself.
#
# The scripts tear their own stack down from a trap, which covers a passing run and a failing one.
# It does not cover a job that is cancelled or times out: the runner kills the script, and a
# container that is still running holds its volumes, which no prune can reclaim. That is how the
# runner's disk fills, and a full disk fails every job on it with "No space left on device", which
# looks like a code failure and is not.
#
# Safe to run while other jobs are running: a stack younger than the sweep's cut-off is left alone,
# and the e2e jobs time out well inside it.

set -uo pipefail

# Nothing still running can be this old: the e2e jobs time out at 45 minutes.
stale_after="${SIPHON_PBX_E2E_STALE_AFTER:-2h}"
# Only ever our own stacks. A project of another kind on this runner is none of our business.
prefix="siphon-pbx"

down() {
  docker compose --project-name "$1" down --volumes --remove-orphans >/dev/null 2>&1
}

# This job's own stack first, named on the command line.
for project in "$@"; do
  [ -n "$project" ] || continue
  printf 'tearing down %s\n' "$project"
  down "$project"
done

# The shared image a run's jobs loaded (siphon-pbx:ci-<run>-<attempt>) is one tag per run, so they pile up on a
# runner that keeps its Docker between runs. One still in use cannot be removed and stays.
old_images="$(docker images --format '{{.Repository}}:{{.Tag}}' --filter "reference=$prefix:ci-*" --filter "until=$stale_after" 2>/dev/null)"
[ -z "$old_images" ] || docker image rm $old_images >/dev/null 2>&1

# Then anything an earlier run left behind, running or exited.
stale="$(docker ps --all --quiet --filter "label=com.docker.compose.project" --filter "until=$stale_after" 2>/dev/null)"
[ -n "$stale" ] || exit 0

# In reverse order, so a cluster run's second stack (`<project>-b`) goes before the first, whose secrets volume
# it mounts: the other way round, that volume is still in use when the first is taken down and is left behind.
projects="$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' $stale 2>/dev/null | sort -ru)"
for project in $projects; do
  case "$project" in
    "$prefix"-e2e-* | "$prefix"-kernel-firewall-e2e-* | "$prefix"-tls-e2e-* | "$prefix"-teams-e2e-* | "$prefix"-whatsapp-e2e-* | "$prefix"-cluster-e2e-* | "$prefix"-e2e | "$prefix"-tls-e2e | "$prefix"-teams-e2e | "$prefix"-whatsapp-e2e | "$prefix"-cluster-e2e | "$prefix"-cluster-e2e-b)
      printf 'sweeping %s, left behind by an earlier run\n' "$project"
      down "$project"
      ;;
  esac
done

# The per-run images those stacks were built from, once nothing is using them any more.
docker image prune --force --filter "until=$stale_after" >/dev/null 2>&1

exit 0
