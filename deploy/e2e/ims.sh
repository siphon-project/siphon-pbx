#!/usr/bin/env bash
# siphon-pbx as an application server in an IMS core, end to end against the real stack.
#
# SIPp stands in for the S-CSCF on both sides of the ISC interface: isc_invite_uac.xml hands calls over
# the way an S-CSCF does (this server's Route entry, then the S-CSCF's own with an original dialog
# identifier, a P-Served-User with its session case, an asserted caller and a charging vector), and
# isc_scscf_uas.xml is the S-CSCF's receiving side, where every leg siphon-pbx sends back into the IMS has
# to arrive. It asserts:
#
#   a terminating call for an IMS line   the served user's own extension is rung back through the S-CSCF:
#                                          the Request-URI is its public identity, the leg carries the
#                                          S-CSCF's Route with the identifier, the caller the S-CSCF asserted
#                                          and the session's charging identifier, and the answer reaches the
#                                          caller with the answering side's P-Asserted-Identity,
#                                          P-Charging-Vector, P-Charging-Function-Addresses and
#                                          P-Access-Network-Info (on every answered step)
#   the same with only the S-CSCF's      the S-CSCF's entry is the way back when it reaches the PBX by next
#     own Route                            hop and puts no entry for the PBX on top
#   the same INVITE from anywhere else   dropped in silence: a P-Served-User is a header anybody can write,
#                                          so from a source that is not the S-CSCF it counts for nothing
#   an originating short dial            the colleague's IMS line is rung through the S-CSCF, asserting the
#                                          served user, so the colleague sees who dialled them
#   an originating call to a colleague's the colleague's IMS line, rung the way the short dial rings it:
#     number                               asserting the served user, not the company number
#   an originating call out              it leaves through the S-CSCF, not the flow's trunk, with the number
#                                          in the IMS domain and the company number asserted (the outbound
#                                          flow's caller-ID policy)
#   a served user nobody has bound       404 under `reject`; under `continue`, the INVITE goes back to the
#                                          S-CSCF unchanged and the answer comes through
#   third-party REGISTERs (5.4.1.7)      the S-CSCF's report of the user's mobile and desk phone shows in the
#                                          organisation's console and the operator API within seconds, Expires 0
#                                          deregisters both, a registration nobody refreshes expires on time, and
#                                          a stranger's is refused 403 and changes nothing
#   siphon-pbx away                      the S-CSCF's INVITE is answered at once
#                                          rather than left to hang, and once siphon-pbx is back the same
#                                          call is served again
#
# **Needs siphon-sip 1.14.0 or later**, the stack's pinned image: before it the control-plane `dial` and
# `route` took no target `route` (siphon-sip#665), so a leg sent back into the IMS went without the
# S-CSCF's Route, which the first step fails on, and a call handed over with no controller connected was
# never answered (siphon-sip#669), which the siphon-pbx-away step fails on. SIPHON_PBX_E2E_SIPHON_SIP_IMAGE
# names another image to run instead; unset, the stack's pinned image is used.
#
# Needs Docker with Compose 2.24 or newer, curl and jq. Everything is published on loopback. SIPHON_PBX_E2E_
# PROJECT names the compose project and the image it builds (siphon-pbx-ims-e2e unless set). KEEP=1 leaves
# the stack running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-ims-e2e}"
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"
siphon_sip_image="${SIPHON_PBX_E2E_SIPHON_SIP_IMAGE:-}"
run="$(date +%s)"

# The stack has a network namespace of its own, so loopback inside it is its own: the S-CSCF stand-in sends
# from 127.0.0.1, which is the S-CSCF source the stack is told to trust, and 127.0.0.2 is a stranger.
stack_address=127.0.0.1
stranger_address=127.0.0.2
# The S-CSCF's receiving side, at an address of its own: a Route entry naming the stack's address is the
# PBX's own, so one at the same host would be read as the PBX's and skipped.
scscf_address=127.0.0.3
# Whether the handed-over INVITE carries the PBX's own Route entry on top of the S-CSCF's (`as-on-top`, TS
# 24.229 5.4.3.2 step 5) or the S-CSCF's alone (`scscf-only`).
route_form=as-on-top
export SIPHON_PBX_SIP_ADDRESS="$stack_address"
export SIPHON_PBX_ISC_TRUSTED_SOURCES="$stack_address"
export SIPHON_PBX_ISC_UNKNOWN_SERVED_USER=reject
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
port=""

work="$(mktemp -d)"
mkdir "$work/scenarios"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml")
# The image goes by the project's name, for every service built here: image_override.py reads which those
# are from the layers (see telephony.sh), so a service added to them cannot be left on the shared tag.
image="siphon-pbx:$project"
override_arguments=(--run "$project" --out "$work/image.yml")
if [ -n "$siphon_sip_image" ]; then
  override_arguments+=(--image "siphon-sip=$siphon_sip_image")
fi
python3 "$here/image_override.py" "${override_arguments[@]}" -- \
  --project-name "$project" "${layers[@]}" || exit 1

compose() {
  docker compose --project-name "$project" "${layers[@]}" -f "$work/image.yml" "$@"
}

sipp_network() { printf '%s' "--network container:$(compose ps --quiet telephony-net)"; }

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

finish() {
  local status=$?
  if [ -n "${scscf_container:-}" ]; then
    docker rm --force "$scscf_container" >/dev/null 2>&1 || true
  fi
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack and of each SIPp run are in %s\n' "$work" >&2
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

publish_flow() {
  local document="$1" name id
  name="$(jq -r .name <<<"$document")"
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

# The S-CSCF's receiving side, detached and listening on 5096 before the call that reaches it is placed.
# expect_leg <request line> <odi> <asserted> <icid> [from]: each a regular expression; the From is the
# asserted identity unless named.
expect_leg() {
  local scenario="$work/scenarios/isc_scscf_uas-$2.xml" from="${5:-$3}"
  # sed reads a backslash in its replacement as an escape, so each is doubled to reach the scenario as
  # written: without it `\+` arrived as `+` and the request-line check matched nothing.
  sed -e "s|EXPECT_REQUEST_LINE|${1//\\/\\\\}|" -e "s|EXPECT_ODI|$2|" \
    -e "s|EXPECT_ASSERTED|${3//\\/\\\\}|" -e "s|EXPECT_ICID|$4|" -e "s|EXPECT_FROM|${from//\\/\\\\}|" \
    "$here/isc_scscf_uas.xml" >"$scenario"
  scscf_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$(basename "$scenario")" -i "$scscf_address" -p 5096 -mi "$scscf_address" \
    -mp 6096 -m 1 -timeout 60s)"
  sleep 1
}

# The S-CSCF's receiving side must have seen exactly what it checks, and finished the call.
leg_arrived() {
  local status
  status="$(timeout 60 docker wait "$scscf_container" 2>/dev/null || echo "did not finish")"
  docker logs "$scscf_container" >"$work/scscf-$1.log" 2>&1 || true
  docker rm --force "$scscf_container" >/dev/null 2>&1 || true
  scscf_container=""
  [ "$status" = 0 ] || {
    tail -n 40 "$work/scscf-$1.log" >&2
    fail "the leg sent back into the IMS failed the S-CSCF's checks (exit: $status): $1"
  }
}

# hand_over <scenario> <expected status> <request user> <served> <sescase> <odi> <asserted> <call id> [from]
hand_over() {
  local scenario="$1" status="$2" user="$3" served="$4" sescase="$5" odi="$6" asserted="$7"
  local call_id="$8" from="${9:-$stack_address}" log="$work/sipp-$8.log" as_entry=""
  [ "$route_form" = as-on-top ] && as_entry='<sip:[remote_ip]:[remote_port];lr>, '
  sed -e "s/EXPECTED_STATUS/$status/" -e "s|AS_ENTRY|$as_entry|" "$here/$scenario" \
    >"$work/scenarios/$status-$scenario"
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$status-$scenario" -i "$from" -p 5094 -s "$user" -cid_str "$call_id" \
    -key served "$served" -key sescase "$sescase" -key odi "$odi" -key asserted "$asserted" \
    -key icid "icid-$odi" -key scscf "$scscf_address" -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$log" 2>&1
}

step "starting the telephony stack, trusting an S-CSCF at $stack_address"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose pull --ignore-buildable --quiet-pull 2>/dev/null || true
compose up --detach --build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"
published="$(compose port telephony-net 8080)"
port="${published##*:}"

step "an organisation with three extensions, two of them reached through the IMS"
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
  '{"name": "Example Office", "time_zone": "Europe/Amsterdam"}' | jq -r .id)"
operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "office.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$organisation/invite" \
  '{"email": "admin@example.com"}' | jq -r .link)"
api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
  extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Reception"]}}}')" >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-domain" '{"ims_domain": "ims.example.test"}' |
  jq -e '.ims_domain == "ims.example.test"' >/dev/null || fail "the IMS domain was not set"
operator_call PUT "/operator/organisations/$organisation/ims-lines/201" \
  '{"impu": "sip:+15550101@ims.example.test"}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/202" \
  '{"impu": "sip:+15550102@ims.example.test"}' >/dev/null
[ "$(operator_call GET "/operator/organisations/$organisation/ims-lines" | jq length)" = 2 ] ||
  fail "the IMS lines were not bound"
# The outbound flow names a trunk, because a dial-out block has to; on a call the S-CSCF handed over it is
# not used, and nothing listens where it points, so a leg sent there would fail the step that checks it.
api_call PUT /organisation/dialling-plan \
  '{"plan":{"country_code":"1","national_prefix":"1","international_prefix":"011"}}' >/dev/null
trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" '{name: "Unused carrier",
  direction: "outbound", host: $host, port: 5099, transport: "udp", authentication: "ip",
  source_networks: []}')" | jq -r .id)"
outbound_flow="$(publish_flow "$(jq -cn --arg trunk "$trunk" '{
  name: "Calls going out",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "out", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "fixed", number: "+15550100"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "out"}]
}')")"
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
wait_until_connected

# third_party <scenario> <expected status> <from address> <registered identity> [-key name value]...: the
# S-CSCF (or a stranger) telling the PBX of a user's registration. P-Associated-URI is the user's implicit
# registration set: a handset without an ISIM registers an identity made from its IMSI, which no IMS line
# names, and the line's identity is in the set.
third_party() {
  local scenario="$1" status="$2" from="$3" registered="$4" log="$work/sipp-3pr-$run-$RANDOM.log"
  shift 4
  sed -e "s/EXPECTED_STATUS/$status/" "$here/$scenario" >"$work/scenarios/$status-$scenario"
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$status-$scenario" -i "$from" -p 5093 -key impu "$registered" \
    -key associated "<sip:+15550101@ims.example.test>, <sip:001010000000001@ims.example.test>, <tel:+15550101>" \
    -key unique "$run-$RANDOM-$RANDOM" -cid_str "3pr-$run-$RANDOM@example.invalid" "$@" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$log" 2>&1 || {
    tail -n 30 "$log" >&2
    return 1
  }
}

# devices_of <extension> <jq filter over its devices>: true once the organisation's console shows it, within
# five seconds; the S-CSCF's report is meant to show at once.
devices_of() {
  local extension="$1" filter="$2" shown=""
  for _ in $(seq 10); do
    shown="$(api_call GET /extensions/ims-registrations)"
    jq -e --arg extension "$extension" ".[] | select(.extension == \$extension) | .devices | $filter" \
      <<<"$shown" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  printf '%s\n' "$shown" >&2
  return 1
}

step "a third-party REGISTER from a stranger: refused, and the line shows nothing registered"
third_party isc_register_uac.xml 403 "$stranger_address" sip:001010000000001@ims.example.test -key expires 3600 \
  -key instance urn:gsma:imei:35-209900-176148-1 -key impi 001010000000001@ims.example.test \
  -key access 3GPP-E-UTRAN-FDD || fail "a stranger's third-party REGISTER was not refused 403"
devices_of 201 'length == 0' || fail "a stranger's third-party REGISTER changed the line's state"

step "the S-CSCF's third-party REGISTERs: the mobile, then the desk phone, registered to the IMS"
third_party isc_register_uac.xml 200 "$stack_address" sip:001010000000001@ims.example.test -key expires 3600 \
  -key instance urn:gsma:imei:35-209900-176148-1 -key impi 001010000000001@ims.example.test \
  -key access 3GPP-E-UTRAN-FDD || fail "the mobile's third-party REGISTER was not answered 200"
devices_of 201 '[.[] | select(.kind == "mobile" and .state == "registered" and .access == "3GPP-E-UTRAN-FDD")]
  | length == 1' || fail "the mobile's registration did not show"
third_party isc_register_uac.xml 200 "$stack_address" sip:+15550101@ims.example.test -key expires 3600 \
  -key instance urn:uuid:00000000-0000-1000-8000-00a0c91e6bf6 -key impi +15550101@ims.example.test \
  -key access IEEE-802.11 || fail "the desk phone's third-party REGISTER was not answered 200"
devices_of 201 '[.[] | select(.state == "registered") | .kind] | sort == ["desk", "mobile"]' ||
  fail "the desk phone's registration did not show beside the mobile's"
operator_call GET "/operator/organisations/$organisation/ims-registrations" |
  jq -e '.[] | select(.extension == "201") | .registered' >/dev/null ||
  fail "the operator does not read the line as registered"

step "the S-CSCF ends the registration (Expires 0, no body): both devices deregistered"
third_party isc_deregister_uac.xml 200 "$stack_address" sip:001010000000001@ims.example.test ||
  fail "the third-party de-REGISTER was not answered 200"
devices_of 201 'length == 2 and all(.state == "deregistered")' ||
  fail "the de-registration did not show for both devices"

step "a registration whose refresh never comes: expired on time"
third_party isc_register_uac.xml 200 "$stack_address" sip:001010000000001@ims.example.test -key expires 2 \
  -key instance urn:gsma:imei:35-209900-176148-1 -key impi 001010000000001@ims.example.test \
  -key access 3GPP-E-UTRAN-FDD || fail "the short third-party REGISTER was not answered 200"
devices_of 201 '[.[] | select(.kind == "mobile")][0].state == "registered"' ||
  fail "the short registration did not show"
sleep 3
devices_of 201 '[.[] | select(.kind == "mobile")][0].state == "expired"' ||
  fail "the registration did not expire on time"

step "a terminating call for an IMS line: rung back through the S-CSCF with its Route, the caller and the ICID"
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2eterm 'sip:\+15550142@ims\.example\.test' \
  icid-e2eterm
call_id="ims-term-$run@example.invalid"
hand_over isc_invite_uac.xml 200 +15550101 sip:+15550101@ims.example.test term e2eterm \
  sip:+15550142@ims.example.test "$call_id" || fail "the terminating call was not answered through the S-CSCF"
leg_arrived "terminating ring"
recorded=""
for _ in $(seq 20); do
  recorded="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$call_id" '$value | @uri')" | jq length)"
  [ "$recorded" = 1 ] && break
  sleep 0.5
done
[ "$recorded" = 1 ] || fail "the terminating call was not recorded for the organisation"

step "the same with only the S-CSCF's own Route: sent back through it"
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2enexthop 'sip:\+15550142@ims\.example\.test' \
  icid-e2enexthop
route_form=scscf-only
hand_over isc_invite_uac.xml 200 +15550101 sip:+15550101@ims.example.test term e2enexthop \
  sip:+15550142@ims.example.test "ims-nexthop-$run@example.invalid" ||
  fail "a call handed over with only the S-CSCF's Route was not answered through the S-CSCF"
route_form=as-on-top
leg_arrived "terminating ring, S-CSCF's own Route only"

step "the same INVITE from a source that is not the S-CSCF: its P-Served-User counts for nothing"
cp "$here/invite_dropped_uac.xml" "$work/scenarios/invite_dropped_uac.xml"
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_dropped_uac.xml -i "$stranger_address" -p 5080 -s +15550101 \
  -cid_str "ims-stranger-$run@example.invalid" -m 1 -timeout 30s "$stack_address:5060" \
  >"$work/sipp-stranger.log" 2>&1 || fail "a stranger's INVITE got a final response"

step "an originating short dial: the colleague's IMS line, asserting the served user"
expect_leg 'INVITE sip:\+15550102@ims\.example\.test SIP/2\.0' e2eorig 'sip:\+15550101@ims\.example\.test' \
  icid-e2eorig
hand_over isc_invite_uac.xml 200 202 sip:+15550101@ims.example.test orig e2eorig \
  sip:+15550101@ims.example.test "ims-orig-$run@example.invalid" ||
  fail "the short dial was not answered through the S-CSCF"
leg_arrived "originating short dial"

step "an originating call to a colleague's number: their IMS line, asserting the served user"
expect_leg 'INVITE sip:\+15550102@ims\.example\.test SIP/2\.0' e2ecolleague 'sip:\+15550101@ims\.example\.test' \
  icid-e2ecolleague
hand_over isc_invite_uac.xml 200 +15550102 sip:+15550101@ims.example.test orig e2ecolleague \
  sip:+15550101@ims.example.test "ims-colleague-$run@example.invalid" ||
  fail "the call to a colleague's number was not answered through the S-CSCF"
leg_arrived "originating call to a colleague's number"

step "an originating call out: through the S-CSCF, presenting the company number"
expect_leg 'INVITE sip:\+15550199@ims\.example\.test;user=phone SIP/2\.0' e2eout \
  'sip:\+15550100@ims\.example\.test;user=phone' icid-e2eout
hand_over isc_invite_uac.xml 200 +15550199 sip:+15550101@ims.example.test orig e2eout \
  sip:+15550101@ims.example.test "ims-out-$run@example.invalid" ||
  fail "the call out was not answered through the S-CSCF"
leg_arrived "originating call out"

step "a served user nobody has bound, under reject: 404"
hand_over isc_refused_uac.xml 404 +15550177 sip:+15550177@ims.example.test term e2eunknown \
  sip:+15550142@ims.example.test "ims-unknown-$run@example.invalid" ||
  fail "the unknown served user was not refused 404"

step "siphon-pbx away: the S-CSCF's INVITE is answered at once, not left to hang"
compose stop siphon-pbx >/dev/null
started="$(date +%s)"
hand_over isc_refused_uac.xml 503 +15550101 sip:+15550101@ims.example.test term e2eaway \
  sip:+15550142@ims.example.test "ims-away-$run@example.invalid" ||
  fail "with siphon-pbx away the S-CSCF's INVITE was not answered 503"
[ $(($(date +%s) - started)) -le 10 ] || fail "the 503 took longer than the handover deadline allows"
compose start siphon-pbx >/dev/null
wait_until_connected
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2eback 'sip:\+15550142@ims\.example\.test' \
  icid-e2eback
hand_over isc_invite_uac.xml 200 +15550101 sip:+15550101@ims.example.test term e2eback \
  sip:+15550142@ims.example.test "ims-back-$run@example.invalid" ||
  fail "once siphon-pbx was back the terminating call was not served"
leg_arrived "terminating ring after siphon-pbx came back"

step "a served user nobody has bound, under continue: sent back to the S-CSCF unchanged"
SIPHON_PBX_ISC_UNKNOWN_SERVED_USER=continue compose up --detach --no-deps --force-recreate siphon-pbx \
  >/dev/null 2>&1
wait_until_connected
# Handed back on `route`, which takes no From (siphon-sip writes this server's host into it), so only the
# legs the PBX places itself are held to the From check.
expect_leg 'INVITE sip:\+15550177@ims\.example\.test;user=phone SIP/2\.0' e2econtinue \
  'sip:\+15550142@ims\.example\.test' icid-e2econtinue '.*'
hand_over isc_invite_uac.xml 200 +15550177 sip:+15550177@ims.example.test term e2econtinue \
  sip:+15550142@ims.example.test "ims-continue-$run@example.invalid" ||
  fail "the session handed back was not answered through the S-CSCF"
leg_arrived "session handed back unchanged"

step "all IMS steps passed"
