#!/usr/bin/env bash
# Two siphon-pbx nodes on one database, end to end: each registering trunk is registered from exactly one.
#
# Two whole telephony stacks in the host-namespace shape (deploy/docker-compose.host.yml), each on a /24 of
# 127.0.0.0/8 of its own, so nothing they bind collides. The second stack's siphon-pbx and siphon-sip use the
# FIRST stack's Postgres, and the two share one secrets volume, which is what several nodes of one deployment
# do: one database, one master key. Each node has its own siphon-sip and media engine, and its own node id.
# Three fake carriers' registrars (fake_registrar.py) verify each trunk's digest and keep the contacts they
# hold, so what is asserted is what a carrier would see.
#
#   A1  three registering trunks       created through the API with both nodes running: split two and one
#                                        between the nodes, each carrier holding exactly one contact, from the
#                                        node the console names as the trunk's owner
#   A2  the second node killed          its siphon-pbx and siphon-sip killed outright (no clean stop, so no
#                                        de-registration and its membership lapses rather than ends): its
#                                        trunk is registered from the first node within a lease and a beat,
#                                        and the console names the first node as its owner
#   A3  the second node back            one trunk moves back to it, make before break: the carrier accepts the
#                                        second node's registration BEFORE the first node sends its
#                                        de-REGISTER (Expires 0) for its own contact, and the first node does
#                                        send one
#
# **What A3 cannot assert: that the carrier then holds one contact.** siphon-sip (v1.15.1) sends the
# de-REGISTER for a registration it was told to drop fire-and-forget and without credentials
# (`Registrant::remove`, src/registrant/mod.rs), so a carrier that challenges it, as this one does and as a
# digest carrier will, answers 401 and keeps the old contact until it expires. That is siphon-sip's to fix;
# the registrar here is not made to accept an unauthenticated de-REGISTER to hide it.
#
# Every bind derives from the two /24s, the way telephony.sh's host-namespace run does. SIPHON_PBX_E2E_PROJECT
# names the first stack's compose project and the image it builds (siphon-pbx-cluster-e2e unless set); the
# second stack is that name with `-b`. Needs Docker with Compose 2.24 or newer (`!override`), curl and jq.
# KEEP=1 leaves both stacks running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-cluster-e2e}"
second_project="$project-b"
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
first_node=e2e-node-a
second_node=e2e-node-b
# The registrars listen on ports clear of every port a stack binds (see pick_address.py's list).
registrar_ports=(5095 5096 5097)
# How often the trunks re-register: siphon-sip's floor, so the run does not wait on a long interval.
registration_interval=60

pick() { # <first third octet to try>
  docker run --rm --network host --volume "$here/pick_address.py:/pick_address.py:ro" "$python_image" \
    python /pick_address.py --start "$1"
}
first_prefix="$(pick "$(($(cksum <<<"$project" | cut -d' ' -f1) % 254))")" || exit 1
second_prefix="$(pick "$((${first_prefix##*.} + 1))")" || exit 1
[ "$first_prefix" != "$second_prefix" ] || {
  printf 'FAIL: both stacks were offered %s\n' "$first_prefix" >&2
  exit 1
}
first_address="$first_prefix.1"
second_address="$second_prefix.1"
# The carriers, at an address of their own in the first /24, reached by both nodes over loopback.
carrier_address="$first_prefix.3"
printf 'the first node on %s, the second on %s, the carriers on %s\n' \
  "$first_address" "$second_address" "$carrier_address"

export RUST_LOG=info
export SIPHON_PBX_PUBLIC_URL=http://pbx.test:8080
port=8080

work="$(mktemp -d)"
mkdir "$work/scenarios" "$work/registrars"
cp "$here/fake_registrar.py" "$work/scenarios/fake_registrar.py"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.host.yml")
image="siphon-pbx:$project"

# The environment one stack is rendered with: every bind from its own address, and its own node id.
# stack_environment <address> <node id> <media window start>
stack_environment() {
  printf '%s\n' \
    "SIPHON_PBX_SIP_BIND=$1" \
    "SIPHON_PBX_TELEPHONY_ADDRESS=$1" \
    "SIPHON_PBX_SIP_ADDRESS=$1" \
    "SIPHON_PBX_CLUSTER_ADDRESS=$1" \
    "SIPHON_PBX_NODE_ID=$2" \
    "SIPHON_PBX_MEDIA_PORT_MIN=$3" \
    "SIPHON_PBX_MEDIA_PORT_MAX=$(($3 + 15))"
}
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
mapfile -t first_environment < <(stack_environment "$first_address" "$first_node" "$media_base")
mapfile -t second_environment < <(stack_environment "$second_address" "$second_node" "$media_base")

env "${first_environment[@]}" python3 "$here/image_override.py" --run "$project" \
  --out "$work/image.yml" -- --project-name "$project" "${layers[@]}" || exit 1
# The second stack runs the image the first built, so the two nodes are the same release.
env "${second_environment[@]}" python3 "$here/image_override.py" --run "$project" \
  --out "$work/image-b.yml" -- --project-name "$second_project" "${layers[@]}" || exit 1
# What makes the second stack a second node of the first rather than a deployment of its own: its
# siphon-pbx, its siphon-sip (whose credential backend reads the same view) and its init-telephony reach the
# FIRST stack's Postgres, and it mounts the first stack's secrets, so the master key the trunk passwords are
# sealed under, the database password and the credential role's password are the same on both nodes. The
# second stack's own Postgres still starts, because its services wait on it, and holds nothing.
cat >"$work/second-node.yml" <<EOF
services:
  siphon-pbx:
    extra_hosts: !override
      - "postgres:$first_address"
      - "prometheus:$second_address"
  siphon-sip:
    extra_hosts: !override
      - "postgres:$first_address"
  init-telephony:
    extra_hosts: !override
      - "postgres:$first_address"
volumes:
  secrets:
    external: true
    name: ${project}_secrets
EOF

first() {
  env "${first_environment[@]}" docker compose --project-name "$project" "${layers[@]}" \
    -f "$work/image.yml" "$@"
}
second() {
  env "${second_environment[@]}" docker compose --project-name "$second_project" "${layers[@]}" \
    -f "$work/image-b.yml" -f "$work/second-node.yml" "$@"
}

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

registrar_containers=()
finish() {
  local status=$?
  for container in "${registrar_containers[@]}"; do
    docker logs "$container" >"$work/registrar-$container.log" 2>&1 || true
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ "$status" -ne 0 ]; then
    first logs --no-color >"$work/first-stack.log" 2>&1 || true
    second logs --no-color >"$work/second-stack.log" 2>&1 || true
    printf 'logs of both stacks and of each registrar are in %s\n' "$work" >&2
  fi
  if [ "${KEEP:-0}" != 1 ]; then
    # The second first: it holds the first stack's secrets volume.
    second down --volumes --remove-orphans >/dev/null 2>&1 || true
    first down --volumes --remove-orphans >/dev/null 2>&1 || true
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

# request <node address> <host> <cookie jar> <method> <path> [json body]
request() {
  local address="$1" host="$2" jar="$3" method="$4" path="$5" body="${6:-}"
  local arguments=(--silent --show-error --fail-with-body --cookie "$jar" --cookie-jar "$jar"
    --resolve "$host:$port:$address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}
# As the organisation's administrator on the first node. Sessions live in the database, so the same cookie
# is good on either.
api_call() { request "$first_address" office.test "$office_cookies" "$@"; }
operator_call() { request "$first_address" pbx.test "$operator_cookies" "$@"; }

# connected <node address>: whether that node's siphon-pbx holds its siphon-sip's control plane.
wait_until_connected() {
  for _ in $(seq 90); do
    if request "$1" office.test "$office_cookies" GET /system 2>/dev/null |
      jq -e '.live_calls.connected' >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  fail "the node at $1 did not connect to its siphon-sip's control plane"
}

# The address a node registers from, by node id.
address_of() {
  case "$1" in
    "$first_node") printf '%s' "$first_address" ;;
    "$second_node") printf '%s' "$second_address" ;;
    *) printf 'nowhere' ;;
  esac
}

# estate: one line per trunk, in creation order: its owner, the node taking it over (or -), and the sources
# of every contact its carrier holds now, comma-separated.
estate() {
  local trunks index name owner handoff sources
  trunks="$(api_call GET /trunks)"
  for index in 1 2 3; do
    name="Carrier $index"
    owner="$(jq -r --arg name "$name" '.[] | select(.name == $name) | .owner_node // "-"' <<<"$trunks")"
    handoff="$(jq -r --arg name "$name" '.[] | select(.name == $name) | .handoff_node // "-"' <<<"$trunks")"
    sources="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$index.json" 2>/dev/null || true)"
    printf '%s %s %s %s\n' "$index" "$owner" "$handoff" "${sources:--}"
  done
}

# settled: every trunk owned, none being handed over, and its carrier holding exactly one contact, from the
# owner. Prints the trunks each node owns, as "<first node's count> <second node's count>".
settled() {
  local line index owner handoff sources first_count=0 second_count=0
  while read -r index owner handoff sources; do
    [ "$handoff" = - ] || return 1
    [ "$sources" = "$(address_of "$owner")" ] || return 1
    case "$owner" in
      "$first_node") first_count=$((first_count + 1)) ;;
      "$second_node") second_count=$((second_count + 1)) ;;
      *) return 1 ;;
    esac
  done < <(estate)
  printf '%s %s' "$first_count" "$second_count"
}

# The lines a registrar has logged so far, for an assertion about what it saw after a moment.
registrar_lines() { docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | grep -c . || true; }

step "the first node: its own stack on $first_address, as $first_node"
first down --volumes --remove-orphans >/dev/null 2>&1 || true
second down --volumes --remove-orphans >/dev/null 2>&1 || true
first pull --ignore-buildable --quiet-pull 2>/dev/null || true
first up --detach --build
first run --rm --no-deps telephony-ready || fail "the first node's stack did not come up"

step "an organisation, set up through the first node"
code=""
for _ in $(seq 60); do
  code="$(first logs --no-color siphon-pbx | grep -o 'setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
  [ -n "$code" ] && break
  sleep 1
done
[ -n "$code" ] || fail "siphon-pbx printed no setup link"
operator_call POST /operator/setup "$(jq -cn --arg code "$code" '{code: $code, operator:
  {name: "Robin Hale", email: "operator@example.com", password: "correct horse battery staple"}}')" >/dev/null
organisation="$(operator_call POST /operator/organisations \
  '{"name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "office.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$organisation/invite" \
  '{"email": "admin@example.com"}' | jq -r .link)"
api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
  extensions: {first: "201", count: 1, names: ["Alex Morgan"]}}}')" >/dev/null
wait_until_connected "$first_address"

step "the second node: its own stack on $second_address, as $second_node, on the first node's database"
second up --detach --no-build
second run --rm --no-deps telephony-ready || fail "the second node's stack did not come up"
wait_until_connected "$second_address"
# Both are members, each by its own id and address, and both take a share of the trunks.
operator_call GET /operator/system | jq -e --arg first "$first_node" --arg second "$second_node" \
  --arg first_address "$first_address" --arg second_address "$second_address" '
  [.instances[] | select(.registers_trunks) | {node_id, cluster_address}] | sort_by(.node_id) ==
  [{node_id: $first, cluster_address: $first_address}, {node_id: $second, cluster_address: $second_address}]
' >/dev/null || {
  operator_call GET /operator/system | jq '.instances' >&2
  fail "the System view does not list both nodes, each taking trunks, at its own address"
}

step "three carriers, each verifying its own trunk's digest and keeping the contacts it holds"
for index in 1 2 3; do
  container="$(docker run --detach --network host --user "$(id -u):$(id -g)" \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/registrars:/state" "$python_image" \
    python /scenarios/fake_registrar.py --host "$carrier_address" \
    --port "${registrar_ports[$((index - 1))]}" --realm carrier.example --username "trunk-$index" \
    --password "the secret of trunk $index" --state "/state/$index.json" --seconds 1200)"
  registrar_containers+=("$container")
done
for index in 1 2 3; do
  for _ in $(seq 40); do
    [ -f "$work/registrars/$index.json" ] && break
    sleep 0.25
  done
  [ -f "$work/registrars/$index.json" ] || fail "carrier $index's registrar did not start"
done

step "A1: three registering trunks split two and one, each carrier holding one contact, from its owner"
for index in 1 2 3; do
  api_call POST /trunks "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((index - 1))]}" --arg index "$index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), password: ("the secret of trunk " + $index),
    realm: "carrier.example", registers: true, registration_interval_secs: $interval,
    source_networks: []}')" | jq -e .id >/dev/null || fail "trunk $index was not created"
done
split=""
for _ in $(seq 60); do
  split="$(settled)" && break
  split=""
  sleep 1
done
[ -n "$split" ] || {
  estate >&2
  fail "the trunks did not settle on one node each, with one contact at each carrier"
}
case "$split" in
  "2 1" | "1 2") printf '   (the first node registers %s, the second %s)\n' ${split} ;;
  *) estate >&2; fail "three trunks split $split between two nodes, not two and one" ;;
esac
for index in 1 2 3; do
  [ "$(docker logs "${registrar_containers[$((index - 1))]}" 2>&1 | grep -c 'digest=bad' || true)" = 0 ] ||
    fail "carrier $index was sent the wrong credential"
done
# Which trunk the second node registers, for the steps that take it away and give one back.
second_trunk="$(estate | awk -v node="$second_node" '$2 == node { print $1 }' | head -n 1)"
[ -n "$second_trunk" ] || fail "the second node registers no trunk"

step "A2: the second node killed outright; its trunk is registered from the first node within a lease and a beat"
killed_at="$(date +%s)"
second kill siphon-pbx siphon-sip >/dev/null
taken_over=""
for _ in $(seq 90); do
  line="$(estate | awk -v trunk="$second_trunk" '$1 == trunk')"
  read -r _ owner handoff sources <<<"$line"
  if [ "$owner" = "$first_node" ] && [ "$handoff" = - ] &&
    [[ ",$sources," == *",$first_address,"* ]]; then
    taken_over=$(($(date +%s) - killed_at))
    break
  fi
  sleep 1
done
[ -n "$taken_over" ] || {
  estate >&2
  fail "the killed node's trunk was not registered from the other node within 90s"
}
# A lease (30 s) or the membership window (30 s), whichever lapses first, then the next beat (10 s), then
# one registration round trip: well inside 75 s. Longer would mean the takeover waited on something else.
[ "$taken_over" -le 75 ] || fail "the takeover took ${taken_over}s, longer than a lease and a beat"
printf '   (registered from the first node %ss after the second was killed)\n' "$taken_over"
estate | awk -v node="$first_node" '$2 != node { found = 1 } END { exit found }' ||
  fail "a trunk is still owned by the killed node"

step "A3: the second node back; one trunk moves to it, make before break"
before=()
for index in 1 2 3; do
  before+=("$(registrar_lines "$index")")
done
second up --detach --no-build
second run --rm --no-deps telephony-ready || fail "the second node did not come back"
moved=""
for _ in $(seq 90); do
  moved="$(estate | awk -v node="$second_node" '$2 == node && $3 == "-" { print $1 }')"
  [ -n "$moved" ] && break
  sleep 1
done
[ -n "$moved" ] || {
  estate >&2
  fail "no trunk moved back to the node that came back"
}
[ "$(wc -w <<<"$moved")" = 1 ] || fail "trunks $moved moved at once, not one"
# The carrier's own record of the move, from the moment the node came back: the second node's REGISTER is
# accepted, and only after that does the first node send its de-REGISTER. The other way round would leave the
# trunk with no contact at all between the two.
lines_since() { docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | tail -n "+$((${before[$(($1 - 1))]} + 1))"; }
cleared=""
for _ in $(seq 30); do
  cleared="$(lines_since "$moved" |
    grep -n "^register .*expires=0 .*source=$first_address " | head -n 1 | cut -d: -f1)" || true
  [ -n "$cleared" ] && break
  sleep 1
done
[ -n "$cleared" ] || {
  lines_since "$moved" >&2
  fail "the first node never sent a de-REGISTER for the trunk that moved"
}
made="$(lines_since "$moved" |
  grep -n "^accepted .*expires=[1-9][0-9]* source=$second_address\$" | head -n 1 | cut -d: -f1)" || true
[ -n "$made" ] || fail "the second node's registration of the trunk that moved was never accepted"
[ "$made" -lt "$cleared" ] ||
  fail "the first node let go (line $cleared) before the second registered (line $made)"
printf '   (trunk %s: registered from the second node at line %s, let go by the first at line %s)\n' \
  "$moved" "$made" "$cleared"
# The positive control for that ordering: the first node had been registering this very trunk until then,
# so its de-REGISTER is a node letting go of something it held, not one that never had it.
[ "$(docker logs "${registrar_containers[$((moved - 1))]}" 2>&1 |
  head -n "${before[$((moved - 1))]}" | grep -c "^accepted .*source=$first_address\$")" -ge 1 ] ||
  fail "the first node never registered the trunk it is said to have handed over"
# Two and one again: the node that came back took its share and no more.
[ "$(estate | awk -v node="$second_node" '$2 == node' | wc -l)" = 1 ] ||
  fail "the node that came back registers more than its share"

step "both nodes, every trunk registered from exactly one: passed"
