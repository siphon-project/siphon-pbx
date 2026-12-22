#!/usr/bin/env bash
# siphon-pbx as a WhatsApp Business Calling endpoint, end to end against the real stack.
#
# A fake Meta (whatsapp_fake.py, Python standard library plus srtp.py) is a WhatsApp user calling a business
# number: a TLS connection to the deployment's public SIP TLS listener (Caddy on 5061, behind which siphon-sip
# reads the PROXY header, so it sees the caller's own address), an INVITE with SDES-SRTP and Opus, and real
# SRTP carrying valid Opus packets both ways. The stack runs telephony + TLS + docker-compose.whatsapp.yml,
# with Meta's networks set to the range the stack's own containers get their addresses from (the fake shares
# the media engine's namespace, so that is where it calls from) and a stranger on an address of the stack's
# network outside it. The organisation's phones are real SRTP phones (desk_phone.py, whatsapp_phone.py)
# registered over TLS: SIPp cannot carry SRTP, and audio at the phone is half of what this proves. It asserts:
#
#   a  a bound number whose flow rings a G.711 extension   answered; the phone is offered SDES-SRTP without
#                                   Opus; SRTP that authenticates reaches the fake (Opus, payload type 111)
#                                   and the phone (G.711), and the engine counts packets both ways with
#                                   none dropped; the call is recorded as answered by the extension
#   b  the phone holds and resumes   the phone's re-INVITEs are answered 200, the fake receives NO
#                                   re-INVITE and NO UPDATE (Meta fails a call on either), and audio from the
#                                   phone reaches the fake again after the resume
#   c  the phone transfers the call blind to a second extension   the REFER is accepted and the transfer
#                                   concludes 200, the fake again receives no re-INVITE or UPDATE, and audio
#                                   flows both ways with the second extension, which only hears the call
#                                   after the transfer
#   d  a number no organisation takes WhatsApp calls on, though a flow claims it   404
#   e  the same INVITE to the bound number from an address outside Meta's networks   not a WhatsApp call: the
#                                   resolver's WhatsApp log line is written for (a) and not for this one, so the
#                                   networks are what decide, with (a) as the positive control
#   f  a bound number whose flow dials an outside number through a trunk   the carrier (carrier_recorder.py,
#                                   in the stack's namespace) receives NO INVITE, the dial-out takes its
#                                   no-route port and the flow's fallback rings a phone, which hears the
#                                   call (not dropped, not hung up), and the refusal is logged with the call
#   g  the identical flow, number and INVITE from a configured inbound trunk instead of from Meta   the
#                                   carrier receives exactly one INVITE: the positive control for (f), so
#                                   (f) is the origin deciding and not a trunk that cannot be reached
#   h  an extension calls a WhatsApp user through the organisation's outbound flow, from a business number
#                                   whose Meta SIP password is stored (a fake Meta edge, whatsapp_meta.py, listens
#                                   where the whatsapp gateway group points). Without a password the dial-out takes
#                                   its no-route port and Meta receives NO INVITE; with a wrong one Meta challenges
#                                   (407), refuses the digest (403) and the caller gets a final failure, not a hang;
#                                   with the right one the digest verifies, the INVITE presents the business number
#                                   as From and P-Asserted-Identity, offers SDES-SRTP with Opus, SRTP flows both ways
#                                   and Meta receives no re-INVITE or UPDATE. The password is in no log and no API
#                                   response
#
# It runs the stack for real, so it runs in CI; locally it needs Docker with Compose 2.24 or newer, curl, jq
# and openssl. Everything the stack publishes goes to loopback. SIPHON_PBX_E2E_PROJECT names the compose
# project (siphon-pbx-whatsapp-e2e unless set). KEEP=1 leaves the stack running afterwards.
#
# What it does NOT prove, and cannot: that Meta's own INVITE has this shape (its Request-URI, the number's
# form, its offer), or that Meta accepts this certificate. Those are for a trial against Meta. And a call
# transferred (blind, by a phone) or by a bot to the PSTN is refused for a WhatsApp caller too, but only the
# dial-out path is proven here: the other paths are proven against the control plane's own test harness.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-whatsapp-e2e}"
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"

export SIPHON_PBX_SIP_ADDRESS=127.0.0.1
export RUST_LOG=info
export SIPHON_PBX_PORT=127.0.0.1:
export SIPHON_PBX_SIP_PORT=127.0.0.1:
export SIPHON_PBX_HEP_PORT=127.0.0.1:
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
export SIPHON_PBX_MEDIA_BIND=127.0.0.1:
export SIPHON_PBX_MEDIA_PORT_MIN=$media_base
export SIPHON_PBX_MEDIA_PORT_MAX=$((media_base + 15))
export PROMETHEUS_PORT=127.0.0.1:
export SIPHON_PBX_HTTP_PORT=127.0.0.1:
export SIPHON_PBX_HTTPS_PORT=127.0.0.1:
export SIPHON_PBX_SIPS_PORT=127.0.0.1:
export SIPHON_PBX_PUBLIC_URL=https://pbx.test
# The stack's network has a subnet of its own derived from the project (see tls.sh): the proxy on .10, Docker's
# own allocations from .128 up. Meta is every address Docker allocates, which is where the fake calls from (the
# media engine's namespace); the stranger is on .50, in the subnet and outside that range.
network_hash="$(cksum <<<"$project" | cut -d' ' -f1)"
network_prefix="10.$((100 + network_hash % 100)).$((network_hash / 100 % 250))"
export SIPHON_PBX_NETWORK_SUBNET="$network_prefix.0/24"
export SIPHON_PBX_NETWORK_IP_RANGE="$network_prefix.128/25"
export SIPHON_PBX_TLS_PROXY_ADDRESS="$network_prefix.10"
stranger_address="$network_prefix.50"
export SIPHON_PBX_CERTIFICATE_ISSUER=internal
export SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS="$network_prefix.128/25"
# Meta's SIP host, which only a call toward a WhatsApp user is sent to: step (h) starts a fake Meta edge on this
# loopback port in the stack's namespace, and until then it is closed, which keeps a run off the internet.
export SIPHON_PBX_WHATSAPP_PROXY=127.0.0.1:5099
https_port=""

business_number=+442079460120
unbound_number=+442079460121
transfer_target=203
breakout_number=+442079460122
carrier_port=5090
sip_domain=sip.office.test

work="$(mktemp -d)"
mkdir "$work/out"
chmod 777 "$work/out"
root="$work/root.crt"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.tls.yml" -f "$deploy/docker-compose.tls.build.yml"
  -f "$deploy/docker-compose.whatsapp.yml")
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

finish() {
  local status=$?
  for container in ${helpers:-}; do
    if [ "$status" -ne 0 ]; then
      printf -- '--- helper %s\n' "${container:0:12}" >&2
      docker logs "$container" 2>&1 | tail -n 40 >&2 || true
    fi
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack and each fake'"'"'s result are in %s\n' "$work" >&2
    # CI keeps none of $work, so what explains a failure is printed here.
    for record in "$work"/out/*.json; do
      [ -s "$record" ] || continue
      printf -- '--- %s\n' "${record##*/}" >&2
      head -c 3000 "$record" >&2 || true
      printf '\n' >&2
    done
    printf -- '--- stack lines about WhatsApp, calls, dials and failures (last 120)\n' >&2
    grep -aiE 'whatsapp|dial|bridge|refer|reinvite|re-invite|barred|warn|error' "$work/stack.log" 2>/dev/null |
      grep -av 'registered successfully' | grep -av 'unsupported rtpengine .replace.' | tail -n 120 >&2 || true
    # The engine's own account of every leg: what each was created and answered with, the pipeline between
    # them, where media started and what each leg counted. Without it a one-way call says only that it was.
    printf -- '--- the media engine, leg by leg (last 80)\n' >&2
    grep -aE 'call created|answer applied|re-offer|media started|siphon_rtp::cdr' "$work/stack.log" 2>/dev/null |
      tail -n 80 >&2 || true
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
  local arguments=(--silent --show-error --fail-with-body --cacert "$root" --cookie "$jar"
    --cookie-jar "$jar" --resolve "$host:$https_port:127.0.0.1" --request "$method"
    --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "https://$host:$https_port/api/v1$path"
}
api_call() { request office.test "$office_cookies" "$@"; }
operator_call() { request pbx.test "$operator_cookies" "$@"; }
uri_encoded() { jq -rn --arg value "$1" '$value | @uri'; }

own_flow_numbers() {
  local claim
  while IFS= read -r claim; do
    api_call POST /trunks/numbers "$claim" >/dev/null 2>&1 || true
  done < <(jq -c '.nodes[].block | select(.type == "inbound") |
    ((.numbers // [])[] | select(test("^\\+?[1-9][0-9]{6,14}$")) | {from: .}),
    ((.ranges // [])[] | {from: .from, to: .to})' <<<"$1")
}

# The second argument names the one warning a flow is published with on purpose (none by default): the
# outbound flow is published before its business number has a password, so step h can show the refusal
# first, and the validator is right to warn about exactly that. Any other issue still fails the run.
publish_flow() {
  local document="$1" expected_warning="${2:-}" name id validation
  name="$(jq -r .name <<<"$document")"
  own_flow_numbers "$document"
  id="$(api_call POST /flows "$(jq -cn --arg name "$name" '{name: $name}')" | jq -r .id)"
  validation="$(api_call PUT "/flows/$id/draft" \
    "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" | jq -c .validation)"
  if [ -z "$expected_warning" ]; then
    jq -e '.issues == []' <<<"$validation" >/dev/null || fail "the flow \"$name\" does not validate: $validation"
  else
    jq -e --arg code "$expected_warning" '(.issues | length) == 1 and .issues[0].severity == "warning"
      and .issues[0].code == $code' <<<"$validation" >/dev/null ||
      fail "the flow \"$name\" was expected to carry only the warning $expected_warning: $validation"
  fi
  api_call POST "/flows/$id/publish" '{"revision": 2}' |
    jq -e '.result == "published"' >/dev/null || fail "the flow \"$name\" was not published"
  printf '%s' "$id"
}

# line_to <number> <extension>: a flow that rings one extension and hangs up on every other outcome.
line_to() { jq -cn --arg number "$1" --arg extension "$2" '{
  name: ("Line " + $number),
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "ring", position: {x: 200, y: 0}, block: {type: "ring_extension", extension: $extension, timeout_secs: 15}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "ring"},
    {from: "ring", port: "no_answer", to: "bye"},
    {from: "ring", port: "busy", to: "bye"},
    {from: "ring", port: "unavailable", to: "bye"}
  ]}'; }

# line_through_a_trunk <number> <trunk> <fallback extension>: a flow that dials the number it was called on out
# through the trunk, and rings the extension when no trunk can be reached.
line_through_a_trunk() { jq -cn --arg number "$1" --arg trunk "$2" --arg extension "$3" '{
  name: ("Outside line " + $number),
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "as_dialled"}, caller_id: {from: "trunk"}, ring_secs: 20}},
    {id: "fallback", position: {x: 400, y: 0}, block: {type: "ring_extension", extension: $extension, timeout_secs: 15}},
    {id: "bye", position: {x: 600, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "carrier"},
    {from: "carrier", port: "no_answer", to: "bye"},
    {from: "carrier", port: "busy", to: "bye"},
    {from: "carrier", port: "rejected", to: "bye"},
    {from: "carrier", port: "no_route", to: "fallback"},
    {from: "fallback", port: "no_answer", to: "bye"},
    {from: "fallback", port: "busy", to: "bye"},
    {from: "fallback", port: "unavailable", to: "bye"}
  ]}'; }

call_record() {
  local record
  for _ in $(seq 20); do
    record="$(api_call GET "/calls?call_id=$(uri_encoded "$1")" | jq -c '.[0] // empty')"
    if [ -n "$record" ]; then
      printf '%s' "$record"
      return 0
    fi
    sleep 0.5
  done
  fail "siphon-pbx kept no record of the call $1"
}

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

# resolved_from_whatsapp: how many calls siphon-pbx has resolved as WhatsApp calls so far.
resolved_from_whatsapp() {
  compose logs --no-color --no-log-prefix siphon-pbx 2>&1 | grep -c 'a call from WhatsApp resolved' || true
}

# wait_logged <container> <pattern> <what> [seconds]: the container's output holds the pattern.
wait_logged() {
  for _ in $(seq "${4:-90}"); do
    if docker logs "$1" 2>&1 | grep >/dev/null "$2"; then
      return 0
    fi
    if [ -z "$(docker ps --quiet --filter "id=$1")" ]; then
      docker logs "$1" >&2 2>&1 || true
      fail "$3: the container exited first"
    fi
    sleep 1
  done
  docker logs "$1" >&2 2>&1 || true
  fail "$3"
}

step "starting the telephony stack behind the TLS proxy, taking WhatsApp calls from $network_prefix.128/25"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose pull --ignore-buildable || fail "could not pull the stack's images"
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"
published="$(compose port caddy 443)"
https_port="${published##*:}"
docker pull --quiet "$python_image" >/dev/null 2>&1 || docker image inspect "$python_image" >/dev/null ||
  fail "the Python image the fakes run in is not here and could not be pulled"

step "trusting the certificate authority Caddy issues from"
for _ in $(seq 60); do
  if compose exec -T caddy cat /data/caddy/pki/authorities/local/root.crt >"$root" 2>/dev/null && [ -s "$root" ]; then
    break
  fi
  sleep 1
done
[ -s "$root" ] || fail "Caddy has no certificate authority to issue from"
chmod 644 "$root"

step "setting siphon-pbx up over HTTPS: an organisation on office.test, extensions 201 to 203, a flow on $business_number"
code=""
for _ in $(seq 60); do
  code="$(compose logs --no-color siphon-pbx |
    grep -o 'https://pbx.test/setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
  [ -n "$code" ] && break
  sleep 1
done
[ -n "$code" ] || fail "siphon-pbx printed no setup link at https://pbx.test"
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
  extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Reception"]}}}')" >/dev/null
operator_call PUT "/operator/organisations/$organisation/sip-domain" "$(jq -cn --arg domain "$sip_domain" '{sip_domain: $domain}')" >/dev/null
bound_flow="$(publish_flow "$(line_to "$business_number" 202)")"
unbound_flow="$(publish_flow "$(line_to "$unbound_number" 202)")"
password_for() {
  local password
  password="$(api_call POST "/extensions/$1/credential" | jq -r .password)"
  [ -n "$password" ] && [ "$password" != null ] || fail "no credential was issued for extension $1"
  printf '%s' "$password"
}
password_202="$(password_for 202)"
password_203="$(password_for 203)"

netns="$(compose ps --quiet telephony-net)"
[ -n "$netns" ] || fail "the stack has no shared network namespace"
caddy_container="$(compose ps --quiet caddy)"
caddy_address="$(docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' \
  "$caddy_container" | grep -m 1 '\.')"
stack_network="$(docker inspect --format '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}' \
  "$caddy_container" | grep -m 1 .)"
# The namespace's own address on that network: where a phone in the namespace is seen to signal from through the
# proxy, and so the one address its media must leave from too (see whatsapp_call).
namespace_address="$(docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' \
  "$netns" | grep -m 1 '\.')"
[ -n "$namespace_address" ] || fail "the stack's namespace has no address on its network"
netns_address="$(docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' \
  "$netns" | grep -m 1 '\.')"
[ -n "$caddy_address" ] && [ -n "$stack_network" ] && [ -n "$netns_address" ] ||
  fail "could not read the proxy's address ($caddy_address), the network ($stack_network) or the namespace's ($netns_address)"
helpers=""

in_namespace() {
  docker run --network "container:$netns" --volume "$here:/e2e:ro" --volume "$work/out:/out" \
    --volume "$root:/fake/root.crt:ro" --label "com.docker.compose.project=$project" \
    --label com.docker.compose.service=whatsapp-fake "$@"
}

# meta_call <name> <number> <talk seconds> [whatsapp_fake.py arguments...]: a WhatsApp user's call from Meta's
# networks (the stack's namespace); the result is $work/out/<name>.json.
meta_call() {
  local name="$1" number="$2" talk="$3"
  shift 3
  in_namespace --rm "$python_image" python /e2e/whatsapp_fake.py --target "$caddy_address:5061" \
    --sni "$sip_domain" --ca /fake/root.crt --number "$number" --call-id "wa-$name-$(date +%s)@fake.invalid" \
    --media-address 127.0.0.1 --talk "$talk" --result "/out/$name.json" "$@" >"$work/fake-$name.log" 2>&1 ||
    { tail -n 20 "$work/fake-$name.log" >&2; fail "the fake Meta's call $name did not run"; }
  [ -s "$work/out/$name.json" ] || fail "the fake Meta wrote no result for $name"
}
result() { jq -c "$2" "$work/out/$1.json"; }

# phone <extension> <password> <talk seconds> [whatsapp_phone.py arguments...]: a registered phone waiting for a
# call; its container is $phone_container once it has registered. Not run in a subshell, so the container is
# among the helpers the exit trap removes.
phone() {
  local extension="$1" password="$2" talk="$3"
  shift 3
  phone_container="$(in_namespace --detach "$python_image" python /e2e/whatsapp_phone.py \
    --host "$caddy_address" --port 5061 --sni "$sip_domain" --user "$extension" --realm "$sip_domain" \
    --password "$password" --talk-seconds "$talk" --invite-wait 90 "$@")"
  helpers="$helpers $phone_container"
  wait_logged "$phone_container" '^REGISTERED' "extension $extension did not register over TLS through the proxy"
}
phone_summary() {
  wait_logged "$1" '^SUMMARY' "the phone never reported what it heard" 60
  docker logs "$1" 2>&1 | sed -n 's/^SUMMARY //p' | tail -n 1
}
phone_event() { docker logs "$1" 2>&1 | sed -n "s/^EVENT $2 //p" | tail -n 1; }

# audio_after <result name> <epoch seconds> <margin>: authenticated packets the fake received more than
# <margin> seconds after the instant.
audio_after() {
  jq -r --argjson at "$2" --argjson margin "$3" \
    '[.media.authenticated_by_second | to_entries[] | select((.key | tonumber) > ($at + $margin)) | .value] | add // 0' \
    "$work/out/$1.json"
}

# ── a ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "WhatsApp is enabled for the deployment, and the organisation binds $business_number to take its calls"
api_call GET /whatsapp | jq -e '.enabled == true and .numbers == []' >/dev/null ||
  fail "GET /whatsapp: $(api_call GET /whatsapp)"
api_call PUT "/whatsapp/numbers/$(uri_encoded "$business_number")" | jq -e --arg number "$business_number" \
  '.number == $number' >/dev/null || fail "the number was not bound"
api_call GET /whatsapp | jq -e --arg number "$business_number" '[.numbers[].number] == [$number]' >/dev/null ||
  fail "the bound number is not listed: $(api_call GET /whatsapp)"

step "a: a bound number's flow rings a G.711 extension: SDES-SRTP and Opus on Meta's leg, SRTP both ways, no re-INVITE"
phone 202 "$password_202" 25
phone_a="$phone_container"
resolved_before="$(resolved_from_whatsapp)"
engine_before="$(engine_log | wc -l)"
meta_call a "$business_number" 6
phone_json="$(phone_summary "$phone_a")"
jq -e --arg network "$network_prefix." '.handshake == "verified" and (.source | startswith($network))' \
  "$work/out/a.json" >/dev/null || fail "the fake did not call from inside the stack's network: $(result a '{handshake, source}')"
[ "$(result a .final)" = 200 ] || fail "the call to a bound number was not answered: $(result a '{statuses, final, ended}')"
[ "$(result a '.in_dialog_requests | length')" = 0 ] ||
  fail "Meta received a re-INVITE or UPDATE: $(result a .in_dialog_requests)"
jq -e '.answer.transport == "RTP/SAVP" and .answer.suite == "AES_CM_128_HMAC_SHA1_80" and (.answer.inline | length) > 0
  and .answer.payload_type == 111 and (.answer_rtpmap["111"] | ascii_downcase) == "opus/48000/2"' "$work/out/a.json" >/dev/null ||
  fail "the answer to Meta was not SDES-SRTP with Opus first: $(result a '{answer, answer_rtpmap}')"
jq -e '.media.authenticated > 20 and .media.sent > 20 and .media.payload_types == [111]' "$work/out/a.json" >/dev/null ||
  fail "SRTP did not authenticate at the fake, as Opus: $(result a .media)"
jq -e '.offered_transport == "RTP/SAVP" and (.offered_payload_types | index(111) | not)
  and .authenticated > 20 and .sent > 20' <<<"$phone_json" >/dev/null ||
  fail "the phone was not offered SDES-SRTP without Opus, or did not hear the call: $phone_json"
legs="$(legs_since "$engine_before")"
for leg in near far; do
  for field in packets_in packets_out; do
    value="$(leg_field "$legs" "$leg" "$field")"
    [ -n "$value" ] && [ "$value" -gt 0 ] || fail "the engine's $leg leg has $field=${value:-none}: $legs"
  done
  [ "$(leg_field "$legs" "$leg" packets_dropped)" = 0 ] || fail "the engine dropped packets on its $leg leg: $legs"
done
[ "$(resolved_from_whatsapp)" -eq $((resolved_before + 1)) ] ||
  fail "siphon-pbx did not resolve exactly one more call as a WhatsApp call"
api_call GET /calls | jq -e --arg flow "$bound_flow" 'map(select(.flow_id == $flow and .outcome.outcome == "answered"
  and .outcome.by == "202")) | length >= 1' >/dev/null || fail "no answered call by 202 on the bound flow: $(api_call GET /calls)"
printf '   (fake: %s authenticated, %s sent; phone: %s authenticated, %s sent; engine near in/out %s/%s, far %s/%s)\n' \
  "$(result a .media.authenticated)" "$(result a .media.sent)" "$(jq .authenticated <<<"$phone_json")" \
  "$(jq .sent <<<"$phone_json")" "$(leg_field "$legs" near packets_in)" "$(leg_field "$legs" near packets_out)" \
  "$(leg_field "$legs" far packets_in)" "$(leg_field "$legs" far packets_out)"

# ── b ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "b: the phone holds and resumes: answered locally, Meta receives no re-INVITE or UPDATE, audio resumes"
phone 202 "$password_202" 25 --event hold:3 --event resume:7
phone_b="$phone_container"
meta_call b "$business_number" 13
phone_json="$(phone_summary "$phone_b")"
[ "$(result b .final)" = 200 ] || fail "the call was not answered: $(result b '{statuses, final, ended}')"
jq -e '[.responses[] | select(.request == "INVITE")] | map(.detail + ":" + (.status | tostring)) == ["hold:200", "resume:200"]' \
  <<<"$phone_json" >/dev/null || fail "the phone's hold and resume were not both answered 200: $(jq -c .responses <<<"$phone_json")"
[ "$(result b '.in_dialog_requests | length')" = 0 ] ||
  fail "a hold or resume reached Meta as a request: $(result b .in_dialog_requests)"
resumed="$(phone_event "$phone_b" resume)"
[ -n "$resumed" ] || fail "the phone did not log its resume"
after="$(audio_after b "${resumed%.*}" 1)"
[ "$after" -gt 10 ] || fail "audio did not reach Meta again after the resume ($after authenticated packets): $(result b .media)"
printf '   (hold and resume answered 200 at the phone; %s authenticated packets reached Meta after the resume; none of Meta'"'"'s requests)\n' "$after"

# ── c ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "c: the phone transfers the call blind to $transfer_target: Meta receives no re-INVITE or UPDATE, audio flows with $transfer_target"
phone "$transfer_target" "$password_203" 25
phone_target="$phone_container"
phone 202 "$password_202" 25 --event "refer:4:sip:$transfer_target@$sip_domain"
phone_c="$phone_container"
meta_call c "$business_number" 14
phone_json="$(phone_summary "$phone_c")"
target_json="$(phone_summary "$phone_target")"
[ "$(result c .final)" = 200 ] || fail "the call was not answered: $(result c '{statuses, final, ended}')"
jq -e '([.responses[] | select(.request == "REFER") | .status] == [202])
  and ([.notifies[].status_line] | last | test("^SIP/2.0 200"))' <<<"$phone_json" >/dev/null ||
  fail "the transfer was not accepted and concluded 200: $(jq -c '{responses, notifies}' <<<"$phone_json")"
[ "$(result c '.in_dialog_requests | length')" = 0 ] ||
  fail "the transfer reached Meta as a request: $(result c .in_dialog_requests)"
transferred="$(phone_event "$phone_c" refer)"
[ -n "$transferred" ] || fail "the phone did not log its REFER"
jq -e '.authenticated > 20 and .sent > 20 and .offered_transport == "RTP/SAVP"' <<<"$target_json" >/dev/null ||
  fail "the transfer target did not carry audio both ways: $target_json"
after="$(audio_after c "${transferred%.*}" 3)"
[ "$after" -gt 10 ] || fail "audio from the transfer target did not reach Meta ($after authenticated packets): $(result c .media)"
printf '   (the target heard %s authenticated packets and sent %s; %s reached Meta after the transfer; none of Meta'"'"'s requests)\n' \
  "$(jq .authenticated <<<"$target_json")" "$(jq .sent <<<"$target_json")" "$after"

# ── d ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "d: a number no organisation takes WhatsApp calls on is 404, though a flow claims it"
meta_call d "$unbound_number" 1 --wait 20
[ "$(result d .final)" = 404 ] || fail "an unbound number was not 404: $(result d '{statuses, final, ended}')"
[ "$(result d '.in_dialog_requests | length')" = 0 ] || fail "an unexpected request reached Meta: $(result d .in_dialog_requests)"

# ── e ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "e: the same INVITE to the bound number from outside Meta's networks is not a WhatsApp call"
resolved_before="$(resolved_from_whatsapp)"
docker run --rm --network "$stack_network" --ip "$stranger_address" --volume "$here:/e2e:ro" \
  --volume "$work/out:/out" --volume "$root:/fake/root.crt:ro" --label "com.docker.compose.project=$project" \
  --label com.docker.compose.service=whatsapp-fake "$python_image" \
  python /e2e/whatsapp_fake.py --target "$caddy_address:5061" --sni "$sip_domain" --ca /fake/root.crt \
  --number "$business_number" --call-id "wa-e-$(date +%s)@fake.invalid" --talk 2 --wait 30 --result /out/e.json \
  >"$work/fake-e.log" 2>&1 || { tail -n 20 "$work/fake-e.log" >&2; fail "the stranger's call did not run"; }
[ -s "$work/out/e.json" ] || fail "the stranger wrote no result"
jq -e --arg address "$stranger_address" '.handshake == "verified" and .source == $address' "$work/out/e.json" >/dev/null ||
  fail "the stranger did not call from $stranger_address: $(result e '{handshake, source}')"
[ "$(resolved_from_whatsapp)" -eq "$resolved_before" ] ||
  fail "a call from outside Meta's networks was resolved as a WhatsApp call"
printf '   (the stranger ended with %s; no WhatsApp resolution, where (a) from %s made exactly one)\n' \
  "$(result e '{final, ended}')" "$(result a .source)"

# ── f ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "f: a WhatsApp call's flow dials an outside number through a trunk: the carrier is sent nothing, the fallback rings"
carrier_log="$work/out/carrier.log"
: >"$carrier_log"
carrier_container="$(in_namespace --detach "$python_image" python /e2e/carrier_recorder.py \
  --port "$carrier_port" --log /out/carrier.log)"
helpers="$helpers $carrier_container"
wait_logged "$carrier_container" '^LISTENING' "the recording carrier did not start"
outside_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$netns_address" --argjson port "$carrier_port" '{
  name: "Recording carrier", direction: "outbound", host: $host, port: $port, transport: "udp",
  authentication: "ip", source_networks: [$host]}')" | jq -r .id)"
[ -n "$outside_trunk" ] && [ "$outside_trunk" != null ] || fail "the recording carrier's trunk was not created"
outside_flow="$(publish_flow "$(line_through_a_trunk "$breakout_number" "$outside_trunk" 203)")"
api_call PUT "/whatsapp/numbers/$(uri_encoded "$breakout_number")" | jq -e --arg number "$breakout_number" \
  '.number == $number' >/dev/null || fail "the second number was not bound"
phone 203 "$password_203" 25
phone_f="$phone_container"
meta_call f "$breakout_number" 6
phone_json="$(phone_summary "$phone_f")"
[ "$(result f .final)" = 200 ] ||
  fail "the call was not answered by the fallback the no-route port leads to: $(result f '{statuses, final, ended}')"
jq -e '.authenticated > 20 and .sent > 20' <<<"$phone_json" >/dev/null ||
  fail "the fallback phone did not carry the call both ways: $phone_json"
[ "$(grep -c '^INVITE' "$carrier_log" || true)" = 0 ] ||
  fail "a WhatsApp call reached a carrier: $(cat "$carrier_log")"
compose logs --no-color --no-log-prefix siphon-pbx 2>&1 | grep >/dev/null 'a WhatsApp call may not leave through an outside line' ||
  fail "siphon-pbx did not log the refusal of the breakout"
api_call GET /calls | jq -e --arg flow "$outside_flow" 'map(select(.flow_id == $flow and .outcome.outcome == "answered"
  and .outcome.by == "203")) | length >= 1' >/dev/null || fail "no answered call by 203 on the outside-line flow: $(api_call GET /calls)"
printf '   (the carrier log is empty; the fallback phone heard %s authenticated packets)\n' "$(jq .authenticated <<<"$phone_json")"

# ── g ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "g: the same INVITE from a configured inbound trunk instead of Meta does reach the carrier, once"
api_call POST /trunks "$(jq -cn --arg host "$stranger_address" --argjson port "$carrier_port" '{
  name: "Inbound carrier", direction: "inbound", host: $host, port: $port, transport: "udp",
  authentication: "ip", source_networks: [$host]}')" | jq -e '.id' >/dev/null || fail "the inbound trunk was not created"
docker run --rm --network "$stack_network" --ip "$stranger_address" --volume "$here:/e2e:ro" \
  --volume "$work/out:/out" --volume "$root:/fake/root.crt:ro" --label "com.docker.compose.project=$project" \
  --label com.docker.compose.service=whatsapp-fake "$python_image" \
  python /e2e/whatsapp_fake.py --target "$caddy_address:5061" --sni "$sip_domain" --ca /fake/root.crt \
  --number "$breakout_number" --call-id "wa-g-$(date +%s)@fake.invalid" --talk 2 --wait 30 --result /out/g.json \
  >"$work/fake-g.log" 2>&1 || { tail -n 20 "$work/fake-g.log" >&2; fail "the trunk caller's call did not run"; }
reached="0"
for _ in $(seq 20); do
  reached="$(grep -c '^INVITE' "$carrier_log" || true)"
  [ "$reached" -ge 1 ] && break
  sleep 1
done
[ "$reached" = 1 ] || fail "the carrier received $reached INVITEs from the trunk caller, not one: $(cat "$carrier_log")"
printf '   (the carrier received: %s)\n' "$(grep '^INVITE' "$carrier_log")"

# ── h ──────────────────────────────────────────────────────────────────────────────────────────────────────

step "h: an extension calls a WhatsApp user through the outbound flow: no password, a wrong one, then the right one"
outbound_number=+442079460123
callee_number=+15550140
meta_password="meta-sip-secret-$(date +%s)"
wrong_password="not-$meta_password"
api_call POST /trunks/numbers "$(jq -cn --arg from "$outbound_number" '{from: $from}')" >/dev/null ||
  fail "the business number was not claimed as the organisation's own"
outbound_flow="$(publish_flow "$(jq -cn --arg business "$outbound_number" '{
  name: "Calls WhatsApp",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "meta", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [], whatsapp: {business_number: $business},
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 20}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "start", port: "next", to: "meta"},
    {from: "meta", port: "no_answer", to: "bye"},
    {from: "meta", port: "busy", to: "bye"},
    {from: "meta", port: "rejected", to: "bye"},
    {from: "meta", port: "no_route", to: "bye"}
  ]}')" whats_app_number_cannot_call)"
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null ||
  fail "the outbound flow was not set"
api_call PUT "/whatsapp/numbers/$(uri_encoded "$outbound_number")" | jq -e --arg number "$outbound_number" \
  '.number == $number and .has_password == false' >/dev/null || fail "the outbound number was not bound without a password"

meta_directory="$work/meta"
mkdir "$meta_directory"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 -subj "/CN=wa.meta.vc" \
  -keyout "$meta_directory/key.pem" -out "$meta_directory/cert.pem" >/dev/null 2>&1 ||
  fail "could not make the fake Meta's certificate"
chmod 644 "$meta_directory/key.pem" "$meta_directory/cert.pem"
meta_log="$work/out/meta.jsonl"
: >"$meta_log"
meta_container="$(in_namespace --detach --volume "$meta_directory:/meta:ro" "$python_image" python /e2e/whatsapp_meta.py \
  --listen 127.0.0.1:5099 --cert /meta/cert.pem --key /meta/key.pem --username "${outbound_number#+}" \
  --password "$meta_password" --log /out/meta.jsonl --talk 6)"
helpers="$helpers $meta_container"
wait_logged "$meta_container" '^LISTENING' "the fake Meta edge did not start"
meta_events() { jq -s -c "$1" "$meta_log"; }

# whatsapp_call <name> <talk seconds>: extension 202 calls $callee_number; the phone's own summary is
# $work/out/<name>.json. Its media goes to the engine at the namespace's address rather than the loopback one
# the stack advertises, so it leaves from the address its signalling reached siphon-sip from, as a real phone's
# does: a call out from one of our phones gates the phone's leg to exactly that address (phone_to_trunk's
# rule), and from loopback every packet would be refused. The phone registers with a Contact port of its own, and calls only once siphon-pbx's
# API shows that binding: siphon-pbx learns a registration asynchronously, and until it has, a call on that
# connection is not yet extension 202's. A real phone registers long before it calls; this one would not.
whatsapp_call() {
  local name="$1" talk="$2" contact_port caller_pid stored=""
  contact_port=$((20000 + RANDOM % 20000))
  rm -f "$work/out/go-$name"
  in_namespace --rm "$python_image" python /e2e/whatsapp_caller.py --host "$caddy_address" --port 5061 \
    --sni "$sip_domain" --user 202 --realm "$sip_domain" --password "$password_202" --number "$callee_number" \
    --contact-port "$contact_port" --go-file "/out/go-$name" --media-host "$namespace_address" \
    --talk-seconds "$talk" --wait 40 >"$work/caller-$name.log" 2>&1 &
  caller_pid=$!
  for _ in $(seq 60); do
    stored="$(api_call GET /extensions/registrations | jq -r --arg port ":$contact_port;" \
      '[.[] | select(.number == "202") | .contacts[] | select((.contact | contains($port)) and .source != null)]
       | length')"
    [ "${stored:-0}" -gt 0 ] && break
    sleep 0.5
  done
  [ "${stored:-0}" -gt 0 ] || { kill "$caller_pid" 2>/dev/null || true
    fail "202's binding for the call $name never reached siphon-pbx: $(tail -n 5 "$work/caller-$name.log")"; }
  touch "$work/out/go-$name"
  wait "$caller_pid" ||
    { tail -n 20 "$work/caller-$name.log" >&2; fail "the phone's call $name did not run"; }
  sed -n 's/^SUMMARY //p' "$work/caller-$name.log" | tail -n 1 >"$work/out/$name.json"
  [ -s "$work/out/$name.json" ] || fail "the phone reported nothing for $name: $(tail -n 5 "$work/caller-$name.log")"
}

printf '   h1: the number holds no password\n'
whatsapp_call h1 3
jq -e '.final >= 300' "$work/out/h1.json" >/dev/null ||
  fail "a call from a number with no password was not refused: $(cat "$work/out/h1.json")"
[ "$(meta_events '[.[] | select(.event == "invite")] | length')" = 0 ] ||
  fail "Meta received an INVITE from a number holding no password: $(cat "$meta_log")"
compose logs --no-color --no-log-prefix siphon-pbx 2>&1 | grep >/dev/null 'holds no SIP password' ||
  fail "siphon-pbx did not log why the call could not be placed"

printf '   h2: a wrong password: challenged, the digest refused, the caller gets a final failure\n'
api_call PUT "/whatsapp/numbers/$(uri_encoded "$outbound_number")" "$(jq -cn --arg password "$wrong_password" '{password: $password}')" |
  jq -e '.has_password == true' >/dev/null ||
  fail "the wrong password was not stored"
whatsapp_call h2 3
jq -e '.final >= 300' "$work/out/h2.json" >/dev/null || fail "a wrong password did not end in a final failure: $(cat "$work/out/h2.json")"
meta_events '[.[] | select(.event == "invite") | .digest]' | jq -e '. == ["missing", "wrong response"]' >/dev/null ||
  fail "Meta did not challenge and then refuse the digest: $(cat "$meta_log")"

printf '   h3: the right password: the call is answered, SDES-SRTP and Opus toward Meta, audio both ways\n'
api_call PUT "/whatsapp/numbers/$(uri_encoded "$outbound_number")" "$(jq -cn --arg password "$meta_password" '{password: $password}')" >/dev/null ||
  fail "the right password was not stored"
whatsapp_call h3 6
jq -e '.final == 200 and .answer_transport == "RTP/SAVP" and .authenticated > 20 and .sent > 20 and .bye_status == 200' \
  "$work/out/h3.json" >/dev/null || fail "the placed call was not answered with audio both ways: $(cat "$work/out/h3.json")"
for _ in $(seq 20); do
  [ "$(meta_events '[.[] | select(.event == "media")] | length')" -ge 1 ] && break
  sleep 1
done
meta_events '[.[] | select(.event == "invite")] | .[2:]' | jq -e --arg business "$outbound_number" --arg callee "$callee_number" '
  length == 2 and .[0].digest == "missing" and .[1].digest == "ok" and .[1].digest_username == ($business | ltrimstr("+"))
  and (.[1].uri | startswith("sip:" + $callee + "@"))
  and (.[1].from | contains("sip:" + $business + "@")) and (.[1].p_asserted_identity | contains("sip:" + $business + "@"))
  and .[1].offer.transport == "RTP/SAVP" and (.[1].offer_rtpmap | to_entries | map(.value | ascii_downcase) | any(startswith("opus/")))' \
  >/dev/null || fail "the INVITE that reached Meta was not the business number's, over SDES-SRTP with Opus: $(cat "$meta_log")"
meta_events '[.[] | select(.event == "media")] | last' | jq -e '.authenticated > 20 and .sent > 20' >/dev/null ||
  fail "SRTP did not authenticate both ways at Meta: $(cat "$meta_log")"
[ "$(meta_events '[.[] | select(.event == "reinvite")] | length')" = 0 ] ||
  fail "Meta received a re-INVITE or UPDATE on a call placed to it: $(cat "$meta_log")"

printf '   h4: the password is in no log and no API response\n'
for secret in "$meta_password" "$wrong_password"; do
  [ "$(compose logs --no-color --no-log-prefix 2>&1 | grep -c -F -- "$secret" || true)" = 0 ] ||
    fail "a password reached the stack's logs"
  api_call GET /whatsapp | jq -e --arg secret "$secret" 'tostring | contains($secret) | not' >/dev/null ||
    fail "a password reached GET /whatsapp"
done
api_call GET /whatsapp | jq -e --arg number "$outbound_number" '[.numbers[] | select(.number == $number)][0].has_password == true' \
  >/dev/null || fail "GET /whatsapp does not say the number holds a password"
printf '   (answered with %s authenticated packets at the phone and %s at Meta; digest missing then ok)\n' \
  "$(jq .authenticated "$work/out/h3.json")" "$(meta_events '[.[] | select(.event == "media")] | last | .authenticated')"

step "all WhatsApp steps passed"
