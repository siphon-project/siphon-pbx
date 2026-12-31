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
#      over UDP, ICE credentials, a fingerprint) and its leg is answered as one (full ICE, a fingerprint, Opus),
#      while the desk phone is offered no ICE and no DTLS and answers PCMA; both ends hear the other's tone.
#   b  a SIP caller rings an extension whose only registered contact is a browser. The browser is offered a
#      WebRTC leg and answers it; the caller's leg stays plain RTP (PCMU); the audio runs both ways.
#   x  a desk phone answers a SIP caller and transfers the call (a blind REFER) to an extension whose only contact is a
#      browser. The transfer is offered the browser's media form (full ICE, DTLS-SRTP, Opus), the browser answers
#      and hears the caller, the desk phone is told 200 on the REFER's subscription and released, and the call's
#      record holds an answered transfer leg at the browser's extension. Wireshark reads the DTLS and ICE.
#   y  a voice bot's warm transfer to an extension whose only contact is a browser: the consult rings the browser
#      with its own media form, the browser answers, and the caller is joined to it in place (siphon-sip 1.32.0, no
#      re-INVITE), the browser hearing the caller across the join. Wireshark reads the DTLS and ICE.
#   c  a browser calls a number a flow hands to a voice bot: the bot hears the browser's audio and the
#      browser hears the bot's.
#   d  Wireshark decodes the DTLS handshake (with the use_srtp extension) and the STUN connectivity checks
#      of the browser's leg and the RTP of the other leg, in a and b.
#   t  a browser that may use nothing but a TURN relay (`iceTransportPolicy: relay`, with the servers and the
#      credential `GET /api/v1/webrtc/ice-servers` answered) answers a SIP caller: the browser's selected
#      candidate is a relay one and siphon-rtp's own TURN metrics show an allocation and relayed bytes. A
#      credential whose expiry is in the past, built with openssl from the secret, is refused 401 and leaves
#      the browser with no relay candidate.
#   e  a browser that never registers places a web call into a flow on a single-use token an organisation's backend
#      asked for (`POST /api/v1/web-calls`, an API token with `calls:web`). The call is admitted and the token reads
#      back `in_progress` then `ended` under the browser's own Call-ID, and the call's record carries the backend's
#      marker. The same token again is refused 403; another organisation's token is refused 403 at this
#      organisation's address, unspent, and admitted at its own; a WebSocket INVITE with no token gets no answer and
#      is counted dropped. A web call into the voice-bot flow adds the bot's brief naming the marker.
#
#   g  web calls past the happy path. An organisation with no bot of its own reaches the bot the operator set for the
#      deployment, the bot's brief names the web call and the browser and the bot hear each other, and the record says the
#      bot ended it. A browser that hangs up itself is recorded as the caller's end, a flow that runs out as the flow's.
#      With the organisation's concurrent limit at 1 a second web call is refused 486 and counted, its token stays
#      issued and is admitted once the first call ends. An INVITE with a made-up token gets no answer and is counted
#      unknown, where an issued token on the same path is admitted. A web call naming no flow or number enters the
#      organisation's default flow (409 `no_default_flow` where it has none), and its record names that flow.
#
# SIPHON_PBX_E2E_TURN_MODE picks the TURN door the stack is run with. `mixed` (the default) is docker-compose.turn.yml
# with docker-compose.turns.yml: turn: on 3478 and turns: on 443 side by side. `tls` is docker-compose.turns-only.yml:
# siphon-rtp has no UDP listener, nothing publishes 3478, and the only relay a browser is told is
# turns:office.test:443?transport=tcp, which Caddy terminates by SNI. Section t runs in either; `mixed` adds section u, a
# browser that is given the turns: URI alone. The relay is reached on the organisation's own host (office.test), the one
# its WebSocket uses, and in both modes the console and WSS on that host and port are asserted in the same run.
#
# siphon-rtp runs with --ice-full (the compose layers pass it): a browser leg gets a full RFC 8445 agent, so the
# engine answers a browser's offer with its own credentials and no a=ice-lite. The sections run a, c, e, g, t and
# then b. Section t asserts relayed media both ways: siphon-rtp 0.30.2 relays to the engine's own media endpoints,
# so no engine limit is left open in this file.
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
turn_mode="${SIPHON_PBX_E2E_TURN_MODE:-mixed}"
case "$turn_mode" in
  mixed) export SIPHON_PBX_TURN_URIS="turn:127.0.0.1:3478,turn:127.0.0.1:3478?transport=tcp" ;;
  tls) ;;
  *) printf 'SIPHON_PBX_E2E_TURN_MODE is mixed or tls, not %s\n' "$turn_mode" >&2; exit 2 ;;
esac
export SIPHON_PBX_CERTIFICATE_ISSUER=internal

work="$(mktemp -d)"
mkdir "$work/scenarios" "$work/out"
root="$work/root.crt"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"
https_port=""

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.tls.yml" -f "$deploy/docker-compose.tls.build.yml")
if [ "$turn_mode" = tls ]; then
  layers+=(-f "$deploy/docker-compose.turns-only.yml")
else
  layers+=(-f "$deploy/docker-compose.turn.yml" -f "$deploy/docker-compose.turns.yml")
fi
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

# The organisation the flow helpers below act for: office.test's, unless a section says otherwise.
acting=api_call

# own_flow_numbers <flow document>: adds the numbers a flow's inbound blocks claim to the organisation's own,
# which a flow may claim only from. One already held is left as it is.
own_flow_numbers() {
  local claim
  while IFS= read -r claim; do
    "$acting" POST /trunks/numbers "$claim" >/dev/null 2>&1 || true
  done < <(jq -c '.nodes[].block | select(.type == "inbound") |
    ((.numbers // [])[] | select(test("^\\+?[1-9][0-9]{6,14}$")) | {from: .}),
    ((.ranges // [])[] | {from: .from, to: .to})' <<<"$1")
}

# publish_flow <flow document>: creates, saves and publishes a flow; prints its id.
publish_flow() {
  local document="$1" name id validation
  name="$(jq -r .name <<<"$document")"
  own_flow_numbers "$document"
  id="$("$acting" POST /flows "$(jq -cn --arg name "$name" '{name: $name}')" | jq -r .id)"
  validation="$("$acting" PUT "/flows/$id/draft" \
    "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" | jq -c .validation)"
  jq -e '.issues == []' <<<"$validation" >/dev/null ||
    fail "the flow \"$name\" does not validate: $validation"
  "$acting" POST "/flows/$id/publish" '{"revision": 2}' |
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
wait_logged "$phone_a" '^SUMMARY' "the desk phone never reported what it heard" 40
docker logs "$phone_a" >"$work/a-phone.log" 2>&1 || true
sed -n 's/^SUMMARY //p' "$work/a-phone.log" >"$work/a-phone.json"
printf 'browser: %s\n' "$(jq -c '.done.final.stats' "$work/a.json")"
printf 'desk phone: %s\n' "$(cat "$work/a-phone.json")"

# What the browser negotiated: the page reports it from its own peer connection.
jq -e '.events | map(select(.event == "registered")) | length == 1' "$work/a.json" >/dev/null ||
  fail "the browser did not register over WSS: $(jq -c '.events' "$work/a.json")"
jq -e '.events[] | select(.event == "registered") | .expires == 120' "$work/a.json" >/dev/null ||
  fail "the browser registered with an expiry other than the one that stays inside siphon-sip's idle close"
jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/a.json" >/dev/null ||
  fail "the browser's call did not finish: $(jq -c '.done' "$work/a.json")"
jq -e '.done.final.local.transport == "UDP/TLS/RTP/SAVPF" and .done.final.local.iceUfrag
  and .done.final.local.fingerprint and (.done.final.local.codecs[0] | startswith("opus/"))' \
  "$work/a.json" >/dev/null ||
  fail "the browser's offer was not a WebRTC one with Opus first: $(jq -c '.done.final.local' "$work/a.json")"
# Full ICE: the engine's answer carries its own credentials and is not ice-lite.
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and (.done.final.remote.iceLite | not)
  and .done.final.remote.iceUfrag and .done.final.remote.fingerprint and .done.final.remote.rtcpMux
  and (.done.final.remote.codecs | map(ascii_downcase | startswith("opus/")) | any)' "$work/a.json" >/dev/null ||
  fail "the engine's answer to the browser was not full-ICE DTLS-SRTP with Opus: $(jq -c '.done.final.remote' "$work/a.json")"
# The browser's own view of the media: DTLS up, a pair nominated, audio both ways in Opus, and sound in it.
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0
  and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus" and (.done.final.stats.outbound.codec | ascii_downcase) == "audio/opus"' \
  "$work/a.json" >/dev/null ||
  fail "the browser's media was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/a.json")"
# The desk phone's: not a WebRTC leg at all, SDES-SRTP PCMA, and it heard the browser's tone. The level is the
# tone after the browser's capture processing and Opus (about 900 measured on 2026-11-28; silence decodes to nearly zero).
jq -e '.offered_webrtc == false and .offered_transport == "RTP/SAVP" and .answered_payload_type == 8
  and (.offered_payload_types | index(111) | not)' "$work/a-phone.json" >/dev/null ||
  fail "the desk phone was not offered a plain leg without Opus: $(cat "$work/a-phone.json")"
jq -e '.authenticated > 50 and .rms > 300 and .payload_types == [8] and .sent > 50' \
  "$work/a-phone.json" >/dev/null ||
  fail "the desk phone did not hear the browser's tone as PCMA (the engine's transcode): $(cat "$work/a-phone.json")"
# d: Wireshark's reading of the capture.
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.dtls.change_cipher_spec >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read a DTLS-SRTP handshake: $(jq -c '.wire | {dtls, stun, conversations, first_bytes}' "$work/a.json")"
jq -e '.wire.stun.requests >= 2 and .wire.stun.successes >= 1
  and (.wire.stun.usernames | length) >= 1 and all(.wire.stun.usernames[]; contains(":"))' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read the ICE connectivity checks: $(jq -c '.wire.stun' "$work/a.json")"
jq -e '[.wire.rtp[] | select(.payload_type == "8" and .packets > 50)] | length >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read PCMA both ways on the desk phone's leg: $(jq -c '.wire | {rtp, conversations, first_bytes, unread}' "$work/a.json")"
jq -e '[.wire.rtp[] | select((.payload_type | tonumber) >= 96 and .packets > 50)] | length >= 2' "$work/a.json" >/dev/null ||
  fail "Wireshark did not read dynamic-payload (Opus) RTP both ways on the browser's leg: $(jq -c '.wire | {rtp, conversations, first_bytes, unread}' "$work/a.json")"
docker rm --force "$phone_a" >/dev/null 2>&1 || true
printf 'a: the browser registered over WSS, called the desk phone and heard its tone; the desk phone heard the browser'"'"'s\n'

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
bot_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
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
}')")"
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
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and (.done.final.remote.iceLite | not)
  and (.done.final.remote.codecs | map(ascii_downcase | startswith("opus/")) | any)
  and .done.final.stats.dtlsState == "connected" and .done.final.stats.inbound.packets > 25
  and .done.final.stats.inbound.energy > 0' "$work/c.json" >/dev/null ||
  fail "the browser did not hear the bot over a full-ICE WebRTC leg: $(jq -c '.done.final' "$work/c.json")"
docker rm --force "$bot_container" >/dev/null 2>&1 || true
printf 'c: the browser reached the voice bot, which heard it and spoke to it\n'

# ── e: a browser calls into a flow on a web-call token ──────────────────────────────────────────────────────

step "e: a browser that never registered calls into a flow on a single-use token, and nothing else gets in"

# bearer_call <host> <token> <method> <path> [json body]: what an organisation's backend sends: a token, no cookie
# and no X-Requested-With. Prints the status on the first line and the body after it.
bearer_call() {
  local host="$1" bearer="$2" method="$3" path="$4" body="${5:-}" status
  local arguments=(--silent --show-error --cacert "$root" --resolve "$host:$https_port:127.0.0.1"
    --request "$method" --header "authorization: Bearer $bearer" --write-out '%{http_code}'
    --output "$work/bearer.body")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  status="$(curl "${arguments[@]}" "https://$host:$https_port/api/v1$path")" || fail "curl could not reach $host"
  printf '%s\n' "$status"
  cat "$work/bearer.body"
}

# mint_web_call <host> <api token> <json body>: asks for a web-call token; prints the answer, which is a 201.
mint_web_call() {
  local reply
  reply="$(bearer_call "$1" "$2" POST /web-calls "$3")"
  [ "${reply%%$'\n'*}" = 201 ] || fail "a web-call token was not issued by $1: $reply"
  printf '%s' "${reply#*$'\n'}"
}

# web_call_state <host> <api token> <web call id>: what became of the token, as the backend that asked reads it.
web_call_state() {
  local reply
  reply="$(bearer_call "$1" "$2" GET "/web-calls/$3")"
  [ "${reply%%$'\n'*}" = 200 ] || fail "the web call $3 could not be read back: $reply"
  printf '%s' "${reply#*$'\n'}"
}

# counter <series>: one series of siphon-pbx's own metrics, 0 until it has been written.
counter() {
  in_namespace --rm "$browser_image" python3 -I -c '
import sys, urllib.request
for line in urllib.request.urlopen("http://127.0.0.1:9109/metrics").read().decode().splitlines():
    if line.startswith(sys.argv[1] + " "):
        print(line.split()[-1])
        break
else:
    print(0)' "$1"
}

# web_call_start <name> <wss url> <sip uri> <token> [flags of browser_run.py]: a browser that places one web call
# and registers nothing, started and left running; prints its container. It gathers host candidates only: the
# TURN servers a token's answer carries are section t's, and Chromium waits out a STUN and a TURN server that
# only answer on one of this namespace's two networks for 40 seconds before it sends the INVITE.
web_call_start() {
  local name="$1" server="$2" target="$3" token="$4"
  shift 4
  mkdir -p "$work/out/$name"
  in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py --server "$server" \
    --map-host "office.test=$caddy_address" --map-host "other.test=$caddy_address" \
    --spki "$spki" --owner "$(id -u):$(id -g)" --keep "/out/$name" --action web-call \
    --target "$target" --token "$token" "$@"
}

# web_call_result <name> <container>: waits for the run, keeps its document in $work/<name>.json.
web_call_result() {
  timeout 150 docker wait "$2" >/dev/null 2>&1 || true
  docker logs "$2" >"$work/$1.log" 2>&1 || true
  sed -n 's/^RESULT //p' "$work/$1.log" >"$work/$1.json"
  [ -s "$work/$1.json" ] || fail "the browser run $1 produced no result"
  docker rm --force "$2" >/dev/null 2>&1 || true
}

# watch_web_call <host> <api token> <web call id> <container>: the states the token passes through, in order,
# while the browser's call runs.
watch_web_call() {
  local seen="" state last=""
  # One read a second: a token may make 120 requests a minute (TOKEN_REQUESTS_PER_MINUTE), and the prompt below
  # keeps the call up for eight.
  for _ in $(seq 90); do
    state="$(web_call_state "$1" "$2" "$3" | jq -r .state)"
    if [ "$state" != "$last" ]; then
      seen="$seen $state"
      last="$state"
    fi
    [ -z "$(docker ps --quiet --filter "id=$4")" ] && break
    sleep 1
  done
  state="$(web_call_state "$1" "$2" "$3" | jq -r .state)"
  [ "$state" = "$last" ] || seen="$seen $state"
  printf '%s' "${seen# }"
}

# A prompt (eight seconds) long enough that the call is still up while the token is read back, and that the flow, not the browser,
# is what ends it. A steady tone, so that what the browser reports hearing (packets and energy) is the engine's
# announcement and not silence.
python3 -I -c '
import math, struct, sys, wave
with wave.open(sys.argv[1], "wb") as handle:
    handle.setnchannels(1)
    handle.setsampwidth(2)
    handle.setframerate(8000)
    handle.writeframes(b"".join(struct.pack("<h", int(12000 * math.sin(2 * math.pi * 440 * index / 8000))) for index in range(8000 * 8)))' "$work/announcement.wav"

# upload_announcement <host> <cookie jar> <name>: the eight-second prompt as that organisation's administrator; prints its id.
upload_announcement() {
  curl --silent --show-error --fail-with-body --cacert "$root" --cookie "$2" --cookie-jar "$2" \
    --resolve "$1:$https_port:127.0.0.1" --header "x-requested-with: siphon-pbx" \
    --header "content-type: audio/wav" --data-binary "@$work/announcement.wav" \
    "https://$1:$https_port/api/v1/prompts?name=$(uri_encoded "$3")" | jq -r .id
}

# announcement_document <name> <number> <prompt id>: a flow that answers, plays the prompt and hangs up.
announcement_document() {
  jq -cn --arg name "$1" --arg number "$2" --arg prompt "$3" '{
    name: $name,
    nodes: [
      {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
      {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
      {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
    ],
    edges: [
      {from: "inbound", port: "next", to: "greeting"},
      {from: "greeting", port: "next", to: "bye"}
    ]}'
}

# The organisation's own backend: a token that may do one thing, ask for web-call tokens.
web_backend="$(api_call POST /tokens '{"name": "Website backend", "scopes": ["calls:web"]}' | jq -r .token)"
[ -n "$web_backend" ] && [ "$web_backend" != null ] || fail "no API token for web calls was issued"
announcement_prompt="$(upload_announcement office.test "$office_cookies" "Web call announcement")"
[ -n "$announcement_prompt" ] && [ "$announcement_prompt" != null ] || fail "the announcement prompt was not created"
announcement_flow="$(publish_flow "$(announcement_document "Web call line" +15550107 "$announcement_prompt")")"

# A second organisation, with a flow of its own: the token of one is no token of the other.
other_organisation="$(operator_call POST /operator/organisations \
  '{"name": "Other Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
operator_call POST "/operator/organisations/$other_organisation/hostnames" '{"hostname": "other.test"}' >/dev/null
other_link="$(operator_call POST "/operator/organisations/$other_organisation/invite" \
  '{"email": "admin@other.example.com"}' | jq -r .link)"
case "$other_link" in
  "https://other.test/setup?invite="*) ;;
  *) fail "the second organisation's invite link is $other_link" ;;
esac
request other.test "$work/other-cookies" POST /setup "$(jq -cn --arg invite "${other_link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Other Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Kim Doe", password: "correct horse battery staple"},
  extensions: {first: "301", count: 1, names: ["Kim Doe"]}}}')" >/dev/null
operator_call PUT "/operator/organisations/$other_organisation/sip-domain" '{"sip_domain": "sip.other.test"}' >/dev/null
other_call() { request other.test "$work/other-cookies" "$@"; }
other_backend="$(other_call POST /tokens '{"name": "Website backend", "scopes": ["calls:web"]}' | jq -r .token)"
[ -n "$other_backend" ] && [ "$other_backend" != null ] || fail "no API token for web calls was issued to the second organisation"
other_prompt="$(upload_announcement other.test "$work/other-cookies" "Web call announcement")"
[ -n "$other_prompt" ] && [ "$other_prompt" != null ] || fail "the second organisation's prompt was not created"
acting=other_call
other_flow="$(publish_flow "$(announcement_document "Other web call line" +15550108 "$other_prompt")")"
acting=api_call

# The flow a web call runs in e1: Prepare bot, which keeps the caller ringing (a 180, no answer, no media) while
# the PBX tells the bot about the call and the bot reads its brief. A call that is ringing is up as far as the web
# call's state is concerned, and needs nothing from the media engine, which is what lets the state be read back
# as in_progress for as long as the bot takes to get ready.
prepare_body="$(jq -cn --arg endpoint "ws://127.0.0.1:$BOT_PORT/stream" --arg secret "$bot_secret" \
  --arg url "http://127.0.0.1:$BOT_PORT/prepare" \
  '{name: "Assistant", endpoint: $endpoint, secret: $secret, prepare_url: $url, context: "none"}')"
jq -e '.prepare_url != null' <<<"$(api_call PUT "/voice-bots/$bot_id" "$prepare_body")" >/dev/null ||
  fail "the voice bot was not given a prepare address"
prepared_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Web call line, prepared",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550109"]}},
    {id: "prepare", position: {x: 200, y: 0}, block: {type: "prepare_voice_bot", bot: $bot, max_wait_secs: 20}},
    {id: "ready", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "prepare"},
    {from: "prepare", port: "ready", to: "ready"},
    {from: "prepare", port: "unavailable", to: "no-bot"}
  ]
}')")"

# e1: the call is admitted and the token's state follows it. The marker is the backend's own label.
marker="order-e2e-$run"
minted="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$prepared_flow" --arg marker "$marker" \
  '{flow: $flow, marker: $marker, caller_name: "Website visitor", ttl_secs: 60}')")"
web_call_id="$(jq -r .id <<<"$minted")"
web_call_token="$(jq -r .token <<<"$minted")"
jq -e --arg marker "$marker" '(.token | test("^swc_[0-9a-f]{64}$")) and .token_header == "X-Siphon-Web-Call-Token"
  and .wss_url == "wss://office.test/sip" and .sip_uri == "sip:web-call@sip.office.test" and .marker == $marker
  and (.ice_servers | length) == 1 and (.id as $id | .ice_servers[0].username | endswith(":wc-" + $id))' \
  <<<"$minted" >/dev/null ||
  fail "the answer to asking for a web-call token is not the documented one (token elided): $(jq -c '.token = "…"' <<<"$minted")"
jq -e '.state == "issued" and .sip_call_id == null' <<<"$(web_call_state office.test "$web_backend" "$web_call_id")" >/dev/null ||
  fail "a token nobody has presented is not in the state issued"
prepare_bot="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$BOT_PORT" --pbx http://127.0.0.1:8080 --secret "$bot_secret" \
  --prepare ready --prepare-delay-secs 6 --listen-secs 4 --linger-secs 1 --calls 1)"
helpers="$helpers $prepare_bot"
wait_logged "$prepare_bot" 'is listening on' "the stub bot did not start listening for the prepared web call" 30
browser_e="$(web_call_start e "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$web_call_token" \
  --talk-seconds 2 --wait-seconds 30)"
helpers="$helpers $browser_e"
states="$(watch_web_call office.test "$web_backend" "$web_call_id" "$browser_e")"
web_call_result e "$browser_e"
printf 'browser: %s\nthe token went through: %s\n' "$(jq -c '.done | del(.final)' "$work/e.json")" "$states"
jq -e '.events | map(select(.event == "registered")) | length == 0' "$work/e.json" >/dev/null ||
  fail "a web call registered: $(jq -c '.events' "$work/e.json")"
# The flow hangs the ringing call up once the bot is ready, so the browser is refused after its 180: a failure
# with a final status of 4xx or 6xx, not a call that was answered.
jq -e '.done.outcome == "failed" and (.done.status >= 400)' "$work/e.json" >/dev/null ||
  fail "the web call was not admitted into the flow and hung up on: $(jq -c '.events' "$work/e.json")"
case " $states " in
  *" in_progress "*) ;;
  *) fail "the token was never read back as in_progress while the call was up: $states" ;;
esac
[ "${states##* }" = ended ] || fail "the token did not end up ended: $states"
browser_call_id="$(jq -r '[.events[] | select(.event == "session")][0].call_id' "$work/e.json")"
[ -n "$browser_call_id" ] && [ "$browser_call_id" != null ] || fail "the page did not report its call's Call-ID"
final="$(web_call_state office.test "$web_backend" "$web_call_id")"
jq -e --arg call_id "$browser_call_id" --arg marker "$marker" \
  '.state == "ended" and .sip_call_id == $call_id and .marker == $marker and (.call_id | type == "string")' \
  <<<"$final" >/dev/null ||
  fail "the token's read-back does not name the browser's Call-ID $browser_call_id: $final"
record="$(call_record "$browser_call_id")"
jq -e --arg marker "$marker" --arg id "$web_call_id" --arg record "$(jq -r .call_id <<<"$final")" --arg flow "$prepared_flow" \
  '.web_call.marker == $marker and .web_call.id == $id and .id == $record and .flow_id == $flow' \
  <<<"$record" >/dev/null ||
  fail "the call's record does not carry the web call's id and marker: $record"
# What the bot was told while the caller rang: the notice is signed, and the brief it read names the web call.
timeout 30 docker wait "$prepare_bot" >/dev/null 2>&1 || true
docker logs "$prepare_bot" >"$work/e-prepare-bot.log" 2>&1 || true
sed -n 's/^served: //p' "$work/e-prepare-bot.log" | tail -n 1 >"$work/e-prepare-bot.json"
[ -s "$work/e-prepare-bot.json" ] || fail "the stub bot said nothing about the prepared web call"
jq -e --arg marker "$marker" --arg id "$web_call_id" --arg call_id "$browser_call_id" \
  '.prepare_post == true and .signature_valid == true and .payload.call_id == $call_id and .brief_status == 200
   and .brief.web_call.marker == $marker and .brief.web_call.id == $id and .ready_status >= 200 and .ready_status < 300' \
  "$work/e-prepare-bot.json" >/dev/null ||
  fail "the bot's brief does not name the web call and its marker: $(jq -c 'del(.payload)' "$work/e-prepare-bot.json")"
docker rm --force "$prepare_bot" >/dev/null 2>&1 || true
printf 'e1: the token was admitted, read back in_progress while the caller rang and ended under the browser'"'"'s Call-ID; its record and the bot'"'"'s brief carry %s\n' "$marker"

# e2: the same token again. Spent on the first call, so the second is a 403, and it spends nothing and ends nothing.
used_before="$(counter 'siphon_pbx_web_calls_refused_total{reason="used"}')"
browser_reuse="$(web_call_start e-reuse "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$web_call_token" \
  --talk-seconds 2 --wait-seconds 20)"
helpers="$helpers $browser_reuse"
web_call_result e-reuse "$browser_reuse"
jq -e '.done.outcome == "failed" and .done.status == 403' "$work/e-reuse.json" >/dev/null ||
  fail "a token used twice was not refused 403: $(jq -c '.done' "$work/e-reuse.json")"
[ "$(counter 'siphon_pbx_web_calls_refused_total{reason="used"}')" -gt "$used_before" ] ||
  fail "the refusal of a spent token was not counted"
jq -e --arg call_id "$browser_call_id" '.state == "ended" and .sip_call_id == $call_id' \
  <<<"$(web_call_state office.test "$web_backend" "$web_call_id")" >/dev/null ||
  fail "a second use of the token changed what the first became"
printf 'e2: the same token a second time was refused 403\n'

# e3: another organisation's token. It names its own organisation's flow, and the Request-URI names this one's
# domain: 403, and the token is not spent, which the same token then proves by being admitted at its own
# organisation's address (the positive control: the refusal is about whose domain, not about the token).
other_minted="$(mint_web_call other.test "$other_backend" "$(jq -cn --arg flow "$other_flow" '{flow: $flow, ttl_secs: 120}')")"
other_id="$(jq -r .id <<<"$other_minted")"
other_token="$(jq -r .token <<<"$other_minted")"
jq -e '.wss_url == "wss://other.test/sip" and .sip_uri == "sip:web-call@sip.other.test"' <<<"$other_minted" >/dev/null ||
  fail "the second organisation's token is not for its own address: $(jq -c '.token = "…"' <<<"$other_minted")"
wrong_before="$(counter 'siphon_pbx_web_calls_refused_total{reason="wrong_organisation"}')"
browser_wrong="$(web_call_start e-wrong "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$other_token" \
  --talk-seconds 2 --wait-seconds 20)"
helpers="$helpers $browser_wrong"
web_call_result e-wrong "$browser_wrong"
jq -e '.done.outcome == "failed" and .done.status == 403' "$work/e-wrong.json" >/dev/null ||
  fail "another organisation's token was not refused 403 at this organisation's address: $(jq -c '.done' "$work/e-wrong.json")"
[ "$(counter 'siphon_pbx_web_calls_refused_total{reason="wrong_organisation"}')" -gt "$wrong_before" ] ||
  fail "the refusal of another organisation's token was not counted"
jq -e '.state == "issued" and .sip_call_id == null' <<<"$(web_call_state other.test "$other_backend" "$other_id")" >/dev/null ||
  fail "the refused token was spent"
browser_own="$(web_call_start e-own "$(jq -r .wss_url <<<"$other_minted")" "$(jq -r .sip_uri <<<"$other_minted")" "$other_token" \
  --talk-seconds 20 --wait-seconds 40)"
helpers="$helpers $browser_own"
web_call_result e-own "$browser_own"
printf 'browser (own organisation): %s\n' "$(jq -c '.done | del(.final)' "$work/e-own.json")"
# The flow answers, plays its announcement (a tone) and hangs up: the browser must have heard it, in Opus, over a
# full-ICE leg the engine answered with credentials of its own.
jq -e '.done.outcome == "ended"' "$work/e-own.json" >/dev/null ||
  fail "the second organisation's token was not admitted and answered at its own address: $(jq -c '.done' "$work/e-own.json")"
jq -e '(.done.final.remote.iceLite | not) and .done.final.remote.iceUfrag and .done.final.stats.dtlsState == "connected"
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.inbound.energy > 0
  and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus"' "$work/e-own.json" >/dev/null ||
  fail "the browser did not hear the announcement over a full-ICE leg: $(jq -c '.done.final' "$work/e-own.json")"
printf 'e3: the announcement played to the browser\n'
other_call_id="$(jq -r '[.events[] | select(.event == "session")][0].call_id' "$work/e-own.json")"
jq -e --arg call_id "$other_call_id" '.state == "ended" and .sip_call_id == $call_id' \
  <<<"$(web_call_state other.test "$other_backend" "$other_id")" >/dev/null ||
  fail "the second organisation's token was not spent by the call it was admitted for"
printf 'e3: another organisation'"'"'s token was refused 403 here, unspent, and answered 200 at its own address\n'

# e4: a stranger. The same WebSocket and the same number the flow claims, with no token: dropped, with no final
# response at all, and counted. The positive control is e1, which reached the very same flow with a token.
dropped_before="$(counter 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
browser_stranger="$(web_call_start e-stranger wss://office.test/sip sip:+15550109@sip.office.test swc_unused \
  --no-token-header --talk-seconds 2 --wait-seconds 8)"
helpers="$helpers $browser_stranger"
web_call_result e-stranger "$browser_stranger"
printf 'stranger: %s\n' "$(jq -c '.done | del(.final)' "$work/e-stranger.json")"
jq -e '(.done.status // null) == null and .done.outcome != "ended" and .done.outcome != "measured"
  and ([.events[] | select(.event == "confirmed")] | length) == 0' "$work/e-stranger.json" >/dev/null ||
  fail "a WebSocket INVITE with no token got an answer: $(jq -c '.done' "$work/e-stranger.json")"
for _ in $(seq 20); do
  [ "$(counter 'siphon_pbx_calls_ended_total{outcome="dropped"}')" -gt "$dropped_before" ] && break
  sleep 0.5
done
[ "$(counter 'siphon_pbx_calls_ended_total{outcome="dropped"}')" -gt "$dropped_before" ] ||
  fail "the stranger's INVITE was not counted as a dropped call"
printf 'e4: a WebSocket INVITE with no token to a number a flow claims got no final response and was counted dropped\n'

# e5: a web call into the voice-bot flow: admitted, its record carries the marker, the bot's brief names the web call
# and the marker, and the engine takes the browser's leg over to the bot's WebSocket so each hears the other.
bot_marker="bot-e2e-$run"
minted="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$bot_flow" --arg marker "$bot_marker" \
  '{flow: $flow, marker: $marker, ttl_secs: 60}')")"
bot_web_call_id="$(jq -r .id <<<"$minted")"
bot_container="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$BOT_PORT" --pbx http://127.0.0.1:8080 --secret "$bot_secret" \
  --report sales --listen-secs 8 --linger-secs 1 --calls 1)"
helpers="$helpers $bot_container"
wait_logged "$bot_container" 'is listening on' "the stub bot did not start listening for the web call" 30
browser_bot="$(web_call_start e-bot "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$(jq -r .token <<<"$minted")" \
  --talk-seconds 14 --wait-seconds 40)"
helpers="$helpers $browser_bot"
web_call_result e-bot "$browser_bot"
bot_call_id="$(jq -r '[.events[] | select(.event == "session")][0].call_id' "$work/e-bot.json")"
[ -n "$bot_call_id" ] && [ "$bot_call_id" != null ] || fail "the page did not report the bot call's Call-ID"
jq -e --arg call_id "$bot_call_id" '.state == "ended" and .sip_call_id == $call_id' \
  <<<"$(web_call_state office.test "$web_backend" "$bot_web_call_id")" >/dev/null ||
  fail "the web call into the bot flow was not admitted and ended under the browser's Call-ID"
jq -e --arg marker "$bot_marker" --arg id "$bot_web_call_id" '.web_call.marker == $marker and .web_call.id == $id' \
  <<<"$(call_record "$bot_call_id")" >/dev/null ||
  fail "the record of the web call into the bot flow does not carry its marker: $(call_record "$bot_call_id")"
timeout 40 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/e-bot-bot.log" 2>&1 || true
sed -n 's/^served: //p' "$work/e-bot-bot.log" | tail -n 1 >"$work/e-bot-bot.json"
[ -s "$work/e-bot-bot.json" ] || fail "the stub bot said nothing about the web call it served"
jq -e --arg marker "$bot_marker" --arg id "$bot_web_call_id" \
  '.brief.web_call.marker == $marker and .brief.web_call.id == $id' "$work/e-bot-bot.json" >/dev/null ||
  fail "the bot's brief does not name the web call and its marker: $(jq -c '.brief' "$work/e-bot-bot.json")"
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25 and .report_status == 204' "$work/e-bot-bot.json" >/dev/null ||
  fail "the bot's socket did not carry the web call's audio both ways: $(cat "$work/e-bot-bot.json")"
jq -e '(.done.outcome == "ended" or .done.outcome == "measured") and .done.final.stats.inbound.packets > 25
  and .done.final.stats.inbound.energy > 0' "$work/e-bot.json" >/dev/null ||
  fail "the web call to the bot did not finish with the bot heard: $(jq -c '.done' "$work/e-bot.json")"
printf 'e5: the web call reached the voice bot, whose brief names %s, and each heard the other\n' "$bot_marker"
docker rm --force "$bot_container" >/dev/null 2>&1 || true

# ── g: web calls to the deployment's bot, who hangs up, the limit and a token nobody issued ───────────────────

step "g: a web call reaches the operator's bot, either end can hang up, the limit answers 486 and a made-up token is dropped"

# web_call_id_of <name>: the Call-ID the page placed its call under.
page_call_id() {
  local call_id
  call_id="$(jq -r '[.events[] | select(.event == "session")][0].call_id' "$work/$1.json")"
  [ -n "$call_id" ] && [ "$call_id" != null ] || fail "the page did not report the Call-ID of $1"
  printf '%s' "$call_id"
}

# g1 and g3: an organisation with no bot of its own, a flow whose voice block names none, and the operator's bot set
# for the whole deployment. The stub finishes the conversation, so the bot is also the end that hangs up (g3).
[ "$(other_call GET /voice-bots | jq 'length')" = 0 ] || fail "the second organisation has a voice bot of its own"
operator_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
operator_call PUT /operator/voice-bot "$(jq -cn --arg endpoint "ws://127.0.0.1:$BOT_PORT/stream" --arg secret "$operator_bot_secret" \
  '{name: "Operator receptionist", endpoint: $endpoint, secret: $secret}')" |
  jq -e '.name == "Operator receptionist"' >/dev/null || fail "the operator's voice bot was not set"
acting=other_call
operator_bot_flow="$(publish_flow '{
  "name": "Unnamed assistant web line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550113"]}},
    {"id": "ask", "position": {"x": 200, "y": 0}, "block": {"type": "voice_bot",
      "instructions": "Answer questions about opening hours.", "max_secs": 30}},
    {"id": "done", "position": {"x": 400, "y": 0}, "block": {"type": "hang_up"}},
    {"id": "no-bot", "position": {"x": 400, "y": 100}, "block": {"type": "hang_up"}}
  ],
  "edges": [
    {"from": "inbound", "port": "next", "to": "ask"},
    {"from": "ask", "port": "completed", "to": "done"},
    {"from": "ask", "port": "unavailable", "to": "no-bot"}
  ]
}')"
acting=api_call
operator_marker="operator-bot-e2e-$run"
minted="$(mint_web_call other.test "$other_backend" "$(jq -cn --arg flow "$operator_bot_flow" --arg marker "$operator_marker" \
  '{flow: $flow, marker: $marker, ttl_secs: 60}')")"
operator_web_call_id="$(jq -r .id <<<"$minted")"
operator_bot_container="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$BOT_PORT" --pbx http://127.0.0.1:8080 --secret "$operator_bot_secret" \
  --finish --listen-secs 6 --linger-secs 1 --calls 1)"
helpers="$helpers $operator_bot_container"
wait_logged "$operator_bot_container" 'is listening on' "the stub standing in for the operator's bot did not start listening" 30
browser_operator="$(web_call_start g-operator "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$(jq -r .token <<<"$minted")" \
  --talk-seconds 30 --wait-seconds 40)"
helpers="$helpers $browser_operator"
web_call_result g-operator "$browser_operator"
timeout 40 docker wait "$operator_bot_container" >/dev/null 2>&1 || true
docker logs "$operator_bot_container" >"$work/g-operator-bot.log" 2>&1 || true
sed -n 's/^served: //p' "$work/g-operator-bot.log" | tail -n 1 >"$work/g-operator-bot.json"
[ -s "$work/g-operator-bot.json" ] || fail "the stub standing in for the operator's bot said nothing about the web call"
printf 'browser: %s\nbot: %s\n' "$(jq -c '.done | del(.final)' "$work/g-operator.json")" \
  "$(jq -c '{audio_frames_in, audio_frames_out, report_status}' "$work/g-operator-bot.json")"
operator_call_id="$(page_call_id g-operator)"
jq -e --arg marker "$operator_marker" --arg id "$operator_web_call_id" \
  '.brief.web_call.marker == $marker and .brief.web_call.id == $id' "$work/g-operator-bot.json" >/dev/null ||
  fail "the operator's bot's brief does not name the web call and its marker: $(jq -c '.brief' "$work/g-operator-bot.json")"
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25 and .brief_status == 200 and .report_status == 204' \
  "$work/g-operator-bot.json" >/dev/null ||
  fail "the operator's bot's socket did not carry the web call's audio both ways: $(cat "$work/g-operator-bot.json")"
jq -e '(.done.outcome == "ended" or .done.outcome == "measured") and .done.final.stats.inbound.packets > 25
  and .done.final.stats.inbound.energy > 0' "$work/g-operator.json" >/dev/null ||
  fail "the browser did not hear the operator's bot: $(jq -c '.done' "$work/g-operator.json")"
jq -e --arg call_id "$operator_call_id" --arg marker "$operator_marker" \
  '.state == "ended" and .sip_call_id == $call_id and .marker == $marker' \
  <<<"$(web_call_state other.test "$other_backend" "$operator_web_call_id")" >/dev/null ||
  fail "the web call to the operator's bot did not end under the browser's Call-ID $operator_call_id"
record="$(request other.test "$work/other-cookies" GET "/calls?call_id=$(uri_encoded "$operator_call_id")" | jq -c '.[0] // empty')"
[ -n "$record" ] || fail "no record of the web call to the operator's bot: $operator_call_id"
# g3: the bot finished and the flow hung up on that report, so the bot is the end that is recorded. The record
# names the operator's bot, which is in no organisation's list, and the web call it came in on.
jq -e --arg marker "$operator_marker" --arg id "$operator_web_call_id" --arg flow "$operator_bot_flow" \
  '.web_call.marker == $marker and .web_call.id == $id and .flow_id == $flow and .ended_by == "bot"
   and (.voice_bots | map(.name) == ["Operator receptionist"]) and .voice_bots[0].report == {kind: "finished"}' \
  <<<"$record" >/dev/null ||
  fail "the record of the web call to the operator's bot does not name the bot, the marker and the bot as the end: $record"
docker rm --force "$operator_bot_container" "$browser_operator" >/dev/null 2>&1 || true
# g1b: a web call that names no target enters the organisation's default flow. The positive control comes first: the
# organisation has none yet, so the very same request is refused 409 `no_default_flow`, and is issued once the
# operator has given it one. The flow hands the call to the operator's bot, whose brief names the marker.
default_marker="default-e2e-$run"
default_ask="$(jq -cn --arg marker "$default_marker" '{marker: $marker, ttl_secs: 60}')"
refused="$(bearer_call other.test "$other_backend" POST /web-calls "$default_ask" || true)"
[ "${refused%%$'\n'*}" = 409 ] && jq -e '.error.code == "no_default_flow"' <<<"${refused#*$'\n'}" >/dev/null ||
  fail "a web call with no target was not refused 409 no_default_flow by an organisation with no default flow: $refused"
default_applied="$(operator_call POST "/operator/organisations/$other_organisation/default-flow")"
default_flow_id="$(jq -r .flow_id <<<"$default_applied")"
[ -n "$default_flow_id" ] && [ "$default_flow_id" != null ] || fail "the default flow was not applied: $default_applied"
minted="$(mint_web_call other.test "$other_backend" "$default_ask")"
default_web_call_id="$(jq -r .id <<<"$minted")"
jq -e --arg flow "$default_flow_id" --arg marker "$default_marker" \
  '.flow == $flow and .number == null and .marker == $marker' <<<"$minted" >/dev/null ||
  fail "a web call with no target was not issued for the default flow $default_flow_id: $(jq -c '.token = "…"' <<<"$minted")"
default_bot_container="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$BOT_PORT" --pbx http://127.0.0.1:8080 --secret "$operator_bot_secret" \
  --finish --listen-secs 6 --linger-secs 1 --calls 1)"
helpers="$helpers $default_bot_container"
wait_logged "$default_bot_container" 'is listening on' "the stub standing in for the operator's bot did not start listening" 30
browser_default="$(web_call_start g-default "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$(jq -r .token <<<"$minted")" \
  --talk-seconds 30 --wait-seconds 40)"
helpers="$helpers $browser_default"
web_call_result g-default "$browser_default"
timeout 40 docker wait "$default_bot_container" >/dev/null 2>&1 || true
docker logs "$default_bot_container" >"$work/g-default-bot.log" 2>&1 || true
sed -n 's/^served: //p' "$work/g-default-bot.log" | tail -n 1 >"$work/g-default-bot.json"
[ -s "$work/g-default-bot.json" ] || fail "the stub standing in for the operator's bot said nothing about the default-flow web call"
jq -e --arg marker "$default_marker" --arg id "$default_web_call_id" \
  '.brief.web_call.marker == $marker and .brief.web_call.id == $id and .brief_status == 200' "$work/g-default-bot.json" >/dev/null ||
  fail "the brief of the default-flow web call does not name its marker: $(jq -c '.brief' "$work/g-default-bot.json")"
default_call_id="$(page_call_id g-default)"
default_record="$(request other.test "$work/other-cookies" GET "/calls?call_id=$(uri_encoded "$default_call_id")" | jq -c '.[0] // empty')"
[ -n "$default_record" ] || fail "no record of the default-flow web call: $default_call_id"
jq -e --arg marker "$default_marker" --arg id "$default_web_call_id" --arg flow "$default_flow_id" \
  '.web_call.marker == $marker and .web_call.id == $id and .flow_id == $flow' <<<"$default_record" >/dev/null ||
  fail "the default-flow web call did not run the default flow $default_flow_id: $default_record"
docker rm --force "$default_bot_container" "$browser_default" >/dev/null 2>&1 || true
# Taken away again, the organisation is as it was and the same request is refused as at the start.
other_call DELETE "/flows/$default_flow_id" >/dev/null || fail "the default flow could not be deleted"
refused="$(bearer_call other.test "$other_backend" POST /web-calls "$default_ask" || true)"
[ "${refused%%$'\n'*}" = 409 ] && jq -e '.error.code == "no_default_flow"' <<<"${refused#*$'\n'}" >/dev/null ||
  fail "a web call with no target was not refused 409 no_default_flow once the default flow was deleted: $refused"
printf 'g1b: a web call naming no target entered the default flow %s, whose brief names %s; refused 409 no_default_flow without one\n' \
  "$default_flow_id" "$default_marker"

# The operator's bot is set back, so nothing after this runs with a bot the deployment did not have.
operator_call DELETE /operator/voice-bot >/dev/null || fail "the operator's voice bot was not removed"
operator_call GET /operator/voice-bot | jq -e '. == null' >/dev/null || fail "the operator's voice bot is still set"
printf 'g1: the web call reached the operator'"'"'s bot, whose brief names %s, and each heard the other\n' "$operator_marker"
printf 'g3: the bot finished, and the record says the bot ended the call\n'

# g2: the browser hangs up. Its talk time is far inside the eight-second announcement, so the flow is still playing
# when the browser sends BYE. The page reports "measured" only from the line just before it terminates the call itself,
# and only if nothing ended the call first, so that event is what tells the browser's hang-up from the flow's.
hangup_marker="hangup-e2e-$run"
minted="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$announcement_flow" --arg marker "$hangup_marker" \
  '{flow: $flow, marker: $marker, ttl_secs: 60}')")"
hangup_web_call_id="$(jq -r .id <<<"$minted")"
browser_hangup="$(web_call_start g-hangup "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$(jq -r .token <<<"$minted")" \
  --talk-seconds 3 --wait-seconds 40)"
helpers="$helpers $browser_hangup"
web_call_result g-hangup "$browser_hangup"
jq -e '([.events[] | select(.event == "measured")] | length) == 1 and .done.final.stats.inbound.packets > 25' \
  "$work/g-hangup.json" >/dev/null ||
  fail "the browser did not hang up the call itself while the announcement played: $(jq -c '.done | del(.final)' "$work/g-hangup.json")"
hangup_call_id="$(page_call_id g-hangup)"
jq -e --arg call_id "$hangup_call_id" --arg marker "$hangup_marker" \
  '.state == "ended" and .sip_call_id == $call_id and .marker == $marker' \
  <<<"$(web_call_state office.test "$web_backend" "$hangup_web_call_id")" >/dev/null ||
  fail "the web call the browser hung up did not end under its Call-ID $hangup_call_id"
record="$(call_record "$hangup_call_id")"
jq -e --arg marker "$hangup_marker" --arg id "$hangup_web_call_id" \
  '.web_call.marker == $marker and .web_call.id == $id and .ended_by == "caller"' <<<"$record" >/dev/null ||
  fail "the record of the web call the browser hung up does not name the caller as the end: $record"
printf 'g2: the browser sent BYE during the announcement; the token ended under its Call-ID and the record says the caller ended it\n'

# g4: the limit. One web call at once; the first is a flow of three announcements (24 seconds), long enough that it
# is still up when the second browser's INVITE arrives.
original_limits="$(operator_call GET "/operator/organisations/$organisation/web-call-limits")"
jq -e '.concurrent >= 1 and .per_minute >= 1' <<<"$original_limits" >/dev/null || fail "the limits read as $original_limits"
operator_call PUT "/operator/organisations/$organisation/web-call-limits" \
  "$(jq -c '.concurrent = 1' <<<"$original_limits")" | jq -e '.concurrent == 1' >/dev/null ||
  fail "the concurrent limit was not set to 1"
long_flow="$(publish_flow "$(jq -cn --arg prompt "$announcement_prompt" '{
  name: "Long web call line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550112"]}},
    {id: "one", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "two", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "three", position: {x: 600, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "bye", position: {x: 800, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "one"},
    {from: "one", port: "next", to: "two"},
    {from: "two", port: "next", to: "three"},
    {from: "three", port: "next", to: "bye"}
  ]}')")"
first="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$long_flow" '{flow: $flow, ttl_secs: 120}')")"
first_id="$(jq -r .id <<<"$first")"
second="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$announcement_flow" '{flow: $flow, ttl_secs: 120}')")"
second_id="$(jq -r .id <<<"$second")"
over_before="$(counter 'siphon_pbx_web_calls_refused_total{reason="over_limit"}')"
browser_first="$(web_call_start g-first "$(jq -r .wss_url <<<"$first")" "$(jq -r .sip_uri <<<"$first")" "$(jq -r .token <<<"$first")" \
  --talk-seconds 60 --wait-seconds 40)"
helpers="$helpers $browser_first"
state=""
for _ in $(seq 60); do
  state="$(web_call_state office.test "$web_backend" "$first_id" | jq -r .state)"
  [ "$state" = in_progress ] && break
  [ -z "$(docker ps --quiet --filter "id=$browser_first")" ] && break
  sleep 1
done
[ "$state" = in_progress ] || fail "the first web call was never in progress (state $state), so the limit was not tested"
browser_second="$(web_call_start g-second "$(jq -r .wss_url <<<"$second")" "$(jq -r .sip_uri <<<"$second")" "$(jq -r .token <<<"$second")" \
  --talk-seconds 2 --wait-seconds 20)"
helpers="$helpers $browser_second"
web_call_result g-second "$browser_second"
jq -e '.done.outcome == "failed" and .done.status == 486' "$work/g-second.json" >/dev/null ||
  fail "a web call over the limit was not refused 486: $(jq -c '.done | del(.final)' "$work/g-second.json")"
[ "$(counter 'siphon_pbx_web_calls_refused_total{reason="over_limit"}')" -gt "$over_before" ] ||
  fail "the refusal over the limit was not counted"
jq -e '.state == "issued" and .sip_call_id == null' <<<"$(web_call_state office.test "$web_backend" "$second_id")" >/dev/null ||
  fail "the token refused over the limit was spent: $(web_call_state office.test "$web_backend" "$second_id")"
# The first call is still up: the limit refused the second and touched nothing else.
[ -n "$(docker ps --quiet --filter "id=$browser_first")" ] &&
  jq -e '.state == "in_progress"' <<<"$(web_call_state office.test "$web_backend" "$first_id")" >/dev/null ||
  fail "the refusal over the limit disturbed the first web call"
web_call_result g-first "$browser_first"
first_call_id="$(page_call_id g-first)"
jq -e --arg call_id "$first_call_id" '.state == "ended" and .sip_call_id == $call_id' \
  <<<"$(web_call_state office.test "$web_backend" "$first_id")" >/dev/null ||
  fail "the first web call did not end under its Call-ID"
# The flow ran out and hung up, which the record says as the flow's end: a third value beside g2's caller and g3's bot.
jq -e '.ended_by == "flow"' <<<"$(call_record "$first_call_id")" >/dev/null ||
  fail "the record of the web call the flow ended is not the flow's: $(call_record "$first_call_id")"
# The positive control: the very token the limit refused is admitted once the first call is gone.
browser_third="$(web_call_start g-third "$(jq -r .wss_url <<<"$second")" "$(jq -r .sip_uri <<<"$second")" "$(jq -r .token <<<"$second")" \
  --talk-seconds 20 --wait-seconds 40)"
helpers="$helpers $browser_third"
web_call_result g-third "$browser_third"
jq -e '.done.outcome == "ended"' "$work/g-third.json" >/dev/null ||
  fail "the token the limit refused was not admitted once the first call ended: $(jq -c '.done | del(.final)' "$work/g-third.json")"
jq -e --arg call_id "$(page_call_id g-third)" '.state == "ended" and .sip_call_id == $call_id' \
  <<<"$(web_call_state office.test "$web_backend" "$second_id")" >/dev/null ||
  fail "the token the limit refused did not end under the call it was finally admitted for"
operator_call PUT "/operator/organisations/$organisation/web-call-limits" "$original_limits" |
  jq -e --argjson limits "$original_limits" '. == $limits' >/dev/null || fail "the limits were not put back"
printf 'g4: a second web call over a limit of one got 486 and was counted, its token stayed issued, and the same token was admitted once the first ended\n'

# g5: a token nobody issued. It has the header and the prefix and is in no row: no answer at all, counted as unknown.
# The positive control is a token that was issued, on the same WebSocket and the same request address.
unknown_before="$(counter 'siphon_pbx_web_calls_refused_total{reason="unknown"}')"
garbage="swc_$(openssl rand -hex 32)"
browser_garbage="$(web_call_start g-garbage "$(jq -r .wss_url <<<"$second")" "$(jq -r .sip_uri <<<"$second")" "$garbage" \
  --talk-seconds 2 --wait-seconds 8)"
helpers="$helpers $browser_garbage"
web_call_result g-garbage "$browser_garbage"
printf 'made-up token: %s\n' "$(jq -c '.done | del(.final)' "$work/g-garbage.json")"
jq -e '(.done.status // null) == null and .done.outcome != "ended" and .done.outcome != "measured"
  and ([.events[] | select(.event == "confirmed")] | length) == 0' "$work/g-garbage.json" >/dev/null ||
  fail "an INVITE with a made-up token got an answer: $(jq -c '.done' "$work/g-garbage.json")"
for _ in $(seq 20); do
  [ "$(counter 'siphon_pbx_web_calls_refused_total{reason="unknown"}')" -gt "$unknown_before" ] && break
  sleep 0.5
done
[ "$(counter 'siphon_pbx_web_calls_refused_total{reason="unknown"}')" -gt "$unknown_before" ] ||
  fail "the INVITE with a made-up token was not counted as an unknown token"
minted="$(mint_web_call office.test "$web_backend" "$(jq -cn --arg flow "$announcement_flow" '{flow: $flow, ttl_secs: 60}')")"
browser_control="$(web_call_start g-valid "$(jq -r .wss_url <<<"$minted")" "$(jq -r .sip_uri <<<"$minted")" "$(jq -r .token <<<"$minted")" \
  --talk-seconds 20 --wait-seconds 40)"
helpers="$helpers $browser_control"
web_call_result g-valid "$browser_control"
jq -e '.done.outcome == "ended"' "$work/g-valid.json" >/dev/null ||
  fail "an issued token was not admitted on the path the made-up one was dropped on: $(jq -c '.done | del(.final)' "$work/g-valid.json")"
printf 'g5: an INVITE with a made-up token got no final response and was counted unknown; an issued token on the same path was admitted\n'

# ── t: a browser that can only use a TURN relay ─────────────────────────────────────────────────────────────

step "t: a browser limited to TURN relays answers a SIP caller, and its media goes through siphon-rtp's relay"
# The servers and the credential are what the API answers a signed-in user, written to a file the page is
# handed unchanged: the one thing between the server's JSON and the browser is jq checking its shape.
api_call GET /webrtc/ice-servers >"$work/out/ice-servers.json"
if [ "$turn_mode" = tls ]; then
  expected_uris='["turns:office.test:443?transport=tcp"]'
else
  expected_uris='["turn:127.0.0.1:3478", "turn:127.0.0.1:3478?transport=tcp", "turns:office.test:443?transport=tcp"]'
fi
jq -e --argjson uris "$expected_uris" '(.ice_servers | length) == 1 and (.ice_servers[0].urls | sort) == $uris
  and (.ice_servers[0].username | test("^[0-9]+:m-[0-9a-f-]{36}$"))' "$work/out/ice-servers.json" >/dev/null ||
  fail "the ice-servers answer is not the one relay of this node ($turn_mode) under a member's credential: $(cat "$work/out/ice-servers.json")"
# The mode is what the engine really listens on, read from the namespace the media engine runs in: TCP 3478 is
# 0D96 in /proc/net/tcp. In `tls` mode nothing answers UDP there and nothing publishes 3478 (the positive control
# is `mixed`, which has both).
listening() {
  local table
  table="$(in_namespace --rm "$browser_image" cat "/proc/net/$1")" || fail "cannot read /proc/net/$1 in the media engine's namespace"
  [ -n "$(awk -v kind="$1" '$2 ~ /:0D96$/ && (kind == "udp" || $4 == "0A")' <<<"$table")" ]
}
listening tcp || fail "nothing listens on TCP 3478 in the media engine's namespace"
if [ "$turn_mode" = tls ]; then
  listening udp && fail "something listens on UDP 3478 in turns-only mode"
  compose port telephony-net 3478/udp >/dev/null 2>&1 && fail "UDP 3478 is published in turns-only mode"
  compose port telephony-net 3478/tcp >/dev/null 2>&1 && fail "TCP 3478 is published in turns-only mode"
else
  listening udp || fail "nothing listens on UDP 3478 in mixed mode"
fi
# The relay is on the organisation's own host: the handshake on 443 for that name verifies against the proxy's own
# authority, and the console, served from the same host and port, is still answered (the positive control).
for name in office.test; do
  openssl s_client -connect "127.0.0.1:$https_port" -servername "$name" -CAfile "$root" -verify_hostname "$name" \
    -verify_return_error </dev/null 2>"$work/s_client-$name.err" | grep >/dev/null 'Verify return code: 0 (ok)' ||
    fail "the handshake on 443 for SNI $name did not verify: $(cat "$work/s_client-$name.err")"
done
api_call GET /extensions/registrations >/dev/null || fail "the console is not served on 443 beside the relay"
printf 't: 443 answers SNI office.test with its certificate and serves the console beside the relay; the relay is %s\n' "$turn_mode"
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
# the file names. It reaches the proxy at 127.0.0.1:443, forwarded to the proxy's own address (see forward_tcp in
# browser_run.py for why a TURN allocation over TLS needs a loopback address here); its WebSocket and the relay
# both go through it, so the same host serves both in the same run, a SIP caller ringing it, and a watch on siphon-rtp's TURN metrics for as long as it all takes.
# Everything it learns is in $work/<name>.json and $work/<name>-metrics.json.
relay_call() {
  local name="$1" servers="$2" talk="$3" watcher browser
  mkdir -p "$work/out/$name"
  watcher="$(in_namespace --detach "$browser_image" python3 -I /e2e/turn_metrics.py http://127.0.0.1:9091/metrics 45)"
  browser="$(in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py \
    --server wss://office.test/sip --realm sip.office.test --map-host "office.test=127.0.0.1" \
    --forward "127.0.0.1:443=$caddy_address:443" \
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

# assert_relay <name>: what a relay-only call of that name must show: the browser selected a relay candidate, media
# was up both ways in Opus through it, and siphon-rtp's own metrics account for the relayed bytes. siphon-rtp 0.30.2
# relays to the engine's own media endpoints (`--turn-peers own-media`, its default), so a CreatePermission 403 for
# that address is a failure here, never a known limit.
assert_relay() {
  local name="$1"
  printf 'browser: %s\nturn metrics: %s\n' "$(jq -c '.done.final.stats' "$work/$name.json")" "$(jq -c 'del(.first, .last)' "$work/$name-metrics.json")"
  jq -e '(.wire.turn.permission_errors["403"] // 0) == 0' "$work/$name.json" >/dev/null ||
    fail "the relay refused CreatePermission for the engine's own media address: $(jq -c '.wire.turn' "$work/$name.json")"
  jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/$name.json" >/dev/null ||
    fail "the relay-only browser's call did not finish: $(jq -c '.done' "$work/$name.json")"
  # The browser's own report of the path it took: the pair it selected has a relay candidate on its side.
  jq -e '.done.final.stats.selectedPair.local == "relay" and .done.final.stats.pairSucceeded
    and .done.final.stats.dtlsState == "connected"' "$work/$name.json" >/dev/null ||
    fail "the browser's selected candidate was not a relay one: $(jq -c '.done.final.stats' "$work/$name.json")"
  jq -e '.done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
    and .done.final.stats.inbound.energy > 0 and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus"' "$work/$name.json" >/dev/null ||
    fail "the media was not up both ways in Opus through the relay: $(jq -c '.done.final.stats' "$work/$name.json")"
  # The credential was accepted: no refusal from the TURN server reached the page, and Wireshark read the allocation.
  jq -e '[.events[] | select(.event == "ice_candidate_error" and .code == 401)] | length == 0' "$work/$name.json" >/dev/null ||
    fail "the TURN server refused the credential it issued: $(jq -c '.events' "$work/$name.json")"
  jq -e '.wire.turn.allocate_successes >= 1' "$work/$name.json" >/dev/null ||
    fail "Wireshark read no successful TURN allocation: $(jq -c '.wire.turn' "$work/$name.json")"
  # siphon-rtp's own account of it, from its metrics: an allocation was alive while the call ran and the bytes it
  # relayed grew in both directions.
  jq -e '.peak_allocations >= 1 and (.relayed_bytes_after - .relayed_bytes_before) > 5000
    and .last.relayed_bytes.client_to_peer > .first.relayed_bytes.client_to_peer
    and .last.relayed_bytes.peer_to_client > .first.relayed_bytes.peer_to_client' "$work/$name-metrics.json" >/dev/null ||
    fail "siphon-rtp's TURN metrics show no relayed media: $(cat "$work/$name-metrics.json")"
  printf '%s: the relay-only browser selected a relay candidate and siphon-rtp relayed its media both ways\n' "$name"
}

# assert_real_client_address: siphon-rtp's own log of the allocations made through the proxy names the browser's
# address and not the proxy's. The browser's TLS reaches the proxy from this namespace's own address (the forwarder
# of browser_run.py connects from here), so the address Caddy accepted the connection from, and wrote into its PROXY
# v2 header, is $netns_address. Without the header siphon-rtp would see the proxy ($caddy_address) as the client of
# every allocation, which is the negative control; the allocation seen from the namespace's address is the positive
# one, and shows the header was read, from the proxy's address alone, and its address used (siphon-rtp 0.30.3 logs
# `TURN allocation created` with `client=<address:port>`).
assert_real_client_address() {
  local allocations
  allocations="$(compose logs --no-color --no-log-prefix siphon-rtp 2>&1 | sed 's/\x1b\[[0-9;]*m//g' |
    grep 'TURN allocation created' || true)"
  printf 'siphon-rtp allocations: %s\n' "$(tr '\n' ';' <<<"$allocations")"
  grep -q "client=$netns_address:" <<<"$allocations" ||
    fail "siphon-rtp did not record the browser's address ($netns_address) for an allocation made through the proxy: $allocations"
  if grep -q "client=$caddy_address:" <<<"$allocations"; then
    fail "siphon-rtp recorded the proxy ($caddy_address) as an allocation's client, so the PROXY header was not read: $allocations"
  fi
  printf 'the allocation through the proxy is recorded by siphon-rtp under the browser'"'"'s address %s, never the proxy'"'"'s %s\n' "$netns_address" "$caddy_address"
}
netns_address="$(docker inspect \
  --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$netns" | grep -m 1 '\.')"
[ -n "$netns_address" ] || fail "could not read the shared namespace's address"
[ "$netns_address" != "$caddy_address" ] || fail "the browser and the proxy have the same address ($netns_address)"

relay_call t "/out/ice-servers.json" 6
assert_relay t
if [ "$turn_mode" = tls ]; then
  assert_real_client_address
fi

# u: a browser given the turns: URI alone (UDP and 3478 are not among what it may try), so its allocation can only
# have gone through TLS on 443 by SNI, through Caddy, to siphon-rtp's TCP listener. In `tls` mode that is what t is
# already, so u is the mixed mode's.
if [ "$turn_mode" = mixed ]; then
  jq '.ice_servers[0].urls |= map(select(startswith("turns:")))' "$work/out/ice-servers.json" >"$work/out/ice-servers-turns.json"
  jq -e '.ice_servers[0].urls == ["turns:office.test:443?transport=tcp"]' "$work/out/ice-servers-turns.json" >/dev/null ||
    fail "the turns-only servers file is not the one turns: URI: $(cat "$work/out/ice-servers-turns.json")"
  relay_call u "/out/ice-servers-turns.json" 6
  assert_relay u
  assert_real_client_address
fi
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
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and (.done.final.remote.iceLite | not)
  and .done.final.remote.iceUfrag and .done.final.remote.fingerprint and .done.final.remote.rtcpMux' "$work/b.json" >/dev/null ||
  fail "the browser was not offered a full-ICE DTLS-SRTP leg: $(jq -c '.done.final.remote' "$work/b.json")"
jq -e '.done.final.remote.codecs[0] | ascii_downcase | startswith("opus/")' "$work/b.json" >/dev/null ||
  fail "the browser was not offered Opus first: $(jq -c '.done.final.remote.codecs' "$work/b.json")"
# The browser's own view: DTLS up, a pair nominated, and the caller's audio heard in Opus (the engine forwards the
# SIP caller's leg to the browser: with an ICE leg on the far side its gate used to stay shut and drop every packet).
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0
  and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus"' "$work/b.json" >/dev/null ||
  fail "the browser's media was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/b.json")"
# The engine dropped nothing of the caller's leg.
caller_leg="$(compose logs --no-color --no-log-prefix siphon-rtp 2>&1 | sed 's/\x1b\[[0-9;]*m//g' |
  grep 'leg="near"' | grep 'remote=127.0.0.1:6091 ' | tail -n 1 || true)"
printf 'the engine'"'"'s last line for the caller'"'"'s leg: %s\n' "$caller_leg"
caller_in="$(sed -n 's/.* packets_in=\([0-9]*\) .*/\1/p' <<<"$caller_leg")"
caller_dropped="$(sed -n 's/.* packets_dropped=\([0-9]*\).*/\1/p' <<<"$caller_leg")"
[ "${caller_in:-0}" -gt 50 ] && [ "${caller_dropped:-0}" -eq 0 ] ||
  fail "the engine did not forward the SIP caller's leg (packets_in=${caller_in:-none}, packets_dropped=${caller_dropped:-none}): $caller_leg"
# The caller's leg: plain RTP, PCMU, to the port SIPp opened, and the engine sent it audio.
jq -e '[.wire.rtp[] | select(.payload_type == "0" and (.dst | endswith(":6091")) and .packets > 50)] | length == 1' \
  "$work/b.json" >/dev/null ||
  fail "Wireshark did not read PCMU from the engine to the SIP caller: $(jq -c '.wire | {rtp, conversations, first_bytes, unread}' "$work/b.json")"
jq -e '[.wire.rtp[] | select(.payload_type == "0" and (.src | endswith(":6091")) and .packets > 50)] | length == 1' \
  "$work/b.json" >/dev/null ||
  fail "Wireshark did not read PCMU from the SIP caller to the engine: $(jq -c '.wire | {rtp, conversations, first_bytes, unread}' "$work/b.json")"
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.stun.requests >= 2 and .wire.stun.successes >= 1' "$work/b.json" >/dev/null ||
  fail "Wireshark did not read the browser leg's DTLS handshake and ICE checks: $(jq -c '.wire' "$work/b.json")"
record="$(call_record "$b_call_id")"
jq -e '.direction == "inbound" and .final_code == 200' <<<"$record" >/dev/null ||
  fail "the call to the browser was kept as $record"
docker rm --force "$browser_b" >/dev/null 2>&1 || true
api_call DELETE "/trunks/$direct_trunk" >/dev/null
printf 'b: the SIP caller rang the browser, which answered over WebRTC and heard the caller while the caller stayed on plain RTP\n'

# ── x: a desk phone transfers a call to a browser ───────────────────────────────────────────────────────────

step "x: a desk phone hands a call it answered to an extension whose only contact is a browser, and the browser answers it"
# The same three parties as telephony.sh's transfer step, with the target a browser: a SIP caller that stays (plain
# RTP, PCMU), the desk phone that answers and then REFERs, and the browser the transfer rings. Before the fix the
# transfer was dialled the desk-phone media profile whatever the target was, an SDES-SRTP offer with no ICE and no
# DTLS, which a browser cannot answer: the transfer failed and the caller stayed with the phone.
mkdir -p "$work/out/x"
phone_x="$(in_namespace --detach "$browser_image" python3 -I /e2e/desk_phone.py \
  --host "$caddy_address" --port 5061 --sni sip.office.test --user 202 --realm sip.office.test \
  --password "$password_202" --talk-seconds 20 --invite-wait 90 \
  --refer-to sip:203@sip.office.test --refer-after 2)"
helpers="$helpers $phone_x"
wait_logged "$phone_x" '^REGISTERED' "the transferring desk phone did not register over TLS through the proxy"
# The browser talks longer than the caller does: the caller's scenario holds the transferred call 4 s and hangs up
# itself, and a browser that hung up first would end the call under it (an unexpected BYE fails the scenario).
browser_x="$(in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py \
  --server wss://office.test/sip --realm sip.office.test --map-host "office.test=$caddy_address" \
  --spki "$spki" --owner "$(id -u):$(id -g)" --keep /out/x --user 203 --password "$password_203" \
  --action answer --talk-seconds 15 --wait-seconds 60)"
helpers="$helpers $browser_x"
wait_logged "$browser_x" '"event": "registered"' "the browser did not register over WSS for extension 203"
# The transfer's target is browser-only and the transferor is not: the two registrations the fix tells apart.
api_call GET /extensions/registrations |
  jq -e '[.[] | select(.number == "203") | .contacts[].source // ""] | any(test("transport=wss?"))' >/dev/null ||
  fail "extension 203 is not registered over WebSocket: $(api_call GET /extensions/registrations)"
api_call GET /extensions/registrations |
  jq -e '[.[] | select(.number == "202") | .contacts[].source // ""] | any(test("transport=tls"))' >/dev/null ||
  fail "extension 202 is not registered over TLS: $(api_call GET /extensions/registrations)"

direct_trunk="$(api_call POST /trunks '{"name": "Direct-dial carrier", "direction": "inbound", "host": "127.0.0.1",
  "port": 5090, "transport": "udp", "authentication": "ip", "source_networks": ["127.0.0.1"]}' | jq -r .id)"
[ -n "$direct_trunk" ] && [ "$direct_trunk" != null ] || fail "the direct-dial carrier trunk was not created"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@sip.office.test/' -e 's/@\[remote_ip\]/@sip.office.test/' \
  "$here/invite_transferred_uac.xml" >"$work/scenarios/invite_transferred_domain_uac.xml"
grep -q 'sip:\[service\]@sip.office.test SIP/2.0' "$work/scenarios/invite_transferred_domain_uac.xml" ||
  fail "the caller's scenario was not addressed to the organisation's SIP domain"
x_call_id="e2e-browser-transfer-$run@example.invalid"
docker run --rm --network "container:$netns" --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_domain_uac.xml -i 127.0.0.1 -p 5092 -mi 127.0.0.1 -mp 6092 -s 202 \
  -cid_str "$x_call_id" -m 1 -timeout 90s -timeout_error 127.0.0.1:5060 >"$work/x-sipp.log" 2>&1 ||
  fail "the party that stays on the call was not moved onto the browser: $(tail -n 30 "$work/x-sipp.log")"
for _ in $(seq 60); do
  if grep -q '^RESULT' <(docker logs "$browser_x" 2>&1); then
    break
  fi
  [ -z "$(docker ps --quiet --filter "id=$browser_x")" ] && break
  sleep 1
done
docker logs "$browser_x" >"$work/x.log" 2>&1 || true
sed -n 's/^RESULT //p' "$work/x.log" >"$work/x.json"
[ -s "$work/x.json" ] || fail "the browser run x produced no result"
wait_logged "$phone_x" '^SUMMARY' "the transferring desk phone never reported what it saw" 40
docker logs "$phone_x" >"$work/x-phone.log" 2>&1 || true
sed -n 's/^SUMMARY //p' "$work/x-phone.log" >"$work/x-phone.json"
printf 'browser: %s\n' "$(jq -c '.done.final.stats' "$work/x.json")"
printf 'desk phone: %s\n' "$(cat "$work/x-phone.json")"

# The transferor's own view of the REFER, which is where the outcome is reported: accepted, then a NOTIFY
# carrying 200 (the only message in RFC 3515's ladder that says the target answered), then its leg released.
jq -e '.transfer.refer_status == 202 and (.transfer.progress | last) == "SIP/2.0 200 OK"
  and .ended_by == "released_after_transfer"' "$work/x-phone.json" >/dev/null ||
  fail "the desk phone's transfer to the browser did not complete: $(cat "$work/x-phone.json")"
# What the browser was rung with: a full-ICE DTLS-SRTP leg with Opus first, which is what a browser answers and
# which the desk-phone profile (RTP/SAVP, SDES, no ICE) is not.
jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/x.json" >/dev/null ||
  fail "the browser did not answer the transferred call: $(jq -c '.done' "$work/x.json")"
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and (.done.final.remote.iceLite | not)
  and .done.final.remote.iceUfrag and .done.final.remote.fingerprint and .done.final.remote.rtcpMux' "$work/x.json" >/dev/null ||
  fail "the transfer did not offer the browser a full-ICE DTLS-SRTP leg: $(jq -c '.done.final.remote' "$work/x.json")"
jq -e '.done.final.remote.codecs[0] | ascii_downcase | startswith("opus/")' "$work/x.json" >/dev/null ||
  fail "the transfer did not offer the browser Opus first: $(jq -c '.done.final.remote.codecs' "$work/x.json")"
# The browser's own view: DTLS up, a pair nominated, and audio both ways in Opus, with sound in what it heard.
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.inbound.packets > 50 and .done.final.stats.outbound.packets > 50
  and .done.final.stats.inbound.energy > 0
  and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus"' "$work/x.json" >/dev/null ||
  fail "the browser's media after the transfer was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/x.json")"
# Wireshark, a third reader: the DTLS-SRTP handshake and the ICE checks of the browser's leg, which only a leg
# offered in the browser's own form carries.
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.stun.requests >= 2 and .wire.stun.successes >= 1' "$work/x.json" >/dev/null ||
  fail "Wireshark did not read the transferred leg's DTLS handshake and ICE checks: $(jq -c '.wire' "$work/x.json")"
record="$(call_record "$x_call_id")"
# The record is what separates a transfer that landed from a call that merely rang: the leg the REFER placed is
# kept as a `transfer` leg answered at the browser's extension, and the transferor's own leg stays a branch.
jq -e '.direction == "inbound" and .final_code == 200 and .outcome.outcome == "answered" and .outcome.by == "202"
  and ([.legs[] | select(.extension_number == "202") | [.kind, .outcome]] == [["branch", "answered"]])
  and ([.legs[] | select(.kind == "transfer") | [.extension_number, .outcome]] == [["203", "answered"]])' \
  <<<"$record" >/dev/null ||
  fail "the transferred call was kept as $record"
docker rm --force "$browser_x" "$phone_x" >/dev/null 2>&1 || true
api_call DELETE "/trunks/$direct_trunk" >/dev/null
printf 'x: the desk phone transferred the caller to the browser, which answered over WebRTC with the caller'"'"'s audio\n'

# ── y: a voice bot's warm transfer to a browser ──────────────────────────────────────────────────────────

step "y: a voice bot's warm transfer to an extension whose only contact is a browser rings it with WebRTC media, the browser answers the consult, and the caller is joined to it"
# The consult is a leg the PBX places, so it is offered the browser's own media (DTLS-SRTP over full ICE, Opus):
# a desk phone's offer is one a browser cannot answer. siphon-sip 1.32.0 then joins the browser's leg into the
# caller's engine call in place, with no re-INVITE to either party (siphon-rtp `join_leg`), where 1.27.0 to 1.31.0
# refused such a bridge and this PBX did not place the consult at all. The finding is a browser never offered a
# session, a bot told anything but `completed`, a caller left with nobody, or a browser that does not hear the
# caller after the join (the engine's own count of what the browser received is the proof of that).
mkdir -p "$work/out/y"
y_bot_port=9102
y_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
y_bot_id="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://127.0.0.1:$y_bot_port/stream" \
  --arg secret "$y_bot_secret" '{name: "Consulting assistant", endpoint: $endpoint, secret: $secret}')" | jq -r .id)"
[ -n "$y_bot_id" ] && [ "$y_bot_id" != null ] || fail "the voice bot of y was not configured"
api_call PUT /settings/transfer-destinations '{"destinations": [{"name": "desk", "description": "A browser desk",
  "target": {"extension": "203"}, "modes": ["warm"]}], "allow_any_number": false}' |
  jq -e '.destinations | length == 1' >/dev/null || fail "the transfer destination for the bot of y was not set"
y_flow="$(publish_flow "$(jq -cn --arg bot "$y_bot_id" '{
  name: "Assistant that consults a browser",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550114"]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to the desk if they ask.", max_secs: 90}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"
[ -n "$y_flow" ] && [ "$y_flow" != null ] || fail "the flow of y was not published"
# The browser answers the consult and stays on after the join; the caller ends the call first.
browser_y="$(in_namespace --detach "$browser_image" python3 -I /e2e/browser_run.py \
  --server wss://office.test/sip --realm sip.office.test --map-host "office.test=$caddy_address" \
  --spki "$spki" --owner "$(id -u):$(id -g)" --keep /out/y --user 203 --password "$password_203" \
  --action answer --talk-seconds 40 --wait-seconds 60)"
helpers="$helpers $browser_y"
wait_logged "$browser_y" '"event": "registered"' "the browser did not register over WSS for extension 203"
api_call GET /extensions/registrations |
  jq -e '[.[] | select(.number == "203") | .contacts[].source // ""] | all(test("transport=wss?"))' >/dev/null ||
  fail "extension 203 is not registered over WebSocket alone: $(api_call GET /extensions/registrations)"
# Two sessions: the caller's, and the consult's. A third would be the caller given back.
y_bot="$(in_namespace --detach "$browser_image" python3 -I /e2e/stub_bot.py \
  --host 127.0.0.1 --port "$y_bot_port" --pbx http://127.0.0.1:8080 --secret "$y_bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 2 --consult accept \
  --transfer '[{"destination": "desk", "mode": "warm", "summary": "wants to change an order"}]')"
helpers="$helpers $y_bot"
wait_logged "$y_bot" 'is listening on' "the stub bot of y did not start listening" 30
direct_trunk="$(api_call POST /trunks '{"name": "Direct-dial carrier", "direction": "inbound", "host": "127.0.0.1",
  "port": 5090, "transport": "udp", "authentication": "ip", "source_networks": ["127.0.0.1"]}' | jq -r .id)"
[ -n "$direct_trunk" ] && [ "$direct_trunk" != null ] || fail "the direct-dial carrier trunk was not created"
# The caller talks to the bot with real audio, expects no re-INVITE when the browser is joined, plays audio again
# once joined, and ends the call itself.
cp "$here/invite_voice_bot_joined_uac.xml" "$work/scenarios/invite_voice_bot_joined_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
y_call_id="e2e-browser-consult-$run@example.invalid"
docker run --rm --network "container:$netns" --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_joined_uac.xml -i 127.0.0.1 -p 5093 -mi 127.0.0.1 -mp 6093 -s +15550114 \
  -cid_str "$y_call_id" -m 1 -timeout 120s -timeout_error 127.0.0.1:5060 >"$work/y-sipp.log" 2>&1 ||
  fail "the caller of y did not stay on the call to the end, or was sent a re-INVITE: $(tail -n 30 "$work/y-sipp.log")"
timeout 40 docker wait "$y_bot" >/dev/null 2>&1 || true
docker logs "$y_bot" >"$work/y-bot.log" 2>&1 || true
y_seen="$(sed -n 's/^served: //p' "$work/y-bot.log" | jq -s -c .)"
for _ in $(seq 60); do
  if grep -q '^RESULT' <(docker logs "$browser_y" 2>&1); then
    break
  fi
  [ -z "$(docker ps --quiet --filter "id=$browser_y")" ] && break
  sleep 1
done
docker logs "$browser_y" >"$work/y.log" 2>&1 || true
sed -n 's/^RESULT //p' "$work/y.log" >"$work/y.json"
[ -s "$work/y.json" ] || fail "the browser run y produced no result"
printf 'bot: %s\nbrowser: %s\n' "$y_seen" "$(jq -c '.done.final.stats' "$work/y.json")"

# The caller's bot was told the transfer completed, and its socket closed when the caller was taken off it.
jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1 and (.[0]
  | .transfers[0].status == 200 and .transfers[0].body == {outcome: "completed"}
  and .closed_by_engine == true and .report == null)' <<<"$y_seen" >/dev/null ||
  fail "the caller's bot was not told its warm transfer to the browser completed: $y_seen"
# The consult's bot: a session of its own that heard the browser (so the consult leg carried audio from it), took
# the browser's answer, and was taken off the leg when the two were joined.
jq -e '[.[] | select(.consult == true)] | length == 1 and (.[0] | .brief_status == 200
  and .brief.kind == "consult" and .brief.summary == "wants to change an order"
  and .report == {outcome: "accept"} and .report_status == 204
  and .closed_by_engine == true and .audio_frames_in > 25)' <<<"$y_seen" >/dev/null ||
  fail "the consult's bot did not consult the browser and accept on a session of its own: $y_seen"
jq -e '[.[] | select(.reattached == true)] | length == 0' <<<"$y_seen" >/dev/null ||
  fail "a warm transfer that completed gave the caller back to the bot as well: $y_seen"
# What the browser was rung with: the browser's own form, not a desk phone's.
jq -e '.done.outcome == "measured" or .done.outcome == "ended"' "$work/y.json" >/dev/null ||
  fail "the browser did not answer the consult: $(jq -c '.done' "$work/y.json")"
jq -e '.done.final.remote.transport == "UDP/TLS/RTP/SAVPF" and (.done.final.remote.iceLite | not)
  and .done.final.remote.iceUfrag and .done.final.remote.fingerprint and .done.final.remote.rtcpMux' "$work/y.json" >/dev/null ||
  fail "the consult did not offer the browser a full-ICE DTLS-SRTP leg: $(jq -c '.done.final.remote' "$work/y.json")"
jq -e '.done.final.remote.codecs[0] | ascii_downcase | startswith("opus/")' "$work/y.json" >/dev/null ||
  fail "the consult did not offer the browser Opus first: $(jq -c '.done.final.remote.codecs' "$work/y.json")"
# The browser's own view, both ways in Opus. The consult's bot speaks to it for about two seconds (a hundred and
# fifty packets at most), so more than four hundred and fifty packets heard is the caller's audio, played only
# once the two were joined, reaching it across the join.
jq -e '.done.final.stats.dtlsState == "connected" and .done.final.stats.pairSucceeded
  and .done.final.stats.outbound.packets > 50 and .done.final.stats.inbound.packets > 450
  and .done.final.stats.inbound.energy > 0
  and (.done.final.stats.inbound.codec | ascii_downcase) == "audio/opus"' "$work/y.json" >/dev/null ||
  fail "the browser did not hear the caller across the join, or its media was not up both ways in Opus: $(jq -c '.done.final.stats' "$work/y.json")"
# Wireshark, a third reader: the DTLS-SRTP handshake and the ICE checks of the browser's leg.
jq -e '.wire.dtls.client_hello >= 1 and .wire.dtls.server_hello >= 1 and .wire.dtls.use_srtp >= 2
  and .wire.stun.requests >= 2 and .wire.stun.successes >= 1' "$work/y.json" >/dev/null ||
  fail "Wireshark did not read the consult leg's DTLS handshake and ICE checks: $(jq -c '.wire' "$work/y.json")"
# The record: the transfer completed, the call is over and not stuck, and the browser's extension answered.
y_record="$(call_record "$y_call_id")"
jq -e '.final_code == 200 and .outcome == {outcome: "transferred", to: "desk", mode: "warm"}
  and (.trace | any(.step == "transfer" and .mode == "warm" and .verdict == "completed"
    and .consult == {answered: true, accepted: true}))
  and (.legs | any(.extension_number == "203" and .outcome == "answered"))' <<<"$y_record" >/dev/null ||
  fail "the warm transfer to the browser was kept as $y_record"
docker rm --force "$browser_y" "$y_bot" >/dev/null 2>&1 || true
api_call DELETE "/trunks/$direct_trunk" >/dev/null
printf 'y: the warm transfer to the browser-only extension rang it with WebRTC media, and the caller was joined to it and heard both ways\n'

step "the browser run is complete"
