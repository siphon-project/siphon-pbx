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
#   an originating call to the         the INVITE is continued to the S-CSCF unchanged (its Request-URI, at a
#     conference factory                 host that is not the IMS domain, reaches the S-CSCF stand-in exactly
#                                          as it came, which a number dialled out would not), with an outbound
#                                          flow published; the same organisation's call to a number, beside
#                                          it, still takes the outbound flow
#   a voice bot answering a handed-    its brief says `caller.asserted` is the P-Asserted-Identity number and
#     over call                          `caller.number` the From's, which the caller wrote and which names
#                                          someone else here; with no P-Asserted-Identity, or the identical
#                                          INVITE from a source that is not the S-CSCF, the key is absent
#   a served user nobody has bound       404 under `reject`; under `continue`, the INVITE goes back to the
#                                          S-CSCF unchanged and the answer comes through
#   third-party REGISTERs (5.4.1.7)      the S-CSCF's report of the user's mobile and desk phone shows in the
#                                          organisation's console and the operator API within seconds, Expires 0
#                                          deregisters both, a registration nobody refreshes expires on time, and
#                                          a stranger's is refused 403 and changes nothing
#   a ringing IMS line picked up at      the S-CSCF forks the line's leg to the user's mobile and desk in
#     another desk                         parallel (two early dialogs); a phone registered at the PBX dials
#                                          *8201, the caller is answered and joined to it with audio both
#                                          ways, the IMS leg gets one CANCEL, its 487 is ACKed and nothing
#                                          more reaches either fork, and the call log reads answered by the
#                                          picking extension with the IMS line's leg cancelled
#   a call held and resumed by the      the S-CSCF's re-INVITE with a=sendonly on the dialog the PBX answered
#     caller (TS 24.610)                 reaches the far leg as a=sendonly (it answers recvonly, which comes
#                                          back to the caller as the 200), and the resume as no held direction;
#                                          the control, a re-INVITE that holds nothing, shows none at either end.
#                                          On a call a flow answered (an IVR menu: one leg) the hold is answered
#                                          200 recvonly by siphon-sip itself, the resume with no held direction
#   XCAP (TS 24.623) on a listener of    a front-end stand-in sets a forward-always on an IMS line through the
#     its own                             simservs document (GET, then PUT with If-Match), and the next call
#                                          handed over for the line is diverted through the S-CSCF to that
#                                          number (Diversion and History-Info, cause 302) and the organisation's
#                                          API shows the forward; a stranger's asserted identity is 403 and an
#                                          unsupported condition 409 with the ETag unmoved, and the next call
#                                          still diverts; deleting the rule rings the line again. The same
#                                          request from an untrusted source, without the token, or with an
#                                          Origin header, beside the one that is served. The no-answer forward
#                                          is not run here: it needs a stand-in that rings, is cancelled and
#                                          then takes the diverted leg on the same port.
#   XCAP, the default caller ID           a front-end stand-in writes presentation-restricted for a line; an
#     restriction (TS 24.607 OIR)         originating call out from it with no Privacy header reaches the
#                                          S-CSCF anonymous in From with Privacy: id and the identity still
#                                          asserted, and is kept as withheld; the same call carrying Privacy:
#                                          none presents; cleared over XCAP, the call with no header presents
#   XCAP, anonymous communication       a front-end stand-in writes the rejection rule for a line; a call
#     rejection (TS 24.611 ACR)           handed over for it with Privacy: id is answered 433 and kept as
#                                          withheld, while the same call carrying Privacy: none, the same
#                                          anonymous call to the other line, and (once the rule is cleared
#                                          over XCAP) the same call to this line are rung through the S-CSCF;
#                                          barring by identity is a 409 that says why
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
source "$here/build_once.sh"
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
# A desk phone registered at the PBX itself, at an address that is neither the S-CSCF's nor the stranger's.
desk_address=127.0.0.4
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
# The XCAP listener is bound in the stack's namespace and published nowhere: a front-end stand-in reaches it from
# its own source address, the only one the stack is told to trust, and 127.0.0.2 is a stranger to it too.
xcap_port=8091
xcap_source=127.0.0.5

work="$(mktemp -d)"
mkdir "$work/scenarios"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

# The XCAP listener is off unless asked for, so this run asks for it in a layer of its own, written here because
# it names a token file of this run: the token is made now and mounted read-only into siphon-pbx.
xcap_token="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
printf '%s\n' "$xcap_token" >"$work/xcap-token"
chmod 644 "$work/xcap-token"
cat >"$work/xcap.yml" <<LAYER
services:
  siphon-pbx:
    environment:
      SIPHON_PBX_XCAP_LISTEN: 127.0.0.1:$xcap_port
      SIPHON_PBX_XCAP_TRUSTED_SOURCES: $xcap_source
      SIPHON_PBX_XCAP_TOKEN_FILE: /xcap-token
    volumes:
      - $work/xcap-token:/xcap-token:ro
LAYER

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml" -f "$work/xcap.yml")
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
    # A leg that failed the S-CSCF stand-in's checks leaves the call unanswered, so the stand-in's own account of
    # what it received is the only place the mismatch is written down.
    if [ "$status" -ne 0 ]; then
      docker logs "$scscf_container" >"$work/scscf-unfinished.log" 2>&1 || true
      printf '\n===== the S-CSCF stand-in that never finished (last 60 lines)\n' >&2
      tail -n 60 "$work/scscf-unfinished.log" >&2 || true
    fi
    docker rm --force "$scscf_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${brief_bot_container:-}" ]; then
    docker rm --force "$brief_bot_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${pickup_caller_container:-}" ]; then
    docker rm --force "$pickup_caller_container" >/dev/null 2>&1 || true
  fi
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack and of each SIPp run are in %s\n' "$work" >&2
    # On a CI runner that directory is gone with the job, so the tail of each log goes into the job log.
    if [ -n "${CI:-}" ]; then
      for log in "$work"/*.log; do
        [ -f "$log" ] || continue
        printf '\n===== %s (last 150 lines)\n' "${log##*/}" >&2
        tail -n 150 "$log" >&2 || true
      done
      # The stack log interleaves every service, so its tail is mostly whichever was busiest last. The two
      # that decide a call get their own: every warning and error of the run, then their last lines.
      for service in siphon-pbx siphon-sip; do
        printf '\n===== %s: warnings and errors\n' "$service" >&2
        compose logs --no-color --no-log-prefix "$service" 2>&1 | grep -E ' (WARN|ERROR) |"level":"(WARN|ERROR)"' | tail -n 200 >&2 || true
        printf '\n===== %s (last 200 lines)\n' "$service" >&2
        compose logs --no-color --no-log-prefix --tail 200 "$service" >&2 2>&1 || true
      done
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

# own_flow_numbers <flow document>: adds the numbers the flow's inbound blocks claim to the organisation's own,
# which a flow may claim only from (the validator says number_not_owned otherwise). One already held is left as it is.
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
  local saved
  saved="$(api_call PUT "/flows/$id/draft" "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')")"
  jq -e '.validation.issues == []' <<<"$saved" >/dev/null ||
    fail "the flow \"$name\" does not validate: $(jq -c '.validation.issues' <<<"$saved")"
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
# expect_leg <request line> <odi> <asserted> <icid> [from] [scenario]: each a regular expression; the From
# is the asserted identity unless named, and the scenario isc_scscf_uas.xml unless named. A seventh argument
# says what the leg must carry for Privacy: `asked` (Privacy: id arrived) or `absent` (no Privacy: id did; the
# caller's own `Privacy: none` is relayed to the leg and is not a request to withhold); left out, it is not looked at.
expect_leg() {
  local template="${6:-isc_scscf_uas.xml}" scenario="$work/scenarios/isc_scscf_uas-$2.xml" from="${5:-$3}"
  local privacy_check=""
  # An eighth argument says what the leg must carry for a diversion (a forward from an IMS line): `none` (neither
  # Diversion nor History-Info arrived) or `<reason token>:<cause>:<diverting number, regex-escaped>`, the
  # diverting party being the served user in the IMS domain.
  local diversion_check=""
  case "${8:-}" in
    none) diversion_check='<ereg regexp="." search_in="hdr" header="Diversion:" check_it_inverse="true" assign_to="diversion" /> <ereg regexp="." search_in="hdr" header="History-Info:" check_it_inverse="true" assign_to="history" /> <log message="no diversion [$diversion] [$history]" />' ;;
    ?*:?*:?*)
      local reason cause diverting
      IFS=: read -r reason cause diverting <<<"$8"
      diversion_check="<ereg regexp=\"sip:$diverting@ims\\.example\\.test>;reason=$reason\" search_in=\"hdr\" header=\"Diversion:\" check_it=\"true\" assign_to=\"diversion\" /> <ereg regexp=\"sip:$diverting@ims\\.example\\.test[^>]*cause%3D$cause\" search_in=\"hdr\" header=\"History-Info:\" check_it=\"true\" assign_to=\"history\" /> <log message=\"diversion [\$diversion] [\$history]\" />"
      ;;
  esac
  case "${7:-}" in
    asked) privacy_check='<ereg regexp="id" search_in="hdr" header="Privacy:" check_it="true" assign_to="privacy" /> <log message="Privacy [$privacy]" />' ;;
    absent) privacy_check='<ereg regexp="id" search_in="hdr" header="Privacy:" check_it_inverse="true" assign_to="privacy" /> <log message="no Privacy [$privacy]" />' ;;
  esac
  # sed reads a backslash in its replacement as an escape, so each is doubled to reach the scenario as
  # written: without it `\+` arrived as `+` and the request-line check matched nothing.
  sed -e "s|EXPECT_REQUEST_LINE|${1//\\/\\\\}|" -e "s|EXPECT_ODI|$2|" \
    -e "s|EXPECT_ASSERTED|${3//\\/\\\\}|" -e "s|EXPECT_ICID|$4|" -e "s|EXPECT_FROM|${from//\\/\\\\}|" \
    -e "s|<!-- PRIVACY_CHECK -->|${privacy_check//|/\\|}|" \
    -e "s|<!-- DIVERSION_CHECK -->|${diversion_check//\\/\\\\}|" \
    -e "s|REFUSAL_STATUS|${refusal:-486}|" \
    "$here/$template" >"$scenario"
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
# [privacy]: the caller's Privacy header, none unless named. $scenario_source is the directory the scenario is
# read from, this one unless a step has written a scenario of its own. $request_target is what follows the user and
# the @ of the Request-URI and the To: the IMS domain with user=phone, as a number is dialled, unless a step
# names another.
request_target="ims.example.test;user=phone"
hand_over() {
  local scenario="$1" status="$2" user="$3" served="$4" sescase="$5" odi="$6" asserted="$7"
  local call_id="$8" from="${9:-$stack_address}" log="$work/sipp-$8.log" as_entry="" privacy="${10:-none}"
  [ "$route_form" = as-on-top ] && as_entry='<sip:[remote_ip]:[remote_port];lr>, '
  sed -e "s/EXPECTED_STATUS/$status/" -e "s|AS_ENTRY|$as_entry|" \
    -e "s|@ims\.example\.test;user=phone|@$request_target|g" "${scenario_source:-$here}/$scenario" \
    >"$work/scenarios/$status-$scenario"
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$status-$scenario" -i "$from" -p 5094 -s "$user" -cid_str "$call_id" \
    -key served "$served" -key sescase "$sescase" -key odi "$odi" -key asserted "$asserted" \
    -key icid "icid-$odi" -key scscf "$scscf_address" -key privacy "$privacy" -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$log" 2>&1
}

# hold_call <label> <hold direction> <how the first answer reads: held|free> <hand_over arguments after the
# scenario and the status>: a handed-over call that is put on hold (or, for the control, not) and resumed, from
# isc_invite_hold_uac.xml. The answer to a hold has to read a=recvonly; any other answer, and the answer to the
# resume, has to read no held direction at all.
hold_call() {
  local label="$1" direction="$2" answer="$3"
  local held_check resume_check
  shift 3
  resume_check='<ereg regexp="a=(sendonly|recvonly|inactive)" search_in="msg" check_it_inverse="true" assign_to="resumed" />'
  if [ "$answer" = held ]; then
    held_check='<ereg regexp="a=recvonly" search_in="msg" check_it="true" assign_to="held" />'
  else
    held_check='<ereg regexp="a=(sendonly|recvonly|inactive)" search_in="msg" check_it_inverse="true" assign_to="held" />'
  fi
  mkdir -p "$work/templated"
  sed -e "s|^a=HOLD_DIRECTION\$|a=$direction|" -e "s|^ *HELD_ANSWER_CHECK\$|${held_check//|/\\|}|" \
    -e "s|^ *RESUME_ANSWER_CHECK\$|${resume_check//|/\\|}|" "$here/isc_invite_hold_uac.xml" \
    >"$work/templated/hold-$label.xml"
  scenario_source="$work/templated" hand_over "hold-$label.xml" 200 "$@"
}

# forwarded_call <label> <hand_over arguments after the scenario and the status>: a handed-over call whose caller
# must be sent 181 Call Is Being Forwarded (TS 24.604) before the final response. isc_invite_uac.xml takes the 181
# as optional, so every other step stays what it was; here it is required, and its bare shape (no History-Info,
# no Diversion) is checked by the scenario either way.
forwarded_call() {
  local label="$1"
  shift
  mkdir -p "$work/templated"
  sed -e 's|<recv response="181" optional="true">|<recv response="181">|' "$here/isc_invite_uac.xml" \
    >"$work/templated/forwarded-$label.xml"
  grep -q '<recv response="181">' "$work/templated/forwarded-$label.xml" ||
    fail "the scenario for a forwarded call does not require the 181"
  scenario_source="$work/templated" hand_over "forwarded-$label.xml" 200 "$@"
}

# upload_prompt <name> <wav file>: uploads a prompt as the organisation's administrator; prints its id.
upload_prompt() {
  curl --silent --show-error --fail-with-body --cookie "$office_cookies" --cookie-jar "$office_cookies" \
    --resolve "office.test:$port:$stack_address" --header "x-requested-with: siphon-pbx" \
    --header "content-type: audio/wav" --data-binary "@$2" \
    "http://office.test:$port/api/v1/prompts?name=$(jq -rn --arg value "$1" '$value | @uri')" | jq -r .id
}

# call_record <call id>: the organisation's record of the call, once it has been written.
call_record() {
  local record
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

# engine_log: siphon-rtp's log with the ANSI escapes stripped, so a grep for `field=value` matches.
engine_log() {
  compose logs --no-color siphon-rtp | sed "s/$(printf '\033')\[[0-9;]*m//g"
}

step "starting the telephony stack, trusting an S-CSCF at $stack_address"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose pull --ignore-buildable --quiet-pull 2>/dev/null || true
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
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
  '{"name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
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

step "an originating call to the conference factory: continued to the S-CSCF unchanged, not run through the outbound flow"
# A handset merging a call into a conference sends an INVITE to the network's conference factory, then REFERs
# the parties to the focus the core answers with. The factory is at a host of its own, not the IMS domain, so
# a Request-URI rewritten into `sip:<number>@<IMS domain>;user=phone` (what the outbound flow does to a number)
# cannot pass the S-CSCF stand-in's request-line check. It is configured without parameters and sent with
# user=phone: the match is on scheme, user and host alone.
operator_call PUT "/operator/organisations/$organisation/conference-factory-uri" \
  '{"conference_factory_uri": "<sip:conf-factory@CONF.ims.example.test;user=phone>"}' |
  jq -e '.conference_factory_uri == "sip:conf-factory@conf.ims.example.test"' >/dev/null ||
  fail "the conference factory was not stored in its canonical form"
expect_leg 'INVITE sip:conf-factory@conf\.ims\.example\.test;user=phone SIP/2\.0' e2efactory \
  'sip:\+15550142@ims\.example\.test' icid-e2efactory '.*'
request_target="conf.ims.example.test;user=phone"
hand_over isc_invite_uac.xml 200 conf-factory sip:+15550101@ims.example.test orig e2efactory \
  sip:+15550142@ims.example.test "ims-factory-$run@example.invalid" ||
  fail "the call to the conference factory was not continued through the S-CSCF"
request_target="ims.example.test;user=phone"
leg_arrived "originating call to the conference factory"

step "the positive control: with the factory set, a number still goes out through the outbound flow"
expect_leg 'INVITE sip:\+15550199@ims\.example\.test;user=phone SIP/2\.0' e2enotfactory \
  'sip:\+15550100@ims\.example\.test;user=phone' icid-e2enotfactory
hand_over isc_invite_uac.xml 200 +15550199 sip:+15550101@ims.example.test orig e2enotfactory \
  sip:+15550101@ims.example.test "ims-notfactory-$run@example.invalid" ||
  fail "with a conference factory set, the call out was not answered through the S-CSCF"
leg_arrived "originating call out, conference factory set"

step "a voice bot's brief on a handed-over call: the asserted caller, from the S-CSCF alone"
# A terminating call for the colleague's IMS line reaches a flow that claims the line's number and hands the
# call to a bot (an endpoint bot told whose call it is, `context: full`), which reads its brief the way
# telephony.sh's stub does. The same call three ways, in this order, one bot connection each:
#
#   1. from the S-CSCF with a P-Asserted-Identity and a From the caller wrote that names someone else:
#      `caller.asserted` is the asserted number and `caller.number` is still the From's. The positive control
#      for the other two.
#   2. from the S-CSCF with no P-Asserted-Identity: no `asserted` key at all.
#   3. the identical INVITE as 1, headers and all, from a carrier's address that is not the S-CSCF: the
#      P-Served-User counts for nothing, so no `asserted` key, while `caller.number` is still the From's.
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
bot_port=9101
bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
bot_id="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$stack_address:$bot_port/stream" \
  --arg secret "$bot_secret" '{name: "Assistant", endpoint: $endpoint, secret: $secret, context: "full"}')" |
  jq -r .id)"
[ -n "$bot_id" ] && [ "$bot_id" != null ] || fail "the voice bot was not configured"
carrier_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stranger_address" '{
  name: "Carrier that is not the S-CSCF",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  source_networks: [$host]
}')" | jq -r .id)"
[ -n "$carrier_trunk" ] && [ "$carrier_trunk" != null ] || fail "the carrier trunk was not created"
publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "The colleague line, answered by a bot",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550102"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Admit the caller by the identity the network asserted.", max_secs: 30}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "ask"},
    {from: "ask", port: "completed", to: "done"},
    {from: "ask", port: "unavailable", to: "no-bot"}
  ]
}')" >/dev/null
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
forged_from="sip:+15550199@ims.example.test"
asserted_identity="sip:+15550142@ims.example.test"
# brief_call <label> <source address> <media port> <P-Asserted-Identity line, or empty>
brief_call() {
  local label="$1" source="$2" media="$3" line="$4" log="$work/sipp-brief-$1.log"
  if [ -n "$line" ]; then
    sed -e 's|AS_ENTRY|<sip:[remote_ip]:[remote_port];lr>, |' -e "s|PAI_LINE|$line|" \
      "$here/isc_invite_bot_uac.xml" >"$work/scenarios/brief-$label.xml"
  else
    sed -e 's|AS_ENTRY|<sip:[remote_ip]:[remote_port];lr>, |' -e '/PAI_LINE/d' \
      "$here/isc_invite_bot_uac.xml" >"$work/scenarios/brief-$label.xml"
  fi
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/brief-$label.xml" -i "$source" -p 5097 -mi "$source" -mp "$media" -s +15550102 \
    -cid_str "ims-brief-$label-$run@example.invalid" -key from "$forged_from" \
    -key served sip:+15550102@ims.example.test -key odi "e2ebrief$label" -key icid "icid-brief-$label" \
    -key scscf "$scscf_address" -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$log" 2>&1
}
brief_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$bot_port" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 3 --result /out/bot-brief.json)"
listening=""
for _ in $(seq 40); do
  if docker logs "$brief_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$brief_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub bot did not start listening"
}
brief_call asserted "$stack_address" 6097 "P-Asserted-Identity: <$asserted_identity>" || {
  tail -n 40 "$work/sipp-brief-asserted.log" >&2
  fail "the handed-over call was not served by the voice bot"
}
brief_call unasserted "$stack_address" 6098 "" || {
  tail -n 40 "$work/sipp-brief-unasserted.log" >&2
  fail "the handed-over call without a P-Asserted-Identity was not served by the voice bot"
}
brief_call untrusted "$stranger_address" 6099 "P-Asserted-Identity: <$asserted_identity>" || {
  tail -n 40 "$work/sipp-brief-untrusted.log" >&2
  fail "the same INVITE from a source that is not the S-CSCF was not served by the voice bot"
}
timeout 30 docker wait "$brief_bot_container" >/dev/null 2>&1 || true
docker logs "$brief_bot_container" >"$work/bot-brief.log" 2>&1 || true
docker rm --force "$brief_bot_container" >/dev/null 2>&1 || true
[ -s "$work/bot-brief.json" ] || fail "the stub standing in for the bot wrote no summary"
jq -e 'length == 3 and all(.brief.context.version == 1)' <"$work/bot-brief.json" >/dev/null ||
  fail "the bot was not served three calls with a context: $(cat "$work/bot-brief.json")"
jq -e --arg asserted "+15550142" --arg from "+15550199" '.[0].brief.context.caller
  | .asserted == $asserted and .number == $from and .privacy == "none"' <"$work/bot-brief.json" >/dev/null ||
  fail "a handed-over call's brief did not carry the asserted caller beside the From's: $(jq -c '.[0].brief.context.caller' <"$work/bot-brief.json")"
jq -e '.[1].brief.context.caller | (has("asserted") | not) and .number == "+15550199"' \
  <"$work/bot-brief.json" >/dev/null ||
  fail "a handed-over call with no P-Asserted-Identity was told an asserted caller: $(jq -c '.[1].brief.context.caller' <"$work/bot-brief.json")"
jq -e '.[2].brief.context.caller | (has("asserted") | not) and .number == "+15550199"' \
  <"$work/bot-brief.json" >/dev/null ||
  fail "a call from a source that is not the S-CSCF was told an asserted caller: $(jq -c '.[2].brief.context.caller' <"$work/bot-brief.json")"

step "a caller who asked for privacy: the handset's leg is anonymous in From, Privacy: id, identity still asserted"
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2eprivacy 'sip:\+15550142@ims\.example\.test' \
  icid-e2eprivacy 'sip:anonymous@anonymous\.invalid' isc_scscf_uas.xml asked
hand_over isc_invite_uac.xml 200 +15550101 sip:+15550101@ims.example.test term e2eprivacy \
  sip:+15550142@ims.example.test "ims-privacy-$run@example.invalid" "$stack_address" id ||
  fail "a terminating call from a caller who asked for privacy was not answered through the S-CSCF"
leg_arrived "terminating ring for a caller who asked for privacy"

step "the control: the same call from a caller who asked for nothing shows their identity and no Privacy"
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2eshown 'sip:\+15550142@ims\.example\.test' \
  icid-e2eshown 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml absent
hand_over isc_invite_uac.xml 200 +15550101 sip:+15550101@ims.example.test term e2eshown \
  sip:+15550142@ims.example.test "ims-shown-$run@example.invalid" "$stack_address" none ||
  fail "a terminating call from a caller who asked for nothing was not answered through the S-CSCF"
leg_arrived "terminating ring for a caller who asked for nothing"

step "a call held and resumed by the caller: the hold reaches the handset's leg as a=sendonly, the resume as no hold"
# The S-CSCF relays its caller's hold (TS 24.610 §4.5.2) as a re-INVITE on the dialog the PBX answered. siphon-sip
# relays it to the other leg of the call, so the far side (the S-CSCF stand-in, where the handset would be) is
# sent a=sendonly and answers a=recvonly, which comes back to the caller as the 200; the resume follows the same
# way. The PBX itself is never told: the call is not interrupted and no step of a flow runs for it.
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2ehold 'sip:\+15550142@ims\.example\.test' \
  icid-e2ehold 'sip:\+15550142@ims\.example\.test' isc_scscf_hold_uas.xml
hold_call two-leg sendonly held +15550101 sip:+15550101@ims.example.test term e2ehold \
  sip:+15550142@ims.example.test "ims-hold-$run@example.invalid" ||
  fail "the caller's hold and resume were not answered 200, the hold as recvonly"
leg_arrived "terminating ring, held and resumed by the caller"

step "the control: the same call with a re-INVITE that holds nothing shows no held direction at either end"
# Without it the step above would pass for any relay that put a=sendonly on every re-INVITE it sent.
expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2enohold 'sip:\+15550142@ims\.example\.test' \
  icid-e2enohold 'sip:\+15550142@ims\.example\.test' isc_scscf_refresh_uas.xml
hold_call no-hold sendrecv free +15550101 sip:+15550101@ims.example.test term e2enohold \
  sip:+15550142@ims.example.test "ims-nohold-$run@example.invalid" ||
  fail "a re-INVITE that holds nothing was not answered 200 without a held direction"
leg_arrived "terminating ring, re-INVITEd without a hold"

step "a hold on a call a flow answered (nothing to relay it to): siphon-sip answers it 200, recvonly"
# An IVR menu waiting for a key holds the call on siphon-rtp alone, one leg: the hold is answered there, a
# sendonly offer with recvonly (RFC 3264 §6.1), and the resume with no held direction.
api_call POST /extensions '{"number":"205","name":"Menu line","voicemail":false}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/205" \
  '{"impu": "sip:+15550105@ims.example.test"}' >/dev/null
hold_prompt="$(upload_prompt "Menu" "$here/prompt.wav")"
[ -n "$hold_prompt" ] && [ "$hold_prompt" != null ] || fail "the menu prompt was not created"
hold_menu_flow="$(publish_flow "$(jq -cn --arg prompt "$hold_prompt" '{
  name: "Menu line, held",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550105"]}},
    {id: "menu", position: {x: 200, y: 0}, block: {type: "ivr_menu", prompt: $prompt, attempts: 1,
      response_timeout_ms: 20000, digit_timeout_ms: 2000, options: [{port: "1", digits: "1"}]}},
    {id: "chose-one", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "nobody-chose", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "menu"},
    {from: "menu", port: "1", to: "chose-one"},
    {from: "menu", port: "no_input", to: "nobody-chose"},
    {from: "menu", port: "invalid", to: "nobody-chose"}
  ]
}')")"
hold_call one-leg sendonly held +15550105 sip:+15550105@ims.example.test term e2eoneleg \
  sip:+15550142@ims.example.test "ims-oneleg-$run@example.invalid" ||
  fail "the hold and resume of a call a flow answered were not answered 200, the hold as recvonly"
record="$(call_record "ims-oneleg-$run@example.invalid")"
jq -e --arg flow "$hold_menu_flow" '.final_code == 200 and .flow_id == $flow' <<<"$record" >/dev/null ||
  fail "the held call was not carried by the menu flow: $record"

step "a busy line with no mailbox: the phone's 486 reaches the caller as 486, so the core's busy services see it"
# An extension with no mailbox of its own has nothing to take a message, so a busy ring is answered busy.
# The S-CSCF refuses the PBX's ring leg as the busy phone would; the caller must be told 486 and not 480.
api_call POST /extensions '{"number":"204","name":"Goods lift","voicemail":false}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/204" \
  '{"impu": "sip:+15550104@ims.example.test"}' >/dev/null
refusal=486 expect_leg 'INVITE sip:\+15550104@ims\.example\.test SIP/2\.0' e2ebusy 'sip:\+15550142@ims\.example\.test' \
  icid-e2ebusy 'sip:\+15550142@ims\.example\.test' isc_scscf_refuses_uas.xml
hand_over isc_refused_uac.xml 486 +15550104 sip:+15550104@ims.example.test term e2ebusy \
  sip:+15550142@ims.example.test "ims-busy-$run@example.invalid" ||
  fail "a busy phone's 486 was not relayed to the caller as 486"
leg_arrived "terminating ring refused busy"

step "the control: the same line unreachable (480) still ends the call as 480"
refusal=480 expect_leg 'INVITE sip:\+15550104@ims\.example\.test SIP/2\.0' e2eunreach 'sip:\+15550142@ims\.example\.test' \
  icid-e2eunreach 'sip:\+15550142@ims\.example\.test' isc_scscf_refuses_uas.xml
hand_over isc_refused_uac.xml 480 +15550104 sip:+15550104@ims.example.test term e2eunreach \
  sip:+15550142@ims.example.test "ims-unreach-$run@example.invalid" ||
  fail "an unreachable line's call did not end 480"
leg_arrived "terminating ring refused unreachable"

step "a forward-always from an IMS line to an outside number: the diverted INVITE goes through the S-CSCF"
# The organisation has an outbound trunk (the unused carrier above), so a divert that left through a trunk
# would never reach the S-CSCF stand-in and the step would fail; the diverted leg has to arrive there, with the
# S-CSCF's Route, the caller the core asserted, the session's charging identifier, and the served user as the
# diverting party (TS 24.604) with the cause an unconditional forward carries. It uses extensions 207 and 208:
# 205 is the menu line the hold step above created and claimed a flow for.
api_call POST /extensions '{"number":"207","name":"Dock office","voicemail":false}' >/dev/null
api_call POST /extensions '{"number":"208","name":"Stockroom","voicemail":false}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/207" \
  '{"impu": "sip:+15550107@ims.example.test"}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/208" \
  '{"impu": "sip:+15550108@ims.example.test"}' >/dev/null
api_call PUT /extensions/207/forwarding '{"always":"+15550188"}' |
  jq -e '.forwarding.always == "+15550188"' >/dev/null || fail "extension 207 would not forward to a number outside"
expect_leg 'INVITE sip:\+15550188@ims\.example\.test;user=phone SIP/2\.0' e2efwd 'sip:\+15550142@ims\.example\.test' \
  icid-e2efwd 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml "" 'unconditional:302:\+15550107'
forwarded_call fwd +15550107 sip:+15550107@ims.example.test term e2efwd \
  sip:+15550142@ims.example.test "ims-forward-$run@example.invalid" ||
  fail "the forwarded call was not answered through the S-CSCF"
leg_arrived "an IMS line's forward to a number outside"

step "the control: an IMS line that forwards nothing is rung at its own identity, with no diversion"
expect_leg 'INVITE sip:\+15550108@ims\.example\.test SIP/2\.0' e2enoforward 'sip:\+15550142@ims\.example\.test' \
  icid-e2enoforward 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml "" none
hand_over isc_invite_uac.xml 200 +15550108 sip:+15550108@ims.example.test term e2enoforward \
  sip:+15550142@ims.example.test "ims-noforward-$run@example.invalid" ||
  fail "the call to a line that forwards nothing was not answered through the S-CSCF"
leg_arrived "an IMS line that forwards nothing"

step "XCAP: a front-end sets forward-always on an IMS line, and the next call is diverted through the S-CSCF"
# The IMS front-end reaches the simservs document (TS 24.623) on the XCAP listener, from the one source the stack
# trusts, with the shared token and the identities it asserts for the handset. Lines 209 and 210 are new, so no
# flow or earlier step has a claim on them. xcap_request.py runs in the stack's namespace because the listener
# is published nowhere.
api_call POST /extensions '{"number":"209","name":"Front desk","voicemail":false}' >/dev/null
api_call POST /extensions '{"number":"210","name":"Back office","voicemail":false}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/209" \
  '{"impu": "sip:+15550109@ims.example.test"}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/210" \
  '{"impu": "sip:+15550110@ims.example.test"}' >/dev/null
cp "$here/xcap_request.py" "$work/scenarios/xcap_request.py"

# xcap <xcap_request.py arguments>: one request from the front-end's address, printed as JSON.
xcap() {
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python -I /scenarios/xcap_request.py --port "$xcap_port" "$@"
}
# xcap_expect <status> <what it is> <xcap_request.py arguments>: the answer's status must be the one named;
# the answer stays in $xcap_result for the checks that follow.
xcap_expect() {
  local expected="$1" label="$2"
  shift 2
  xcap_result="$(xcap "$@")" || fail "the XCAP client could not send: $label"
  jq -e --argjson expected "$expected" '.status == $expected' <<<"$xcap_result" >/dev/null ||
    fail "$label: expected $expected, got $(jq -c '{status, body}' <<<"$xcap_result")"
}
# xcap_uri <xui> [selector]: the document's URI, or a node's, each part percent-encoded once.
xcap_uri() {
  printf '/simservs.ngn.etsi.org/users/%s/simservs.xml' "$(jq -rn --arg value "$1" '$value | @uri')"
  if [ -n "${2:-}" ]; then
    printf '/~~/%s' "$(jq -rn --arg value "$2" '$value | @uri')"
  fi
}
xui_209="sip:+15550109@ims.example.test"
xui_210="sip:+15550110@ims.example.test"
asserted_209='"sip:+15550109@ims.example.test", "tel:+15550109"'
asserted_210='"sip:+15550110@ims.example.test", "tel:+15550110"'
simservs_type="application/vnd.etsi.simservs+xml"
rule_selector='simservs/communication-diversion/cp:ruleset/cp:rule[@id="always"]'
# As the front-end sends it on every request: the source, the token and the asserted identities.
front_end=(--source "$xcap_source" --token "$xcap_token" --asserted "$asserted_209")

# The refusals first, each beside the request that is the same but for what is refused, the last of them.
xcap_expect 403 "a request from a source the stack does not trust" \
  --source "$stranger_address" --token "$xcap_token" --asserted "$asserted_209" GET "$(xcap_uri "$xui_209")"
xcap_expect 401 "a request with no token" \
  --source "$xcap_source" --asserted "$asserted_209" GET "$(xcap_uri "$xui_209")"
jq -e '.headers["www-authenticate"] == "Bearer realm=\"xcap\""' <<<"$xcap_result" >/dev/null ||
  fail "the 401 carries no challenge: $(jq -c .headers <<<"$xcap_result")"
xcap_expect 403 "a request carrying an Origin header" "${front_end[@]}" \
  --header "Origin: https://example.com" GET "$(xcap_uri "$xui_209")"
xcap_expect 403 "another line's identity asserted on this line's document" \
  --source "$xcap_source" --token "$xcap_token" --asserted "$asserted_210" GET "$(xcap_uri "$xui_209")"
xcap_expect 404 "a path outside the users tree" "${front_end[@]}" GET /xcap-caps/global/index

xcap_expect 200 "the document of the line the asserted identities name" "${front_end[@]}" \
  GET "$(xcap_uri "$xui_209")"
jq -e --arg type "$simservs_type" '.headers["content-type"] == $type and (.headers.etag | test("^\"[0-9a-f]{64}\"$"))' \
  <<<"$xcap_result" >/dev/null || fail "the document came back with the wrong type or ETag: $(jq -c .headers <<<"$xcap_result")"
etag_before="$(jq -r .headers.etag <<<"$xcap_result")"
jq -e '.body | contains("<cp:rule ") | not' <<<"$xcap_result" >/dev/null ||
  fail "a line that forwards nothing came with a rule: $(jq -r .body <<<"$xcap_result")"
xcap_expect 200 "the control: the line's own document, on the second line's identities" \
  --source "$xcap_source" --token "$xcap_token" --asserted "$asserted_210" GET "$(xcap_uri "$xui_210")"

step "XCAP: forward-always written with If-Match, then a call handed over for the line is diverted"
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><communication-diversion active="true"><NoReplyTimer>20</NoReplyTimer><cp:ruleset><cp:rule id="always"><cp:conditions></cp:conditions><cp:actions><forward-to><target>tel:+15550166</target><notify-caller>true</notify-caller></forward-to></cp:actions></cp:rule></cp:ruleset></communication-diversion></simservs>' \
  >"$work/scenarios/xcap-forward-always.xml"
xcap_expect 412 "a write with a stale If-Match" "${front_end[@]}" --content-type "$simservs_type" \
  --header 'If-Match: "0000"' --body-file /scenarios/xcap-forward-always.xml PUT "$(xcap_uri "$xui_209")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .forwarding.always == null' >/dev/null ||
  fail "a write refused 412 still changed the line's forward"
xcap_expect 200 "the write with the ETag the document had" "${front_end[@]}" --content-type "$simservs_type" \
  --header "If-Match: $etag_before" --body-file /scenarios/xcap-forward-always.xml PUT "$(xcap_uri "$xui_209")"
etag_after="$(jq -r .headers.etag <<<"$xcap_result")"
[ "$etag_after" != "$etag_before" ] || fail "the write left the document's ETag where it was"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .forwarding.always == "+15550166"' >/dev/null ||
  fail "the organisation's API does not show the forward the front-end wrote"

expect_leg 'INVITE sip:\+15550166@ims\.example\.test;user=phone SIP/2\.0' e2exfwd 'sip:\+15550142@ims\.example\.test' \
  icid-e2exfwd 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml "" 'unconditional:302:\+15550109'
forwarded_call xcap-fwd +15550109 sip:+15550109@ims.example.test term e2exfwd \
  sip:+15550142@ims.example.test "ims-xcap-forward-$run@example.invalid" ||
  fail "the call for the line the front-end set to forward was not diverted through the S-CSCF"
leg_arrived "a forward the front-end wrote over XCAP"

step "XCAP: a stranger's identity and an unsupported condition change nothing, and the next call still diverts"
xcap_expect 403 "a stranger's asserted identity writing the line's document" \
  --source "$xcap_source" --token "$xcap_token" --asserted "$asserted_210" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-forward-always.xml PUT "$(xcap_uri "$xui_209")"
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><communication-diversion active="true"><NoReplyTimer>20</NoReplyTimer><cp:ruleset><cp:rule id="roaming"><cp:conditions><roaming/></cp:conditions><cp:actions><forward-to><target>tel:+15550177</target></forward-to></cp:actions></cp:rule></cp:ruleset></communication-diversion></simservs>' \
  >"$work/scenarios/xcap-unsupported.xml"
# notify-caller true is what a handset writes (and the TS 24.604 default), and is what the call above was
# diverted under: the caller was sent its 181. False cannot be honoured, so it is refused and not kept.
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><communication-diversion active="true"><NoReplyTimer>20</NoReplyTimer><cp:ruleset><cp:rule id="always"><cp:conditions></cp:conditions><cp:actions><forward-to><target>tel:+15550177</target><notify-caller>false</notify-caller></forward-to></cp:actions></cp:rule></cp:ruleset></communication-diversion></simservs>' \
  >"$work/scenarios/xcap-notify-false.xml"
xcap_expect 409 "a rule that asks for the caller not to be notified" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-notify-false.xml PUT "$(xcap_uri "$xui_209")"
jq -e '.body | contains("notify-caller")' <<<"$xcap_result" >/dev/null ||
  fail "the 409 does not name notify-caller: $(jq -c . <<<"$xcap_result")"
xcap_expect 409 "a rule with a condition this server cannot keep" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-unsupported.xml PUT "$(xcap_uri "$xui_209")"
jq -e '.headers["content-type"] == "application/xcap-error+xml" and (.body | contains("<cannot-insert phrase="))' \
  <<<"$xcap_result" >/dev/null || fail "the 409 is not an xcap-error saying why: $(jq -c . <<<"$xcap_result")"
xcap_expect 200 "the document after the refusals" "${front_end[@]}" GET "$(xcap_uri "$xui_209")"
[ "$(jq -r .headers.etag <<<"$xcap_result")" = "$etag_after" ] ||
  fail "a refused write moved the document's ETag"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .forwarding.always == "+15550166"' >/dev/null ||
  fail "a refused write changed the line's forward"
expect_leg 'INVITE sip:\+15550166@ims\.example\.test;user=phone SIP/2\.0' e2exfwdagain 'sip:\+15550142@ims\.example\.test' \
  icid-e2exfwdagain 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml "" 'unconditional:302:\+15550109'
forwarded_call xcap-fwd-again +15550109 sip:+15550109@ims.example.test term e2exfwdagain \
  sip:+15550142@ims.example.test "ims-xcap-forward-again-$run@example.invalid" ||
  fail "after the refused writes the call was no longer diverted through the S-CSCF"
leg_arrived "a forward that refused writes left alone"

step "XCAP: the rule deleted, and the line rings itself again (the control for the diverted calls above)"
xcap_expect 200 "the rule deleted" "${front_end[@]}" DELETE "$(xcap_uri "$xui_209" "$rule_selector")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .forwarding.always == null' >/dev/null ||
  fail "deleting the rule left the line's forward in place"
xcap_expect 404 "the rule deleted a second time" "${front_end[@]}" DELETE "$(xcap_uri "$xui_209" "$rule_selector")"
expect_leg 'INVITE sip:\+15550109@ims\.example\.test SIP/2\.0' e2exfwdgone 'sip:\+15550142@ims\.example\.test' \
  icid-e2exfwdgone 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml "" none
hand_over isc_invite_uac.xml 200 +15550109 sip:+15550109@ims.example.test term e2exfwdgone \
  sip:+15550142@ims.example.test "ims-xcap-forward-gone-$run@example.invalid" ||
  fail "with the rule deleted the call for the line was not rung at its own identity"
leg_arrived "a line whose forward the front-end deleted"

step "XCAP: the default caller ID restriction set on a line, and its originating call out leaves anonymous with Privacy: id"
# TS 24.607 OIR, permanent mode: the front-end writes default-behaviour presentation-restricted, and a call the
# line places with no Privacy header of its own is anonymised by the PBX (anonymous From, Privacy: id, the identity
# still asserted for the trust domain), as a caller who asked per call is. hand_over always sends a Privacy header
# (none unless named), so the calls with no header at all come from a copy of the scenario without that line.
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"><originating-identity-presentation-restriction active="true"><default-behaviour>presentation-restricted</default-behaviour></originating-identity-presentation-restriction></simservs>' \
  >"$work/scenarios/xcap-oir-restricted.xml"
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"><originating-identity-presentation-restriction active="true"><default-behaviour>presentation-not-restricted</default-behaviour></originating-identity-presentation-restriction></simservs>' \
  >"$work/scenarios/xcap-oir-presented.xml"
mkdir -p "$work/templated"
sed -e '/^Privacy: \[privacy\]$/d' "$here/isc_invite_uac.xml" >"$work/templated/isc_invite_no_privacy_uac.xml"
grep -q '^Privacy:' "$work/templated/isc_invite_no_privacy_uac.xml" &&
  fail "the scenario for a call with no Privacy header still carries one"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .withhold_caller_id == false' >/dev/null ||
  fail "a line nobody restricted withholds its caller ID"
xcap_expect 200 "the default behaviour written as restricted" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-oir-restricted.xml PUT "$(xcap_uri "$xui_209")"
# A PUT is answered 200 or 201 with no body (RFC 4825 section 7.8), so what it stored is read back below.
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .withhold_caller_id == true' >/dev/null ||
  fail "the organisation's API does not show the default the front-end wrote"
api_call GET /extensions | jq -e '.[] | select(.number == "210") | .withhold_caller_id == false' >/dev/null ||
  fail "writing one line's default changed the other line's"
xcap_expect 200 "the document read back" "${front_end[@]}" GET "$(xcap_uri "$xui_209")"
jq -e '.body | contains("<default-behaviour>presentation-restricted</default-behaviour>")' <<<"$xcap_result" >/dev/null ||
  fail "a GET does not show the default the line holds: $(jq -r .body <<<"$xcap_result")"

expect_leg 'INVITE sip:\+15550199@ims\.example\.test;user=phone SIP/2\.0' e2eoirout \
  'sip:\+15550100@ims\.example\.test;user=phone' icid-e2eoirout 'sip:anonymous@anonymous\.invalid' \
  isc_scscf_uas.xml asked
scenario_source="$work/templated" hand_over isc_invite_no_privacy_uac.xml 200 +15550199 sip:+15550109@ims.example.test orig \
  e2eoirout sip:+15550109@ims.example.test "ims-oir-out-$run@example.invalid" ||
  fail "an originating call out from a line that withholds by default was not answered through the S-CSCF"
leg_arrived "an originating call out from a line that withholds by default"
call_record "ims-oir-out-$run@example.invalid" | jq -e '.caller_withheld == true' >/dev/null ||
  fail "the call from a line that withholds by default was not kept as withheld: $(call_record "ims-oir-out-$run@example.invalid")"

step "the control: a call carrying Privacy: none from the same line presents (TS 24.607 temporary mode)"
expect_leg 'INVITE sip:\+15550199@ims\.example\.test;user=phone SIP/2\.0' e2eoirnone \
  'sip:\+15550100@ims\.example\.test;user=phone' icid-e2eoirnone \
  'sip:\+15550100@ims\.example\.test;user=phone' isc_scscf_uas.xml absent
hand_over isc_invite_uac.xml 200 +15550199 sip:+15550109@ims.example.test orig e2eoirnone \
  sip:+15550109@ims.example.test "ims-oir-none-$run@example.invalid" "$stack_address" none ||
  fail "an originating call out carrying Privacy: none was not answered through the S-CSCF"
leg_arrived "an originating call out carrying Privacy: none from a line that withholds by default"
call_record "ims-oir-none-$run@example.invalid" | jq -e '.caller_withheld == false' >/dev/null ||
  fail "a call carrying Privacy: none was kept as withheld: $(call_record "ims-oir-none-$run@example.invalid")"

step "the control: the default cleared over XCAP, the same call with no Privacy header presents"
xcap_expect 200 "the default behaviour written as not restricted" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-oir-presented.xml PUT "$(xcap_uri "$xui_209")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .withhold_caller_id == false' >/dev/null ||
  fail "the organisation's API still shows the default the front-end cleared"
expect_leg 'INVITE sip:\+15550199@ims\.example\.test;user=phone SIP/2\.0' e2eoirshown \
  'sip:\+15550100@ims\.example\.test;user=phone' icid-e2eoirshown \
  'sip:\+15550100@ims\.example\.test;user=phone' isc_scscf_uas.xml absent
scenario_source="$work/templated" hand_over isc_invite_no_privacy_uac.xml 200 +15550199 sip:+15550109@ims.example.test orig \
  e2eoirshown sip:+15550109@ims.example.test "ims-oir-shown-$run@example.invalid" ||
  fail "an originating call out from a line that presents was not answered through the S-CSCF"
leg_arrived "an originating call out from a line that presents by default"

step "XCAP: anonymous communication rejection (TS 24.611) set on a line, and a terminating call carrying Privacy: id is refused 433"
# The front-end writes an incoming-communication-barring rule with the anonymous condition and allow false; the PBX
# answers an anonymous call for that line 433 Anonymity Disallowed itself, before the S-CSCF stand-in is sent
# anything. Controls beside it: the same call carrying Privacy: none rings the line, the same anonymous call to the
# other line (nobody set it there) rings it, any other barring is a 409 that says why, and cleared over XCAP the
# anonymous call rings again. isc_refused_uac.xml carries no Privacy header, so its copy here gets one.
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><incoming-communication-barring active="true"><cp:ruleset><cp:rule id="rule1"><cp:conditions><anonymous/></cp:conditions><cp:actions><allow>false</allow></cp:actions></cp:rule></cp:ruleset></incoming-communication-barring></simservs>' \
  >"$work/scenarios/xcap-acr-on.xml"
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><incoming-communication-barring active="true"><cp:ruleset><cp:rule id="rule1"><cp:conditions><cp:identity><cp:one id="sip:+15550123@example.test"/></cp:identity></cp:conditions><cp:actions><allow>false</allow></cp:actions></cp:rule></cp:ruleset></incoming-communication-barring></simservs>' \
  >"$work/scenarios/xcap-icb-identity.xml"
printf '%s' '<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><incoming-communication-barring active="true"><cp:ruleset/></incoming-communication-barring></simservs>' \
  >"$work/scenarios/xcap-acr-off.xml"
mkdir -p "$work/templated"
sed -e 's|^P-Asserted-Identity: <\[asserted\]>$|&\nPrivacy: [privacy]|' "$here/isc_refused_uac.xml" >"$work/templated/isc_refused_private_uac.xml"
grep -q '^Privacy: \[privacy\]$' "$work/templated/isc_refused_private_uac.xml" ||
  fail "the scenario for a refused call carrying Privacy did not get its header"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .reject_anonymous == false' >/dev/null ||
  fail "a line nobody set rejects anonymous callers"
xcap_expect 200 "the anonymous communication rejection rule written" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-acr-on.xml PUT "$(xcap_uri "$xui_209")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .reject_anonymous == true' >/dev/null ||
  fail "the organisation's API does not show the rejection the front-end wrote"
api_call GET /extensions | jq -e '.[] | select(.number == "210") | .reject_anonymous == false' >/dev/null ||
  fail "writing one line's rejection changed the other line's"
xcap_expect 200 "the document read back" "${front_end[@]}" GET "$(xcap_uri "$xui_209")"
jq -e '.body | contains("<anonymous/>") and contains("<allow>false</allow>")' <<<"$xcap_result" >/dev/null ||
  fail "a GET does not show the rule the line holds: $(jq -r .body <<<"$xcap_result")"

scenario_source="$work/templated" hand_over isc_refused_private_uac.xml 433 +15550109 sip:+15550109@ims.example.test term e2eacr \
  sip:+15550142@ims.example.test "ims-acr-$run@example.invalid" "$stack_address" id ||
  fail "an anonymous terminating call to a line that rejects anonymous callers was not refused 433"
call_record "ims-acr-$run@example.invalid" | jq -e '.final_code == 433 and .caller_withheld == true' >/dev/null ||
  fail "the refused anonymous call was not kept as a 433 from a withheld caller: $(call_record "ims-acr-$run@example.invalid")"

step "the control: the same call carrying Privacy: none rings the line that rejects anonymous callers"
expect_leg 'INVITE sip:\+15550109@ims\.example\.test SIP/2\.0' e2eacrnone 'sip:\+15550142@ims\.example\.test' \
  icid-e2eacrnone 'sip:\+15550142@ims\.example\.test' isc_scscf_uas.xml absent
hand_over isc_invite_uac.xml 200 +15550109 sip:+15550109@ims.example.test term e2eacrnone \
  sip:+15550142@ims.example.test "ims-acr-none-$run@example.invalid" "$stack_address" none ||
  fail "a call carrying Privacy: none was not rung through to a line that rejects anonymous callers"
leg_arrived "a call that is not anonymous to a line that rejects anonymous callers"

step "the control: the same anonymous call to the line nobody set rings it"
expect_leg 'INVITE sip:\+15550110@ims\.example\.test SIP/2\.0' e2eacrother 'sip:\+15550142@ims\.example\.test' \
  icid-e2eacrother 'sip:anonymous@anonymous\.invalid' isc_scscf_uas.xml asked
hand_over isc_invite_uac.xml 200 +15550110 sip:+15550110@ims.example.test term e2eacrother \
  sip:+15550142@ims.example.test "ims-acr-other-$run@example.invalid" "$stack_address" id ||
  fail "an anonymous call to a line that does not reject anonymous callers was not rung through"
leg_arrived "an anonymous call to a line that does not reject anonymous callers"

step "XCAP: any other incoming barring is a 409 that says why, and the rejection stays"
xcap_expect 409 "barring a caller by identity" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-icb-identity.xml PUT "$(xcap_uri "$xui_209")"
jq -e '.body | contains("incoming communication barring is not supported")' <<<"$xcap_result" >/dev/null ||
  fail "the refusal does not say why: $(jq -r .body <<<"$xcap_result")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .reject_anonymous == true' >/dev/null ||
  fail "a refused write changed the rejection"

step "the control: the rule cleared over XCAP, the same anonymous call rings the line"
xcap_expect 200 "the service written with no rule" "${front_end[@]}" --content-type "$simservs_type" \
  --body-file /scenarios/xcap-acr-off.xml PUT "$(xcap_uri "$xui_209")"
api_call GET /extensions | jq -e '.[] | select(.number == "209") | .reject_anonymous == false' >/dev/null ||
  fail "the organisation's API still shows the rejection the front-end cleared"
expect_leg 'INVITE sip:\+15550109@ims\.example\.test SIP/2\.0' e2eacrcleared 'sip:\+15550142@ims\.example\.test' \
  icid-e2eacrcleared 'sip:anonymous@anonymous\.invalid' isc_scscf_uas.xml asked
hand_over isc_invite_uac.xml 200 +15550109 sip:+15550109@ims.example.test term e2eacrcleared \
  sip:+15550142@ims.example.test "ims-acr-cleared-$run@example.invalid" "$stack_address" id ||
  fail "an anonymous call to a line whose rejection was cleared was not rung through"
leg_arrived "an anonymous call to a line whose rejection was cleared"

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

step "a ringing IMS line picked up at another desk: the S-CSCF's forks are cancelled and the two talk"
# The S-CSCF forks an IMS line's leg in parallel to every registered device of the public identity: here
# the user's mobile and the desk phone beside it, which isc_scscf_forks_uas.xml alerts as two early
# dialogs. While they ring, a desk phone registered at the PBX itself dials the pickup code with the line's
# extension after it, the busy-lamp form. What has to come out of that:
#
#   - the IMS leg is CANCELled once, its 487 ACKed, and nothing more reaches either fork branch (the
#     S-CSCF stand-in's own exit status, see the scenario);
#   - the caller is answered and re-INVITEd onto the picking phone (isc_picked_up_uac.xml), and the
#     engine's per-leg counters show audio crossing both ways;
#   - the call log reads as a ring that extension answered, with the IMS line's leg kept as cancelled.
#
# The picking phone registers from an address of its own: the S-CSCF's address is the ISC trusted source,
# where a REGISTER is read as a third-party one. It needs the organisation's SIP domain to register under.
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "office.test"}' >/dev/null
pickup_password="$(api_call POST /extensions/203/credential | jq -r .password)"
[ -n "$pickup_password" ] && [ "$pickup_password" != null ] || fail "no credential was issued for 203"
api_call POST /feature-codes '{"code": "*8", "name": "Pick up", "action": {"kind": "pick_up"}}' >/dev/null ||
  fail "*8 was not claimed as a pickup code"
cp "$here/register_uac.xml" "$work/scenarios/register_uac.xml"
printf 'SEQUENTIAL\noffice.test;203;r%s\n' "$(date +%s%N)" >"$work/scenarios/register.csv"
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/register_uac.xml -inf /scenarios/register.csv -au 203 -ap "$pickup_password" \
  -m 1 -timeout 30s -i "$desk_address" -p 5106 "$stack_address:5060" >"$work/sipp-register-203.log" 2>&1 || {
  tail -n 40 "$work/sipp-register-203.log" >&2
  fail "the picking desk phone 203 did not register"
}
# The binding has to have reached siphon-pbx: the code is found only for a call tied to it.
pickup_seen=""
for _ in $(seq 40); do
  pickup_seen="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "203") | .contacts[] | .source // empty |
      select(contains(":5106"))] | first // empty')"
  [ -n "$pickup_seen" ] && break
  sleep 0.5
done
[ -n "$pickup_seen" ] || fail "203's binding from port 5106 never reached siphon-pbx"

expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' e2epickup 'sip:\+15550142@ims\.example\.test' \
  icid-e2epickup 'sip:\+15550142@ims\.example\.test' isc_scscf_forks_uas.xml
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/invite_picks_up_uac.xml" "$work/scenarios/invite_picks_up_uac.xml"
sed -e 's|AS_ENTRY|<sip:[remote_ip]:[remote_port];lr>, |' "$here/isc_picked_up_uac.xml" \
  >"$work/scenarios/isc_picked_up_uac.xml"
pickup_call="ims-picked-up-$run@example.invalid"
pickup_caller_container="$(docker run --detach $(sipp_network) --volume "$work/scenarios:/scenarios:ro" \
  "$sipp_image" -sf /scenarios/isc_picked_up_uac.xml -i "$stack_address" -p 5094 -mi "$stack_address" \
  -mp 6190 -s +15550101 -cid_str "$pickup_call" -key served sip:+15550101@ims.example.test -key sescase term \
  -key odi e2epickup -key asserted sip:+15550142@ims.example.test -key icid icid-e2epickup \
  -key scscf "$scscf_address" -m 1 -timeout 120s -timeout_error "$stack_address:5060")"

# The forks have to be alerting before the code is dialled, or the pickup finds nothing ringing. A branch
# shows in siphon-sip's live-call list only once the flow has rung the line.
pickup_ringing=""
for _ in $(seq 60); do
  pickup_ringing="$(operator_call GET /operator/system/calls |
    jq -c --arg id "$pickup_call" 'first(.value[] | select(.call_id == $id)) // empty')"
  [ -n "$pickup_ringing" ] && [ "$(jq '.branches | length' <<<"$pickup_ringing")" -ge 1 ] && break
  sleep 0.5
done
[ -n "$pickup_ringing" ] && [ "$(jq '.branches | length' <<<"$pickup_ringing")" -ge 1 ] || {
  docker logs "$pickup_caller_container" 2>&1 | tail -n 30 >&2 || true
  fail "the IMS line was not being rung, so there was nothing to pick up"
}
engine_lines_before="$(engine_log | wc -l)"

printf 'SEQUENTIAL\n203;office.test\n' >"$work/scenarios/pickup.csv"
pickup_picker_call="ims-picks-up-$run@example.invalid"
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_picks_up_uac.xml -inf /scenarios/pickup.csv -i "$desk_address" -p 5106 \
  -mi "$desk_address" -mp 6194 -s '*8201' -cid_str "$pickup_picker_call" -m 1 -timeout 90s \
  -timeout_error "$stack_address:5060" >"$work/sipp-$pickup_picker_call.log" 2>&1 || {
  tail -n 40 "$work/sipp-$pickup_picker_call.log" >&2
  docker logs "$pickup_caller_container" 2>&1 | tail -n 30 >&2 || true
  fail "dialling *8201 at the desk did not take the call ringing on the IMS line"
}
leg_arrived "IMS line's forked leg cancelled by the pickup"
pickup_caller_status="$(timeout 120 docker wait "$pickup_caller_container" 2>/dev/null || echo "did not finish")"
docker logs "$pickup_caller_container" >"$work/sipp-$pickup_call.log" 2>&1 || true
docker rm --force "$pickup_caller_container" >/dev/null 2>&1 || true
pickup_caller_container=""
[ "$pickup_caller_status" = 0 ] || {
  tail -n 40 "$work/sipp-$pickup_call.log" >&2
  fail "the picked-up IMS caller failed its own checks (exit: $pickup_caller_status)"
}

# The audio, from the engine's per-leg counters, each party's leg found by its own media socket.
pickup_legs=""
for _ in $(seq 30); do
  pickup_legs="$(engine_log | tail -n +"$((engine_lines_before + 1))" | grep -E 'leg="(near|far)"' || true)"
  printf '%s\n' "$pickup_legs" | grep >/dev/null 'leg="far"' && break
  sleep 1
done
printf '%s\n' "$pickup_legs" | grep >/dev/null 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the pickup: $pickup_legs"
# <address> <media port> <counter>: that party's own leg, last reported.
pickup_field() {
  printf '%s\n' "$pickup_legs" | grep "remote=${1//./\\.}:$2\\b" | grep -o "$3=[0-9]\+" | cut -d= -f2 |
    tail -n 1
}
pickup_caller_in="$(pickup_field "$stack_address" 6190 packets_in)"
pickup_caller_out="$(pickup_field "$stack_address" 6190 packets_out)"
pickup_picker_in="$(pickup_field "$desk_address" 6194 packets_in)"
pickup_picker_out="$(pickup_field "$desk_address" 6194 packets_out)"
[ -n "$pickup_caller_in" ] && [ -n "$pickup_caller_out" ] && [ -n "$pickup_picker_in" ] &&
  [ -n "$pickup_picker_out" ] ||
  fail "siphon-rtp reported no leg at one of the two parties' own media sockets: $pickup_legs"
# All four, because any three hold for a pair heard in one direction only.
[ "$pickup_caller_in" -gt 0 ] && [ "$pickup_caller_out" -gt 0 ] && [ "$pickup_picker_in" -gt 0 ] &&
  [ "$pickup_picker_out" -gt 0 ] ||
  fail "the picked-up pair did not carry audio both ways: caller in $pickup_caller_in out $pickup_caller_out, \
desk in $pickup_picker_in out $pickup_picker_out"
printf '   (the picked-up pair: the caller sent %s and was sent %s; the desk sent %s and was sent %s)\n' \
  "$pickup_caller_in" "$pickup_caller_out" "$pickup_picker_in" "$pickup_picker_out"

record="$(call_record "$pickup_call")"
jq -e '.final_code == 200 and .outcome.outcome == "answered" and .outcome.by == "203"' <<<"$record" \
  >/dev/null || fail "the picked-up IMS call was kept as $record"
jq -e '(.legs | length) == 1 and .legs[0].extension_number == "201" and .legs[0].outcome == "cancelled"' \
  <<<"$record" >/dev/null ||
  fail "the IMS line's leg of a picked-up call is not kept as cancelled: $(jq -c .legs <<<"$record")"
record="$(call_record "$pickup_picker_call")"
jq -e '.caller_extension == "203" and .dialled_number == "*8201" and .final_code == 200
  and .outcome.outcome == "answered"' <<<"$record" >/dev/null ||
  fail "the pickup's own call was kept as $record"

step "a handed-over call into a flow that records and transcribes it, then rings a colleague through the S-CSCF"
# **Whether a call an S-CSCF hands over can be recorded and transcribed.** A flow claims a number, and the call
# that reaches it is the S-CSCF's: the flow's Record step answers it (a recording is written from the engine's
# session, so the call is anchored there, the S-CSCF seeing one 200 with the engine's SDP and none of the
# answering party's), its Transcribe step copies the audio, and its Ring step then rings the colleague's IMS
# line back through the S-CSCF, so the pair is bridged on the engine under the trunk profile and the recording
# and the copy both have to carry on across it. Both legs stream real audio from SIPp (a pcap), so what is
# asserted is what the audio and the wire prove, never that a verb was accepted:
#
#   - two recording parts, numbered from one, each decoded by ffmpeg (which shares no code with the engine's
#     writer or the PBX's reader) to stereo with sound on both channels, listed by /recordings for the call;
#   - the engine's own closures, each of some length;
#   - a transcriber that was dialled twice (the caller alone before the bridge, both parties after it, the
#     copy the bridge took down being asked for again) and a stored transcript with both parties in it.
#
# Done twice, one per direction: a terminating session (the flow claims the served user's own number) and an
# originating one (the served user dials a number the flow claims).
#
# The same flow reached from a caller that is not the S-CSCF is not repeated here: telephony.sh records a call
# out to a carrier and a call rung to a phone, and transcribes a conversation, with this very shape ("a
# recorded call out", "a transcribed conversation"). The control that belongs beside this one is below: a call
# a flow answers and does not record, which is answered and anchored the same way and has no recording.
api_call POST /extensions '{"number":"206","name":"Recorded line","voicemail":false}' >/dev/null
operator_call PUT "/operator/organisations/$organisation/ims-lines/206" \
  '{"impu": "sip:+15550106@ims.example.test"}' >/dev/null
source "$here/recorded_part.sh"
python_image="${python_image:-python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f}"
transcriber_secret="a-transcriber-secret-for-this-run"
transcriber_port=9200
api_call PUT /transcriber "$(jq -cn --arg host "$stack_address" --arg port "$transcriber_port" \
  --arg secret "$transcriber_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.transcriber.has_secret == true and .transcriber.protected == true' >/dev/null ||
  fail "the transcriber was not configured"
# A hold of a couple of seconds between the recording and the ring, so the first recording part and the first
# copy have something to hold before the colleague's leg joins (the greeting is what keeps the caller there).
python3 -I - "$work/recorded-hold.wav" <<'PY'
import math, struct, sys, wave
with wave.open(sys.argv[1], 'wb') as hold:
    hold.setnchannels(1)
    hold.setsampwidth(2)
    hold.setframerate(8000)
    hold.writeframes(b''.join(struct.pack('<h', int(6000 * math.sin(2 * math.pi * 440 * n / 8000)))
                              for n in range(8000 * 2)))
PY
recorded_hold_prompt="$(upload_prompt "Hold" "$work/recorded-hold.wav")"
[ -n "$recorded_hold_prompt" ] && [ "$recorded_hold_prompt" != null ] || fail "the hold prompt was not created"
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
sed -e 's|AS_ENTRY|<sip:[remote_ip]:[remote_port];lr>, |' "$here/isc_invite_recorded_uac.xml" \
  >"$work/scenarios/isc_invite_recorded_uac.xml"

# recorded_flow <name> <number>: a flow claiming the number that records the call, transcribes it, holds the
# caller a moment and rings the extension 201 (its IMS line). Prints its id.
recorded_flow() {
  publish_flow "$(jq -cn --arg name "$1" --arg number "$2" --arg prompt "$recorded_hold_prompt" '{
    name: $name,
    nodes: [
      {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
      {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
      {id: "listen", position: {x: 400, y: 0}, block: {type: "transcribe", summarise: false}},
      {id: "hold", position: {x: 600, y: 0}, block: {type: "announcement", prompt: $prompt}},
      {id: "ring", position: {x: 800, y: 0}, block: {type: "ring_extension", extension: "201", timeout_secs: 20}},
      {id: "failed", position: {x: 400, y: 200}, block: {type: "hang_up"}},
      {id: "nobody", position: {x: 1000, y: 100}, block: {type: "hang_up"}}
    ],
    edges: [
      {from: "inbound", port: "next", to: "tape"},
      {from: "tape", port: "next", to: "listen"},
      {from: "tape", port: "failed", to: "failed"},
      {from: "listen", port: "next", to: "hold"},
      {from: "listen", port: "failed", to: "failed"},
      {from: "hold", port: "next", to: "ring"},
      {from: "ring", port: "no_answer", to: "nobody"},
      {from: "ring", port: "busy", to: "nobody"},
      {from: "ring", port: "unavailable", to: "nobody"}
    ]
  }')"
}

# recorded_isc_call <label> <orig|term> <dialled> <served identity> <asserted identity> <asserted regex> <flow id>
# <caller media port>: the whole check above, for one direction. The S-CSCF stand-in's receiving side is the
# colleague's leg, which has to arrive from the PBX bridged onto the caller the flow answered.
recorded_isc_call() {
  local label="$1" sescase="$2" dialled="$3" served="$4" asserted="$5" asserted_regex="$6" flow="$7" media="$8"
  local call_id="ims-recorded-$label-$run@example.invalid" odi="e2erecorded$label"
  local container transcribed saw
  container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_transcriber.py --host "$stack_address" --port "$transcriber_port" \
    --pbx "http://$stack_address:8080" --secret "$transcriber_secret" \
    --wrong-secret "a-credential-that-is-not-this-transcribers" \
    --connections 2 --max-secs 25)"
  transcribed=""
  for _ in $(seq 40); do
    if docker logs "$container" 2>&1 | grep "is listening on" >/dev/null; then
      transcribed=1
      break
    fi
    sleep 0.25
  done
  [ -n "$transcribed" ] || {
    docker logs "$container" 2>&1 | tail -n 20 >&2
    fail "the stub transcriber did not start listening ($label)"
  }
  expect_leg 'INVITE sip:\+15550101@ims\.example\.test SIP/2\.0' "$odi" "$asserted_regex" \
    "icid-$odi" "$asserted_regex" isc_scscf_bridged_uas.xml
  local lines_before
  lines_before="$(engine_log | wc -l)"
  docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/isc_invite_recorded_uac.xml -i "$stack_address" -p 5094 -mi "$stack_address" -mp "$media" \
    -s "$dialled" -cid_str "$call_id" -key served "$served" -key sescase "$sescase" -key odi "$odi" \
    -key asserted "$asserted" -key icid "icid-$odi" -key scscf "$scscf_address" \
    -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker logs "$container" 2>&1 | tail -n 30 >&2
    fail "the $label call was not answered, recorded and bridged onto the colleague's IMS leg"
  }
  leg_arrived "the colleague's IMS leg, bridged onto a recorded caller ($label)"

  local record id parts position node
  record="$(call_record "$call_id")"
  jq -e --arg flow "$flow" '.flow_id == $flow and .final_code == 200
    and .outcome.outcome == "answered"' <<<"$record" >/dev/null ||
    fail "the recorded $label call was kept as $record"
  # Both steps left by `next`, asserted positively: a Record or Transcribe step that took its failed port hangs
  # the call up, so the call would not have reached the colleague either, but the trace says which.
  for node in tape listen; do
    [ "$(jq -r --arg node "$node" '[.trace[] | select(.node == $node and .step == "left")][0].port' <<<"$record")" = next ] ||
      fail "the $node step did not leave by next ($label): $(jq -c --arg node "$node" '[.trace[] | select(.node == $node)]' <<<"$record")"
  done
  id="$(jq -r .id <<<"$record")"

  # The recording: two parts, numbered from one, stereo Ogg Opus with sound on both channels, listed for the call.
  parts="$(api_call GET "/calls/$id/recording")"
  [ "$(jq length <<<"$parts")" = 2 ] ||
    fail "a bridged recorded $label call must be kept in two parts, not $(jq length <<<"$parts"): $parts"
  jq -e '[.[].position] == [1, 2]' <<<"$parts" >/dev/null || fail "the parts are not numbered one then two ($label): $parts"
  jq -e 'all(.[]; .duration_ms > 500 and .bytes > 44 and .format == "ogg_opus" and .channels == 2)' <<<"$parts" >/dev/null ||
    fail "a part holds no audio worth the name, or is not stereo Ogg Opus ($label): $parts"
  for position in 1 2; do
    api_call GET "/calls/$id/recording/$position" >"$work/ims-$label-part-$position.opus"
    assert_recorded_part "$work/ims-$label-part-$position.opus" \
      "$(jq -r --argjson position "$position" '.[] | select(.position == $position) | .duration_ms' <<<"$parts")" 2 every
  done
  api_call GET "/recordings?limit=200" | jq -e --arg call "$id" \
    '[.recordings[] | select(.call.id == $call)] | length == 2 and all(.format == "ogg_opus" and .channels == 2)' \
    >/dev/null || fail "the recorded $label call's parts are not listed by /recordings: $(api_call GET "/recordings?limit=200")"
  # The engine's own account, the other implementation's word that it wrote audio rather than headers: one
  # closure per part, each of some length.
  local engine_durations closed reported
  engine_durations="$(engine_log | tail -n +"$((lines_before + 1))" |
    grep -o 'recording closed.*' | grep -o 'duration_ms=[0-9]\+' | cut -d= -f2 || true)"
  closed=0
  while read -r reported; do
    [ -n "$reported" ] || continue
    closed=$((closed + 1))
    [ "$reported" -gt 0 ] || fail "siphon-rtp recorded ${reported}ms of the $label call: asked, and wrote nothing"
  done <<<"$engine_durations"
  [ "$closed" -eq 2 ] ||
    fail "siphon-rtp reported $closed closed recordings for the bridged recorded $label call, not exactly two: $engine_durations"

  # The transcript: the sink exits after its second stream and its post (bounded, so a run that never
  # re-issued the copy fails here rather than hanging).
  for _ in $(seq 60); do
    if [ "$(docker inspect --format '{{.State.Running}}' "$container" 2>/dev/null)" = false ]; then
      break
    fi
    sleep 1
  done
  docker logs "$container" >"$work/transcriber-ims-$label-$run.log" 2>&1 || true
  docker rm --force "$container" >/dev/null 2>&1 || true
  saw="$(grep -F 'summary: ' "$work/transcriber-ims-$label-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
  [ -n "$saw" ] || {
    tail -n 40 "$work/transcriber-ims-$label-$run.log" >&2
    fail "the stub transcriber printed no summary, so no copy of the $label call's audio reached it"
  }
  jq -e '.streams | length == 2' <<<"$saw" >/dev/null || {
    printf '%s\n' "$saw" >&2
    fail "the engine dialled the transcriber $(jq -r '.streams | length' <<<"$saw") time(s), not twice ($label): the copy the bridge takes down was not asked for again"
  }
  jq -e '.streams[0] | .channels == 1 and .tracks == ["inbound"]' <<<"$saw" >/dev/null ||
    fail "the copy on the answered caller should carry the caller alone, in mono ($label): $saw"
  jq -e '.streams[1] | .channels == 2 and .tracks == ["inbound", "outbound"] and .frames > 0 and .spoke == [true, true]' \
    <<<"$saw" >/dev/null || fail "the copy after the bridge did not carry both parties' speech ($label): $saw"
  jq -e '.streams[0].session == .streams[1].session and (.streams[0].session | length) > 0' <<<"$saw" >/dev/null ||
    fail "the two streams named different sessions ($label)"
  jq -e '.post_statuses | length > 0 and (last == 204)' <<<"$saw" >/dev/null ||
    fail "the transcript was not accepted ($label): $(jq -c '.post_statuses' <<<"$saw")"
  api_call GET "/calls/$id/transcript" >"$work/ims-transcript-$label-$run.json"
  python3 "$here/transcript_check.py" "$work/ims-transcript-$label-$run.json" --one-segment-per-speaker ||
    fail "the stored transcript is not a transcript of this $label conversation (the faults are above)"
}

terminating_recorded_flow="$(recorded_flow "The recorded line, recorded and transcribed" "+15550106")"
recorded_isc_call terminating term +15550106 sip:+15550106@ims.example.test sip:+15550142@ims.example.test \
  'sip:\+15550142@ims\.example\.test' "$terminating_recorded_flow" 6210

step "an originating call to a number a flow claims: recorded and transcribed the same way"
# The served user dials a number the organisation's flow claims, read as a desk phone's dial is. The leg to the
# colleague asserts the served user, as every originating leg does.
originating_recorded_flow="$(recorded_flow "A dialled number, recorded and transcribed" "+15550107")"
recorded_isc_call originating orig +15550107 sip:+15550102@ims.example.test sip:+15550102@ims.example.test \
  'sip:\+15550102@ims\.example\.test' "$originating_recorded_flow" 6214

step "the control: a handed-over call a flow answers and does not record has no recording"
# Answered and anchored exactly as the call above, by the menu flow of the held call earlier; the difference is
# the Record step, so a recording appearing for the call above is the step's doing and not something every
# answered call on ISC gets.
api_call GET "/calls/$(jq -r .id <<<"$(call_record "ims-oneleg-$run@example.invalid")")/recording" |
  jq -e 'length == 0' >/dev/null || fail "a handed-over call with no Record step has a recording"

step "all IMS steps passed"
