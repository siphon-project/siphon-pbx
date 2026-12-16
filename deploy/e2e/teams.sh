#!/usr/bin/env bash
# siphon-pbx as a Microsoft Teams Direct Routing SBC, end to end against the real stack.
#
# A fake Microsoft (teams_fake.py, Python standard library only) stands in for Microsoft's SIP proxy and
# for a Teams user calling through it. It speaks TLS with certificates from a throwaway authority made
# here, and real SDES-SRTP (srtp.py, held to the RFC 3711 vectors by test_srtp.py). The stack runs with
# docker-compose.teams.yml, the SBC certificate covering `sbc.example.test` and `*.sbc.example.test`, and
# the organisation as the derived trunk `office.sbc.example.test`. It asserts:
#
#   the OPTIONS probe            siphon-sip's probe reaches Microsoft's proxy over TLS presenting the SBC's
#                                  own certificate (the fake refuses a connection without one), From the
#                                  base FQDN, and VERIFYING the proxy's (SIPHON_PBX_TEAMS_SERVER_CA is the
#                                  test authority): the second proxy, whose certificate names another host,
#                                  is refused at the handshake while the first and third are reached
#   the Teams listener           a TLS client verifying against the test authority completes a handshake
#                                  for the derived trunk and for the base, and gets 200 to its OPTIONS; for
#                                  a name the certificate does not cover it cannot
#   a mixed ring                 a ring group of a Teams user and a phone validates through the API, as one
#                                  of Teams users alone and one of phones alone do
#   a Teams user calls a         the phone rings and answers; every Contact the Teams user is shown (18x
#     colleague                    and 2xx) names the derived trunk; the call's record names the bound
#                                  extension as the caller; the engine accepts the Teams user's SRTP
#                                  (packets in, none refused)
#   a Teams user transfers       their REFER is answered 603 by siphon-pbx at once, well inside siphon-sip's
#                                  own three-second deadline
#   a Teams user calls out       through the organisation's outbound flow and its trunk to a SIPp carrier;
#                                  the derived trunk on every Contact; the bound extension on the record;
#                                  SRTP both ways on the Teams leg against plain RTP on the carrier's
#   a call to an extension       reaches the fake proxy: Request-URI `sip:+E164@<proxy>;user=phone`, Contact
#     bound to Teams               host the derived trunk, RTP/SAVP with a=crypto, over a connection that
#                                  presented the SBC certificate; SRTP both ways, transcrypted from and to
#                                  the carrier's plain RTP
#   a queue with a Teams agent   the offer reaches the fake proxy as the Teams user, never the agent's
#                                  desk address, OFFERED EARLY (its INVITE carries RTP/SAVP with a=crypto),
#                                  and the call is recorded as answered by that agent
#   a ring after a prompt to a   the first proxy rings the user and is declined 486: its INVITE carried an
#     Teams user who declines      early SRTP offer, and NO later proxy got an INVITE for that user, so they
#                                  were not rung again (the caller's own scenario fails on a bridge too)
#   a ring after a prompt that   the first proxy refuses 503 before ringing, the second's certificate fails
#     fails over                   verification, the third rings, answers and is bridged: failover works,
#                                  which is the positive control for the line above
#   the SBC's identity           on a host-namespace layout (the phones' TLS hop on a port of its own,
#                                  advertising another address), every request toward Microsoft's proxy for a
#                                  call (INVITE, ACK and BYE) has a top Via under the SBC's domain, a Contact
#                                  on the Teams port and a connection with the SBC certificate: for a direct
#                                  dial, a queue's offer, a ring group, a forward, a desk phone's transfer,
#                                  a call placed through the API and a voice bot's warm-transfer consult,
#                                  each to a Teams user (teams_fake.identity_fault)
#   a delayed offer              the fake refuses a new INVITE without SDP (488), as Direct Routing does, so
#                                  a placed call and a bot's consult reach the Teams user only with the
#                                  early offer the engine makes; none is refused over the run
#   an unknown derived trunk     404
#   an unbound Teams number      404, and the carrier sees nothing (the positive control is the call out)
#   a source outside Microsoft's no final response at all: the same INVITE that rings the colleague is a
#     networks                     stranger's from anywhere else (the positive control is the first call)
#
# What it does NOT prove, and cannot: that Microsoft's own INVITE names the derived trunk as its
# Request-URI host, that Microsoft accepts this certificate or this SDP, or how Microsoft's proxies fail
# over. Those are for a trial tenant. Verification is proven against an IP-literal proxy (an iPAddress
# subjectAltName), not against a name, and against the test authority, not the root Microsoft's real chain
# ends at.
#
# Needs Docker with Compose 2.24 or newer, curl, jq and openssl. Everything is published on loopback.
# SIPHON_PBX_E2E_PROJECT names the compose project and the image it builds (siphon-pbx-teams-e2e unless
# set). KEEP=1 leaves the stack running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-teams-e2e}"
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
run="$(date +%s)"

# The stack has a network namespace of its own, so loopback inside it is its own: the stack answers on
# 127.0.0.1, the fake Microsoft proxy listens and sends from 127.0.0.4 (the one address the stack is told
# Microsoft sends from), and 127.0.0.2 is a stranger.
stack_address=127.0.0.1
stranger_address=127.0.0.2
microsoft_address=127.0.0.4
proxy_port=5096
base=sbc.example.test
derived=office.$base
# The Teams port is published on every interface, so it is derived from the project name rather than
# left at 5068: two runs on one runner must not collide. Not the default is also worth having in itself —
# the port a listener advertises has to follow the setting, not a constant.
teams_port=$((15000 + $(cksum <<<"$project" | cut -d' ' -f1) % 1000))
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
export SIPHON_PBX_TEAMS_SBC_FQDN="$base"
export SIPHON_PBX_TEAMS_PORT="$teams_port"
export SIPHON_PBX_TEAMS_SIGNALLING_NETWORKS="$microsoft_address/32"
# Three proxies, as Microsoft has: the first and third present a certificate naming the address they are
# reached at, the second one naming another host, so a verifying SBC must refuse it.
second_proxy_port=$((proxy_port + 1))
third_proxy_port=$((proxy_port + 2))
export SIPHON_PBX_TEAMS_PROXIES="$microsoft_address:$proxy_port,$microsoft_address:$second_proxy_port,$microsoft_address:$third_proxy_port"
port=""

work="$(mktemp -d)"
mkdir "$work/scenarios" "$work/teams" "$work/fake" "$work/out"
# siphon-sip reads the certificate as a user of its own, through a bind mount of this directory; the
# directory and the key are a throwaway authority's, made for this run and gone with it.
chmod 755 "$work" "$work/teams" "$work/fake"
chmod 777 "$work/out"
export SIPHON_PBX_TEAMS_CERTIFICATE_DIR="$work/teams"
# The test authority, inside the certificate directory because that is what is mounted into siphon-sip.
export SIPHON_PBX_TEAMS_SERVER_CA="$work/teams/microsoft-authority.pem"
# The phones' TLS hop on a port of its own, as a host-namespace deploy renders it (docker-compose.host.yml):
# there the hop advertises the public address and 5061, and it is the first TLS listener, so a Teams probe
# that falls back to the default TLS identity names the bare address instead of the SBC FQDN. On the compose
# network the hop binds 5061 itself and advertises nothing, which hid exactly that regression.
cat >"$work/tls-hop.yml" <<'EOF'
services:
  init-telephony:
    environment:
      SIPHON_PBX_SIP_TLS_LISTEN: 0.0.0.0:5062
  siphon-pbx:
    environment:
      SIPHON_PBX_SIP_TLS_LISTEN: 0.0.0.0:5062
EOF
layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.teams.yml" -f "$work/tls-hop.yml")
# The image goes by the project's name, for every service built here: image_override.py reads which those
# are from the layers (see telephony.sh), so a service added to them cannot be left on the shared tag. It
# runs after the Teams variables are set, because the Teams layer refuses to load without them.
image="siphon-pbx:$project"
python3 "$here/image_override.py" --run "$project" --out "$work/image.yml" -- \
  --project-name "$project" "${layers[@]}" || exit 1
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

compose() {
  docker compose --project-name "$project" "${layers[@]}" -f "$work/image.yml" "$@"
}

in_the_stack() { printf '%s' "--network container:$(compose ps --quiet telephony-net)"; }

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

finish() {
  local status=$?
  if [ -n "${proxy_container:-}" ]; then
    docker logs "$proxy_container" >"$work/fake-proxy.log" 2>&1 || true
  fi
  for container in "${proxy_container:-}" "${second_proxy_container:-}" "${third_proxy_container:-}" \
    "${phone_container:-}" "${carrier_container:-}"; do
    [ -n "$container" ] && docker rm --force "$container" >/dev/null 2>&1
  done
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack, the fake Microsoft and each SIPp run are in %s\n' "$work" >&2
    # CI keeps none of $work, so a failure is only ever diagnosable from what is printed here: the last
    # requests each fake Microsoft proxy saw, and what the stack said about dials, bridges and TLS.
    for record in "$work"/out/*.jsonl; do
      [ -s "$record" ] || continue
      printf -- '--- last records of %s\n' "${record##*/}" >&2
      tail -n 15 "$record" >&2 || true
    done
    printf -- '--- stack lines about dials, bridges, TLS and failures (last 120)\n' >&2
    grep -aiE 'dial|bridge|tls|handshake|certificate|failover|hunt|warn|error' "$work/stack.log" 2>/dev/null |
      grep -av 'registered successfully' | tail -n 120 >&2 || true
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

request() {
  local host="$1" jar="$2" method="$3" path="$4" body="${5:-}"
  local arguments=(--silent --show-error --fail-with-body --cookie "$jar" --cookie-jar "$jar"
    --resolve "$host:$port:$stack_address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}
api_call() { request office.test "$office_cookies" "$@"; }
operator_call() { request pbx.test "$operator_cookies" "$@"; }

# draft_issues <flow document>: what the validator says about a flow, saved as a draft and never published.
draft_issues() {
  local document="$1" id
  own_flow_numbers "$document"
  id="$(api_call POST /flows "$(jq -cn --arg name "$(jq -r .name <<<"$document")" '{name: $name}')" | jq -r .id)"
  api_call PUT "/flows/$id/draft" "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" |
    jq -c .validation.issues
}

# own_flow_numbers <flow document>: adds the numbers and blocks the flow's inbound blocks claim to the
# organisation's own numbers, which a flow may claim only from. One already held is left as it is.
own_flow_numbers() {
  local claim
  while IFS= read -r claim; do
    api_call POST /trunks/numbers "$claim" >/dev/null 2>&1 || true
  done < <(jq -c '.nodes[].block | select(.type == "inbound") |
    ((.numbers // [])[] | select(test("^\\+?[1-9][0-9]{6,14}$")) | {from: .}),
    ((.ranges // [])[] | {from: .from, to: .to})' <<<"$1")
}

publish_flow() {
  local document="$1" name id
  name="$(jq -r .name <<<"$document")"
  own_flow_numbers "$document"
  id="$(api_call POST /flows "$(jq -cn --arg name "$name" '{name: $name}')" | jq -r .id)"
  api_call PUT "/flows/$id/draft" "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" |
    jq -e '.validation.issues == []' >/dev/null || fail "the flow \"$name\" does not validate"
  api_call POST "/flows/$id/publish" '{"revision": 2}' |
    jq -e '.result == "published"' >/dev/null || fail "the flow \"$name\" was not published"
  printf '%s' "$id"
}

wait_until_connected() {
  for _ in $(seq 90); do
    if api_call GET /system 2>/dev/null | jq -e '.live_calls.connected' >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  fail "siphon-pbx did not connect to siphon-sip's control plane"
}

# The SQL the next change's console replaces: the operator's label and the administrator's binding have no
# API in this release, so the test writes the two rows the way the core module does.
psql_stack() { compose exec -T postgres psql -U siphon_pbx -d siphon_pbx -v ON_ERROR_STOP=1 -qtA -c "$1"; }

# engine_log: siphon-rtp's log with its colour escapes stripped, so `name=value` can be matched.
engine_log() { compose logs --no-color siphon-rtp | sed "s/$(printf '\033')\[[0-9;]*m//g"; }

# legs_since <line count>: the engine's per-leg summaries written after that line, once a far leg is there.
legs_since() {
  local before="$1" legs=""
  for _ in $(seq 30); do
    legs="$(engine_log | tail -n +"$((before + 1))" | grep -E 'leg="(near|far)"' || true)"
    if [[ "$legs" == *leg=\"far\"* ]]; then
      break
    fi
    sleep 1
  done
  printf '%s' "$legs"
}
leg_field() { printf '%s\n' "$1" | grep "leg=\"$2\"" | grep -o "$3=[0-9]\+" | cut -d= -f2 | tail -n 1; }

# teams_user <result name> [teams_fake call arguments...]: a Teams user's call through the fake, from
# Microsoft's address unless --source says otherwise; the result is $work/out/<name>.json.
teams_user() {
  local name="$1"
  shift
  docker run --rm $(in_the_stack) --volume "$here:/e2e:ro" --volume "$work/fake:/fake:ro" \
    --volume "$work/out:/out" "$python_image" \
    python /e2e/teams_fake.py call --target "$stack_address:$teams_port" \
    --ca /fake/ca.pem --cert /fake/microsoft.pem --key /fake/microsoft.key \
    --result "/out/$name.json" "$@" >"$work/fake-$name.log" 2>&1 ||
    { tail -n 20 "$work/fake-$name.log" >&2; fail "the fake Teams user's call $name did not run"; }
  [ -s "$work/out/$name.json" ] || fail "the fake Teams user wrote no result for $name"
}
result() { jq -c "$2" "$work/out/$1.json"; }

# proxy_log <jq filter over its lines, as one array>: what the fake proxy received.
#
# Nothing logged yet is `null`, said outright: `jq -s` over a file that is not there prints `null` and then
# fails, so a fallback after it would print a second one and the answer would read as something.
proxy_log() { proxy_log_of proxy "$1"; }
# proxy_log_of <log name> <filter>: the same for one of the other proxies (proxy2, proxy3).
proxy_log_of() {
  if [ -s "$work/out/$1.jsonl" ]; then
    jq -s -c "$2" "$work/out/$1.jsonl"
  else
    printf 'null'
  fi
}

# identity_mark: how many requests (probes aside) the first fake proxy has received so far, taken before a
# call so that assert_identity reads only what that call sent.
identity_mark() { proxy_log '[.[] | select(.event == "request" and .method != "OPTIONS")] | length'; }

# assert_identity <what the call was> <mark>: every request siphon-sip sent Microsoft's proxy since the mark,
# for one call, carries the SBC's identity. The fake records a verdict on each (teams_fake.identity_fault):
# the top Via names an FQDN under the SBC (the base or the organisation's derived trunk: which of the two
# a Via carries is siphon-sip's, so only the SBC's domain is required), a Contact names one on the Teams
# port, and the connection presented the SBC certificate. The INVITE's Contact is required to be the
# organisation's derived trunk, as the steps above assert for their own calls. On a host-namespace deploy
# (the hop layer above) the phones' hop is siphon-sip's default TLS identity, so a request that falls back
# to it fails here. Read per method, so a message says which of the INVITE, its ACK and the BYE that ended the call went out wrong, and each is
# required to be there at all: a call with no BYE has not shown that the BYE carries the identity.
assert_identity() {
  local what="$1" mark="$2" requests=null method
  for _ in $(seq 20); do
    requests="$(proxy_log "[.[] | select(.event == \"request\" and .method != \"OPTIONS\")][$mark:]")"
    jq -e 'any(.[]?; .method == "BYE")' <<<"$requests" >/dev/null 2>&1 && break
    sleep 1
  done
  for method in INVITE ACK BYE; do
    jq -e --arg method "$method" 'any(.[]?; .method == $method)' <<<"$requests" >/dev/null 2>&1 ||
      fail "$what: no $method reached Microsoft's proxy, so its identity was not checked: $requests"
    jq -e --arg method "$method" '[.[] | select(.method == $method and .identity_fault != null)] | length == 0' \
      <<<"$requests" >/dev/null ||
      fail "$what: the $method toward Teams did not carry the SBC's identity: $(jq -c --arg method "$method" \
        '[.[] | select(.method == $method and .identity_fault != null) | {fault: .identity_fault, via, contact}]' \
        <<<"$requests")"
  done
  jq -e --arg host "$derived" --arg port "$teams_port" '[.[] | select(.method == "INVITE")
    | select((.contact // "") | contains($host + ":" + $port) | not)] | length == 0' <<<"$requests" >/dev/null ||
    fail "$what: the INVITE toward Teams does not present a Contact at $derived:$teams_port: $(jq -c \
      '[.[] | select(.method == "INVITE") | .contact]' <<<"$requests")"
  printf '   (%s: %s requests toward Teams, every one with the SBC identity)\n' "$what" "$(jq length <<<"$requests")"
}

call_record() {
  local record=""
  for _ in $(seq 20); do
    record="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$1" '$value | @uri')" | jq -c '.[0] // empty')"
    if [ -n "$record" ]; then
      printf '%s' "$record"
      return 0
    fi
    sleep 0.5
  done
  fail "siphon-pbx kept no record of the call $1"
}

step "a throwaway authority, the SBC certificate for $base and *.$base, and the fake Microsoft's"
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$work/fake/ca.key" -out "$work/fake/ca.pem" -days 2 \
  -subj "/CN=Teams e2e authority" 2>/dev/null
certificate() { # <name> <common name> <subjectAltName>
  openssl req -newkey rsa:2048 -nodes -keyout "$work/fake/$1.key" -out "$work/fake/$1.csr" -subj "/CN=$2" \
    2>/dev/null
  printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth,clientAuth\n' "$3" >"$work/fake/$1.ext"
  openssl x509 -req -in "$work/fake/$1.csr" -CA "$work/fake/ca.pem" -CAkey "$work/fake/ca.key" \
    -CAcreateserial -out "$work/fake/$1.pem" -days 2 -extfile "$work/fake/$1.ext" 2>/dev/null
}
certificate sbc "$base" "DNS:$base,DNS:*.$base"
# The proxy's certificate names the address it is reached at, which is what a verifying SBC checks an
# IP-literal next hop against (RFC 5922 section 7); the second proxy's names another host and nothing else.
certificate microsoft fake-microsoft.example.test "DNS:fake-microsoft.example.test,IP:$microsoft_address"
certificate elsewhere fake-elsewhere.example.test "DNS:fake-elsewhere.example.test"
cp "$work/fake/ca.pem" "$work/teams/microsoft-authority.pem"
cp "$work/fake/sbc.pem" "$work/teams/fullchain.pem"
openssl x509 -in "$work/fake/ca.pem" >>"$work/teams/fullchain.pem"
cp "$work/fake/sbc.key" "$work/teams/privkey.pem"
chmod 644 "$work/teams/"* "$work/fake/"*

step "starting the telephony stack as a Teams SBC: $base on port $teams_port, Microsoft at $microsoft_address"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
# Pulling is its own step with its own exit status, as in telephony.sh, and not quiet: a pull that failed
# unseen used to surface only as a confusing `No such image` when the stack started. A pull can still fail
# for an image that is already here (the registry unreachable for a digest this machine holds), so a failed
# pull is checked image by image rather than swallowed: carrying on only if every image the stack does not
# build is present, and naming the ones that are not.
if ! compose pull --ignore-buildable; then
  # Read before checking, so a configuration that cannot be read fails here rather than reading as "no
  # images to check".
  pulled_images="$(compose config --format json | python3 -c '
import json, sys
for service in json.load(sys.stdin)["services"].values():
    if "build" not in service and service.get("image"):
        print(service["image"])
')" || fail "the pull failed, and the stack's images could not be read to see which are missing"
  [ -n "$pulled_images" ] || fail "the pull failed, and the stack names no image to check"
  missing=()
  while IFS= read -r image; do
    docker image inspect "$image" >/dev/null 2>&1 || missing+=("$image")
  done <<<"$pulled_images"
  [ "${#missing[@]}" -eq 0 ] || fail "could not pull the stack's images, and these are not here: ${missing[*]}"
  echo "the pull failed, but every image the stack does not build is already here; carrying on"
fi
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"
published="$(compose port telephony-net 8080)"
port="${published##*:}"

step "the fake Microsoft proxies, requiring a client certificate from the test authority"
# Labelled into the compose project, so a run that is killed before its trap leaves no proxy behind that
# `compose down --remove-orphans` (and so teardown.sh) cannot find.
proxy_container="$(docker run --detach $(in_the_stack) \
  --label "com.docker.compose.project=$project" --label com.docker.compose.service=teams-fake --volume "$here:/e2e:ro" --volume "$work/fake:/fake:ro" \
  --volume "$work/out:/out" "$python_image" \
  python /e2e/teams_fake.py serve --listen "$microsoft_address:$proxy_port" --log /out/proxy.jsonl \
  --talk 4 --ca /fake/ca.pem --cert /fake/microsoft.pem --key /fake/microsoft.key \
  --busy +15550103 --refuse +15550104 --sbc-fqdn "$base" --teams-port "$teams_port")"
fake_proxy() { # <log name> <port> <certificate name>
  docker run --detach $(in_the_stack) \
    --label "com.docker.compose.project=$project" --label com.docker.compose.service=teams-fake \
    --volume "$here:/e2e:ro" --volume "$work/fake:/fake:ro" --volume "$work/out:/out" "$python_image" \
    python /e2e/teams_fake.py serve --listen "$microsoft_address:$2" --log "/out/$1.jsonl" \
    --talk 4 --sbc-fqdn "$base" --teams-port "$teams_port" --ca /fake/ca.pem --cert "/fake/$3.pem" --key "/fake/$3.key"
}
second_proxy_container="$(fake_proxy proxy2 "$second_proxy_port" elsewhere)"
third_proxy_container="$(fake_proxy proxy3 "$third_proxy_port" microsoft)"

step "an organisation as the derived trunk $derived, 201 bound to the Teams user +15550101"
code=""
for _ in $(seq 60); do
  code="$(compose logs --no-color siphon-pbx | grep -o 'setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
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
  extensions: {first: "201", count: 4, names: ["Alex Morgan", "Sam Carter", "Reception", "Lee Park"]}}}')" >/dev/null
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "office.test"}' >/dev/null
psql_stack "UPDATE tenants SET teams_label = 'office' WHERE id = '$organisation'" >/dev/null
psql_stack "INSERT INTO teams_lines (tenant_id, extension_number, number)
  VALUES ('$organisation', '201', '+15550101'), ('$organisation', '203', '+15550103'),
         ('$organisation', '204', '+15550104')" >/dev/null
api_call PUT /organisation/dialling-plan \
  '{"plan":{"country_code":"1","national_prefix":"1","international_prefix":"011"}}' >/dev/null
carrier_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" '{name: "Loopback carrier",
  direction: "outbound", host: $host, port: 5090, transport: "udp", authentication: "ip",
  source_networks: [$host]}')" | jq -r .id)"
outbound_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "out", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "out"}]
}')")"
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
teams_flow="$(publish_flow '{
  "name": "Teams line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550111"]}},
    {"id": "alex", "position": {"x": 200, "y": 0}, "block": {"type": "ring_extension", "extension": "201", "timeout_secs": 20}},
    {"id": "bye", "position": {"x": 400, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [
    {"from": "inbound", "port": "next", "to": "alex"},
    {"from": "alex", "port": "no_answer", "to": "bye"},
    {"from": "alex", "port": "busy", "to": "bye"},
    {"from": "alex", "port": "unavailable", "to": "bye"}
  ]
}')"
wait_until_connected

step "siphon-sip's OPTIONS probe reaches Microsoft's proxy with the SBC certificate, From $base"
probe=null
for _ in $(seq 90); do
  probe="$(proxy_log '[.[] | select(.event == "request" and .method == "OPTIONS")][0]')"
  [ "$probe" != null ] && break
  sleep 1
done
[ "$probe" != null ] || { docker logs "$proxy_container" >&2; fail "no OPTIONS reached the fake proxy"; }
jq -e --arg base "$base" '.client_certificate == $base' <<<"$probe" >/dev/null ||
  fail "the probe's connection did not present the SBC certificate: $probe"
jq -e --arg base "$base" '.from | test("@?" + ($base | gsub("\\."; "\\.")) + "[>;:]")' <<<"$probe" >/dev/null ||
  fail "the probe is not From the SBC's base FQDN: $probe"
printf '   (%s)\n' "$(jq -r .from <<<"$probe")"

# What the fake Microsoft checks and the certificate does not: the probe names the SBC, not the listener the
# phones use. siphon-sip sends it from the Teams listener only when the gateway row carries probe_listener
# (siphon-sip 1.23.1); before that it left from the default TLS listener and Microsoft refused it (cause 63).
# The precondition that makes the check below mean something: the phones' hop is the first TLS listener and
# advertises an address of its own, as in a host-namespace deploy. Without it the default TLS identity would
# be the Teams listener's and a probe would pass with or without probe_listener.
step "the phones' TLS hop is the first TLS listener and advertises something other than $base"
rendered="$(docker run --rm --volume "${project}_siphon-sip-config:/rendered:ro" "$python_image" cat /rendered/siphon.yaml)" ||
  fail "could not read siphon-sip's rendered configuration"
hop="$(grep -A3 -m1 '0.0.0.0:5062' <<<"$rendered")" ||
  fail "the rendered configuration has no TLS hop on 0.0.0.0:5062"
grep -q 'advertise:.*:5061' <<<"$hop" || fail "the TLS hop advertises nothing: $hop"
grep -q "$base" <<<"$hop" && fail "the TLS hop advertises the SBC FQDN: $hop"

step "the probe is accepted: its Contact and Via name $base, not a bare address"
jq -e '.refused == null' <<<"$probe" >/dev/null ||
  fail "Microsoft refused the probe: $probe"
jq -e --arg base "$base" '(.contact | test("^<?sips?:([^@>]*@)?" + ($base | gsub("\\."; "\\.")) + "[:;>]")) and (.via | test(" " + ($base | gsub("\\."; "\\.")) + "[:;]"))' \
  <<<"$probe" >/dev/null || fail "the probe's Contact and Via do not both name $base: $probe"
[ "$(proxy_log '[.[] | select(.event == "request" and .method == "OPTIONS" and .refused != null)] | length')" = 0 ] ||
  fail "a probe was refused for naming something other than $base: $(proxy_log '[.[] | select(.refused != null)]')"

step "the Teams listener serves the SBC certificate for the derived trunk and the base, and answers OPTIONS"
for name in "$derived" "$base"; do
  teams_user "options-$name" --source "$microsoft_address" --sni "$name" --options-only
  result "options-$name" '.' | jq -e '.handshake == "verified" and .options == 200' >/dev/null ||
    fail "the Teams listener for $name: $(result "options-$name" .)"
done
# The control: a name the certificate does not cover. Whatever the listener serves for it, a client
# verifying the name cannot complete the handshake — so the two above verified because of the names.
docker run --rm $(in_the_stack) --volume "$here:/e2e:ro" --volume "$work/fake:/fake:ro" \
  --volume "$work/out:/out" "$python_image" \
  python /e2e/teams_fake.py call --target "$stack_address:$teams_port" --source "$microsoft_address" \
  --sni other.example.invalid --options-only --ca /fake/ca.pem --cert /fake/microsoft.pem \
  --key /fake/microsoft.key --result /out/options-other.json >"$work/fake-options-other.log" 2>&1 || true
[[ "$(result options-other .handshake)" == \"refused* ]] ||
  fail "a name the SBC certificate does not cover was verified: $(result options-other .)"

step "a ring of a Teams user and a phone validates, as Teams users alone and phones alone do"
group() { jq -cn --arg name "$1" --argjson members "$2" '{
  name: $name,
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550120"]}},
    {id: "group", position: {x: 200, y: 0}, block: {type: "ring_group", extensions: $members,
      strategy: "all", timeout_secs: 20}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "group"},
    {from: "group", port: "no_answer", to: "bye"},
    {from: "group", port: "busy", to: "bye"},
    {from: "group", port: "unavailable", to: "bye"}
  ]}'; }
# The control that the validator is reading these drafts at all: a member that does not exist is refused.
unknown="$(draft_issues "$(group Unknown '["201", "299"]')")"
jq -e 'map(select(.severity == "error" and .node == "group")) | length >= 1' <<<"$unknown" >/dev/null ||
  fail "a ring naming an extension that does not exist was not refused: $unknown"
for members in '["201", "202"]' '["201", "203"]' '["202"]'; do
  # A flow's name is unique in its organisation, so each draft is named by its members.
  issues="$(draft_issues "$(group "Group $members" "$members")")"
  [ "$issues" = "[]" ] || fail "the ring group $members does not validate: $issues"
done

step "a Teams user calls a colleague: the phone answers, and every Contact they are shown names $derived"
password_202="$(api_call POST /extensions/202/credential | jq -r .password)"
cp "$here/register_uac.xml" "$work/scenarios/register_uac.xml"
printf 'SEQUENTIAL\noffice.test;202;r%s\n' "$(date +%s%N)" >"$work/scenarios/register.csv"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/register_uac.xml -inf /scenarios/register.csv -au 202 -ap "$password_202" \
  -m 1 -timeout 30s -i "$stack_address" -p 5081 "$stack_address:5060" >"$work/sipp-register-202.log" 2>&1 ||
  fail "202 did not register"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
phone_container="$(docker run --detach $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_uas.xml -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6081 \
  -m 1 -timeout 120s)"
colleague_call="teams-colleague-$run@fake.invalid"
engine_before="$(engine_log | wc -l)"
teams_user colleague --source "$microsoft_address" --sni "$derived" --call-id "$colleague_call" \
  --request-uri "sip:202@$derived" --caller +15550101 --asserted +15550101 --talk 3 \
  --refer-to "sip:203@$derived"
status="$(timeout 60 docker wait "$phone_container" 2>/dev/null || echo "did not finish")"
docker logs "$phone_container" >"$work/sipp-phone-202.log" 2>&1 || true
docker rm --force "$phone_container" >/dev/null 2>&1 || true
phone_container=""
[ "$status" = 0 ] || { tail -n 30 "$work/sipp-phone-202.log" >&2; fail "the colleague's phone failed its checks"; }
result colleague '.' | jq -e '.final == 200' >/dev/null ||
  fail "the Teams user's call to a colleague was not answered: $(result colleague .)"
# The host is the derived trunk and the port the Teams listener's own: that port is the carrier trunk's
# -SIPSignalingPort, which is where Microsoft sends what follows in the dialog.
result colleague '.' | jq -e --arg host "$derived" --arg port "$teams_port" \
  '(.contacts | length) >= 2 and (.contacts | map(.status) | index(200) != null)
   and all(.contacts[]; .host == $host and (.contact | contains($host + ":" + $port)))' >/dev/null ||
  fail "a Contact the Teams user was shown does not name $derived:$teams_port: $(result colleague .contacts)"
record="$(call_record "$colleague_call")"
jq -e '.caller_extension == "201"' <<<"$record" >/dev/null ||
  fail "the call from the Teams user was not recorded as 201's: $record"
legs="$(legs_since "$engine_before")"
teams_in="$(leg_field "$legs" near packets_in)"
teams_dropped="$(leg_field "$legs" near packets_dropped)"
[ -n "$teams_in" ] && [ "$teams_in" -gt 0 ] && [ "$teams_dropped" = 0 ] ||
  fail "the engine did not take the Teams user's SRTP: $legs"
printf '   (Teams leg: %s packets in, %s refused; the phone sends none, so this is one way)\n' \
  "$teams_in" "$teams_dropped"

step "a Teams user presses transfer: their REFER is declined at once, not left to the deadline"
result colleague '.refer' | jq -e '.status == 603 and .reason == "Transfer Not Available"
  and .milliseconds < 2000' >/dev/null ||
  fail "the Teams user's transfer was not declined at once by siphon-pbx: $(result colleague .refer)"
printf '   (%s)\n' "$(result colleague .refer)"

step "a Teams user calls out: the organisation's outbound flow and trunk, SRTP to Teams, plain to the carrier"
cp "$here/carrier_uas.xml" "$work/scenarios/carrier_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
carrier_container="$(docker run --detach $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_uas.xml -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 \
  -m 10 -timeout 120s)"
out_call="teams-out-$run@fake.invalid"
engine_before="$(engine_log | wc -l)"
teams_user out --source "$microsoft_address" --sni "$derived" --call-id "$out_call" \
  --request-uri "sip:+15550199@$derived" --caller +15550101 --asserted +15550101 --talk 4
docker logs "$carrier_container" >"$work/sipp-carrier.log" 2>&1 || true
result out '.' | jq -e --arg host "$derived" --arg port "$teams_port" '.final == 200
  and all(.contacts[]; .host == $host and (.contact | contains($host + ":" + $port)))' >/dev/null ||
  fail "the Teams user's call out: $(result out .)"
result out '.media' | jq -e '.authenticated > 0' >/dev/null ||
  fail "no SRTP from the engine authenticated at the Teams user: $(result out .media)"
record="$(call_record "$out_call")"
jq -e --arg flow "$outbound_flow" '.caller_extension == "201" and .flow_id == $flow
  and .dialled_number == "+15550199"' <<<"$record" >/dev/null ||
  fail "the Teams user's call out was recorded as $record"
legs="$(legs_since "$engine_before")"
teams_in="$(leg_field "$legs" near packets_in)"
teams_dropped="$(leg_field "$legs" near packets_dropped)"
carrier_out="$(leg_field "$legs" far packets_out)"
[ -n "$teams_in" ] && [ "$teams_in" -gt 0 ] && [ "$teams_dropped" = 0 ] && [ "${carrier_out:-0}" -gt 0 ] ||
  fail "the Teams user's audio did not reach the carrier: $legs"
printf '   (Teams sent %s, the engine refused %s and sent the carrier %s; %s of the engine'"'"'s SRTP authenticated)\n' \
  "$teams_in" "$teams_dropped" "$carrier_out" "$(result out .media.authenticated)"

step "an unbound Teams number is refused 404, and nothing is sent to the carrier"
invites_before="$(grep -c 'INVITE sip' "$work/sipp-carrier.log" || true)"
teams_user unbound --source "$microsoft_address" --sni "$derived" \
  --request-uri "sip:+15550199@$derived" --caller +15550177 --asserted +15550177
[ "$(result unbound .final)" = 404 ] || fail "an unbound Teams number got $(result unbound .)"
sleep 1
docker logs "$carrier_container" >"$work/sipp-carrier.log" 2>&1 || true
[ "$(grep -c 'INVITE sip' "$work/sipp-carrier.log" || true)" = "$invites_before" ] ||
  fail "an unbound Teams number's call reached the carrier"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""

step "a derived trunk no organisation has is refused 404"
teams_user unknown --source "$microsoft_address" --sni "$derived" \
  --request-uri "sip:202@branch.$base" --caller +15550101 --asserted +15550101
[ "$(result unknown .final)" = 404 ] || fail "an unknown derived trunk got $(result unknown .)"

step "the same INVITE that rang the colleague, from outside Microsoft's networks: no final response"
teams_user stranger --source "$stranger_address" --sni "$derived" --wait 8 \
  --request-uri "sip:202@$derived" --caller +15550101 --asserted +15550101
[ "$(result stranger .final)" = null ] ||
  fail "an INVITE from outside Microsoft's networks was answered: $(result stranger .)"

step "a call to the extension bound to Teams reaches Microsoft as the Teams user, presenting $derived"
cp "$here/invite_to_teams_uac.xml" "$work/scenarios/invite_to_teams_uac.xml"
to_teams_call="to-teams-$run@example.invalid"
direct_mark="$(identity_mark)"
engine_before="$(engine_log | wc -l)"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_to_teams_uac.xml -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550111 -cid_str "$to_teams_call" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$to_teams_call.log" 2>&1 ||
  { tail -n 30 "$work/sipp-$to_teams_call.log" >&2; fail "the call to the Teams-bound extension was not answered"; }
invite="$(proxy_log '[.[] | select(.event == "request" and .method == "INVITE")][0]')"
[ "$invite" != null ] || fail "no INVITE reached the fake proxy"
jq -e --arg proxy "$microsoft_address" '.uri == ("sip:+15550101@" + $proxy + ";user=phone")' <<<"$invite" \
  >/dev/null || fail "the INVITE to Teams was sent to $(jq -r .uri <<<"$invite")"
# The port too: Microsoft sends the rest of the dialog to the Contact, and the Teams port is the one it
# reaches this SBC on.
jq -e --arg host "$derived" --arg port "$teams_port" '.contact | contains($host + ":" + $port)' <<<"$invite" \
  >/dev/null || fail "the INVITE to Teams presents the Contact $(jq -r .contact <<<"$invite")"
jq -e --arg base "$base" '.client_certificate == $base' <<<"$invite" >/dev/null ||
  fail "the INVITE to Teams came over a connection without the SBC certificate: $invite"
jq -e '.sdp.transport == "RTP/SAVP" and .sdp.suite == "AES_CM_128_HMAC_SHA1_80" and (.sdp.inline | length) > 0' \
  <<<"$invite" >/dev/null || fail "the INVITE to Teams did not offer SDES-SRTP: $(jq -c .sdp <<<"$invite")"
jq -e '.p_asserted_identity | test("sip:\\+15550142@")' <<<"$invite" >/dev/null ||
  fail "the INVITE to Teams does not assert the caller: $(jq -r .p_asserted_identity <<<"$invite")"
media=null
for _ in $(seq 15); do
  media="$(proxy_log '[.[] | select(.event == "media")][0]')"
  [ "$media" != null ] && break
  sleep 1
done
jq -e '.authenticated > 0 and .sent > 0' <<<"$media" >/dev/null ||
  fail "SRTP did not flow between the engine and the Teams user: $media"
legs="$(legs_since "$engine_before")"
teams_in="$(leg_field "$legs" far packets_in)"
teams_dropped="$(leg_field "$legs" far packets_dropped)"
caller_out="$(leg_field "$legs" near packets_out)"
[ -n "$teams_in" ] && [ "$teams_in" -gt 0 ] && [ "$teams_dropped" = 0 ] && [ "${caller_out:-0}" -gt 0 ] ||
  fail "the Teams user's audio did not reach the caller: $legs"
printf '   (Teams received %s SRTP packets that authenticated, sent %s; the caller received %s)\n' \
  "$(jq -r .authenticated <<<"$media")" "$teams_in" "$caller_out"
record="$(call_record "$to_teams_call")"
jq -e --arg flow "$teams_flow" '.flow_id == $flow and .outcome.outcome == "answered" and .outcome.by == "201"' \
  <<<"$record" >/dev/null || fail "the call to the Teams user was recorded as $record"
assert_identity "a direct dial to an extension bound to Teams" "$direct_mark"

step "a queue offers its caller to an agent bound to Teams in Teams, never at the agent's desk"
# The agent has no phone registered here — that is what being bound to Teams means — so this also proves
# the queue counts them as reachable rather than reading them as switched off and offering nobody.
prompt_id="$(curl --silent --show-error --fail-with-body --cookie "$office_cookies" \
  --cookie-jar "$office_cookies" --resolve "office.test:$port:$stack_address" \
  --header "x-requested-with: siphon-pbx" --header "content-type: audio/wav" \
  --data-binary "@$here/prompt.wav" "http://office.test:$port/api/v1/prompts?name=Hold" | jq -r .id)"
[ -n "$prompt_id" ] && [ "$prompt_id" != null ] || fail "the hold music was not uploaded"
queue="$(api_call POST /queues "$(jq -cn --arg music "$prompt_id" '{
  name: "Teams agents", strategy: "ring_all", max_wait_secs: 30, join_when_empty: true,
  leave_when_empty: false, hold_music: $music, agent_ring_secs: 20, agent_retry_secs: 1,
  wrap_up_secs: 0, members: [{extension: "201", priority: 1}]}')" | jq -r .id)"
[ -n "$queue" ] && [ "$queue" != null ] || fail "the queue was not created"
queue_flow="$(publish_flow "$(jq -cn --arg queue "$queue" '{
  name: "Teams queue line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550140"]}},
    {id: "line", position: {x: 200, y: 0}, block: {type: "queue", queue: $queue}},
    {id: "gave-up", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [{from: "inbound", port: "next", to: "line"}, {from: "line", port: "failover", to: "gave-up"}]
}')")"
invites_before="$(proxy_log '[.[] | select(.event == "request" and .method == "INVITE")] | length')"
queue_mark="$(identity_mark)"
queue_call="queue-to-teams-$run@example.invalid"
# The queue block answers the caller for its hold music, so the agent who picks up is bridged onto that
# answer with a re-INVITE: the caller's scenario has to take one, which the prompt-then-ring caller does.
cp "$here/invite_prompt_then_ring_uac.xml" "$work/scenarios/invite_prompt_then_ring_uac.xml"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550140 -cid_str "$queue_call" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$queue_call.log" 2>&1 ||
  { tail -n 30 "$work/sipp-$queue_call.log" >&2; fail "the queued call was not answered"; }
offer="$(proxy_log "[.[] | select(.event == \"request\" and .method == \"INVITE\")][$invites_before]")"
[ "$offer" != null ] || fail "the queue's offer did not reach Microsoft: $(proxy_log .)"
jq -e --arg proxy "$microsoft_address" --arg host "$derived" --arg port "$teams_port" \
  '.uri == ("sip:+15550101@" + $proxy + ";user=phone") and (.contact | contains($host + ":" + $port))' \
  <<<"$offer" >/dev/null || fail "the queue's offer to the Teams agent was $offer"
# The caller was answered for the hold music, so the agent is rung by a bridging dial, whose legs go out
# without SDP unless told otherwise; Direct Routing takes no INVITE without one, so the offer is early: the
# INVITE itself carries SDES-SRTP.
jq -e '.sdp.transport == "RTP/SAVP" and .sdp.suite == "AES_CM_128_HMAC_SHA1_80" and (.sdp.inline | length) > 0' \
  <<<"$offer" >/dev/null || fail "the queue's offer to Teams was not an early SDES-SRTP offer: $(jq -c .sdp <<<"$offer")"
record="$(call_record "$queue_call")"
jq -e --arg flow "$queue_flow" '.flow_id == $flow and .outcome.outcome == "answered" and .outcome.by == "201"
  and (.legs | length) == 1 and .legs[0].extension_number == "201"' <<<"$record" >/dev/null ||
  fail "the queued call answered in Teams was kept as $record"
assert_identity "a queue's offer to an agent bound to Teams" "$queue_mark"

# invites_for <log name> <number>: the INVITEs one fake proxy received for one Teams user, as an array.
invites_for() {
  local found
  found="$(proxy_log_of "$1" "[.[] | select(.event == \"request\" and .method == \"INVITE\"
    and (.uri | startswith(\"sip:$2@\")))]")"
  [ "$found" = null ] && found='[]'
  printf '%s' "$found"
}
prompt_then_teams() { jq -cn --arg prompt "$prompt_id" --arg number "$1" --arg extension "$2" '{
  name: ("Teams after a prompt " + $extension),
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "teams", position: {x: 400, y: 0}, block: {type: "ring_extension", extension: $extension, timeout_secs: 15}},
    {id: "bye", position: {x: 600, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "teams"},
    {from: "teams", port: "no_answer", to: "bye"},
    {from: "teams", port: "busy", to: "bye"},
    {from: "teams", port: "unavailable", to: "bye"}
  ]}'; }

step "a Teams user rung after a prompt declines: offered early, and not rung again through another proxy"
declined_flow="$(publish_flow "$(prompt_then_teams +15550130 203)")"
declined_call="teams-declined-$run@example.invalid"
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
# The caller is answered for the greeting, hears the ring, and is hung up on when the ring ends busy. A
# re-ring through another proxy that answered would bridge the caller with a re-INVITE this scenario does not
# take, so it would fail here as well as below.
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550130 -cid_str "$declined_call" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$declined_call.log" 2>&1 ||
  { tail -n 30 "$work/sipp-$declined_call.log" >&2; fail "the call whose Teams user declined did not end as it should"; }
first="$(invites_for proxy +15550103)"
jq -e 'length == 1 and (.[0].sdp.transport == "RTP/SAVP") and (.[0].sdp.inline | length) > 0' <<<"$first" \
  >/dev/null || fail "the first proxy was not offered the declining Teams user once, early, in SRTP: $first"
for later in proxy2 proxy3; do
  again="$(invites_for "$later" +15550103)"
  [ "$again" = '[]' ] || fail "the Teams user who declined was rung again through $later: $again"
done
record="$(call_record "$declined_call")"
jq -e --arg flow "$declined_flow" '.flow_id == $flow and .outcome.outcome != "answered"' <<<"$record" >/dev/null ||
  fail "the declined Teams call was kept as $record"

step "a Teams user rung after a prompt through a proxy that reached nobody fails over, past one that fails verification"
failover_flow="$(publish_flow "$(prompt_then_teams +15550131 204)")"
failover_call="teams-failover-$run@example.invalid"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550131 -cid_str "$failover_call" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$failover_call.log" 2>&1 ||
  { tail -n 30 "$work/sipp-$failover_call.log" >&2; fail "the call that should have failed over was not bridged"; }
refused="$(invites_for proxy +15550104)"
jq -e 'length == 1' <<<"$refused" >/dev/null || fail "the first proxy did not see the failover call once: $refused"
reached="$(invites_for proxy3 +15550104)"
jq -e 'length == 1 and (.[0].sdp.transport == "RTP/SAVP") and (.[0].sdp.inline | length) > 0' <<<"$reached" \
  >/dev/null || fail "the third proxy was not offered the Teams user early in SRTP: $reached"
# The second proxy's certificate names another host: verified, every connection to it is refused at the
# handshake (its own probes included), so no request of any kind ever reaches it.
[ "$(proxy_log_of proxy2 '[.[] | select(.event == "request")] | length')" = 0 ] ||
  [ "$(proxy_log_of proxy2 '[.[] | select(.event == "request")] | length')" = null ] ||
  fail "a request reached the proxy whose certificate names another host: $(proxy_log_of proxy2 .)"
[ "$(proxy_log_of proxy2 '[.[] | select(.event == "handshake_refused")] | length')" -ge 1 ] 2>/dev/null ||
  fail "nothing tried the proxy whose certificate names another host, so its silence proves nothing: $(proxy_log_of proxy2 .)"
[ "$(proxy_log_of proxy3 '[.[] | select(.event == "request" and .method == "OPTIONS")] | length')" -ge 1 ] \
  2>/dev/null || fail "the third proxy, whose certificate is good, was never probed: $(proxy_log_of proxy3 .)"
record="$(call_record "$failover_call")"
jq -e --arg flow "$failover_flow" '.flow_id == $flow and .outcome.outcome == "answered" and .outcome.by == "204"' \
  <<<"$record" >/dev/null || fail "the call answered through the third proxy was kept as $record"
printf '   (first proxy %s INVITE, second refused at the handshake %s times, third answered)\n' \
  "$(jq length <<<"$refused")" "$(proxy_log_of proxy2 '[.[] | select(.event == "handshake_refused")] | length')"

# ── The rest of the ways a call reaches a Teams user. Each is a call whose every request toward Microsoft
# (INVITE, ACK, BYE) must carry the SBC's identity, which on the host-namespace layout above is only so if
# siphon-sip pins the Teams gateway's calls to the Teams listener (the gateway rows' `listener`).
cp "$here/invite_to_teams_uac.xml" "$work/scenarios/invite_to_teams_uac.xml"
# carrier_to_teams <name> <number>: the carrier caller of the Teams step above, whose flow rings the Teams user
# some other way; it talks and hangs up, so the BYE toward Teams is the one siphon-sip sends for it.
carrier_to_teams() {
  local call="teams-$1-$run@example.invalid"
  docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_to_teams_uac.xml -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
    -s "$2" -cid_str "$call" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
    >"$work/sipp-$call.log" 2>&1 ||
    { tail -n 30 "$work/sipp-$call.log" >&2; fail "the call whose Teams user is rung by $1 was not answered"; }
}

step "a ring group with a Teams user in it rings Microsoft as the SBC, ACK and BYE included"
group_flow="$(publish_flow "$(jq -cn '{
  name: "Teams in a ring group",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550151"]}},
    {id: "group", position: {x: 200, y: 0}, block: {type: "ring_group", extensions: ["201", "202"],
      strategy: "all", timeout_secs: 20}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "group"},
    {from: "group", port: "no_answer", to: "bye"},
    {from: "group", port: "busy", to: "bye"},
    {from: "group", port: "unavailable", to: "bye"}
  ]}')")"
group_mark="$(identity_mark)"
carrier_to_teams ring-group +15550151
record="$(call_record "teams-ring-group-$run@example.invalid")"
jq -e --arg flow "$group_flow" '.flow_id == $flow and .outcome.outcome == "answered" and .outcome.by == "201"' \
  <<<"$record" >/dev/null || fail "the ring group's call was kept as $record"
assert_identity "a ring group with a Teams user in it" "$group_mark"

step "a call forwarded to a Teams user rings Microsoft as the SBC, ACK and BYE included"
forward_flow="$(publish_flow "$(jq -cn '{
  name: "Forward to Teams",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550152"]}},
    {id: "forward", position: {x: 200, y: 0}, block: {type: "divert",
      target: {to: "extension", extension: "201"}, reason: "unconditional", ring_secs: 20}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "forward"},
    {from: "forward", port: "no_answer", to: "bye"},
    {from: "forward", port: "busy", to: "bye"},
    {from: "forward", port: "unavailable", to: "bye"}
  ]}')")"
forward_mark="$(identity_mark)"
carrier_to_teams forward +15550152
record="$(call_record "teams-forward-$run@example.invalid")"
jq -e --arg flow "$forward_flow" '.flow_id == $flow' <<<"$record" >/dev/null ||
  fail "the forwarded call was kept as $record"
assert_identity "a call forwarded to a Teams user" "$forward_mark"

step "a call transferred to a Teams user rings Microsoft as the SBC, ACK and BYE included"
# Three parties, as telephony.sh's transfer step: a carrier caller that stays, a registered phone that
# answers and REFERs, and the Teams user the REFER names, rung by the transfer itself.
sipp_network() { in_the_stack; }
phone_passed() { # <container> <what the phone was there to check>
  local status
  status="$(timeout 60 docker wait "$1" 2>/dev/null || echo "did not finish")"
  if [ "$status" != 0 ]; then
    docker logs "$1" 2>&1 | tail -n 40 >&2 || true
    docker rm --force "$1" >/dev/null 2>&1 || true
    fail "a rung phone failed its own checks (exit: $status): $2"
  fi
}
transfer_from="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$transfer_from" ] || fail "no numeric extension to derive the transferring phone's from"
api_call POST /extensions "$(jq -cn --arg number "$transfer_from" \
  '{number: $number, name: ("Transfer " + $number), voicemail: false}')" >/dev/null
transfer_password="$(api_call POST "/extensions/$transfer_from/credential" | jq -r .password)"
cp "$here/register_uac.xml" "$work/scenarios/register_uac.xml"
printf 'SEQUENTIAL\n%s;%s;r%s\n' office.test "$transfer_from" "$(date +%s%N)" >"$work/scenarios/register.csv"
mkdir "$work/register-trace"
chmod 777 "$work/register-trace"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" \
  --volume "$work/register-trace:/trace" --workdir /trace "$sipp_image" \
  -sf /scenarios/register_uac.xml -inf /scenarios/register.csv -au "$transfer_from" -ap "$transfer_password" \
  -m 1 -timeout 30s -i "$stack_address" -p 5100 "$stack_address:5060" \
  -trace_msg -message_file /trace/messages.log >"$work/sipp-register-$transfer_from.log" 2>&1 || {
  cat "$work/register-trace/messages.log" >>"$work/sipp-register-$transfer_from.log" 2>/dev/null || true
  tail -n 40 "$work/sipp-register-$transfer_from.log" >&2
  fail "the transferring phone did not register"
}
transfer_flow="$(publish_flow "$(jq -cn --arg extension "$transfer_from" '{
  name: "Transfer line to Teams",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550153"]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension",
      extension: $extension, timeout_secs: 30}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]}')")"
cp "$here/invite_transferred_uac.xml" "$work/scenarios/invite_transferred_uac.xml"
sed -e "s#REFER_TARGET#sip:201@office.test#" -e 's#EXPECTED_SIPFRAG#SIP/2\\.0 200#' \
  "$here/phone_transfers_uas.xml" >"$work/scenarios/phone_transfers_to_teams_uas.xml"
transferor_container="$(docker run --detach $(in_the_stack) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_transfers_to_teams_uas.xml \
  -i "$stack_address" -p 5100 -mi "$stack_address" -mp 6170 -m 1 -timeout 180s)"
transfer_mark="$(identity_mark)"
transfer_call="teams-transfer-$run@example.invalid"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml -i "$stack_address" -p 5102 -mi "$stack_address" -mp 6178 \
  -s +15550153 -cid_str "$transfer_call" -m 1 -timeout 180s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$transfer_call.log" 2>&1 || {
  tail -n 40 "$work/sipp-$transfer_call.log" >&2
  docker logs "$transferor_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$transferor_container" >/dev/null 2>&1 || true
  fail "the party that stays on a call transferred to a Teams user was not moved onto the Teams user"
}
phone_passed "$transferor_container" "the phone that transferred its call to a Teams user"
docker rm --force "$transferor_container" >/dev/null 2>&1 || true
assert_identity "a call transferred to a Teams user" "$transfer_mark"
# And the audio crossed after the re-INVITE that moved the caller onto the Teams user, both ways. The
# leg the transfer placed is its own engine call, named by the Call-ID of the INVITE Microsoft got: the
# fake proves the SRTP half (it sent, and what it received authenticated), and that engine call's per-leg
# summary proves the carrier half, each leg having taken media in and sent it out.
transfer_leg="$(jq -r . <<<"$(proxy_log "[.[] | select(.event == \"request\" and .method != \"OPTIONS\")]
  [$transfer_mark:] | map(select(.method == \"INVITE\"))[0].call_id")")"
[ -n "$transfer_leg" ] && [ "$transfer_leg" != null ] || fail "no INVITE to Teams for the transferred call"
transfer_media=null
for _ in $(seq 15); do
  transfer_media="$(proxy_log "[.[] | select(.event == \"media\" and .call_id == \"$transfer_leg\")][0]")"
  [ "$transfer_media" != null ] && break
  sleep 1
done
jq -e '.authenticated > 0 and .sent > 0' <<<"$transfer_media" >/dev/null ||
  fail "SRTP did not flow both ways between the engine and the Teams user a call was transferred to: \
$transfer_media"
transfer_legs=""
for _ in $(seq 30); do
  transfer_legs="$(engine_log | grep -F "call_id=$transfer_leg " | grep -E 'leg="(near|far)"' || true)"
  [[ "$transfer_legs" == *leg=\"far\"* ]] && break
  sleep 1
done
for transfer_side in near far; do
  for counter in packets_in packets_out; do
    value="$(leg_field "$transfer_legs" "$transfer_side" "$counter")"
    [ -n "$value" ] && [ "$value" -gt 0 ] ||
      fail "the transferred call's $transfer_side leg has $counter ${value:-missing}: $transfer_legs"
  done
done
printf '   (Teams sent %s and authenticated %s; the engine legs: near in %s out %s, far in %s out %s)\n' \
  "$(jq -r .sent <<<"$transfer_media")" "$(jq -r .authenticated <<<"$transfer_media")" \
  "$(leg_field "$transfer_legs" near packets_in)" "$(leg_field "$transfer_legs" near packets_out)" \
  "$(leg_field "$transfer_legs" far packets_in)" "$(leg_field "$transfer_legs" far packets_out)"

step "a call placed through the API reaches a Teams user as the SBC, ACK and BYE included"
# The extension takes the placed call: it is rung first and the number once it answers. A Teams-bound
# extension is rung through Microsoft; the carrier is the number's far end, and ends the call from the
# console, which is the BYE both legs wait for.
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
carrier_container="$(docker run --detach $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 \
  -m 10 -timeout 120s)"
originate_token="$(api_call POST /tokens '{"name": "Backend", "scopes": ["calls:originate"]}' | jq -r .token)"
[ -n "$originate_token" ] && [ "$originate_token" != null ] || fail "no token that may place calls was issued"
originate_mark="$(identity_mark)"
placed="$(curl --silent --show-error --resolve "office.test:$port:$stack_address" \
  --header "authorization: Bearer $originate_token" --header "content-type: application/json" \
  --data '{"to": "+15550118", "destination": {"extension": "201"}}' \
  --write-out '\n%{http_code}' "http://office.test:$port/api/v1/calls")"
[ "$(tail -n 1 <<<"$placed")" = 202 ] || fail "the call to a Teams user was not accepted: $placed"
placed_live=""
for _ in $(seq 60); do
  placed_live="$(api_call GET /calls/live |
    jq -c 'first(.calls[] | select(.direction == "outbound" and .dialled_number == "+15550118")) // empty')"
  [ -n "$placed_live" ] && break
  sleep 0.5
done
[ -n "$placed_live" ] || {
  api_call GET /calls/live >&2 || true
  docker logs "$carrier_container" 2>&1 | tail -n 30 >&2 || true
  fail "the call placed to a Teams user is not among the organisation's live calls"
}
api_call POST "/calls/live/$(jq -rn --arg id "$(jq -r .id <<<"$placed_live")" '$id | @uri')/hang-up" >/dev/null ||
  fail "the call placed to a Teams user was not ended through the API"
assert_identity "a call placed through the API to a Teams user" "$originate_mark"

step "a voice bot's warm transfer consults a Teams user as the SBC with an early offer, and joins the caller"
# The bot asks for `support`, which is extension 201, bound to the Teams user +15550101. The consult is placed
# to Microsoft with an offer the engine makes itself: the fake refuses an INVITE without SDP, as Direct Routing
# does, so the consult reaching the Teams user at all is the proof. The stub bot plays both roles (the caller's
# bot holding its transfer open, the consult's bot that hears the Teams user and accepts), as in telephony.sh.
BOT_PORT=9101
bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
bot_stored="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$stack_address:$BOT_PORT/stream" \
  --arg secret "$bot_secret" '{name: "Assistant", endpoint: $endpoint, secret: $secret}')")"
bot_id="$(jq -r .id <<<"$bot_stored")"
[ -n "$bot_id" ] && [ "$bot_id" != null ] || fail "the voice bot was not configured: $bot_stored"
api_call PUT /settings/transfer-destinations '{
  "destinations": [{"name": "support", "description": "Problems with something already bought",
    "target": {"extension": "201"}, "modes": ["cold", "warm"]}],
  "allow_any_number": false}' | jq -e '(.destinations | length) == 1' >/dev/null ||
  fail "the organisation's transfer destinations were not set"
publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Bot that consults Teams",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550154"]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to support if they ask.", max_secs: 60}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]}')" >/dev/null
bot_container="$(docker run --detach $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 2 --consult accept \
  --transfer '[{"destination": "support", "mode": "warm", "summary": "wants to change an order"}]')"
listening=""
for _ in $(seq 40); do
  if [ "$(docker logs "$bot_container" 2>&1 | grep -c -F "is listening on" || true)" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
consult_mark="$(identity_mark)"
consult_call="teams-consult-$run@example.invalid"
docker run --rm $(in_the_stack) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml -i "$stack_address" -p 5104 -mi "$stack_address" -mp 6182 \
  -s +15550154 -cid_str "$consult_call" -m 1 -timeout 120s -timeout_error "$stack_address:5060" \
  >"$work/sipp-$consult_call.log" 2>&1 || {
  tail -n 40 "$work/sipp-$consult_call.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  proxy_log '[.[] | select(.event == "delayed_offer_refused")]' >&2 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer to a Teams user did not join the caller to them"
}
timeout 120 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$consult_call.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
seen="$(sed -n 's/^served: //p' "$work/bot-$consult_call.log" | jq -s -c .)"
# The consult's bot heard the Teams user (the fake talks SRTP for four seconds) and accepted on a session of
# its own; the caller's bot was told the transfer completed.
if ! jq -e '[.[] | select(.consult == true)] | length == 1 and (.[0] | .brief.kind == "consult"
  and .report == {outcome: "accept"} and .audio_frames_in > 25)' <<<"$seen" >/dev/null; then
  # What the engine carried on the consult leg: whether the Teams user's SRTP arrived, and was refused or
  # passed on, is what tells a fault in the engine from one in the fake.
  consult_leg="$(jq -r '[.[] | select(.consult == true)][0].call_id // empty' <<<"$seen")"
  sleep 2
  [ -n "$consult_leg" ] && engine_log | grep -F "call_id=$consult_leg " | grep -F 'siphon_rtp::cdr' >&2
  fail "the consult's bot did not hear and accept the Teams user: $seen"
fi
jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1
  and (.[0] | .transfers[0].body == {outcome: "completed"})' <<<"$seen" >/dev/null ||
  fail "the caller's bot was not told its warm transfer to a Teams user completed: $seen"
record="$(call_record "$consult_call")"
jq -e '.outcome == {outcome: "transferred", to: "support", mode: "warm"}
  and (.legs | any(.extension_number == "201"))' <<<"$record" >/dev/null ||
  fail "the call a bot transferred warm to a Teams user was kept as $record"
# The consult's INVITE carried an offer: it was answered, and the fake refused none of this call's INVITEs.
jq -e '[.[] | select(.event == "delayed_offer_refused")] | length == 0' <<<"$(proxy_log '.')" >/dev/null ||
  fail "an INVITE without SDP reached Microsoft's proxy: $(proxy_log '[.[] | select(.event == "delayed_offer_refused")]')"
assert_identity "a voice bot's consult to a Teams user" "$consult_mark"

step "all Teams steps passed"
