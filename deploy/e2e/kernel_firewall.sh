#!/usr/bin/env bash
# The kernel firewall layer (deploy/docker-compose.kernel-firewall.yml) end to end, against the real stack.
#
# Brings up the telephony stack in the published-port shape with the layer, and asserts, from the wire and
# from nf_tables itself:
#
#   the layer applied            siphon-sip programmed `table inet siphon` in the stack's own network
#                                namespace: the banned4 set and the drop rule that reads it
#   a source before it is banned connects to siphon-sip's SIP port over TCP
#   a trusted source             sends the same scanner requests and is NOT banned: 127.0.0.1 is the one
#                                address this stack exempts from its abuse controls (no proxy, no trunk)
#   a scanner                    sends scanner-User-Agent requests over TCP from 127.0.0.2, which siphon-sip
#                                scores as a strong signal against the sender until it bans it
#   the ban reaches the kernel   127.0.0.2 is an element of banned4, with an expiry
#   the drop                     a TCP connect from 127.0.0.2 to the SIP port TIMES OUT (the SYN is dropped;
#                                a refusal would be a reset), while 127.0.0.3 and the trusted 127.0.0.1
#                                connect, so the timeout is the ban and not a port that stopped listening
#   the documented unban         `nft delete element inet siphon banned4 { 127.0.0.2 }`, run in that
#                                namespace, lets 127.0.0.2 connect again
#
# **Safety, which is the first design constraint.** The drop rule is a rule in a network namespace, and this
# one is the telephony stack's own: telephony-net's, a container's, never the machine's. Every address used
# is in 127.0.0.0/8 and exists only inside that namespace (the probes join it with `--network container:`),
# so nothing here can name an address of the runner or put a rule on it. The host-namespace shape is NOT
# tested here, on purpose: there the same rule lands in the runner's own namespace and drops a source on
# every port of a shared machine, and no address on it is one that nothing else uses. The reach in that
# shape is documented (docs/deployment.md), not exercised.
#
# nft is needed to LOOK at the sets and to lift a ban, and the stack has no such binary, so the runner's is
# entered into the stack's namespace with nsenter. `in_stack_namespace` refuses to run unless that
# namespace is a different one from this process's own, and the trap empties the sets before the stack is
# taken down, even when the run failed.
#
# Needs docker, python3 (for image_override.py), nft, and root or passwordless sudo, on the machine.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-kernel-firewall-e2e}"
# The probes run in this (the same digest telephony.sh pins): nothing in the stack has Python.
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"

stack_address=127.0.0.1
banned_address=127.0.0.2
control_address=127.0.0.3
sip_port=5060
export SIPHON_PBX_SIP_ADDRESS="$stack_address"
export RUST_LOG=info
export SIPHON_PBX_PORT="$stack_address:"
export SIPHON_PBX_SIP_PORT="$stack_address:"
export SIPHON_PBX_HEP_PORT="$stack_address:"
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
export SIPHON_PBX_MEDIA_BIND="$stack_address:"
export SIPHON_PBX_MEDIA_PORT_MIN=$media_base
export SIPHON_PBX_MEDIA_PORT_MAX=$((media_base + 15))
export PROMETHEUS_PORT="$stack_address:"
export SIPHON_PBX_PUBLIC_URL=http://pbx.test:8080

work="$(mktemp -d)"
layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.kernel-firewall.yml")
image="siphon-pbx:$project"
python3 "$here/image_override.py" --run "$project" --out "$work/image.yml" -- \
  --project-name "$project" "${layers[@]}" || exit 1

compose() {
  docker compose --project-name "$project" "${layers[@]}" -f "$work/image.yml" "$@"
}

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

superuser() {
  if [ "$(id -u)" = 0 ]; then
    "$@"
  else
    sudo -n "$@"
  fi
}

# in_stack_namespace <nft arguments>: nft, run in the stack's network namespace and nowhere else.
#
# The one place this script reaches outside a container, so it is the one place that checks. The pid is the
# pause container's, a number or nothing; and the namespace it names must not be this process's own, or the
# command would run against the machine and not the stack. Either failing stops the run.
in_stack_namespace() {
  local container pid ours theirs
  container="$(compose ps --quiet telephony-net)"
  [ -n "$container" ] || fail "the stack's namespace owner is not running"
  pid="$(docker inspect --format '{{.State.Pid}}' "$container")"
  [[ "$pid" =~ ^[1-9][0-9]*$ ]] || fail "the stack's namespace owner has no pid ($pid)"
  ours="$(readlink /proc/self/ns/net)"
  theirs="$(superuser readlink "/proc/$pid/ns/net")"
  if [ -z "$theirs" ] || [ "$ours" = "$theirs" ]; then
    fail "refusing to run nft: the namespace of pid $pid ($theirs) is not distinct from this process's own ($ours)"
  fi
  superuser nsenter --net="/proc/$pid/ns/net" -- nft "$@"
}

# probe <mode> <source> [more arguments]: the probe's own exit status, from a source address inside the
# stack's namespace. 0 connected, 3 timed out, 4 refused (see kernel_firewall_probe.py).
probe() {
  local mode="$1" source="$2" status=0
  shift 2
  docker run --rm --network "container:$(compose ps --quiet telephony-net)" \
    --volume "$here/kernel_firewall_probe.py:/probe.py:ro" "$python_image" \
    python /probe.py "$mode" --source "$source" --target "$stack_address" --port "$sip_port" "$@" ||
    status=$?
  return "$status"
}

expect_probe() { # <expected status> <what> <mode> <source> [more arguments]
  local expected="$1" what="$2" status=0
  shift 2
  probe "$@" >/dev/null || status=$?
  [ "$status" = "$expected" ] || fail "$what: expected exit status $expected, got $status"
}

finish() {
  local status=$?
  # The sets first, so nothing this run banned outlives it in any namespace it could have reached, and
  # whether or not the run got far enough to have either. Never fatal: this runs on the failure path.
  if [ -n "$(compose ps --quiet telephony-net 2>/dev/null)" ]; then
    # In subshells: the namespace guard ends its shell with `fail`, and that must not end this one before
    # the stack is taken down.
    (in_stack_namespace flush set inet siphon banned4) >/dev/null 2>&1 || true
    (in_stack_namespace flush set inet siphon banned6) >/dev/null 2>&1 || true
  fi
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'the stack log is %s/stack.log\n' "$work" >&2
    if [ -n "${CI:-}" ]; then
      for service in siphon-sip; do
        printf '\n===== %s: warnings and errors\n' "$service" >&2
        compose logs --no-color --no-log-prefix "$service" 2>&1 | grep -E ' (WARN|ERROR) |"level":"(WARN|ERROR)"' | tail -n 100 >&2 || true
        printf '\n===== %s (last 100 lines)\n' "$service" >&2
        compose logs --no-color --no-log-prefix --tail 100 "$service" >&2 2>&1 || true
      done
      printf '\n===== table inet siphon\n' >&2
      (in_stack_namespace list table inet siphon) >&2 2>&1 || true
    fi
  fi
  if [ "${KEEP:-0}" != 1 ]; then
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    docker image rm "$image" >/dev/null 2>&1 || true
  fi
  if [ "$status" -eq 0 ]; then
    rm -rf "$work"
  fi
  exit "$status"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

command -v nft >/dev/null || fail "nft is not installed on this machine"
superuser true || fail "this needs root, or sudo without a password, to enter the stack's namespace"

step "starting the telephony stack with the kernel firewall layer"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"

step "siphon-sip programmed nf_tables in the stack's namespace, with a drop rule that reads the ban set"
table=""
for _ in $(seq 60); do
  if table="$(in_stack_namespace list table inet siphon 2>/dev/null)" && grep -q -F '@banned4' <<<"$table"; then
    break
  fi
  table=""
  sleep 1
done
[ -n "$table" ] || fail "no table inet siphon appeared: siphon-sip was not given the capability, or was not told to use it"
grep -q -E 'ip +saddr +@banned4 +drop' <<<"$table" || fail "the table has no drop rule for banned4: $table"
grep -q -F 'set banned4' <<<"$table" || fail "the table has no banned4 set: $table"
if compose logs --no-color siphon-sip 2>&1 | grep >/dev/null -F 'kernel firewall (nf_tables) unavailable'; then
  fail "siphon-sip reports the kernel firewall unavailable"
fi

step "before any ban, every source reaches the SIP port"
for address in "$stack_address" "$banned_address" "$control_address"; do
  expect_probe 0 "$address before any ban" connect "$address"
done

step "a trusted source sending scanner requests is not banned"
probe scan "$stack_address" --count 8 || fail "the scan from the trusted source sent nothing"

step "a scanner is banned, and its address reaches the kernel set with an expiry"
probe scan "$banned_address" --count 8 || fail "the scan from the scanner sent nothing"
elements=""
for _ in $(seq 60); do
  elements="$(in_stack_namespace list set inet siphon banned4 2>/dev/null)" || elements=""
  if grep -q -F "$banned_address" <<<"$elements"; then
    break
  fi
  sleep 1
done
grep -q -F "$banned_address" <<<"$elements" || fail "$banned_address never reached banned4: $elements"
grep -F "$banned_address" <<<"$elements" | grep >/dev/null -F 'expires' ||
  fail "the kernel element for $banned_address has no expiry: $elements"
# The negative beside the positive above: the trusted source sent the same requests before the scanner
# did, and the set that holds the scanner does not hold it. The third address sent nothing, and is there
# so an empty answer to this check cannot be mistaken for a set that lists everybody but the scanner.
for exempt in "$stack_address" "$control_address"; do
  if grep -q -F "$exempt" <<<"$elements"; then
    fail "$exempt is in banned4, but it was never banned: $elements"
  fi
done

step "the drop: the banned source times out, the others connect"
expect_probe 3 "$banned_address after its ban (the SYN must be dropped, not refused)" connect "$banned_address"
expect_probe 0 "$control_address, which was never banned" connect "$control_address"
expect_probe 0 "$stack_address, the trusted source" connect "$stack_address"

step "lifting the kernel element with nft, as the deployment guide says, lets the source connect again"
in_stack_namespace delete element inet siphon banned4 "{ $banned_address }" ||
  fail "nft could not delete $banned_address from banned4"
expect_probe 0 "$banned_address after its element was deleted" connect "$banned_address"

step "passed"
