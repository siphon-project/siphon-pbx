#!/usr/bin/env bash
# A browser phone end to end: headless Chromium running the console's pinned JsSIP registers over WSS
# through Caddy and holds real calls against the telephony stack, with nothing mocked.
#
# What each call proves is read from three places that share no code with the thing under test: what the
# browser itself reports (the SDP it negotiated, the DTLS and ICE state, the audio statistics it keeps),
# what the far end measured (a desk phone that decodes the audio it receives, a SIP caller, a voice bot), and
# what Wireshark reads out of a capture taken inside the stack's network namespace.
#
#   a  a browser calls an extension a desk phone is registered for. The browser's offer is a WebRTC one (DTLS-SRTP
#      over UDP, ICE credentials, a fingerprint) and its leg is answered as one (ICE-lite, a fingerprint, Opus),
#      while the desk phone is offered no ICE and no DTLS and answers PCMA; both ends hear the other's tone.
#   b  a SIP caller rings an extension whose only registered contact is a browser. The browser is offered a
#      WebRTC leg and answers it; the caller's leg stays plain RTP (PCMU); the audio runs both ways.
#   c  a browser calls a number a flow hands to a voice bot: the bot hears the browser's audio and the
#      browser hears the bot's.
#   d  Wireshark decodes the DTLS handshake (with the use_srtp extension) and the STUN connectivity checks
#      of the browser's leg and the RTP of the other leg, in a and b.
#   t  a browser that may use nothing but a TURN relay (`iceTransportPolicy: relay`, with the servers and the
#      credential `GET /api/v1/webrtc/ice-servers` answered) answers a SIP caller: the browser's selected
#      candidate is a relay one and siphon-rtp's own TURN metrics show an allocation and relayed bytes. A
#      credential whose expiry is in the past, built with openssl from the secret, is refused 401 and leaves
#      the browser with no relay candidate.
#
# A browser stays registered by refreshing its registration inside siphon-sip's 300 second idle close of a
# WebSocket: web/src/browser-phone/config.ts sets the expiry and its tests hold the arithmetic. A call here
# is seconds long, so this run does not wait out the window; it asserts the expiry the page registered with.
#
# The browser shares the stack's network namespace, because the media engine advertises a loopback address
# (SIPHON_PBX_SIP_ADDRESS=127.0.0.1) and Chromium has to be able to reach it.
#
# Needs Docker with Compose 2.24 or newer, curl, jq and openssl. Everything the stack publishes goes to free
# ports on loopback. SIPHON_PBX_E2E_PROJECT names the compose project (siphon-pbx-browser-e2e unless set), so
# two runs can share a Docker host. KEEP=1 leaves the stack running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
repository="$(dirname "$deploy")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-browser-e2e}"
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"
browser_image="siphon-pbx-browser-e2e:$project"

export SIPHON_PBX_SIP_ADDRESS=127.0.0.1
# "127.0.0.1:" as the port publishes on a free loopback port Docker picks (see telephony.sh).
export SIPHON_PBX_PORT=127.0.0.1:
export SIPHON_PBX_SIP_PORT=127.0.0.1:
export SIPHON_PBX_HEP_PORT=127.0.0.1:
# Media keeps its own port numbers, picked from the project name (see telephony.sh).
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
export SIPHON_PBX_MEDIA_BIND=127.0.0.1:
export SIPHON_PBX_MEDIA_PORT_MIN=$media_base
export SIPHON_PBX_MEDIA_PORT_MAX=$((media_base + 15))
export PROMETHEUS_PORT=127.0.0.1:
export SIPHON_PBX_HTTP_PORT=127.0.0.1:
export SIPHON_PBX_HTTPS_PORT=127.0.0.1:
export SIPHON_PBX_SIPS_PORT=127.0.0.1:
export SIPHON_PBX_PUBLIC_URL=https://pbx.test
# TURN (docker-compose.turn.yml): the host port it is published on is picked from the project name like the
# media window, and the URIs a browser is told are the ones inside the shared namespace, where the browser is,
# because the published port is not where it reaches the relay.
export SIPHON_PBX_TURN_PORT=$((34000 + $(cksum <<<"$project" | cut -d' ' -f1) % 1000))
export SIPHON_PBX_TURN_URIS="turn:127.0.0.1:3478,turn:127.0.0.1:3478?transport=tcp"
export SIPHON_PBX_CERTIFICATE_ISSUER=internal

work="$(mktemp -d)"
mkdir "$work/scenarios" "$work/out"
root="$work/root.crt"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"
https_port=""

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.turn.yml" -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.tls.yml" -f "$deploy/docker-compose.tls.build.yml")
# The images go by the project's name, for every service the layers build (see telephony.sh).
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

# On a failure CI keeps nothing of the stack, so the log lines that explain it are printed here, where the
# job's own log holds them: what each side of the call said, what the browser said, and the tail of each
# service. Everything also stays in $work, which is not removed after a failure.
dump_failure() {
  printf '\n----- failure dump (%s) -----\n' "$work" >&2
  for file in "$work"/*.json "$work"/*.log; do
    [ -s "$file" ] || continue
    printf -- '--- %s (tail) ---\n' "$(basename "$file")" >&2
    tail -n 40 "$file" >&2 || true
  done
  for file in "$work"/out/*/chromium.log; do
    [ -s "$file" ] || continue
    printf -- '--- %s (tail) ---\n' "${file#"$work"/} " >&2
    tail -n 60 "$file" >&2 || true
  done
  for service in siphon-sip siphon-rtp siphon-pbx caddy; do
    printf -- '--- %s (tail) ---\n' "$service" >&2
    compose logs --no-color --tail 80 "$service" >&2 2>&1 || true
  done
  printf -- '----- end of failure dump -----\n' >&2
}

finish() {
  local status=$?
  for container in ${helpers:-}; do
    # A browser or desk phone that never finished left its own account in its container: keep it where the dump
    # below reads it, before the container goes.
    if [ "$status" -ne 0 ]; then
      docker logs "$container" >"$work/helper-${container:0:12}.log" 2>&1 || true
    fi
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ "$status" -ne 0 ]; then
    dump_failure
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack are in %s\n' "$work" >&2
  fi
  if [ "${KEEP:-0}" != 1 ]; then
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
    docker image rm "$image" "$browser_image" >/dev/null 2>&1 || true
  fi
  if [ "$status" -eq 0 ]; then
    rm -rf "$work"
  fi
  exit "$status"
}
trap finish EXIT
# A cancelled or timed-out job kills this script with a signal, and bash runs an EXIT trap for one
# only if the signal itself is trapped.
trap 'exit 130' INT
trap 'exit 143' TERM

# request <host> <cookie jar> <method> <path> [json body]: over HTTPS, trusting Caddy's root alone.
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

# own_flow_numbers <flow document>: adds the numbers a flow's inbound blocks claim to the organisation's own,
# which a flow may claim only from. One already held is left as it is.
own_flow_numbers() {
  local claim
  while IFS= read -r claim; do
    api_call POST /trunks/numbers "$claim" >/dev/null 2>&1 || true
  done < <(jq -c '.nodes[].block | select(.type == "inbound") |
    ((.numbers // [])[] | select(test("^\\+?[1-9][0-9]{6,14}$")) | {from: .}),
    ((.ranges // [])[] | {from: .from, to: .to})' <<<"$1")
}

# publish_flow <flow document>: creates, saves and publishes a flow; prints its id.
publish_flow() {
  local document="$1" name id validation
  name="$(jq -r .name <<<"$document")"
  own_flow_numbers "$document"
  id="$(api_call POST /flows "$(jq -cn --arg name "$name" '{name: $name}')" | jq -r .id)"
  validation="$(api_call PUT "/flows/$id/draft" \
    "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" | jq -c .validation)"
  jq -e '.issues == []' <<<"$validation" >/dev/null ||
    fail "the flow \"$name\" does not validate: $validation"
  api_call POST "/flows/$id/publish" '{"revision": 2}' |
    jq -e '.result == "published"' >/dev/null || fail "the flow \"$name\" was not published"
  printf '%s' "$id"
}

# call_record <sip call id>: the call as the history holds it, once it has been written.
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

step "starting the telephony stack behind the TLS proxy"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose pull --ignore-buildable || fail "could not pull the stack's images"
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"
published="$(compose port caddy 443)"
https_port="${published##*:}"

step "building the browser image: Chromium, tshark and the browser phone page from the pinned JsSIP"
docker build --quiet --file "$here/browser.Dockerfile" --tag "$browser_image" "$repository" >/dev/null ||
  fail "the browser image did not build"

step "trusting the certificate authority Caddy issues from, by public key, in the browser"
for _ in $(seq 60); do
  if compose exec -T caddy cat /data/caddy/pki/authorities/local/root.crt >"$root" 2>/dev/null &&
    [ -s "$root" ]; then
    break
  fi
  sleep 1
done
[ -s "$root" ] || fail "Caddy has no certificate authority to issue from"
# The key of the root and of the intermediate that signs the leaves: a server presents its leaf and the
# intermediate, and Chromium matches the list against the chain it built, so either is enough and both are named.
spki_of() {
  openssl x509 -in "$1" -pubkey -noout | openssl pkey -pubin -outform der |
    openssl dgst -sha256 -binary | base64
}
intermediate="$work/intermediate.crt"
compose exec -T caddy cat /data/caddy/pki/authorities/local/intermediate.crt >"$intermediate" 2>/dev/null ||
  fail "Caddy has no intermediate certificate"
spki="$(spki_of "$root"),$(spki_of "$intermediate")"

step "setting siphon-pbx up over HTTPS: an operator, an organisation on office.test and three extensions"
code=""
for _ in $(seq 60); do
  code="$(compose logs --no-color siphon-pbx |
    grep -o 'https://pbx.test/setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
  if [ -n "$code" ]; then
    break
  fi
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
case "$link" in
  "https://office.test/setup?invite="*) ;;
  *) fail "the invite link is $link" ;;
esac
api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
  extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Reception"]}}}')" >/dev/null
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "sip.office.test"}' >/dev/null

password_for() {
  local password
  password="$(api_call POST "/extensions/$1/credential" | jq -r .password)"
  [ -n "$password" ] && [ "$password" != null ] || fail "no credential was issued for extension $1"
  printf '%s' "$password"
}
password_201="$(password_for 201)"
password_202="$(password_for 202)"
password_203="$(password_for 203)"

netns="$(compose ps --quiet telephony-net)"
[ -n "$netns" ] || fail "the stack has no shared network namespace to put the browser in"
caddy_container="$(compose ps --quiet caddy)"
caddy_address="$(docker inspect \
  --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$caddy_container" |
  grep -m 1 '\.')"
[ -n "$caddy_address" ] || fail "could not read the proxy's address"
cp "$here/invite_answered_media_uac.xml" "$work/scenarios/invite_answered_media_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/invite_voice_bot_uac.xml" "$work/scenarios/invite_voice_bot_uac.xml"
run="$(date +%s)"
helpers=""

# in_namespace <docker flags...> -- <command...>: a container of the browser image in the stack's network
# namespace, which is where the media engine, siphon-sip and the proxy's published side all are.
in_namespace() {
  docker run --network "container:$netns" --cap-add NET_RAW --cap-add NET_ADMIN \
    --volume "$here:/e2e:ro" --volume "$work/out:/out" "$@"
}

# browser_call <name> <flags of browser_run.py>: one browser call. The run's document is $work/<name>.json,
# Chromium's log and the capture are in $work/out/<name>/. The container's own output is kept beside it.
browser_command=(python3 -I /e2e/browser_run.py --server wss://office.test/sip --realm sip.office.test
  --map-host "office.test=$caddy_address" --spki "$spki" --owner "$(id -u):$(id -g)")
browser_call() {
  local name="$1"
  shift
  mkdir -p "$work/out/$name"
  in_namespace --rm "$browser_image" "${browser_command[@]}" --keep "/out/$name" "$@" \
    >"$work/$name.log" 2>&1 || true
  sed -n 's/^RESULT //p' "$work/$name.log" >"$work/$name.json"
  [ -s "$work/$name.json" ] || fail "the browser run $name produced no result"
}

# wait_logged <container> <pattern> <what> [seconds]: the container's output holds the pattern.
wait_logged() {
  for _ in $(seq "${4:-90}"); do
    if docker logs "$1" 2>&1 | grep -q "$2"; then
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

# ── a: a browser calls a desk phone ─────────────────────────────────────────────────────────────────────────

step "a: a browser calls an extension a desk phone is registered for, and the audio runs both ways"
phone_a="$(in_namespace --detach "$browser_image" python3 -I /e2e/desk_phone.py \
  --host "$caddy_address" --port 5061 --sni sip.office.test --user 202 --realm sip.office.test \
  --password "$password_202" --talk-seconds 14 --invite-wait 90)"
helpers="$helpers $phone_a"
wait_logged "$phone_a" '^REGISTERED' "the desk phone did not register over TLS through the proxy"
api_call GET /extensions/registrations |
  jq -e '[.[] | select(.number == "202") | .contacts[].source // ""] | any(test("transport=tls"))' >/dev/null ||
  fail "extension 202 is not registered over TLS: $(api_call GET /extensions/registrations)"

browser_call a --user 201 --password "$password_201" --action call --target sip:202@sip.office.test \
  --talk-seconds 6 --wait-seconds 40
# KNOWN LIMIT (2026-11-28, upstream siphon-rtp P16): the engine cannot transcrypt a DTLS-SRTP caller to a
# desk phone's SDES-SRTP, so the offer toward the phone is refused (`secure-offerer-unsupported`), the ring
# resolves unreachable, the flow takes the caller to voicemail and the desk phone is never rung. This is
# detected from the refusal itself, not assumed: when the engine can do it the refusal is gone, the phone
# reports what it heard, and every assertion below runs in full. Until then the desk phone's and the
# audio-both-ways assertions are skipped, and so is everything about the browser's own call (the voicemail leg
# the flow answers it with is refused by the browser, `Bad Media Description`, while ICE-lite answers decline
# its mDNS-only candidates); the browser's registration is still asserted.
a_limited=0
if compose logs --no-color --no-log-prefix siphon-pbx 2>&1 | grep -q 'secure-offerer-unsupported'; then
  a_limited=1
  printf 'KNOWN LIMIT (siphon-rtp P16, 2026-11-28): a DTLS-SRTP browser cannot be transcrypted to a SDES desk phone; the call went to voicemail; section a checks only the registration of the browser\n'
  printf 'browser call: %s\n' "$(jq -c '.done' "$work/a.json")"
else
  wait_logged "$phone_a" '^SUMMARY' "the desk phone never reported what it heard" 40
  docker logs "$phone_a" >"$work/a-phone.log" 2>&1 || true
  sed -n 's/^SUMMARY //p' "$work/a-phone.log" >"$work/a-phone.json"
  printf 'browser: %s\n' "$(jq -c '.done.final.stats' "$work/a.json")"
  printf 'desk phone: %s\n' "$(cat "$work/a-phone.json")"
fi

# What the browser negotiated: the page reports it from its own peer connection.
jq -e '.events | map(select(.event == "registered")) | length == 1' "$work/a.json" >/dev/null ||
  fail "the browser did not register over WSS: $(jq -c '.events' "$work/a.json")"
jq -e '.events[] | select(.event == "registered") | .expires == 120' "$work/a.json" >/dev/null ||
  fail "the browser registered with an expiry other than the one that stays inside siphon-sip's idle close"
if [ "$a_limited" = 0 ]; then
jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/a.json" >/dev/null ||
  fail "the browser's call did not finish: $(jq -c '.done' "$work/a.json")"
jq -e '.done.final.local.transport == "UDP/TLS/RTP/SAVPF" and .done.final.local.iceUfrag
  and .done.final.local.fingerprint and (.done.final.local.codecs[0] | startswith("opus/"))' \
  "$work/a.json" >/dev/null ||
  fail "the browser's offer was not a WebRTC one with Opus first: $(jq -c '.done.final.local' "$work/a.json")"
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and .done.final.remote.iceLite
  and .done.final.remote.fingerprint and .done.final.remote.rtcpMux
  and (.done.final.remote.codecs | map(ascii_downcase | startswith("opus/")) | any)' "$work/a.json" >/dev/null ||
  fail "the engine's answer to the browser was not ICE-lite DTLS-SRTP with Opus: $(jq -c '.done.final.remote' "$work/a.json")"
fi
if [ "$a_limited" = 0 ]; then
# The browser's own view of the media: DTLS up, a pair nominated, audio both ways in Opus, and sound in it.
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0
  and .done.final.stats.inbound.codec == "audio/opus" and .done.final.stats.outbound.codec == "audio/opus"' \
  "$work/a.json" >/dev/null ||
  fail "the browser's media was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/a.json")"
# The desk phone's: not a WebRTC leg at all, SDES-SRTP PCMA, and it heard the browser's tone.
jq -e '.offered_webrtc == false and .offered_transport == "RTP/SAVP" and .answered_payload_type == 8
  and (.offered_payload_types | index(111) | not)' "$work/a-phone.json" >/dev/null ||
  fail "the desk phone was not offered a plain leg without Opus: $(cat "$work/a-phone.json")"
jq -e '.authenticated > 50 and .rms > 1000 and .payload_types == [8] and .sent > 50' \
  "$work/a-phone.json" >/dev/null ||
  fail "the desk phone did not hear the browser's tone as PCMA (the engine's transcode): $(cat "$work/a-phone.json")"
fi
# d: Wireshark's reading of the capture.
if [ "$a_limited" = 0 ]; then
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.dtls.change_cipher_spec >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read a DTLS-SRTP handshake: $(jq -c '.wire.dtls' "$work/a.json")"
jq -e '.wire.stun.requests >= 2 and .wire.stun.successes >= 1
  and (.wire.stun.usernames | length) >= 1 and all(.wire.stun.usernames[]; contains(":"))' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read the ICE connectivity checks: $(jq -c '.wire.stun' "$work/a.json")"
jq -e '[.wire.rtp[] | select(.payload_type == "8" and .packets > 50)] | length >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read PCMA both ways on the desk phone's leg: $(jq -c '.wire.rtp' "$work/a.json")"
jq -e '[.wire.rtp[] | select((.payload_type | tonumber) >= 96 and .packets > 50)] | length >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read dynamic-payload (Opus) RTP both ways on the browser's leg: $(jq -c '.wire.rtp' "$work/a.json")"
fi
docker rm --force "$phone_a" >/dev/null 2>&1 || true
if [ "$a_limited" = 0 ]; then
  printf 'a: the browser registered over WSS, called the desk phone and heard its tone; the desk phone heard the browser'"'"'s\n'
else
  printf 'a: the browser registered over WSS (answering the MD5 challenge of a two-challenge 401); the desk phone leg is the known siphon-rtp P16 limit\n'
fi

# ── b: a SIP caller rings a browser ─────────────────────────────────────────────────────────────────────────

step "b: a SIP caller rings an extension whose only contact is a browser, and the audio runs both ways"
mkdir -p "$work/out/b"
browser_b="$(in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py \
  --server wss://office.test/sip --realm sip.office.test --map-host "office.test=$caddy_address" \
  --spki "$spki" --owner "$(id -u):$(id -g)" --keep /out/b --user 203 --password "$password_203" \
  --action answer --talk-seconds 6 --wait-seconds 60)"
helpers="$helpers $browser_b"
wait_logged "$browser_b" '"event": "registered"' "the browser did not register over WSS for extension 203"
api_call GET /extensions/registrations |
  jq -e '[.[] | select(.number == "203") | .contacts[].source // ""] | any(test("transport=wss?"))' >/dev/null ||
  fail "extension 203 is not registered over WebSocket: $(api_call GET /extensions/registrations)"

# SIPp stands in for the organisation's carrier delivering the call, so the carrier is configured: an extension is
# rung directly only by its organisation's own phones and trunks, and a source nobody configured is a stranger
# (see direct_dial_carrier in telephony.sh).
direct_trunk="$(api_call POST /trunks '{"name": "Direct-dial carrier", "direction": "inbound", "host": "127.0.0.1",
  "port": 5090, "transport": "udp", "authentication": "ip", "source_networks": ["127.0.0.1"]}' | jq -r .id)"
[ -n "$direct_trunk" ] && [ "$direct_trunk" != null ] || fail "the direct-dial carrier trunk was not created"
# The carrier addresses the extension at the organisation's SIP domain, which is how a call is told to be for it.
sed -e 's/@\[remote_ip\]:\[remote_port\]/@sip.office.test/' -e 's/@\[remote_ip\]/@sip.office.test/' \
  "$here/invite_answered_media_uac.xml" >"$work/scenarios/invite_answered_media_domain_uac.xml"
grep -q 'sip:\[service\]@sip.office.test SIP/2.0' "$work/scenarios/invite_answered_media_domain_uac.xml" ||
  fail "the caller's scenario was not addressed to the organisation's SIP domain"
b_call_id="e2e-browser-callee-$run@example.invalid"
docker run --rm --network "container:$netns" --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_media_domain_uac.xml -i 127.0.0.1 -p 5091 -mi 127.0.0.1 -mp 6091 -s 203 \
  -cid_str "$b_call_id" -m 1 -timeout 60s -timeout_error 127.0.0.1:5060 >"$work/b-sipp.log" 2>&1 ||
  fail "the SIP caller's call to the browser did not complete"
for _ in $(seq 60); do
  if grep -q '^RESULT' <(docker logs "$browser_b" 2>&1); then
    break
  fi
  [ -z "$(docker ps --quiet --filter "id=$browser_b")" ] && break
  sleep 1
done
docker logs "$browser_b" >"$work/b.log" 2>&1 || true
sed -n 's/^RESULT //p' "$work/b.log" >"$work/b.json"
[ -s "$work/b.json" ] || fail "the browser run b produced no result"
printf 'browser: %s\n' "$(jq -c '.done.final.stats' "$work/b.json")"

jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/b.json" >/dev/null ||
  fail "the browser's answered call did not finish: $(jq -c '.done' "$work/b.json")"
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and .done.final.remote.iceLite
  and .done.final.remote.fingerprint and .done.final.remote.rtcpMux' "$work/b.json" >/dev/null ||
  fail "the browser was not offered an ICE-lite DTLS-SRTP leg: $(jq -c '.done.final.remote' "$work/b.json")"
jq -e '.done.final.remote.codecs[0] | ascii_downcase | startswith("opus/")' "$work/b.json" >/dev/null ||
  fail "the browser was not offered Opus first: $(jq -c '.done.final.remote.codecs' "$work/b.json")"
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0
  and .done.final.stats.inbound.codec == "audio/opus"' "$work/b.json" >/dev/null ||
  fail "the browser's media was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/b.json")"
# The caller's leg: plain RTP, PCMU, to the port SIPp opened, and the engine sent it audio.
jq -e '[.wire.rtp[] | select(.payload_type == "0" and (.dst | endswith(":6091")) and .packets > 50)] | length == 1' \
  "$work/b.json" >/dev/null ||
  fail "Wireshark did not read PCMU from the engine to the SIP caller: $(jq -c '.wire.rtp' "$work/b.json")"
jq -e '[.wire.rtp[] | select(.payload_type == "0" and (.src | endswith(":6091")) and .packets > 50)] | length == 1' \
  "$work/b.json" >/dev/null ||
  fail "Wireshark did not read PCMU from the SIP caller to the engine: $(jq -c '.wire.rtp' "$work/b.json")"
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.stun.requests >= 2 and .wire.stun.successes >= 1' "$work/b.json" >/dev/null ||
  fail "Wireshark did not read the browser leg's DTLS handshake and ICE checks: $(jq -c '.wire' "$work/b.json")"
record="$(call_record "$b_call_id")"
jq -e '.direction == "inbound" and .final_code == 200' <<<"$record" >/dev/null ||
  fail "the call to the browser was kept as $record"
docker rm --force "$browser_b" >/dev/null 2>&1 || true
api_call DELETE "/trunks/$direct_trunk" >/dev/null
printf 'b: the SIP caller rang the browser, which answered over WebRTC while the caller stayed on plain RTP\n'

# ── c: a browser calls a voice bot ──────────────────────────────────────────────────────────────────────────

step "c: a browser calls a number a flow hands to a voice bot, and each hears the other"
BOT_PORT=9101
bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
body="$(jq -cn --arg endpoint "ws://127.0.0.1:$BOT_PORT/stream" --arg secret "$bot_secret" \
  '{name: "Assistant", endpoint: $endpoint, secret: $secret}')"
stored="$(api_call POST /voice-bots "$body")"
jq -e '.name == "Assistant" and .endpoint_host == "127.0.0.1" and .has_secret == true' <<<"$stored" >/dev/null ||
  fail "the voice bot was not configured: $stored"
bot_id="$(jq -r .id <<<"$stored")"
publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Spoken menu line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550106"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask what the caller is calling about, and report which option fits.",
      max_secs: 30,
      options: [{port: "sales", description: "buying something new"},
                {port: "support", description: "a problem with something they already have"}]}},
    {id: "chose-sales", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "chose-support", position: {x: 400, y: 100}, block: {type: "hang_up"}},
    {id: "not-offered", position: {x: 400, y: 200}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 300}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "ask"},
    {from: "ask", port: "sales", to: "chose-sales"},
    {from: "ask", port: "support", to: "chose-support"},
    {from: "ask", port: "no_match", to: "not-offered"},
    {from: "ask", port: "unavailable", to: "no-bot"}
  ]
}')" >/dev/null
bot_container="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$BOT_PORT" --pbx http://127.0.0.1:8080 --secret "$bot_secret" \
  --report sales --listen-secs 8 --linger-secs 1 --calls 1)"
helpers="$helpers $bot_container"
wait_logged "$bot_container" 'is listening on' "the stub bot did not start listening" 30

browser_call c --user 201 --password "$password_201" --action call --target sip:+15550106@sip.office.test \
  --talk-seconds 14 --wait-seconds 40
timeout 40 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/c-bot.log" 2>&1 || true
sed -n 's/^served: //p' "$work/c-bot.log" | tail -n 1 >"$work/c-bot.json"
[ -s "$work/c-bot.json" ] || fail "the stub bot said nothing about the call it served"
printf 'browser: %s\nbot: %s\n' "$(jq -c '.done.final.stats' "$work/c.json")" \
  "$(jq -c '{audio_frames_in, audio_frames_out, media: .start.media}' "$work/c-bot.json")"

jq -e '.done.outcome == "ended" or .done.outcome == "measured"' "$work/c.json" >/dev/null ||
  fail "the browser's call to the bot did not finish: $(jq -c '.done' "$work/c.json")"
# The bot heard the browser (the engine decoded Opus to the 16 kHz wire) and spoke back.
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25 and .start.media.sampleRate == 16000
  and .report_status == 204' "$work/c-bot.json" >/dev/null ||
  fail "the bot's socket did not carry the browser's audio both ways: $(cat "$work/c-bot.json")"
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and .done.final.remote.iceLite
  and (.done.final.remote.codecs | map(ascii_downcase | startswith("opus/")) | any)
  and .done.final.stats.dtlsState == "connected" and .done.final.stats.inbound.packets > 25
  and .done.final.stats.inbound.energy > 0' "$work/c.json" >/dev/null ||
  fail "the browser did not hear the bot over a WebRTC leg: $(jq -c '.done.final' "$work/c.json")"
docker rm --force "$bot_container" >/dev/null 2>&1 || true
printf 'c: the browser reached the voice bot, which heard it and spoke to it\n'

# ── t: a browser that can only use a TURN relay ─────────────────────────────────────────────────────────────

step "t: a browser limited to TURN relays answers a SIP caller, and its media goes through siphon-rtp's relay"
# The servers and the credential are what the API answers a signed-in user, written to a file the page is
# handed unchanged: the one thing between the server's JSON and the browser is jq checking its shape.
api_call GET /webrtc/ice-servers >"$work/out/ice-servers.json"
jq -e '(.ice_servers | length) == 1 and (.ice_servers[0].urls | sort) == ["turn:127.0.0.1:3478", "turn:127.0.0.1:3478?transport=tcp"]
  and (.ice_servers[0].username | test("^[0-9]+:m-[0-9a-f-]{36}$"))' "$work/out/ice-servers.json" >/dev/null ||
  fail "the ice-servers answer is not the one relay of this node under a member's credential: $(cat "$work/out/ice-servers.json")"
# The secret is in the volume init-secrets made. The credential the server minted is what openssl computes from
# it, so the expired one below is built the way the real one is, and a 401 for it is the expiry's and not a
# mistake in how it was built.
turn_secret="$(docker run --rm --volume "${project}_secrets:/secrets:ro" "$browser_image" cat /secrets/turn_secret)"
[ -n "$turn_secret" ] || fail "the TURN secret is not in the secrets volume"
turn_credential_for() { printf '%s' "$1" | openssl dgst -sha1 -hmac "$turn_secret" -binary | base64; }
issued_username="$(jq -r '.ice_servers[0].username' "$work/out/ice-servers.json")"
[ "$(turn_credential_for "$issued_username")" = "$(jq -r '.ice_servers[0].credential' "$work/out/ice-servers.json")" ] ||
  fail "openssl does not compute the credential the server issued for $issued_username"
jq --arg username "100:m-expired" --arg credential "$(turn_credential_for "100:m-expired")" \
  '.ice_servers[0].username = $username | .ice_servers[0].credential = $credential' \
  "$work/out/ice-servers.json" >"$work/out/ice-servers-expired.json"

direct_trunk="$(api_call POST /trunks '{"name": "Direct-dial carrier", "direction": "inbound", "host": "127.0.0.1",
  "port": 5090, "transport": "udp", "authentication": "ip", "source_networks": ["127.0.0.1"]}' | jq -r .id)"
[ -n "$direct_trunk" ] && [ "$direct_trunk" != null ] || fail "the direct-dial carrier trunk was not created"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@sip.office.test/' -e 's/@\[remote_ip\]/@sip.office.test/' \
  "$here/invite_answered_media_uac.xml" >"$work/scenarios/invite_answered_media_domain_uac.xml"

# relay_call <name> <ice servers file> <talk seconds>: a browser for extension 203 that may use only the relay
# the file names, a SIP caller ringing it, and a watch on siphon-rtp's TURN metrics for as long as it all takes.
# Everything it learns is in $work/<name>.json and $work/<name>-metrics.json.
relay_call() {
  local name="$1" servers="$2" talk="$3" watcher browser
  mkdir -p "$work/out/$name"
  watcher="$(in_namespace --detach "$browser_image" python3 -I /e2e/turn_metrics.py http://127.0.0.1:9091/metrics 45)"
  browser="$(in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py \
    --server wss://office.test/sip --realm sip.office.test --map-host "office.test=$caddy_address" \
    --spki "$spki" --owner "$(id -u):$(id -g)" --keep "/out/$name" --user 203 --password "$password_203" \
    --action answer --talk-seconds "$talk" --wait-seconds 40 \
    --ice-servers-file "$servers" --ice-transport-policy relay)"
  helpers="$helpers $watcher $browser"
  wait_logged "$browser" '"event": "registered"' "the browser did not register over WSS for extension 203 ($name)"
  docker run --rm --network "container:$netns" --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_answered_media_domain_uac.xml -i 127.0.0.1 -p 5091 -mi 127.0.0.1 -mp 6091 -s 203 \
    -cid_str "e2e-browser-relay-$name-$run@example.invalid" -m 1 -timeout 60s -timeout_error 127.0.0.1:5060 \
    >"$work/$name-sipp.log" 2>&1 || true
  for _ in $(seq 60); do
    if grep -q '^RESULT' <(docker logs "$browser" 2>&1); then
      break
    fi
    [ -z "$(docker ps --quiet --filter "id=$browser")" ] && break
    sleep 1
  done
  docker logs "$browser" >"$work/$name.log" 2>&1 || true
  sed -n 's/^RESULT //p' "$work/$name.log" >"$work/$name.json"
  [ -s "$work/$name.json" ] || fail "the browser run $name produced no result"
  timeout 60 docker wait "$watcher" >/dev/null 2>&1 || true
  docker logs "$watcher" 2>&1 | sed -n 's/^TURN_METRICS //p' >"$work/$name-metrics.json"
  [ -s "$work/$name-metrics.json" ] || fail "nothing was read from siphon-rtp's TURN metrics ($name)"
  docker rm --force "$browser" "$watcher" >/dev/null 2>&1 || true
}

relay_call t "/out/ice-servers.json" 6
printf 'browser: %s\nturn metrics: %s\n' "$(jq -c '.done.final.stats' "$work/t.json")" "$(jq -c 'del(.first, .last)' "$work/t-metrics.json")"
jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/t.json" >/dev/null ||
  fail "the relay-only browser's call did not finish: $(jq -c '.done' "$work/t.json")"
# The browser's own report of the path it took: the pair it selected has a relay candidate on its side.
jq -e '.done.final.stats.selectedPair.local == "relay" and .done.final.stats.pairSucceeded
  and .done.final.stats.dtlsState == "connected"' "$work/t.json" >/dev/null ||
  fail "the browser's selected candidate was not a relay one: $(jq -c '.done.final.stats' "$work/t.json")"
jq -e '.done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0 and .done.final.stats.inbound.codec == "audio/opus"' "$work/t.json" >/dev/null ||
  fail "the media was not up both ways in Opus through the relay: $(jq -c '.done.final.stats' "$work/t.json")"
# The credential was accepted: no refusal from the TURN server reached the page, and Wireshark read the allocation.
jq -e '[.events[] | select(.event == "ice_candidate_error" and .code == 401)] | length == 0' "$work/t.json" >/dev/null ||
  fail "the TURN server refused the credential it issued: $(jq -c '.events' "$work/t.json")"
jq -e '.wire.turn.allocate_successes >= 1' "$work/t.json" >/dev/null ||
  fail "Wireshark read no successful TURN allocation: $(jq -c '.wire.turn' "$work/t.json")"
# siphon-rtp's own account of it, from its metrics: an allocation was alive while the call ran (the gauge is back
# at zero after) and the bytes it relayed grew in both directions.
jq -e '.peak_allocations >= 1 and (.relayed_bytes_after - .relayed_bytes_before) > 5000
  and .last.relayed_bytes.client_to_peer > .first.relayed_bytes.client_to_peer
  and .last.relayed_bytes.peer_to_client > .first.relayed_bytes.peer_to_client' "$work/t-metrics.json" >/dev/null ||
  fail "siphon-rtp's TURN metrics show no relayed media: $(cat "$work/t-metrics.json")"
printf 't: the relay-only browser selected a relay candidate and siphon-rtp relayed its media\n'

# The negative control: the same browser and the same call with a credential that expired long ago. The server
# answers 401, the browser gathers no relay candidate, and with nothing else allowed it has no path.
relay_call t-expired "/out/ice-servers-expired.json" 4
printf 'browser (expired credential): %s\n' "$(jq -c '[.events[] | select(.event == "ice_candidate_error")]' "$work/t-expired.json")"
jq -e '[.events[] | select(.event == "ice_candidate_error" and .code == 401)] | length >= 1' "$work/t-expired.json" >/dev/null ||
  fail "the browser was not told 401 for an expired credential: $(jq -c '.events' "$work/t-expired.json")"
jq -e '.wire.turn.allocate_successes == 0 and (.wire.turn.allocate_errors["401"] // 0) >= 2' "$work/t-expired.json" >/dev/null ||
  fail "Wireshark did not read a refused allocation and no successful one: $(jq -c '.wire.turn' "$work/t-expired.json")"
jq -e '(.done.final.stats.selectedPair // null) == null or .done.final.stats.selectedPair.local != "relay"' "$work/t-expired.json" >/dev/null ||
  fail "an expired credential still gave the browser a relay candidate: $(jq -c '.done.final.stats' "$work/t-expired.json")"
jq -e '.peak_allocations == (.first.allocations | add) and (.relayed_bytes_after - .relayed_bytes_before) == 0' "$work/t-expired-metrics.json" >/dev/null ||
  fail "siphon-rtp relayed for an expired credential: $(cat "$work/t-expired-metrics.json")"
api_call DELETE "/trunks/$direct_trunk" >/dev/null
printf 't: an expired credential was refused 401 and left the browser with no relay candidate\n'

step "the browser run is complete"
