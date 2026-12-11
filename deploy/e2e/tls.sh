#!/usr/bin/env bash
# HTTPS in front of siphon-pbx end to end: docker-compose.tls.yml on top of the telephony stack, the
# shape a machine on a public address runs, with nothing mocked. Caddy issues from its own certificate
# authority rather than Let's Encrypt, through the same on-demand gate siphon-pbx answers.
#
# Creates the first operator at https://pbx.test and an organisation on office.test through the API,
# then asserts:
#
#   the setup and invite links are https, and both session cookies are Secure __Host- cookies
#   pbx.test and office.test are served with certificates Caddy issued on their first visit
#   office.test serves its related origins document for passkeys through Caddy, as application/json
#   a name siphon-pbx does not serve fails the TLS handshake, and no certificate is issued for it
#   plain HTTP is redirected to HTTPS
#   Caddy runs the configuration siphon-pbx rendered, and `siphon-pbx proxy apply` loads a render into it
#     with no restart, while a configuration Caddy refuses leaves the old one serving
#   a plain `docker compose up` of a new release (init-proxy recreated, Caddy not) loads the new render into
#     the running Caddy by itself: no `proxy apply`, no restart
#   a phone registers over SIP/TLS through the proxy and is rung back down that connection
#   siphon-sip records the phone's own address for that REGISTER, not the proxy's (PROXY protocol on the
#     hop), and takes a header from — and exempts — the proxy's network alone
#   the deployment's address rules: a denied address, or one outside an allow list, is answered 403 on a
#     tenant site and on the console and closed on 5061 while the run's own address is served; the console's
#     own list refuses at the console alone; rules that would shut the operator out are refused; init-proxy
#     and a restarted Caddy start on the stored rules; `proxy reset` clears them
#   the deployment's rate limit: one below the floor is refused; past the limit one address is answered 429
#     with Retry-After on every site while another is served in the same window and its SIP over TLS is not
#     limited; init-proxy renders it; clearing it serves the refused address again; `proxy reset` clears it
#   the wildcard certificate, issued by Caddy's own authority in place of DNS-01: a malformed token is refused
#     without being repeated; set, an organisation's name under the base and a SIP name under it on 5061 are
#     served `*.<base>` and none gets a certificate of its own, while names outside it keep or get their own;
#     its ACME form adapts and provisions in the pinned Caddy for Cloudflare and Route 53; `proxy reset` keeps
#     it; removed, the proxy is on the default render again
#
# TEAMS=1 runs all of it with docker-compose.teams.yml on top, with a throwaway SBC certificate, and then
# asserts that the Teams listener presents that certificate to a client naming the SBC, a derived trunk,
# or no server at all. Every step before it then also proves the proxied phone is unaffected by the Teams
# listener and by the SBC certificate being siphon-sip's default. Microsoft's proxies are replaced by a
# closed loopback port, so a run never reaches the internet. Not with HOST_NETWORK=1.
#
# TURNS=1 runs all of it with docker-compose.turns-only.yml on top: 443 is then a layer4 server that terminates
# the TLS and tells a TURN stream from HTTP, with the HTTPS site behind it on loopback. Every step then proves
# the console, the redirect, the certificates, the address rules, the rate limit and the WebSocket path unchanged
# on that 443.
#
# ACME=1 swaps Caddy's own authority for Pebble, Let's Encrypt's test CA (docker-compose.acme.yml), which validates
# every name for real: it fetches the HTTP-01 token or opens the TLS-ALPN-01 handshake on the proxy's own 80 and 443.
# It is a separate, shorter run, not a variant of the steps above: it asserts that the operator address and a hostname
# given to an organisation afterwards each get a certificate Pebble issued (chaining to the root Pebble publishes), and
# that Caddy logs the challenge server starting and the certificate obtained, then stops. Valid with TURNS=1, which is
# the point: with 443 owned by layer4, a render that made Caddy bind its challenge solvers somewhere that cannot be
# listened on failed every challenge, and no new name got a certificate. Not with HOST_NETWORK=1 or TEAMS=1.
#
# HOST_RENDER=1 runs the published-port shape with the host-namespace deployment's RENDER of the phones' TLS hop
# (deploy/e2e/docker-compose.host-render.yml and its proxy half): siphon-sip's hop on :5062 with
# `advertise: <address>:5061`, and Caddy's upstream moved to :5062, which is what docker-compose.host.yml and
# docker-compose.tls-host.yml make a deployment render. It exists because every run here used to render the
# other shape, where the hop binds 5061 and advertises nothing, and a regression in what the hop advertises
# (#544) passed them all. The step after the stack is up asserts the render, so the run cannot pass on the
# default one, and the proxied phone then has to be handed the advertised address and the port the proxy
# serves. NOT the host namespace itself: the services stay on the bridge, so the hop binds 0.0.0.0 rather than
# loopback and Caddy and siphon-sip do not share a namespace. Not with HOST_NETWORK=1 (which is that shape), or
# ACME=1 (the hop plays no part in issuance).
#
# A certificate from Let's Encrypt itself needs a name the internet resolves to the machine, so that is
# checked where siphon-pbx is deployed, not here.
#
# Needs Docker with Compose 2.24 or newer, curl and jq. Everything the stack publishes goes to free
# ports on loopback. SIPHON_PBX_E2E_PROJECT names the compose project and the image it builds
# (siphon-pbx-tls-e2e unless set), so two runs can share a Docker host. KEEP=1 leaves the stack running
# afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-tls-e2e}"
# HOST_NETWORK=1 runs the stack the way the deployment does: every service on the host's own network
# namespace, nothing published. The proxy then binds 80, 443 and 5061 on the machine itself, which is
# the shape this test has to cover — the two of them sharing a namespace is exactly where the proxy
# and siphon-sip's own TLS listener can collide, and a collision there answers phones with the wrong
# certificate. Only one such run fits on a machine at a time, and no CI job runs it.
#
# That last part is where this script differs from telephony.sh, which gives each host-namespace run an
# address in 127.0.0.0/8 of its own and can therefore run several at once. Two things would have to happen
# here for the same: this script deriving its binds from such an address, and caddy/Caddyfile taking one,
# since its HTTPS site and its layer4 block bind every interface rather than a named one. The second is
# the load-bearing half — without it two proxies collide on 80, 443 and 5061 whatever the rest does.
host_network="${HOST_NETWORK:-0}"
teams="${TEAMS:-0}"
turns="${TURNS:-0}"
host_render="${HOST_RENDER:-0}"
# The port siphon-sip's internal TLS hop binds: the public one on the compose network, one of its own where the
# proxy holds 5061 on the same machine (the host namespace, and HOST_RENDER=1 as a render of it).
hop_port=5061
acme="${ACME:-0}"
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"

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
# SIP over TLS: Caddy terminates it on 5061 (see caddy/Caddyfile), on a free loopback port here.
export SIPHON_PBX_SIPS_PORT=127.0.0.1:
export SIPHON_PBX_PUBLIC_URL=https://pbx.test
# The proxy's fixed address needs a subnet of the stack's own (docker-compose.tls.yml), and two runs on one
# Docker host would collide on the default one, so each project's is derived from its name: 10.<a>.<b>.0/24,
# the proxy on .10 and Docker's own allocations from .128 up.
network_hash="$(cksum <<<"$project" | cut -d' ' -f1)"
network_prefix="10.$((100 + network_hash % 100)).$((network_hash / 100 % 250))"
export SIPHON_PBX_NETWORK_SUBNET="$network_prefix.0/24"
export SIPHON_PBX_NETWORK_IP_RANGE="$network_prefix.128/25"
export SIPHON_PBX_TLS_PROXY_ADDRESS="$network_prefix.10"
export SIPHON_PBX_CERTIFICATE_ISSUER=internal
if [ "$host_render" = 1 ]; then
  [ "$host_network" = 1 ] && { printf 'FAIL: HOST_RENDER=1 renders the host shape on the published-port one, so not with HOST_NETWORK=1\n' >&2; exit 1; }
  [ "$acme" = 1 ] && { printf 'FAIL: HOST_RENDER=1 does not run with ACME=1\n' >&2; exit 1; }
  hop_port=5062
fi
if [ "$acme" = 1 ]; then
  [ "$host_network" = 1 ] && { printf 'FAIL: ACME=1 runs in the published-port shape only\n' >&2; exit 1; }
  [ "$teams" = 1 ] && { printf 'FAIL: ACME=1 does not run with TEAMS=1\n' >&2; exit 1; }
  export SIPHON_PBX_CERTIFICATE_ISSUER="acme https://pebble:14000/dir"
fi
https_port=""
http_port=""
sips_port=""

work="$(mktemp -d)"
mkdir "$work/scenarios"
root="$work/root.crt"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.tls.yml" -f "$deploy/docker-compose.tls.build.yml")
if [ "$teams" = 1 ]; then
  layers+=(-f "$deploy/docker-compose.teams.yml")
fi
if [ "$host_network" = 1 ]; then
  layers+=(-f "$deploy/docker-compose.host.yml" -f "$deploy/docker-compose.tls-host.yml")
fi
if [ "$host_render" = 1 ]; then
  layers+=(-f "$here/docker-compose.host-render.yml" -f "$here/docker-compose.host-render-proxy.yml")
fi
if [ "$turns" = 1 ]; then
  layers+=(-f "$deploy/docker-compose.turns-only.yml")
  if [ "$host_network" = 1 ]; then
    layers+=(-f "$deploy/docker-compose.turns-only-host.yml")
  fi
fi
if [ "$acme" = 1 ]; then
  layers+=(-f "$deploy/e2e/docker-compose.acme.yml")
fi
image="siphon-pbx:$project"
# The render of a deployment that configures nothing: with TURNS=1 the one that serves turns on 443, which has a
# different file because layer4 owns 443 there (siphon-pbx-core's caddy tests hold each equal to its render).
default_render="$deploy/caddy/Caddyfile"
wildcard_site_line='*.wild.test {'
if [ "$turns" = 1 ]; then
  default_render="$deploy/caddy/Caddyfile.turns"
  wildcard_site_line='https://*.wild.test:8444 {'
fi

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
  if [ -n "${phone_pid:-}" ]; then
    kill "$phone_pid" >/dev/null 2>&1 || true
  fi
  for container in ${websocket_containers:-}; do
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ -n "${stranger_container:-}" ]; then
    docker rm --force "$stranger_container" >/dev/null 2>&1 || true
  fi
  for container in ${squatters:-}; do
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ -n "${storage_container:-}" ]; then
    if [ "$status" -ne 0 ]; then
      docker logs "$storage_container" >"$work/storage-caddy.log" 2>&1 || true
    fi
    docker rm --force "$storage_container" >/dev/null 2>&1 || true
  fi
  if [ "$status" -ne 0 ]; then
    compose logs --no-color >"$work/stack.log" 2>&1 || true
    printf 'logs of the stack are in %s\n' "$work" >&2
    # On a CI runner that directory is gone with the job, so the tail of each log goes into the job log.
    if [ -n "${CI:-}" ]; then
      for log in "$work"/*.log "$work"/register-response.txt; do
        [ -f "$log" ] || continue
        printf '\n===== %s (last 150 lines)\n' "${log##*/}" >&2
        tail -n 150 "$log" >&2 || true
      done
      # The stack log interleaves every service, so its tail is mostly whichever was busiest last. The
      # services that decide a call get their own: every warning and error of the run, then their last lines.
      for service in siphon-pbx siphon-sip caddy; do
        printf '\n===== %s: warnings and errors\n' "$service" >&2
        compose logs --no-color --no-log-prefix "$service" 2>&1 | grep -Ei ' (WARN|ERROR) |"level":"(WARN|ERROR)"|warn|error' | tail -n 200 >&2 || true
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
# A cancelled or timed-out job kills this script with a signal, and bash runs an EXIT trap for one
# only if the signal itself is trapped. Without these the stack is left running on the runner,
# holding volumes no prune can reclaim.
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

# api_call <method> <path> [json body]: as the organisation's administrator, on its hostname.
api_call() { request office.test "$office_cookies" "$@"; }

# operator_call <method> <path> [json body]: as the operator, at the operator address.
operator_call() { request pbx.test "$operator_cookies" "$@"; }

# handshake <host>: curl's exit status for an HTTPS request to the host, trusting Caddy's root alone.
handshake() {
  local status=0
  curl --silent --output /dev/null --cacert "$root" --resolve "$1:$https_port:127.0.0.1" \
    "https://$1:$https_port/api/v1/status" || status=$?
  printf '%s' "$status"
}

# certificate_names: the names Caddy holds a certificate for, one per line.
certificate_names() {
  compose exec -T caddy find /data/caddy/certificates -name '*.crt' -exec basename {} .crt ';' \
    2>/dev/null || true
}

# secure_cookie <cookie jar> <name>: whether the jar holds the named cookie, marked Secure.
secure_cookie() {
  awk -F '\t' -v name="$2" '$6 == name && $4 == "TRUE" { found = 1 } END { exit !found }' "$1"
}

# sip_tls_certificate <name>: whether the SIP-TLS front (Caddy on 5061) completes a TLS handshake for
# the SNI and presents a certificate that chains to Caddy's own authority. Proves the layer4 front
# terminates TLS and issues the SNI's certificate on demand, through the same gate the web UI uses.
sip_tls_certificate() {
  # What s_client said is kept for the failure dump: its exit status alone cannot say whether the
  # handshake, the verification or the connect failed.
  echo |
    openssl s_client -connect "127.0.0.1:$sips_port" -servername "$1" -CAfile "$root" \
      -verify_return_error >"$work/sip-tls-$1.log" 2>&1
}

# sip_tls_subject <name>: the subject of whatever answers the SIP-TLS port for that SNI. The proxy must
# be what answers it: siphon-sip serves the re-encrypted hop on a port of its own, and the two only keep
# out of each other's way while they are in different network namespaces. Share a namespace and
# siphon-sip wins the port, answering phones with the internal self-signed certificate — which no phone
# will accept, so none can register. Asserting "a handshake happened" cannot tell the two apart.
sip_tls_subject() {
  echo |
    openssl s_client -connect "127.0.0.1:$sips_port" -servername "$1" -CAfile "$root" 2>/dev/null |
    grep -m 1 '^subject=' || true
}

# sip_tls_register_challenged <sip domain>: send a bare REGISTER over the SIP-TLS front and expect
# siphon-sip's 401 challenge back through it. Proves the front terminates the phone's TLS, forwards the
# decrypted SIP to siphon-sip, and returns siphon-sip's response through the tunnel. (Digest verification
# itself does not depend on the transport and is covered by the plaintext register in telephony.sh. SIPp
# cannot drive this: it sends no TLS SNI, so the front's on-demand issuance has no name to work from.)
sip_tls_register_challenged() {
  local domain="$1" response
  # The trailing sleep keeps the connection open after the REGISTER so s_client reads the response
  # rather than closing on stdin EOF first; the whole exchange is captured, then checked.
  response="$(
    {
      printf 'REGISTER sip:%s SIP/2.0\r\nVia: SIP/2.0/TLS %s:5071;branch=z9hG4bK-%s\r\nMax-Forwards: 70\r\nFrom: <sip:201@%s>;tag=e2e\r\nTo: <sip:201@%s>\r\nCall-ID: %s@example.invalid\r\nCSeq: 1 REGISTER\r\nContact: <sip:201@%s:5071;transport=tls>\r\nExpires: 3600\r\nContent-Length: 0\r\n\r\n' \
        "$domain" "$domain" "$RANDOM$RANDOM" "$domain" "$domain" "$RANDOM$RANDOM" "$domain"
      sleep 2
    } | timeout 8 openssl s_client -quiet -connect "127.0.0.1:$sips_port" -servername "$domain" \
      -CAfile "$root" 2>/dev/null
  )" || true
  # Kept for the failure dump: an empty answer and a non-401 one read alike from the status alone.
  printf '%s\n' "$response" >"$work/register-response.txt"
  grep -q '^SIP/2.0 401' <<<"$response"
}

if [ "$teams" = 1 ]; then
  [ "$host_network" = 1 ] && fail "TEAMS=1 runs in the published-port shape only"
  # A throwaway SBC certificate for the base and every subdomain of it, mounted at its own path as the
  # layer mounts a real one. Its key is readable by anyone: it secures nothing outside this run.
  teams_sbc=sbc.example.test
  mkdir "$work/teams"
  openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=$teams_sbc" \
    -addext "subjectAltName=DNS:$teams_sbc,DNS:*.$teams_sbc" \
    -keyout "$work/teams/privkey.pem" -out "$work/teams/fullchain.pem" >/dev/null 2>&1 ||
    fail "could not make the SBC certificate"
  chmod 0755 "$work" "$work/teams"
  chmod 0644 "$work/teams/privkey.pem" "$work/teams/fullchain.pem"
  export SIPHON_PBX_TEAMS_SBC_FQDN="$teams_sbc"
  export SIPHON_PBX_TEAMS_CERTIFICATE_DIR="$work/teams"
  # A port of the project's own, on loopback, so runs sharing a machine do not collide on it.
  export SIPHON_PBX_TEAMS_PORT=$((20000 + $(cksum <<<"$project" | cut -d' ' -f1) % 1000))
  export SIPHON_PBX_TEAMS_BIND=127.0.0.1:
  # Port 9 on loopback is closed: siphon-sip's OPTIONS probes go nowhere instead of to Microsoft.
  export SIPHON_PBX_TEAMS_PROXIES=127.0.0.1:9
fi

if [ "$acme" = 1 ]; then
  # Pebble's directory is HTTPS under its own test CA, which only the image holds (it has no shell, so the file is
  # copied out of a created container). Caddy trusts that and nothing else for the directory: SSL_CERT_FILE.
  pebble_image="$(sed -n 's/^    image: \(ghcr.io\/letsencrypt\/pebble:.*\)$/\1/p' "$deploy/e2e/docker-compose.acme.yml")"
  [ -n "$pebble_image" ] || fail "could not read Pebble's image from docker-compose.acme.yml"
  docker pull --quiet "$pebble_image" >/dev/null || fail "could not pull $pebble_image"
  pebble_container="$(docker create "$pebble_image")" || fail "could not create a container of $pebble_image"
  docker cp "$pebble_container:/test/certs/pebble.minica.pem" "$work/minica.pem" >/dev/null || {
    docker rm "$pebble_container" >/dev/null 2>&1 || true
    fail "Pebble's image has no test CA at /test/certs/pebble.minica.pem"
  }
  docker rm "$pebble_container" >/dev/null 2>&1 || true
  chmod 0644 "$work/minica.pem"
  export E2E_PEBBLE_MINICA_FILE="$work/minica.pem"
fi

# The image goes by the project's name too, so a stack never starts from an image another run built. Which
# services get it is read from the layers by image_override.py (see telephony.sh), not listed here. It runs after the
# Teams variables are set, because the Teams layer refuses to load without them.
python3 "$here/image_override.py" --run "$project" --out "$work/image.yml" -- \
  --project-name "$project" "${layers[@]}" || exit 1

step "starting the telephony stack behind the TLS proxy"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
# Pulling is its own step so it has its own exit status, and deliberately not quiet: a registry
# failure then names the image and the registry's own reason. Folded into `up --quiet-pull` the cause
# was suppressed and the first visible symptom was "No such image" at container-creation time, which
# names the image but not why it is missing. --ignore-buildable leaves the locally built siphon-pbx
# image alone, which CI loads rather than pulls.
compose pull --ignore-buildable || fail "could not pull the stack's images"
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"

step "the phones' TLS hop is rendered the way this run says: on :$hop_port, advertising $([ "$host_render" = 1 ] && echo "the address with the proxy's port" || echo nothing)"
# The precondition of every host-render assertion below, and the control beside it: the same read of the same
# file in the default run says the hop is on 5061 with no advertise, so the two runs differ here and cannot
# both pass on one render. The first TLS listener is the hop (siphon-sip's default TLS identity follows it).
first_rendered="$(docker run --rm --user 0:0 --entrypoint /bin/sh \
  --volume "${project}_siphon-sip-config:/rendered:ro" "$image" -c 'cat /rendered/siphon.yaml')" ||
  fail "could not read the rendered siphon.yaml"
hop_listener="$(awk '/^  tls:/ { in_tls = 1; next } in_tls && /^  [a-z]+:/ { exit } in_tls' <<<"$first_rendered" |
  awk '/^  *- address:/ { count++ } count == 1')"
grep -qE "^ *- address: .*:$hop_port([^0-9]|\$)" <<<"$hop_listener" ||
  fail "the first TLS listener is not on :$hop_port: $hop_listener"
if [ "$host_render" = 1 ]; then
  grep -qE "^ +advertise: .?$SIPHON_PBX_SIP_ADDRESS:5061.?\$" <<<"$hop_listener" ||
    fail "the hop does not advertise $SIPHON_PBX_SIP_ADDRESS:5061, so this run is not the host render: $hop_listener"
else
  if grep -q 'advertise:' <<<"$hop_listener"; then
    fail "the hop advertises something on the compose network render: $hop_listener"
  fi
fi
printf '%s\n' "$hop_listener"
if [ "$host_network" = 1 ]; then
  # Bound, not published: the proxy owns the machine's own 80, 443 and 5061.
  https_port=443
  http_port=80
  sips_port=5061
else
published="$(compose port caddy 443)"
https_port="${published##*:}"
published="$(compose port caddy 80)"
http_port="${published##*:}"
published="$(compose port caddy 5061)"
sips_port="${published##*:}"
fi

if [ "$acme" = 1 ]; then
  step "trusting the root Pebble publishes"
  published="$(compose port pebble 15000)"
  # The management API is HTTPS under the same test CA. The root is per run: Pebble makes it at start.
  for _ in $(seq 60); do
    if curl --silent --fail --cacert "$work/minica.pem" --resolve "pebble:${published##*:}:127.0.0.1" \
      "https://pebble:${published##*:}/roots/0" >"$root" 2>/dev/null && [ -s "$root" ]; then
      break
    fi
    sleep 1
  done
  [ -s "$root" ] || fail "Pebble publishes no root"
  openssl x509 -in "$root" -noout -subject >/dev/null 2>&1 || fail "what Pebble published as its root is not a certificate"

  # issued_by_pebble <name>: the issuer of the certificate the published 443 presents for the name, when the
  # handshake verifies against Pebble's root alone. The first handshake of a name is what asks Caddy to obtain it,
  # so this waits for the obtain to finish rather than reading a certificate that is not there yet.
  issued_by_pebble() {
    local name="$1" issuer="" deadline=$((SECONDS + 90))
    while [ "$SECONDS" -lt "$deadline" ]; do
      if echo | timeout 20 openssl s_client -connect "127.0.0.1:$https_port" -servername "$name" -CAfile "$root" \
        -verify_return_error -verify_hostname "$name" >"$work/handshake-$name.log" 2>&1; then
        issuer="$(timeout 20 openssl s_client -connect "127.0.0.1:$https_port" -servername "$name" </dev/null 2>/dev/null |
          openssl x509 -noout -issuer 2>/dev/null)" || true
        case "$issuer" in
          *"Pebble Intermediate CA"*)
            printf '%s\n' "$issuer"
            return 0
            ;;
        esac
        printf 'the certificate for %s was not issued by Pebble: %s\n' "$name" "$issuer" >&2
        return 1
      fi
      sleep 1
    done
    return 1
  }

  # caddy_challenge_failure: Caddy's own account of why a name got no certificate, for the failure message.
  caddy_challenge_failure() {
    compose logs --no-color --no-log-prefix caddy 2>&1 |
      grep -E 'could not start listener for challenge server|solving challenge|failed to obtain|ACME' | tail -n 5
  }

  step "the operator address gets a certificate from Pebble, with 443 as it is rendered"
  issuer="$(issued_by_pebble pbx.test)" || {
    printf 'FAIL: pbx.test got no certificate from Pebble\n%s\n' "$(caddy_challenge_failure)" >&2
    exit 1
  }
  printf '%s\n' "$issuer"
else
step "trusting the certificate authority Caddy issues from"
for _ in $(seq 60); do
  if compose exec -T caddy cat /data/caddy/pki/authorities/local/root.crt >"$root" 2>/dev/null &&
    [ -s "$root" ]; then
    break
  fi
  sleep 1
done
[ -s "$root" ] || fail "Caddy has no certificate authority to issue from"
fi

step "setting siphon-pbx up over HTTPS: the first operator, then an organisation on office.test by invite"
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
secure_cookie "$operator_cookies" __Host-siphon_pbx_operator ||
  fail "the operator's session cookie is not a Secure __Host- cookie"
secure_cookie "$office_cookies" __Host-siphon_pbx_session ||
  fail "the administrator's session cookie is not a Secure __Host- cookie"

step "both names are served with the certificates Caddy issued on their first visit"
api_call GET /organisation | jq -e '.name == "Example Office"' >/dev/null ||
  fail "office.test did not serve its organisation over HTTPS"
names="$(certificate_names)"
for name in pbx.test office.test; do
  grep -qxF "$name" <<<"$names" || fail "Caddy holds no certificate for $name, only: $names"
done

if [ "$acme" = 1 ]; then
  step "a hostname given to an organisation afterwards gets a certificate from Pebble on its first visit"
  if grep -qxF fresh.test <<<"$(certificate_names)"; then
    fail "Caddy held a certificate for fresh.test before anyone asked for it"
  fi
  operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "fresh.test"}' >/dev/null
  issuer="$(issued_by_pebble fresh.test)" || {
    printf 'FAIL: fresh.test got no certificate from Pebble\n%s\n' "$(caddy_challenge_failure)" >&2
    exit 1
  }
  printf '%s\n' "$issuer"
  grep -qxF fresh.test <<<"$(certificate_names)" || fail "Caddy stored no certificate for fresh.test"

  step "Caddy's log shows the challenges answered and the certificates obtained, and no challenge server that could not start"
  caddy_log="$work/caddy.log"
  compose logs --no-color --no-log-prefix caddy >"$caddy_log" 2>&1
  if grep -q 'could not start listener for challenge server' "$caddy_log"; then
    fail "Caddy could not start a listener for its challenge server: $(grep -m 1 'could not start listener for challenge server' "$caddy_log")"
  fi
  for name in pbx.test office.test fresh.test; do
    grep -E '"msg":"certificate obtained successfully"' "$caddy_log" | grep >/dev/null "\"identifier\":\"$name\"" ||
      fail "Caddy did not log a certificate obtained for $name"
  done
  grep -q 'validations succeeded\|authorization finalized' "$caddy_log" || fail "Caddy logged no ACME challenge answered"
  printf 'ACME run passed: pbx.test, office.test and fresh.test issued by Pebble\n'
  exit 0
fi

step "office.test, the organisation's first hostname, serves its related origins document through the proxy"
headers="$work/webauthn-headers"
document="$(curl --silent --show-error --fail --cacert "$root" --resolve "office.test:$https_port:127.0.0.1" \
  --dump-header "$headers" "https://office.test:$https_port/.well-known/webauthn")" ||
  fail "https://office.test/.well-known/webauthn was not served"
grep -qi '^content-type: application/json' "$headers" ||
  fail "the related origins document is not application/json: $(cat "$headers")"
jq -e '.origins == ["https://office.test"]' <<<"$document" >/dev/null ||
  fail "the related origins document of office.test is: $document"

step "a name siphon-pbx does not serve fails the handshake and gets no certificate"
status="$(handshake unknown.test)"
[ "$status" = 35 ] || fail "HTTPS to unknown.test ended with curl status $status, not a failed handshake (35)"
if grep -qxF unknown.test <<<"$(certificate_names)"; then
  fail "Caddy issued a certificate for unknown.test"
fi

step "plain HTTP is redirected to HTTPS"
redirect="$(curl --silent --output /dev/null --write-out '%{http_code} %{redirect_url}' \
  --resolve "office.test:$http_port:127.0.0.1" "http://office.test:$http_port/")"
case "$redirect" in
  "308 https://office.test/") ;;
  *) fail "plain HTTP to office.test answered: $redirect" ;;
esac

step "Caddy runs the configuration siphon-pbx rendered, on an admin socket only the proxy group can reach"
# init-proxy wrote it before Caddy started. The repository's caddy/Caddyfile is the default render
# (siphon-pbx-core's caddy tests hold the two equal), so the file Caddy runs must be exactly that.
running="$work/running.Caddyfile"
compose exec -T caddy cat /proxy/Caddyfile >"$running" || fail "Caddy has no rendered configuration at /proxy/Caddyfile"
cmp -s "$running" "$default_render" ||
  fail "the configuration Caddy runs is not the default render: $(diff "$default_render" "$running" | head -n 20)"
# The directory is root's and the proxy group's with the setgid bit, so the socket Caddy made and the file
# siphon-pbx writes take the group; neither is open to anyone else.
modes="$(compose exec -T caddy stat -c '%a %g %n' /proxy /proxy/admin.sock /proxy/Caddyfile)" ||
  fail "could not read the proxy volume's modes"
expected_modes="$(printf '2770 10001 /proxy\n660 10001 /proxy/admin.sock\n640 10001 /proxy/Caddyfile')"
[ "$modes" = "$expected_modes" ] || fail "the proxy volume's modes are: $modes"

# office_headers: the response headers office.test answers /api/v1/status with, through the proxy.
office_headers() {
  curl --silent --show-error --fail --output /dev/null --dump-header - --cacert "$root" \
    --resolve "office.test:$https_port:127.0.0.1" "https://office.test:$https_port/api/v1/status"
}
caddy_started() { docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet caddy)"; }

step "proxy apply loads a render into the running Caddy, with no restart"
# A configuration that differs observably is loaded first with Caddy's own client — the default render plus a
# response header — so that taking it away again is something only siphon-pbx's load can do. Nothing in
# siphon-pbx can render that header; it exists in this step only.
started="$(caddy_started)"
sed 's/^\theader -Server$/\theader -Server\n\theader X-E2E-Variant loaded/' "$default_render" \
  >"$work/variant.Caddyfile"
grep -q 'X-E2E-Variant' "$work/variant.Caddyfile" || fail "could not make the variant configuration"
compose exec -T caddy sh -c 'cat > /tmp/variant.Caddyfile' <"$work/variant.Caddyfile"
compose exec -T caddy caddy reload --config /tmp/variant.Caddyfile --adapter caddyfile \
  --address unix//proxy/admin.sock >"$work/reload-variant.log" 2>&1 || {
  cat "$work/reload-variant.log" >&2
  fail "Caddy did not take the variant configuration over its admin socket"
}
office_headers | grep >/dev/null -i '^x-e2e-variant: loaded' ||
  fail "the variant configuration is not what office.test is served with"

applied="$(compose exec -T siphon-pbx siphon-pbx proxy apply /proxy 2>&1)" || {
  printf '%s\n' "$applied" >&2
  fail "siphon-pbx proxy apply failed"
}
printf '%s\n' "$applied"
headers="$(office_headers)" || fail "office.test is not served after proxy apply"
if grep -qi '^x-e2e-variant' <<<"$headers"; then
  fail "Caddy still serves the variant after proxy apply: the render was not loaded"
fi
[ "$(caddy_started)" = "$started" ] || fail "Caddy was restarted, not reloaded"
compose exec -T caddy cat /proxy/Caddyfile | cmp -s - "$default_render" ||
  fail "proxy apply left /proxy/Caddyfile different from the render"

step "a configuration Caddy refuses is refused whole, and the one it had keeps serving"
sed 's/^\theader -Server$/\theader -Server\n\tnot_a_directive at all/' "$default_render" \
  >"$work/broken.Caddyfile"
compose exec -T caddy sh -c 'cat > /tmp/broken.Caddyfile' <"$work/broken.Caddyfile"
if compose exec -T caddy caddy reload --config /tmp/broken.Caddyfile --adapter caddyfile \
  --address unix//proxy/admin.sock >"$work/reload-broken.log" 2>&1; then
  fail "Caddy took a configuration with a directive it does not know"
fi
grep -q 'not_a_directive' "$work/reload-broken.log" ||
  fail "Caddy's refusal does not name what it refused: $(cat "$work/reload-broken.log")"
office_headers >/dev/null || fail "office.test stopped being served after a refused load"
api_call GET /organisation | jq -e '.name == "Example Office"' >/dev/null ||
  fail "office.test did not serve its organisation after a refused load"
[ "$(caddy_started)" = "$started" ] || fail "a refused load restarted Caddy"

step "a restarted Caddy starts on the rendered file, over the same socket"
compose restart caddy >/dev/null
# A published port on "127.0.0.1:" is picked afresh each time the container starts, so read them again.
if [ "$host_network" != 1 ]; then
  published="$(compose port caddy 443)"
  https_port="${published##*:}"
  published="$(compose port caddy 80)"
  http_port="${published##*:}"
  published="$(compose port caddy 5061)"
  sips_port="${published##*:}"
fi
served=""
for _ in $(seq 30); do
  if office_headers >/dev/null 2>&1; then
    served=1
    break
  fi
  sleep 1
done
[ -n "$served" ] || fail "Caddy did not come back after a restart: $(compose logs --no-color --tail 20 caddy)"
applied="$(compose exec -T siphon-pbx siphon-pbx proxy apply /proxy 2>&1)" || {
  printf '%s\n' "$applied" >&2
  fail "the admin socket did not come back with Caddy"
}

step "a plain compose up of a new release loads its render into the running Caddy, with no proxy apply and no restart"
# What an upgrade does: the release's image changes, so compose recreates init-proxy and leaves Caddy alone,
# still running the render of the release before. Nothing here runs `proxy apply`; init-proxy has to load it.
# The old release is stood in for by the default render plus a response header (nothing in siphon-pbx renders
# that header), loaded into Caddy and written as the file; the new release by the same image under another
# tag, which is all that makes compose recreate init-proxy.
docker tag "$image" "$image-next" || fail "could not tag the next release's image"
printf 'services:\n  init-proxy:\n    image: %s\n' "$image-next" >"$work/next-release.yml"
compose_next() { compose -f "$work/next-release.yml" "$@"; }
sed 's/^\theader -Server$/\theader -Server\n\theader X-E2E-Variant previous-release/' "$default_render" \
  >"$work/previous-release.Caddyfile"
grep -q 'X-E2E-Variant' "$work/previous-release.Caddyfile" || fail "could not make the previous release's render"
compose exec -T caddy sh -c 'cat > /tmp/previous-release.Caddyfile' <"$work/previous-release.Caddyfile"
compose exec -T caddy caddy reload --config /tmp/previous-release.Caddyfile --adapter caddyfile \
  --address unix//proxy/admin.sock >"$work/reload-previous.log" 2>&1 || {
  cat "$work/reload-previous.log" >&2
  fail "Caddy did not take the previous release's render"
}
compose exec -T caddy sh -c 'cat > /proxy/Caddyfile' <"$work/previous-release.Caddyfile"
# The positive control: before the upgrade the live Caddy and its file are on the previous render, so the
# assertions after it can only pass if the upgrade changed them.
office_headers | grep >/dev/null -i '^x-e2e-variant: previous-release' ||
  fail "the previous release's render is not what office.test is served with before the upgrade"
compose exec -T caddy grep -q 'X-E2E-Variant previous-release' /proxy/Caddyfile ||
  fail "the previous release's render is not the proxy's file before the upgrade"
started="$(caddy_started)"
init_before="$(compose ps --all --quiet init-proxy)"
compose_next up --detach --no-build >"$work/upgrade-up.log" 2>&1 || {
  cat "$work/upgrade-up.log" >&2
  fail "docker compose up of the next release failed"
}
init_after="$(compose_next ps --all --quiet init-proxy)"
[ -n "$init_after" ] && [ "$init_after" != "$init_before" ] ||
  fail "compose did not recreate init-proxy for the new image, so this is not an upgrade: $(cat "$work/upgrade-up.log")"
[ "$(docker inspect --format '{{.Config.Image}}' "$init_after")" = "$image-next" ] ||
  fail "init-proxy was recreated on another image than the next release's"
upgraded=""
for _ in $(seq 30); do
  if ! office_headers | grep >/dev/null -i '^x-e2e-variant'; then
    upgraded=1
    break
  fi
  sleep 1
done
[ -n "$upgraded" ] ||
  fail "after docker compose up Caddy still serves the previous release's render: $(compose_next logs --no-color init-proxy)"
[ "$(caddy_started)" = "$started" ] || fail "Caddy was restarted by the upgrade: it has to be reloaded by init-proxy"
compose exec -T caddy cat /proxy/Caddyfile | cmp -s - "$default_render" ||
  fail "init-proxy left /proxy/Caddyfile different from the new render"
init_log="$(compose_next logs --no-color --no-log-prefix init-proxy 2>&1)"
grep -q 'Caddy took the rendered configuration' <<<"$init_log" ||
  fail "init-proxy did not say it loaded the render into the running Caddy: $init_log"
[ "$(docker inspect --format '{{.State.ExitCode}}' "$init_after")" = 0 ] || fail "init-proxy did not exit 0"
printf '%s\n' "$init_log"
office_headers >/dev/null || fail "office.test is not served after the upgrade"

step "siphon-pbx's /internal routes are not served through the proxy, on any name"
# They are siphon-sip's, which reaches siphon-pbx on the telephony address and never through here. Through the
# proxy each answers 404 from Caddy, on the operator address and on an organisation's hostname alike.
for host in office.test pbx.test; do
  for path in /internal/gateways /internal/registrants /internal /INTERNAL/gateways /internal%2Fgateways; do
    status="$(curl --silent --output /dev/null --write-out '%{http_code}' --cacert "$root" \
      --resolve "$host:$https_port:127.0.0.1" "https://$host:$https_port$path")"
    case "$path" in
      # An encoded slash is one path segment to Caddy and to siphon-pbx's router both, so it names no internal
      # route: whatever it is answered, it must not be the route's own 401.
      /internal%2Fgateways)
        [ "$status" != 401 ] || fail "$path on $host reached an /internal route through the proxy" ;;
      *)
        [ "$status" = 404 ] || fail "$path on $host was answered $status through the proxy, not 404" ;;
    esac
  done
done
# Nor on siphon-pbx's main listener, the one the proxy forwards to and a stack publishes on the host: the
# routes are served on the internal listener alone.
main="$(compose exec -T caddy sh -c 'wget -S -O /dev/null http://siphon-pbx:8080/internal/gateways 2>&1' || true)"
grep -q 'HTTP/1.1 404' <<<"$main" ||
  fail "siphon-pbx's main listener did not answer /internal/gateways 404: $main"
# The positive control: the same route on the internal listener, asked from beside the proxy, is there and
# refuses a request with no token. Without it a route that had been removed would pass both checks above.
direct="$(compose exec -T caddy sh -c 'wget -S -O /dev/null http://siphon-pbx:9109/internal/gateways 2>&1' || true)"
grep -q 'HTTP/1.1 401' <<<"$direct" ||
  fail "siphon-pbx's internal listener did not answer /internal/gateways 401, so the 404s prove nothing: $direct"
printf '/internal is 404 through the proxy and on the main listener, and 401 on the internal listener\n'

step "SIP over TLS reaches siphon-sip through the front: the SIP domain's certificate is issued on demand and a REGISTER is challenged"
# A SIP domain that is deliberately not one of the organisation's web hostnames: nothing visits it over
# HTTPS, so the SIP-TLS connection is the only thing that drives its certificate, which also exercises
# the certificate gate's SIP-domain path (certificates.rs).
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "sip.office.test"}' >/dev/null
sip_tls_certificate sip.office.test || fail "the SIP-TLS front served no certificate for the SIP domain"
grep -qxF sip.office.test <<<"$(certificate_names)" || fail "Caddy issued no certificate for the SIP domain"
# A name that is neither a hostname nor a SIP domain gets no certificate and no SIP-TLS handshake.
if sip_tls_certificate other.test; then
  fail "the SIP-TLS front issued a certificate for a name siphon-pbx does not serve"
fi
sip_tls_register_challenged sip.office.test ||
  fail "a REGISTER over TLS was not forwarded to siphon-sip and challenged"

# The check above verifies the presented certificate against Caddy's own root, which siphon-sip's
# self-signed hop certificate could never pass — so a collision already fails there. This names the
# failure when it happens, because "no certificate" and "the wrong service answered" read alike.
subject="$(sip_tls_subject sip.office.test)"
case "$subject" in
  *siphon-sip-internal*)
    fail "the phone's port answered with the internal hop's certificate ($subject): the proxy lost it"
    ;;
  # Caddy's internal authority issues SAN-only certificates, so an empty subject is normal here.
  *) ;;
esac

step "a phone registered over TLS through the proxy can be rung: the INVITE returns over the re-encrypted hop"
# The reason the Caddy->siphon-sip hop is re-encrypted rather than plain TCP. A phone behind the proxy
# registers over TLS; siphon-sip registers that inbound (re-encrypted) connection and rings the phone by
# sending the INVITE back down it. Over the old plain-TCP hop siphon-sip did not register the inbound
# connection, so it had no route back to a phone behind the proxy and the ring never arrived.
#
# tls_phone.py is the phone (SIPp cannot be: its build drops a new-Call-ID INVITE on a scenario that
# began with a REGISTER, so it cannot register and receive on one connection, and it sends no usable TLS
# SNI). It keeps one TLS connection through Caddy, registers extension 201 with digest, and waits for
# the INVITE. Its Contact is an unreachable documentation address, like a real phone's private address,
# so the INVITE can reach it only by connection reuse — never by siphon-sip dialing the Contact.
password_201="$(api_call POST /extensions/201/credential | jq -r .password)"
[ -n "$password_201" ] && [ "$password_201" != null ] || fail "no credential was issued for extension 201"

phone_result="$work/phone.result"
rm -f "$phone_result"
python3 "$here/tls_phone.py" --host 127.0.0.1 --port "$sips_port" --sni sip.office.test \
  --user 201 --realm sip.office.test --password "$password_201" --result "$phone_result" \
  --register-wait 25 --invite-wait 45 --hangup >"$work/phone.log" 2>&1 &
phone_pid=$!

# The phone's registration reaches siphon-pbx (so siphon-sip holds the binding and its connection too),
# and the phone reports it registered. If the phone dies first, its log says why.
registered=""
for _ in $(seq 60); do
  if ! kill -0 "$phone_pid" 2>/dev/null; then
    cat "$work/phone.log" >&2
    fail "the phone exited before it registered over TLS through the proxy"
  fi
  registered="$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')" || true
  if [ "$registered" = true ] && grep -q REGISTERED "$phone_result" 2>/dev/null; then
    break
  fi
  sleep 0.5
done
[ "$registered" = true ] || {
  cat "$work/phone.log" >&2
  fail "extension 201 did not register over TLS through the proxy"
}

step "siphon-sip recorded the phone's own address on that REGISTER, not the proxy's"
# What the PROXY protocol on the re-encrypted hop is for, and the only assertion that shows it working:
# the proxy terminates the phone's TLS and opens its own connection, so without the header the source of
# every phone's SIP is the proxy — auto-ban scores the proxy, NAT return-routing writes it into
# received=/rport=, the media relay is aimed at it, and the capture and the CDR record one address for
# every subscriber.
#
# The phone runs here and reaches the proxy through a published port, so the address the proxy sees for it
# is this machine's own on the stack's bridge: the network's gateway. On a deployment it is the phone's
# public address instead. Either way it is not the proxy's, and both addresses come from Docker rather
# than from an assumption about how it translates.
caddy_container="$(compose ps --quiet caddy)"
[ -n "$caddy_container" ] || fail "the TLS proxy is not running"
caddy_address="$(docker inspect \
  --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$caddy_container" |
  grep -m 1 '\.')"
stack_network="$(docker inspect \
  --format '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}' \
  "$caddy_container" | grep -m 1 .)"
stack_subnet="$(docker network inspect \
  --format '{{range .IPAM.Config}}{{println .Subnet}}{{end}}' "$stack_network" | grep -m 1 '\.')"
# A network with a subnet of its own (docker-compose.tls.yml) lists no gateway in its IPAM config, and Docker
# puts it on the first address of the range it allocates from (.128 here), not the subnet's.
phone_address="$(docker network inspect \
  --format '{{range .IPAM.Config}}{{println .Gateway}}{{end}}' "$stack_network" | grep -m 1 '\.' || true)"
[ -n "$phone_address" ] || phone_address="$network_prefix.128"
[ -n "$caddy_address" ] && [ -n "$phone_address" ] && [ -n "$stack_subnet" ] ||
  fail "could not read the proxy's address ($caddy_address), the phone's ($phone_address) or the network ($stack_subnet)"
[ "$caddy_address" != "$phone_address" ] ||
  fail "the proxy and the phone share an address ($caddy_address), so this step could not tell them apart"

# "REGISTER 201@sip.office.test tenant=sip.office.test from <address>:<port>/tls accepted"
logged_address="$(compose logs --no-color siphon-sip |
  grep -F 'REGISTER 201@sip.office.test' | grep -F ' accepted' | tail -n 1 |
  sed -n 's|.* from \([0-9.]*\):[0-9]*/tls accepted.*|\1|p')"
[ -n "$logged_address" ] || {
  compose logs --no-color siphon-sip | grep -F REGISTER | tail -n 10 >&2
  fail "siphon-sip logged no accepted REGISTER over TLS for extension 201"
}
[ "$logged_address" != "$caddy_address" ] ||
  fail "siphon-sip still sees the proxy ($caddy_address) as the source of the phone's REGISTER: the PROXY header is not reaching it"
[ "$logged_address" = "$phone_address" ] ||
  fail "siphon-sip logged $logged_address, which is neither the proxy ($caddy_address) nor where the phone reached it from ($phone_address)"

# And it reaches siphon-pbx with the binding, which is the address an administrator sees in the console.
contact_source="$(api_call GET /extensions/registrations |
  jq -r 'map(select(.number == "201")) | .[0].contacts[0].source // ""')"
case "$contact_source" in
  *"$caddy_address"*) fail "the stored registration source is the proxy: $contact_source" ;;
  *"$phone_address"*) ;;
  *) fail "the stored registration source is \"$contact_source\", not the phone's address ($phone_address)" ;;
esac

# The two lists that let this happen, read from what siphon-sip is actually running: the header is
# accepted from the proxy's network alone, and that same network is all the abuse controls exempt — not
# the private address space it sits in. The file is root-owned on a volume only siphon-sip mounts, so a
# throwaway container reads it rather than assuming siphon-sip's image has a shell.
rendered="$(docker run --rm --user 0:0 --entrypoint /bin/sh \
  --volume "${project}_siphon-sip-config:/rendered:ro" "$image" \
  -c 'cat /rendered/siphon.yaml')" || fail "could not read the rendered siphon.yaml"
# listen_from <transport>: the networks one transport's listeners take a PROXY header from. Each listener
# names its own list, so they are read per transport rather than all at once.
listen_from() {
  awk -v transport="  $1:" '/^  [a-z]+:/ { in_transport = ($0 == transport) }
    in_transport && /^      from:/ { in_from = 1; next }
    in_from && /^      - / { print $2; next }
    in_from { in_from = 0 }' <<<"$rendered"
}
proxy_only="$caddy_address/32"
allowed="$(listen_from tls)"
[ "$allowed" = "$proxy_only" ] ||
  fail "siphon-sip takes a PROXY header from \"$allowed\", not from the proxy alone ($proxy_only)"
# The WebSocket listener is the same hop and takes the header from the same address and no other.
allowed_websocket="$(listen_from ws)"
[ "$allowed_websocket" = "$proxy_only" ] ||
  fail "siphon-sip's WebSocket listener takes a PROXY header from \"$allowed_websocket\", not from the proxy alone ($proxy_only)"
exempt="$(awk '/^security:/ { in_security = 1; next }
  in_security && /^[^ ]/ { in_security = 0 }
  in_security && /^  - / { print $2 }' <<<"$rendered")"
expected_exempt="$proxy_only"
if [ "$teams" = 1 ]; then
  # An SBC exempts Microsoft's published ranges too, after the proxy, and nothing else.
  expected_exempt="$(printf '%s\n' "$proxy_only" 52.112.0.0/14 52.120.0.0/14 2603:1063:400::/40)"
fi
[ "$exempt" = "$expected_exempt" ] ||
  fail "siphon-sip exempts \"$exempt\", not the proxy ($proxy_only) and no more"
# The negative controls, each beside the positive one above: neither the bridge's subnet nor its gateway is in
# either list. The gateway is what every connection docker-proxy relays, and every host-local one, arrives from; a
# phone on this machine registering through the proxy (above) is the control that the proxy's /32 alone is enough.
for list in "$allowed" "$allowed_websocket" "$exempt"; do
  if grep -Fxq -e "$stack_subnet" -e "$phone_address/32" <<<"$list"; then
    fail "siphon-sip trusts the bridge's subnet ($stack_subnet) or its gateway ($phone_address): $list"
  fi
done
case "$exempt" in
  10.0.0.0/8 | 172.16.0.0/12 | 192.168.0.0/16)
    fail "siphon-sip still exempts a whole private address family ($exempt)"
    ;;
esac
printf 'the phone registered from %s, with the proxy on %s; header taken from %s\n' \
  "$logged_address" "$caddy_address" "$allowed"

# Ring it: a caller dials 201 at the SIP domain and the auto-ring path rings the registered phone. The
# caller's own outcome is informational; the assertion is that the phone received the INVITE, since that
# is what the re-encrypted hop makes possible. The SIPp run may not tear the call down cleanly, so its
# exit status is not the gate.
#
# The caller stands in for the organisation's carrier delivering the call: an extension is rung directly only by
# the organisation's own registered phones and by a trunk of that organisation, and a source nobody configured is
# a stranger however the Request-URI is written. So the carrier is configured, for the length of this call.
caller_trunk="$(api_call POST /trunks '{"name": "Direct-dial carrier", "direction": "inbound", "host": "127.0.0.1",
  "port": 5090, "transport": "udp", "authentication": "ip", "source_networks": ["127.0.0.1"]}' | jq -r .id)"
[ -n "$caller_trunk" ] && [ "$caller_trunk" != null ] || fail "the direct-dial carrier trunk was not created"
call_id="e2e-ring-tls-$(date +%s)@example.invalid"
cp "$here/invite_ring_uac.xml" "$work/scenarios/invite_ring_uac.xml"
docker run --rm --network "container:$(compose ps --quiet telephony-net)" \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf "/scenarios/invite_ring_uac.xml" -i 127.0.0.1 -p 5075 -s 201 -cid_str "$call_id" \
  -m 1 -timeout 40s -timeout_error 127.0.0.1:5060 >"$work/sipp-ring.log" 2>&1 || true

wait "$phone_pid" || true
phone_pid=""
api_call DELETE "/trunks/$caller_trunk" >/dev/null
result="$(cat "$phone_result" 2>/dev/null || true)"
case "$result" in
  INVITE_RECEIVED | ANSWERED | HUNGUP) ;;
  *)
    printf -- '--- phone log ---\n' >&2
    cat "$work/phone.log" >&2
    printf -- '--- caller log (tail) ---\n' >&2
    tail -n 30 "$work/sipp-ring.log" >&2
    fail "the ring did not reach the proxied phone (the phone reached: ${result:-nothing}); re-encrypting the hop is not enough on its own"
    ;;
esac
printf 'the phone behind the proxy was rung over the re-encrypted hop: %s\n' "$result"
step "siphon-sip hands the phone the port the proxy serves, not its internal hop's"
# The Contact and every Record-Route siphon-sip wrote on the ring name where a peer opens a NEW connection for
# an in-dialog request. On the host's namespace the hop binds a loopback port of its own, so without the
# listener's `advertise` they named that port, which nothing outside reaches: a phone, or a recording client
# answered by the SIPREC server, that does not reuse the connection could never send its ACK or BYE. On the
# compose network the hop binds 5061 itself, so this holds there with no advertise at all.
grep -E '^(REMOTE_TARGET|ROUTE) ' "$work/phone.log" || true
advertised_ports="$(grep -E '^(REMOTE_TARGET|ROUTE) ' "$work/phone.log" |
  sed -E 's/^[A-Z_]+ sips?:([^@]*@)?(\[[^]]*\]|[^:;>]*)(:([0-9]+))?.*/\4/' | sort -u | tr '\n' ' ')"
[ "$advertised_ports" = "5061 " ] ||
  fail "siphon-sip advertised port(s) \"$advertised_ports\" to the phone; only 5061, the port the proxy serves, is reachable"
if [ "$host_render" = 1 ]; then
  # And the host: the hop's `advertise` names the advertised address, so that is what the phone is told to open a
  # new connection to, not the bound 0.0.0.0 nor a name of another listener. The Via of the phone's own request
  # and the carrier's are not this listener's, so only the dialog's Contact and Record-Route are read.
  advertised_hosts="$(grep -E '^(REMOTE_TARGET|ROUTE) ' "$work/phone.log" |
    sed -E 's/^[A-Z_]+ sips?:([^@]*@)?(\[[^]]*\]|[^:;>]*)(:([0-9]+))?.*/\2/' | sort -u | tr '\n' ' ')"
  [ "$advertised_hosts" = "$SIPHON_PBX_SIP_ADDRESS " ] ||
    fail "siphon-sip told the phone to reach it at \"$advertised_hosts\", not at the advertised address $SIPHON_PBX_SIP_ADDRESS"
fi

step "the phone can hang the call up itself, over the connection the ring arrived on"
# The other half of the re-encrypted hop, and the half a ring does not prove. siphon-sip writes the
# port it BOUND into the Contact and Record-Route it sends a phone unless the listener advertises one, and
# a phone that reuses the connection the INVITE came down does not depend on that at all. If that ever regresses,
# a phone can answer a call but never end one, and the leg stays up with nothing driving it.
if [ "$result" != HUNGUP ]; then
  printf -- '--- phone log ---\n' >&2
  cat "$work/phone.log" >&2
  fail "the proxied phone could not end the call it answered (it reached: ${result:-nothing}); an in-dialog request from a phone is not surviving the re-encrypted hop"
fi
printf 'the proxied phone ended its own call: siphon-sip answered the BYE it sent up the reused connection\n'

step "a restarted or recreated proxy is still the address siphon-sip trusts, and a container beside it is not"
# siphon-sip believes a PROXY header from the proxy's own address and no other. Docker gives a container an
# address afresh each time it starts, so a proxy on an address of Docker's choosing is stale after a restart
# or a host reboot and every phone and browser is then refused (siphon-sip logs "TLS refusing <address> on
# the proxy_protocol listener: not in proxy_protocol.from"). The proxy therefore has a fixed address on a
# network that never hands it out. Here the proxy is stopped, other containers take addresses, and the
# proxy comes back: a squatter is what made the old behaviour move it, so it is the control that this
# step could fail.
proxy_address() {
  docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' \
    "$(compose ps --quiet caddy)" | grep -m 1 '\.' || true
}
wait_for_proxied_register() {
  local ready=""
  for _ in $(seq 40); do
    if sip_tls_register_challenged sip.office.test; then
      ready=1
      break
    fi
    sleep 1
  done
  [ -n "$ready" ] || {
    compose logs --no-color --tail 20 siphon-sip >&2
    fail "$1: a REGISTER over TLS was not forwarded to siphon-sip and challenged"
  }
}
reread_published_ports() {
  if [ "$host_network" != 1 ]; then
    # "127.0.0.1:" publishes a port picked afresh each time the container starts.
    published="$(compose port caddy 443)"
    https_port="${published##*:}"
    published="$(compose port caddy 80)"
    http_port="${published##*:}"
    published="$(compose port caddy 5061)"
    sips_port="${published##*:}"
  fi
}
squatters=""
if [ "$host_network" != 1 ]; then
  [ "$(proxy_address)" = "$SIPHON_PBX_TLS_PROXY_ADDRESS" ] ||
    fail "the proxy is on $(proxy_address), not the address the layer fixed for it ($SIPHON_PBX_TLS_PROXY_ADDRESS)"
  compose stop caddy >/dev/null
  for _ in 1 2 3; do
    squatter="$(docker run --detach --rm --network "$stack_network" --entrypoint sleep "$image" 600)" ||
      fail "could not start a container to take addresses while the proxy is stopped"
    squatters="$squatters $squatter"
  done
  compose start caddy >/dev/null
  for squatter in $squatters; do
    squatter_address="$(docker inspect \
      --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$squatter" | grep -m 1 '\.')"
    [ "$squatter_address" != "$SIPHON_PBX_TLS_PROXY_ADDRESS" ] ||
      fail "a container beside the proxy was given the proxy's address ($squatter_address)"
  done
  [ "$(proxy_address)" = "$caddy_address" ] ||
    fail "the proxy moved from $caddy_address to $(proxy_address) when it was restarted beside other containers"
else
  compose restart caddy >/dev/null
fi
reread_published_ports
wait_for_proxied_register "after a restart"
printf 'the proxy came back on %s after a restart, with %s other containers placed beside it\n' \
  "$caddy_address" "$(wc -w <<<"$squatters")"

compose up --detach --no-build --force-recreate --no-deps caddy >/dev/null ||
  fail "could not recreate the proxy"
reread_published_ports
[ "$host_network" = 1 ] || [ "$(proxy_address)" = "$caddy_address" ] ||
  fail "the proxy moved from $caddy_address to $(proxy_address) when it was recreated"
wait_for_proxied_register "after a recreate"
# The rendered lists are the ones read above and were not rendered again: that a REGISTER is still challenged
# is what shows siphon-sip still believes the proxy.
printf 'the recreated proxy is still the address siphon-sip trusts\n'

if [ "$host_network" != 1 ]; then
  # The negative control, beside the positive one just above: a container on the same network that sends a
  # PROXY v2 header (naming an address of its choosing as the phone) to siphon-sip's internal listener is
  # refused, the very connection the proxy's header is believed on. The header is a TCP4 PROXY command with
  # source 192.0.2.99:5071 and destination 192.0.2.1:5061.
  caddy_image="$(docker inspect --format '{{.Config.Image}}' "$(compose ps --quiet caddy)")"
  probe="$(docker run --detach --rm --network "$stack_network" --entrypoint sleep "$caddy_image" 600)" ||
    fail "could not start the probe container"
  squatters="$squatters $probe"
  probe_address="$(docker inspect \
    --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$probe" | grep -m 1 '\.')"
  sip_address="$(docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' \
    "$(compose ps --quiet telephony-net)" | grep -m 1 '\.')"
  [ -n "$probe_address" ] && [ -n "$sip_address" ] ||
    fail "could not read the probe's ($probe_address) or siphon-sip's ($sip_address) address"
  docker exec "$probe" sh -c \
    'printf "\r\n\r\n\000\r\nQUIT\n\041\021\000\014\300\000\002\143\300\000\002\001\023\317\023\305" | nc -w 3 "$1" "$2" >/dev/null 2>&1' \
    sh "$sip_address" "$hop_port" || true
  refused=""
  for _ in $(seq 20); do
    if compose logs --no-color siphon-sip 2>&1 | grep -F 'TLS refusing' | grep >/dev/null -F "$probe_address"; then
      refused=1
      break
    fi
    sleep 0.5
  done
  [ -n "$refused" ] || {
    compose logs --no-color --tail 30 siphon-sip >&2
    fail "siphon-sip did not refuse a PROXY header from $probe_address, a container beside the proxy"
  }
  if compose logs --no-color siphon-sip 2>&1 | grep -F 'TLS refusing' | grep >/dev/null -F "$caddy_address"; then
    fail "siphon-sip refused the proxy itself ($caddy_address)"
  fi
  printf 'a PROXY header from %s, beside the proxy on %s, was refused\n' "$probe_address" "$caddy_address"
  for container in $squatters; do
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
fi

step "siphon-sip found the address its internal listener advertises in that listener's certificate"
# siphon-sip warns at start for a TLS listener whose advertised IP literal tls.certificate carries no
# iPAddress subjectAltName for. The hop works without it, because the phone reuses its connection, but the
# warning reads like a missing setting, so init-sip-tls puts the advertised address in the certificate
# (deploy/siphon-sip/internal-certificate.sh). The phone just registered and was rung through this very
# listener, which is what shows the certificate swap did not cost the hop anything, and it is also the
# positive control here: the log being read is the one that recorded that REGISTER.
#
# Not with TEAMS=1: an SBC makes its own certificate siphon-sip's tls.certificate, and the warning is
# checked against that one, which no certificate of this hop's can change.
sip_log="$(compose logs --no-color siphon-sip 2>&1)"
grep -qF 'REGISTER 201@sip.office.test' <<<"$sip_log" ||
  fail "siphon-sip's log does not hold the REGISTER this run made, so it is not the log to read"
if [ "$teams" != 1 ]; then
  warned="$(grep -F 'iPAddress subjectAltName' <<<"$sip_log" || true)"
  [ -z "$warned" ] || {
    printf '%s\n' "$warned" >&2
    fail "siphon-sip still warns that the internal TLS certificate does not carry the address it advertises"
  }
  printf 'siphon-sip raised no subjectAltName warning for the internal listener\n'
fi

step "SIP over WebSocket reaches siphon-sip through the proxy on 443, each browser under its own address"
# RFC 7118, the transport a browser phone has: wss://<the organisation's hostname>/sip, on the port the
# console is served on, with no port of its own. Caddy takes the upgrade on /sip and proxies it to siphon-sip's
# WebSocket listener behind a PROXY header, the way it does a phone's TLS, so the binding carries the browser's
# own address. Each client below is a container on the stack's network, so each reaches the proxy from an
# address of its own that is neither the proxy's nor the run's; ws_phone.py is the browser's side
# (standard library only, its framing checked against the RFC's own bytes in test_ws_phone.py).
if [ "$host_network" = 1 ]; then
  printf 'the WebSocket steps place clients on the stack network; skipped with HOST_NETWORK=1\n'
else
  websocket_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
  # ws_phone <docker flags> <extension> <password> <seconds to hold the connection> [origin]: one browser phone,
  # on the stack network, reaching the proxy by its own address with the organisation's name as SNI and Host,
  # sending an Origin header when one is given and none otherwise.
  ws_phone() {
    # shellcheck disable=SC2086  # the flags are a word list on purpose
    docker run $1 --network "$stack_network" --volume "$here:/e2e:ro" --volume "$root:/root.crt:ro" \
      "$websocket_image" python3 -I /e2e/ws_phone.py --host "$caddy_address" --port 443 \
      --server-name office.test --cacert /root.crt --user "$2" --realm sip.office.test \
      --password "$3" --hold "$4" ${5:+--origin "$5"}
  }
  fail_ws() { printf '%s\n' "$1" >&2; fail "$2"; }
  # ws_value <output> <marker>: the first word after the marker's name on its line.
  ws_value() { sed -n "s/^$2 \([^ ]*\).*/\1/p" <<<"$1" | head -n 1; }

  # A plain GET on /sip is not an upgrade: it is siphon-pbx's like any other path, so it is answered exactly
  # as a path that does not exist is, and never reaches siphon-sip, where a request that is not an upgrade
  # on a WebSocket listener is scored as a scan.
  plain_sip="$(curl --silent --show-error --include --cacert "$root" \
    --resolve "office.test:$https_port:127.0.0.1" "https://office.test:$https_port/sip" | tr -d '\r')" ||
    fail "a plain GET /sip got no answer"
  plain_missing="$(curl --silent --show-error --include --cacert "$root" \
    --resolve "office.test:$https_port:127.0.0.1" "https://office.test:$https_port/no-such-path" | tr -d '\r')" ||
    fail "a plain GET on another path got no answer"
  plain_status="$(sed -n '1s|^HTTP/[0-9.]* \([0-9]*\).*|\1|p' <<<"$plain_sip")"
  [ -n "$plain_status" ] && [ "$plain_status" != 101 ] ||
    fail "a GET /sip with no Upgrade was answered \"$plain_status\", not as an ordinary request"
  [ "$plain_status" = "$(sed -n '1s|^HTTP/[0-9.]* \([0-9]*\).*|\1|p' <<<"$plain_missing")" ] &&
    [ "$(sed -n '/^$/,$p' <<<"$plain_sip")" = "$(sed -n '/^$/,$p' <<<"$plain_missing")" ] ||
    fail "a plain GET /sip is not answered as any other path is, so something other than siphon-pbx took it: $plain_sip"
  printf 'a GET /sip with no Upgrade is answered %s, as any other path is\n' "$plain_status"

  password_202="$(api_call POST /extensions/202/credential | jq -r .password)"
  password_203="$(api_call POST /extensions/203/credential | jq -r .password)"
  [ -n "$password_202" ] && [ "$password_202" != null ] && [ -n "$password_203" ] && [ "$password_203" != null ] ||
    fail "no credential was issued for extensions 202 and 203"

  # A wrong password is never registered: the answer to the authenticated REGISTER is 401 or 403, and the
  # extension holds no binding. The right password on the same extension and the same path, just below, is the
  # positive control: it gets 200.
  wrong="$(ws_phone --rm 202 "not-the-password-$RANDOM" 0)" ||
    fail_ws "$wrong" "the WebSocket phone with a wrong password did not run to its answer"
  [ "$(ws_value "$wrong" UPGRADE)" = 101 ] || fail "the upgrade on /sip through the proxy was not 101: $wrong"
  case "$(ws_value "$wrong" FINAL)" in
    401 | 403) ;;
    *) fail "a wrong password over WebSocket was not refused with 401 or 403: $wrong" ;;
  esac
  [ "$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "202")')" = false ] ||
    fail "extension 202 holds a binding after a REGISTER with a wrong password"

  # Two browsers on two addresses, both holding their connection while the registrations are read.
  websocket_containers=""
  declare -A ws_container
  for extension in 202 203; do
    password="password_$extension"
    ws_container[$extension]="$(ws_phone "--detach --rm" "$extension" "${!password}" 90)" ||
      fail "could not start the WebSocket phone for extension $extension"
    websocket_containers="$websocket_containers ${ws_container[$extension]}"
  done
  declare -A ws_output ws_address
  for extension in 202 203; do
    for _ in $(seq 60); do
      ws_output[$extension]="$(docker logs "${ws_container[$extension]}" 2>&1)" || true
      grep -q '^HOLDING' <<<"${ws_output[$extension]}" && break
      grep -q '^\(FINAL\|ERROR\)' <<<"${ws_output[$extension]}" &&
        ! grep -q '^FINAL 200' <<<"${ws_output[$extension]}" && break
      sleep 0.5
    done
    [ "$(ws_value "${ws_output[$extension]}" UPGRADE)" = 101 ] ||
      fail_ws "${ws_output[$extension]}" "the WebSocket upgrade through the proxy for $extension was not 101"
    [ "$(ws_value "${ws_output[$extension]}" FINAL)" = 200 ] ||
      fail_ws "${ws_output[$extension]}" "extension $extension did not get 200 OK to its REGISTER over WebSocket"
    ws_address[$extension]="$(ws_value "${ws_output[$extension]}" LOCAL)"
  done
  [ -n "${ws_address[202]}" ] && [ -n "${ws_address[203]}" ] && [ "${ws_address[202]}" != "${ws_address[203]}" ] ||
    fail "the two WebSocket phones do not have addresses of their own (${ws_address[202]}, ${ws_address[203]})"
  [ "$(ws_value "${ws_output[202]}" UPGRADE)" = 101 ] &&
    grep -q '^UPGRADE 101 sip$' <<<"${ws_output[202]}" ||
    fail_ws "${ws_output[202]}" "the proxy did not carry the sip subprotocol back to the browser"

  step "siphon-pbx lists each WebSocket binding under that browser's own address and a ws transport"
  # The PROXY header on the WebSocket hop, shown the way the TLS one was above: the proxy opened the
  # connection to siphon-sip, so without the header both bindings would carry the proxy's address. Two
  # different addresses at once is also what a pooled upstream connection would get wrong, by sending the
  # second browser's REGISTER down the first one's header.
  for extension in 202 203; do
    sources=""
    for _ in $(seq 40); do
      sources="$(api_call GET /extensions/registrations |
        jq -r --arg number "$extension" '[.[] | select(.number == $number) | .contacts[].source // ""] | join(" ")')" || true
      [ -n "$sources" ] && break
      sleep 0.5
    done
    case "$sources" in
      *"$caddy_address"*) fail "extension $extension's stored source is the proxy: $sources" ;;
      *"sip:${ws_address[$extension]}:"*";transport=ws"*) ;;
      *) fail "extension $extension's stored source is \"$sources\", not its WebSocket phone's address (${ws_address[$extension]}) over ws or wss" ;;
    esac
  done
  # Neither binding carries the other's address.
  other_sources="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "202") | .contacts[].source // ""] | join(" ")')"
  case "$other_sources" in
    *"${ws_address[203]}"*) fail "extension 202's binding carries 203's address: $other_sources" ;;
  esac
  # And the registrar's own log of the same two REGISTERs, from siphon-sip's side.
  sip_ws_log="$(compose logs --no-color siphon-sip 2>&1)"
  for extension in 202 203; do
    grep -F "REGISTER $extension@sip.office.test" <<<"$sip_ws_log" | grep -F ' accepted' |
      grep >/dev/null -E "from ${ws_address[$extension]//./\\.}:[0-9]+/wss? accepted" ||
      fail "siphon-sip logged no accepted REGISTER for $extension from ${ws_address[$extension]} over ws"
  done
  printf 'two WebSocket phones registered through the proxy, from %s and %s, each listed under its own address\n' \
    "${ws_address[202]}" "${ws_address[203]}"
  for container in ${websocket_containers:-}; do
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  websocket_containers=""

  step "the organisation's list of origins gates the upgrade in the real proxy, and a browser with no Origin never asks"
  # forward_auth on the /sip upgrade route: a browser's upgrade carries an Origin, and Caddy asks siphon-pbx's
  # internal /ws/allowed before it proxies the upgrade. A 2xx must let the 101 through and a refusal must reach
  # the browser as the gate's 403, with siphon-sip never seeing it. An upgrade with no Origin skips the question.
  # Every refusal sits beside the same upgrade being let through in the same step, so it is the list's doing.
  refused_total() {
    docker run --rm --network "$stack_network" "$websocket_image" python3 -I -c \
      'import urllib.request
for line in urllib.request.urlopen("http://siphon-pbx:9109/metrics").read().decode().splitlines():
    if line.startswith("siphon_pbx_websocket_origin_refused_total "):
        print(line.split()[1])' ||
      fail "could not read siphon_pbx_websocket_origin_refused_total"
  }
  # upgrade_status <origin, or - for none>: what the upgrade on /sip is answered with (101 or the refusal).
  upgrade_status() {
    local origin="" out=""
    if [ "$1" != "-" ]; then origin="$1"; fi
    out="$(ws_phone --rm 202 "$password_202" 0 "$origin")" || true
    ws_value "$out" UPGRADE
  }
  [ "$(api_call GET /organisation/websocket-origins | jq -c .)" = '{"origins":[]}' ] ||
    fail "the organisation starts with origins listed"
  counter_before="$(refused_total)"
  [ "$counter_before" = 0 ] || fail "siphon_pbx_websocket_origin_refused_total is $counter_before before any list is set"

  # An empty list enforces nothing: today's behaviour, whatever the Origin.
  for origin in "https://shop.example.com" "https://evil.example" null; do
    [ "$(upgrade_status "$origin")" = 101 ] || fail "with no list, an upgrade with Origin $origin was not 101"
  done
  [ "$(refused_total)" = 0 ] || fail "an upgrade was counted refused while no list was set"
  printf 'with no list, an upgrade is 101 whatever its Origin (the gate answered 200 through forward_auth)\n'

  [ "$(api_call PUT /organisation/websocket-origins '{"origins":["https://shop.example.com"]}' | jq -c .)" = \
    '{"origins":["https://shop.example.com"]}' ] || fail "the origin list was not stored"
  # The positive controls: a listed origin, no Origin at all, and the organisation's own hostname.
  for origin in "https://shop.example.com" - "https://office.test"; do
    [ "$(upgrade_status "$origin")" = 101 ] || fail "with a list set, an upgrade with Origin $origin was not 101"
  done
  [ "$(refused_total)" = 0 ] || fail "an upgrade that the list allows was counted refused"
  # The refusals, each counted: another site, and null (a sandboxed frame).
  expected=0
  for origin in "https://evil.example" null "http://shop.example.com"; do
    [ "$(upgrade_status "$origin")" = 403 ] || fail "with a list set, an upgrade with Origin $origin was not refused with 403"
    expected=$((expected + 1))
    [ "$(refused_total)" = "$expected" ] ||
      fail "siphon_pbx_websocket_origin_refused_total is $(refused_total), not $expected, after refusing $origin"
  done
  # What the proxy refused is in siphon-pbx's log with the origin that was refused.
  pbx_log="$(compose logs --no-color siphon-pbx 2>&1)"
  grep -F 'https://evil.example' <<<"$pbx_log" | grep >/dev/null -i 'websocket upgrade' ||
    fail "siphon-pbx logged no refused websocket upgrade for https://evil.example"
  grep -F 'a websocket upgrade from an origin the organisation does not list was refused' <<<"$pbx_log" | tail -n 2
  printf 'with a list set: a listed Origin, none and the organisation own hostname are 101; another site, null and http are 403, counted\n'

  # A removal takes effect on the next upgrade, and the empty list is today's behaviour again.
  api_call PUT /organisation/websocket-origins '{"origins":[]}' >/dev/null || fail "the origin list was not cleared"
  [ "$(upgrade_status "https://evil.example")" = 101 ] || fail "an upgrade was refused after the origin list was cleared"
  printf 'the origin list is restored empty, and an upgrade with any Origin is 101 again\n'
fi

# The deployment's address rules, which siphon-pbx renders into this proxy. Two addresses, both read from
# Docker: the run's own, which reaches the proxy through a published port, so the proxy sees the network's
# gateway (the phone's address in the step above), and a stranger, a throwaway container on the stack's own
# network, which the proxy sees at that container's address. Every refusal below stands beside the same
# request from the run's own address being served, in the same step; and before any rule, the stranger is
# served too, so a refusal can only be the rules'.
if [ "$host_network" = 1 ]; then
  printf 'the address rules steps need the stack network to place a second address on; skipped with HOST_NETWORK=1\n'
else
  # status_from_here <host> <path>: the HTTP status the proxy answers this machine with.
  status_from_here() {
    curl --silent --output /dev/null --write-out '%{http_code}' --cacert "$root" \
      --resolve "$1:$https_port:127.0.0.1" "https://$1:$https_port$2" || true
  }
  stranger="$(docker run --detach --rm --network "$stack_network" --entrypoint sleep "$image" 600)" ||
    fail "could not start the stranger's container"
  stranger_container="$stranger"
  stranger_address="$(docker inspect \
    --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$stranger" | grep -m 1 '\.')"
  [ -n "$stranger_address" ] && [ "$stranger_address" != "$phone_address" ] ||
    fail "the stranger has no address of its own ($stranger_address, the run's is $phone_address)"
  # stranger_response <host> <path>: the status line and body the proxy answers the stranger with.
  stranger_response() {
    docker exec "$stranger" sh -c 'printf "GET %s HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n" "$2" "$1" |
      timeout 10 openssl s_client -quiet -connect "$3:443" -servername "$1" 2>/dev/null' \
      sh "$1" "$2" "$caddy_address" | tr -d '\r' || true
  }
  stranger_status() { stranger_response "$@" | sed -n '1s|^HTTP/1.1 \([0-9]*\).*|\1|p'; }
  # stranger_sip_tls <sip domain>: whether the stranger completes a TLS handshake on 5061.
  stranger_sip_tls() {
    docker exec "$stranger" sh -c 'echo | timeout 10 openssl s_client -connect "$2:5061" -servername "$1" >/dev/null 2>&1' \
      sh "$1" "$caddy_address"
  }
  # addresses_put <json>: the operator saves the rules; prints the HTTP status, the body goes to a file.
  addresses_put() {
    curl --silent --output "$work/addresses.json" --write-out '%{http_code}' --cacert "$root" \
      --cookie "$operator_cookies" --cookie-jar "$operator_cookies" --resolve "pbx.test:$https_port:127.0.0.1" \
      --request PUT --header "x-requested-with: siphon-pbx" --header "content-type: application/json" \
      --data "$1" "https://pbx.test:$https_port/api/v1/operator/security/addresses" || true
  }
  # rules <allow> <deny> <console allow>, each a space-separated list.
  rules() {
    jq -cn --arg allow "$1" --arg deny "$2" --arg console "$3" \
      '{allow: ($allow | split(" ") | map(select(. != ""))), deny: ($deny | split(" ") | map(select(. != ""))),
        console_allow: ($console | split(" ") | map(select(. != "")))}'
  }
  # what_caddy_runs_adapts: the file Caddy restarts on is one its own adapter takes, and holds `$1`.
  what_caddy_runs_adapts() {
    compose exec -T caddy caddy adapt --config /proxy/Caddyfile --adapter caddyfile --validate \
      >"$work/adapt.log" 2>&1 || { cat "$work/adapt.log" >&2; fail "Caddy's adapter refuses the render it runs"; }
    compose exec -T caddy cat /proxy/Caddyfile | grep >/dev/null -F "$1" ||
      fail "the file Caddy restarts on does not hold: $1"
  }
  # limited_rules <events> <window seconds>: no address lists, and a rate limit.
  limited_rules() {
    jq -cn --argjson events "$1" --argjson window "$2" \
      '{allow: [], deny: [], console_allow: [], rate_limit: {events: $events, window_seconds: $window}}'
  }
  # stranger_burst <host> <count>: the stranger sends <count> requests down one connection, pipelined, and
  # prints one line per answer: its status and its Retry-After ("-" for none).
  stranger_burst() {
    local index
    for index in $(seq "$2"); do
      if [ "$index" = "$2" ]; then
        printf 'GET /api/v1/status HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n' "$1"
      else
        printf 'GET /api/v1/status HTTP/1.1\r\nHost: %s\r\n\r\n' "$1"
      fi
    done | docker exec -i "$stranger" timeout 30 openssl s_client -quiet -connect "$caddy_address:443" \
      -servername "$1" 2>/dev/null | tr -d '\r' |
      # A JSON body ends without a new line, so the next status line can follow it on the same line: the
      # status lines and the Retry-After headers are taken out wherever they are.
      grep -aoE 'HTTP/1\.1 [0-9]{3}|[Rr]etry-[Aa]fter: *[0-9]+' |
      awk '$1 == "HTTP/1.1" { if (status != "") print status, retry; status = $2; retry = "-"; next }
           { retry = $2 }
           END { if (status != "") print status, retry }' || true
  }
  # served_everywhere_from_here: the run's own address is served on the tenant site, the console and 5061.
  served_everywhere_from_here() {
    [ "$(status_from_here office.test /api/v1/status)" = 200 ] || fail "office.test refused the run's own address $1"
    [ "$(status_from_here pbx.test /api/v1/status)" = 200 ] || fail "the console refused the run's own address $1"
    sip_tls_certificate sip.office.test || fail "5061 refused the run's own address $1"
  }

  step "before any address rule, the stranger is served on a tenant site, on the console and on 5061"
  [ "$(stranger_status office.test /api/v1/status)" = 200 ] ||
    fail "the stranger at $stranger_address is not served on office.test before any rule: $(stranger_response office.test /api/v1/status | head -n 1)"
  [ "$(stranger_status pbx.test /api/v1/status)" = 200 ] || fail "the stranger is not served on the console before any rule"
  stranger_sip_tls sip.office.test || fail "the stranger completes no handshake on 5061 before any rule"
  # The address the proxy sees for this machine is the one siphon-pbx checks a write against.
  seen="$(operator_call GET /operator/security/addresses | jq -r '.your_address + " " + (.configured | tostring)')"
  [ "$seen" = "$phone_address true" ] ||
    fail "siphon-pbx reads this machine as \"$seen\", not the proxy's $phone_address with a proxy configured"

  step "address rules that would shut the operator out are refused, and nothing reaches the proxy"
  before_rules="$(compose exec -T caddy cat /proxy/Caddyfile)"
  status="$(addresses_put "$(rules "" "$phone_address" "")")"
  [ "$status" = 409 ] && jq -e '.error.code == "access_would_refuse_you"' "$work/addresses.json" >/dev/null ||
    fail "denying the operator's own address answered $status: $(cat "$work/addresses.json")"
  [ "$(compose exec -T caddy cat /proxy/Caddyfile)" = "$before_rules" ] || fail "a refused write changed the proxy's file"
  served_everywhere_from_here "after a refused write"

  step "a denied address is answered 403 on a tenant site and on the console and closed on 5061, and the run's own is served"
  status="$(addresses_put "$(rules "" "$stranger_address" "")")"
  [ "$status" = 200 ] || fail "denying $stranger_address answered $status: $(cat "$work/addresses.json")"
  what_caddy_runs_adapts "@address_denied remote_ip $stranger_address/32"
  for host in office.test pbx.test; do
    response="$(stranger_response "$host" /api/v1/status)"
    case "$response" in
      "HTTP/1.1 403"*"not available from the address you are connecting from"*) ;;
      *) fail "the denied stranger on $host was answered: $(head -n 1 <<<"$response")" ;;
    esac
  done
  if stranger_sip_tls sip.office.test; then fail "the denied stranger completed a handshake on 5061"; fi
  served_everywhere_from_here "with a deny for the stranger"

  step "an allow list refuses every address it does not name, on the sites and on 5061"
  status="$(addresses_put "$(rules "$phone_address" "" "")")"
  [ "$status" = 200 ] || fail "allowing only $phone_address answered $status: $(cat "$work/addresses.json")"
  what_caddy_runs_adapts "@address_not_allowed not remote_ip $phone_address/32"
  [ "$(stranger_status office.test /api/v1/status)" = 403 ] || fail "the stranger was served on office.test past an allow list"
  [ "$(stranger_status pbx.test /api/v1/status)" = 403 ] || fail "the stranger was served on the console past an allow list"
  if stranger_sip_tls sip.office.test; then fail "the stranger completed a handshake on 5061 past an allow list"; fi
  served_everywhere_from_here "inside the allow list"

  step "the console's own list refuses at the console alone: the stranger keeps the tenant site and 5061"
  status="$(addresses_put "$(rules "" "203.0.113.0/24" "$phone_address")")"
  [ "$status" = 200 ] || fail "the console list answered $status: $(cat "$work/addresses.json")"
  what_caddy_runs_adapts "not remote_ip $phone_address/32"
  [ "$(stranger_status pbx.test /api/v1/status)" = 403 ] || fail "the stranger was served on the console past its own list"
  [ "$(stranger_status office.test /api/v1/status)" = 200 ] || fail "the console's list refused the stranger on a tenant site"
  stranger_sip_tls sip.office.test || fail "the console's list closed the stranger's SIP over TLS"
  served_everywhere_from_here "inside the console's list"

  step "init-proxy renders the stored rules, and a restarted Caddy starts on them"
  # Run again now, it renders what the database holds: the file Caddy runs is already exactly that, which a
  # render without the rules would not be.
  rendered_again="$(compose run --rm --no-deps init-proxy 2>&1)" || { printf '%s\n' "$rendered_again" >&2; fail "init-proxy failed"; }
  grep -q 'already held it' <<<"$rendered_again" ||
    fail "init-proxy did not render the rules the proxy runs: $rendered_again"
  compose restart caddy >/dev/null
  published="$(compose port caddy 443)"
  https_port="${published##*:}"
  published="$(compose port caddy 5061)"
  sips_port="${published##*:}"
  caddy_address="$(docker inspect \
    --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$(compose ps --quiet caddy)" |
    grep -m 1 '\.')"
  for _ in $(seq 30); do
    [ "$(status_from_here pbx.test /api/v1/status)" = 200 ] && break
    sleep 1
  done
  served_everywhere_from_here "after a restart"
  [ "$(stranger_status pbx.test /api/v1/status)" = 403 ] || fail "a restarted Caddy served the stranger on the console"

  step "a rate limit below the floor is refused, and nothing reaches the proxy"
  before_limit="$(compose exec -T caddy cat /proxy/Caddyfile)"
  status="$(addresses_put "$(limited_rules 99 60)")"
  [ "$status" = 422 ] && jq -e '.error.message | contains("at least 100")' "$work/addresses.json" >/dev/null ||
    fail "a rate limit of 99 a minute answered $status: $(cat "$work/addresses.json")"
  [ "$(compose exec -T caddy cat /proxy/Caddyfile)" = "$before_limit" ] || fail "a refused rate limit changed the proxy's file"

  step "past the rate limit one address is answered 429 with Retry-After on every site, and another is served in the same window"
  # The floor itself, which the write above was one short of: so the refusal there was the floor's.
  status="$(addresses_put "$(limited_rules 100 60)")"
  [ "$status" = 200 ] || fail "a rate limit of 100 a minute answered $status: $(cat "$work/addresses.json")"
  what_caddy_runs_adapts "events 100"
  burst="$(stranger_burst office.test 110)"
  served="$(grep -c '^200 ' <<<"$burst" || true)"
  limited="$(grep -c '^429 ' <<<"$burst" || true)"
  printf 'the stranger sent 110 requests: %s served, %s answered 429\n' "$served" "$limited"
  [ "$served" = 100 ] && [ "$limited" -ge 1 ] ||
    fail "past a limit of 100 the stranger was served $served times and refused $limited: $(sort <<<"$burst" | uniq -c)"
  # Every refusal comes after the hundredth answer and says when to come back.
  awk 'NR <= 100 && $1 != 200 { exit 1 } NR > 100 && ($1 != 429 || $2 !~ /^[0-9]+$/ || $2 < 1) { exit 1 }' <<<"$burst" ||
    fail "the answers past the limit were not each a 429 with a Retry-After: $(sed -n '99,$p' <<<"$burst")"
  # The limit is the address's, not the site's: the console refuses the stranger too.
  [ "$(stranger_status pbx.test /api/v1/status)" = 429 ] || fail "the stranger over the limit was served on the console"
  # The positive control, in the same window: the run's own address is served everywhere, and the stranger's
  # SIP over TLS, which the limit does not cover, still completes its handshake.
  served_everywhere_from_here "while the stranger is over the rate limit"
  stranger_sip_tls sip.office.test || fail "the rate limit closed the stranger's SIP over TLS"

  step "init-proxy renders the stored rate limit"
  rendered_again="$(compose run --rm --no-deps init-proxy 2>&1)" || { printf '%s\n' "$rendered_again" >&2; fail "init-proxy failed"; }
  grep -q 'already held it' <<<"$rendered_again" ||
    fail "init-proxy did not render the rate limit the proxy runs: $rendered_again"

  step "clearing the rate limit serves the address it refused, in the same window"
  status="$(addresses_put "$(rules "" "" "")")"
  [ "$status" = 200 ] || fail "removing the rate limit answered $status: $(cat "$work/addresses.json")"
  jq -e '.rules.rate_limit == null' "$work/addresses.json" >/dev/null || fail "the rate limit is still stored: $(cat "$work/addresses.json")"
  if compose exec -T caddy cat /proxy/Caddyfile | grep >/dev/null rate_limit; then fail "the proxy's file still holds the rate limit"; fi
  [ "$(stranger_status office.test /api/v1/status)" = 200 ] || fail "the stranger is still refused with no rate limit"
  # Set again, for proxy reset to clear.
  status="$(addresses_put "$(limited_rules 100 60)")"
  [ "$status" = 200 ] || fail "setting the rate limit again answered $status: $(cat "$work/addresses.json")"

  step "proxy reset clears the rules and opens the console again, and Reload proxy loads what is stored"
  reset="$(compose exec -T siphon-pbx siphon-pbx proxy reset --as operator@example.com 2>&1)" ||
    { printf '%s\n' "$reset" >&2; fail "proxy reset failed"; }
  printf '%s\n' "$reset"
  grep -q 'and the rate limit' <<<"$reset" || fail "proxy reset did not say it removed the rate limit: $reset"
  [ "$(stranger_status pbx.test /api/v1/status)" = 200 ] || fail "the stranger is still refused on the console after proxy reset"
  operator_call GET /operator/security/addresses |
    jq -e '.rules == {allow: [], deny: [], console_allow: [], rate_limit: null}' >/dev/null || fail "proxy reset left rules stored"
  compose exec -T caddy cat /proxy/Caddyfile | cmp -s - "$default_render" ||
    fail "after proxy reset the proxy's file is not the default render"
  operator_call POST /operator/security/addresses/apply '{}' | jq -e '.configured == true' >/dev/null ||
    fail "Reload proxy was not taken"
  served_everywhere_from_here "after proxy reset"
  docker rm --force "$stranger" >/dev/null 2>&1 || true
  stranger_container=""
fi

# The deployment's wildcard certificate. A real DNS-01 issuance needs a zone the internet resolves, so this run
# issues the wildcard from Caddy's own authority (SIPHON_PBX_CERTIFICATE_ISSUER=internal, which the render
# restates on the wildcard's site), and proves the render, the reload with no restart, and which certificate
# each name is served; then that the ACME form the same setting renders for a real deployment is one the pinned
# Caddy adapts and provisions, for both providers. Real issuance through Route 53 or Cloudflare is proven only
# on a live deployment.
wildcard_token="cfut_FAKEe2eTOKENnotREALforTESTSonly012345"
wildcard_secret_key="FAKEe2eSECRETnotREALforTESTSonly00000000"
# certificate_put <json>: the operator sets the wildcard; prints the HTTP status, the body goes to a file.
certificate_put() {
  curl --silent --output "$work/certificate.json" --write-out '%{http_code}' --cacert "$root" \
    --cookie "$operator_cookies" --cookie-jar "$operator_cookies" --resolve "pbx.test:$https_port:127.0.0.1" \
    --request PUT --header "x-requested-with: siphon-pbx" --header "content-type: application/json" \
    --data "$1" "https://pbx.test:$https_port/api/v1/operator/security/certificate" || true
}
# served_names <port> <server name>: the DNS names in the certificate whatever answers that port presents for
# the name, verified against Caddy's root, one per line; nothing when the handshake fails.
served_names() {
  echo | timeout 10 openssl s_client -connect "127.0.0.1:$1" -servername "$2" -CAfile "$root" \
    -verify_return_error 2>/dev/null | openssl x509 -noout -ext subjectAltName 2>/dev/null |
    grep -oE 'DNS:[^, ]+' | cut -d: -f2 || true
}

step "a wildcard with a malformed token is refused without repeating it, and nothing reaches the proxy"
before_wildcard="$(compose exec -T caddy cat /proxy/Caddyfile)"
status="$(certificate_put '{"base": "wild.test", "provider": "cloudflare", "api_token": "FAKE-e2e malformed {token}"}')"
[ "$status" = 422 ] || fail "a malformed token answered $status: $(cat "$work/certificate.json")"
! grep -qF 'FAKE-e2e malformed' "$work/certificate.json" || fail "the refusal repeats the token"
[ "$(compose exec -T caddy cat /proxy/Caddyfile)" = "$before_wildcard" ] || fail "a refused wildcard changed the proxy's file"

step "a wildcard certificate is loaded with no restart and serves an organisation's name under its base, on HTTPS and on 5061"
operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "team.wild.test"}' >/dev/null
status="$(certificate_put "$(jq -cn --arg token "$wildcard_token" '{base: "wild.test", provider: "cloudflare", api_token: $token}')")"
[ "$status" = 200 ] || fail "setting the wildcard answered $status: $(cat "$work/certificate.json")"
jq -e '.wildcard.site == "*.wild.test" and .wildcard.secret_stored and .issuer == "internal"' "$work/certificate.json" >/dev/null ||
  fail "the wildcard is not what was set: $(cat "$work/certificate.json")"
! grep -qF "$wildcard_token" "$work/certificate.json" || fail "the answer to the write repeats the token"
read_back="$(operator_call GET /operator/security/certificate)"
jq -e '.wildcard.base == "wild.test"' <<<"$read_back" >/dev/null || fail "a read of the wildcard is: $read_back"
! grep -qF "$wildcard_token" <<<"$read_back" || fail "a read of the wildcard repeats the token"
compose exec -T caddy caddy adapt --config /proxy/Caddyfile --adapter caddyfile --validate >"$work/adapt.log" 2>&1 ||
  { cat "$work/adapt.log" >&2; fail "Caddy's adapter refuses the render it runs"; }
running="$(compose exec -T caddy cat /proxy/Caddyfile)"
grep -qxF "$wildcard_site_line" <<<"$running" || fail "the file Caddy runs has no wildcard site"
grep -qxF $'\t\tissuer internal' <<<"$running" || fail "the wildcard's site does not issue from Caddy's own authority"
# Issued internally, the DNS provider is not used, so its token is not written at all.
! grep -qF "$wildcard_token" <<<"$running" || fail "the internal render carries the DNS token"
# The wildcard's site is not on demand: Caddy issues it as soon as the configuration is loaded.
names=""
for _ in $(seq 60); do
  names="$(served_names "$https_port" team.wild.test)"
  [ "$names" = '*.wild.test' ] && break
  sleep 1
done
[ "$names" = '*.wild.test' ] || fail "team.wild.test was served a certificate for: ${names:-nothing}"
[ "$(curl --silent --output /dev/null --write-out '%{http_code}' --cacert "$root" \
  --resolve "team.wild.test:$https_port:127.0.0.1" "https://team.wild.test:$https_port/api/v1/status")" = 200 ] ||
  fail "team.wild.test is not served through the wildcard"
names="$(served_names "$sips_port" phones.wild.test)"
[ "$names" = '*.wild.test' ] || fail "SIP over TLS naming phones.wild.test was served a certificate for: ${names:-nothing}"
# None of them got one of their own, which is the point: no name under the base reaches a transparency log.
held="$(certificate_names)"
grep -qxF 'wildcard_.wild.test' <<<"$held" || fail "Caddy holds no wildcard certificate, only: $held"
for name in team.wild.test phones.wild.test; do
  ! grep -qxF "$name" <<<"$held" || fail "Caddy issued $name a certificate of its own"
done
# The positive control, on both ports: a name outside the base keeps its own, and one never visited before
# gets its own on demand through the same gate.
[ "$(served_names "$https_port" office.test)" = office.test ] || fail "office.test is not served its own certificate"
[ "$(served_names "$sips_port" sip.office.test)" = sip.office.test ] || fail "sip.office.test is not served its own certificate"
operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "branch.test"}' >/dev/null
[ "$(served_names "$https_port" branch.test)" = branch.test ] || fail "branch.test was not issued its own certificate on demand"
grep -qxF branch.test <<<"$(certificate_names)" || fail "Caddy holds no certificate of its own for branch.test"
[ "$(handshake unknown.test)" = 35 ] || fail "a name siphon-pbx does not serve completed a handshake with the wildcard set"

step "the ACME form of the wildcard adapts and provisions in the pinned Caddy, for both providers, and stays in the proxy's own file"
for provider in cloudflare route53; do
  if [ "$provider" = cloudflare ]; then
    setting="$(jq -cn --arg token "$wildcard_token" '{base: "wild.test", provider: "cloudflare", api_token: $token}')"
    secret="$wildcard_token"
  else
    setting="$(jq -cn --arg key "$wildcard_secret_key" '{base: "wild.test", provider: "route53", region: "eu-central-1",
      access_key_id: "AKIAFAKEE2ENOTREAL00", secret_access_key: $key, hosted_zone_id: "Z0FAKEE2E"}')"
    secret="$wildcard_secret_key"
  fi
  status="$(certificate_put "$setting")"
  [ "$status" = 200 ] || fail "setting the $provider wildcard answered $status: $(cat "$work/certificate.json")"
  rendered_acme="$(compose run --rm --no-deps -e SIPHON_PBX_CERTIFICATE_ISSUER=acme \
    init-proxy init-proxy /proxy/acme-render 2>&1)" ||
    { printf '%s\n' "$rendered_acme" >&2; fail "init-proxy did not render the ACME form"; }
  acme_file="$(compose exec -T caddy cat /proxy/acme-render/Caddyfile)"
  grep -qxF $'\t\t\tdns '"$provider"' {' <<<"$acme_file" || fail "the ACME render names no $provider challenge"
  grep -qF "$secret" <<<"$acme_file" || fail "the ACME render does not carry the $provider credential"
  grep -qxF $'\tpersist_config off' <<<"$acme_file" || fail "the ACME render lets Caddy save a copy of the credential"
  [ "$(compose exec -T caddy stat -c '%a %g' /proxy/acme-render/Caddyfile)" = "640 10001" ] ||
    fail "the render with the credential is not 0640 and the proxy group's"
  # --validate provisions every module, Cloudflare's token check included, without touching the network.
  compose exec -T -e SIPHON_PBX_CERTIFICATE_ISSUER=acme caddy caddy adapt --config /proxy/acme-render/Caddyfile \
    --adapter caddyfile --validate >"$work/adapt-acme.log" 2>&1 ||
    { grep -v -F "$secret" "$work/adapt-acme.log" >&2; fail "the pinned Caddy refuses the $provider ACME render"; }
  compose exec -T caddy rm -rf /proxy/acme-render
done

step "proxy reset keeps the wildcard, and removing it gives the proxy the render without it"
reset="$(compose exec -T siphon-pbx siphon-pbx proxy reset --as operator@example.com 2>&1)" ||
  { printf '%s\n' "$reset" >&2; fail "proxy reset failed"; }
after_reset="$(compose exec -T caddy cat /proxy/Caddyfile)"
grep -qxF "$wildcard_site_line" <<<"$after_reset" || fail "proxy reset removed the wildcard"
[ "$(served_names "$https_port" team.wild.test)" = '*.wild.test' ] || fail "after proxy reset team.wild.test lost the wildcard"
removed="$(curl --silent --output /dev/null --write-out '%{http_code}' --cacert "$root" \
  --cookie "$operator_cookies" --resolve "pbx.test:$https_port:127.0.0.1" --request DELETE \
  --header "x-requested-with: siphon-pbx" "https://pbx.test:$https_port/api/v1/operator/security/certificate" || true)"
[ "$removed" = 204 ] || fail "removing the wildcard answered $removed"
compose exec -T caddy cat /proxy/Caddyfile | cmp -s - "$default_render" ||
  fail "without a wildcard or rules the proxy's file is not the default render"

# Shared certificate storage: a render with SIPHON_PBX_CADDY_STORAGE=postgresql, run by a second Caddy on the
# pinned image beside the stack's own (which stays on its volume, as the steps above prove), keeps the
# certificate it issues in the stack's Postgres, under a role and schema of Caddy's own. The connection string,
# password included, is in that Caddy's environment alone: neither the render nor the config Caddy autosaves
# from it may hold the password.
if [ "$host_network" = 1 ]; then
  printf 'the shared storage step needs the stack network to place a second Caddy on; skipped with HOST_NETWORK=1\n'
else
  step "with shared storage on, init-proxy names the database and a Caddy on that render stores its certificate there"
  storage_password="caddy-e2e-$RANDOM$RANDOM$RANDOM"
  compose exec -T postgres psql --quiet -v ON_ERROR_STOP=1 -U siphon_pbx -d siphon_pbx \
    -c "CREATE ROLE caddy LOGIN PASSWORD '$storage_password'" -c "CREATE SCHEMA caddy AUTHORIZATION caddy" ||
    fail "could not give Caddy a role and schema of its own"
  rendered_storage="$(compose run --rm --no-deps -e SIPHON_PBX_CADDY_STORAGE=postgresql \
    init-proxy init-proxy /proxy/shared-storage 2>&1)" ||
    { printf '%s\n' "$rendered_storage" >&2; fail "init-proxy did not render with shared storage"; }
  compose exec -T caddy cat /proxy/shared-storage/Caddyfile >"$work/storage.Caddyfile" ||
    fail "init-proxy wrote no render with shared storage"
  grep -qxF $'\t\tdsn "{env.CADDY_STORAGE_DSN}"' "$work/storage.Caddyfile" ||
    fail "the render names no Postgres storage: $(grep -n storage "$work/storage.Caddyfile")"
  ! grep -qF "$storage_password" "$work/storage.Caddyfile" || fail "the render holds the storage password"
  caddy_image="$(docker inspect --format '{{.Config.Image}}' "$(compose ps --quiet caddy)")"
  proxy_volume="$(docker inspect \
    --format '{{range .Mounts}}{{if eq .Destination "/proxy"}}{{.Name}}{{end}}{{end}}' "$(compose ps --quiet caddy)")"
  [ -n "$caddy_image" ] && [ -n "$proxy_volume" ] || fail "could not read the proxy's image ($caddy_image) or volume ($proxy_volume)"
  storage_container="$(docker run --detach --network "$stack_network" --group-add 10001 \
    --volume "$proxy_volume:/proxy" \
    --env SIPHON_PBX_CERTIFICATE_ISSUER=internal \
    --env CADDY_STORAGE_DSN="postgres://caddy:$storage_password@postgres:5432/siphon_pbx?sslmode=disable&search_path=caddy" \
    "$caddy_image" caddy run --config /proxy/shared-storage/Caddyfile --adapter caddyfile)" ||
    fail "could not start a Caddy on the shared storage render"
  storage_address="$(docker inspect \
    --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$storage_container" | grep -m 1 '\.')"
  [ -n "$storage_address" ] || fail "the shared storage Caddy has no address: $(docker logs "$storage_container" 2>&1 | tail -n 20)"
  storage_sql() {
    compose exec -T postgres psql -At -U siphon_pbx -d siphon_pbx -c "$1" 2>/dev/null || true
  }
  stored_certificate=""
  for _ in $(seq 60); do
    # A handshake naming office.test is what makes it issue on demand; the first may arrive before it listens.
    docker run --rm --network "$stack_network" --entrypoint sh "$image" -c \
      'echo | timeout 5 openssl s_client -connect "$1:443" -servername office.test >/dev/null 2>&1' \
      sh "$storage_address" || true
    stored_certificate="$(storage_sql \
      "SELECT key FROM caddy.caddy_objects WHERE key LIKE 'certificates/%/office.test/office.test.crt'")"
    [ -n "$stored_certificate" ] && break
    sleep 1
  done
  [ -n "$stored_certificate" ] ||
    fail "no certificate for office.test reached Postgres: $(docker logs "$storage_container" 2>&1 | tail -n 20)"
  [ "$(storage_sql "SELECT to_regclass('public.caddy_objects') IS NULL")" = t ] ||
    fail "Caddy's tables were created outside its own schema"
  docker exec "$storage_container" cat /config/caddy/autosave.json >"$work/autosave.json" ||
    fail "the shared storage Caddy autosaved no config"
  grep -qF '{env.CADDY_STORAGE_DSN}' "$work/autosave.json" || fail "the autosaved config does not name the storage"
  ! grep -qF "$storage_password" "$work/autosave.json" || fail "the autosaved config holds the storage password"
  # And the stack's own Caddy never held it: its volume, not the database, has its certificates.
  [ -z "$(compose exec -T caddy printenv CADDY_STORAGE_DSN || true)" ] || fail "the stack's Caddy was given a storage DSN"
  printf 'stored %s in caddy.caddy_objects (%s rows), no password in the render or the autosave\n' \
    "$stored_certificate" "$(storage_sql 'SELECT count(*) FROM caddy.caddy_objects')"
  docker rm --force "$storage_container" >/dev/null 2>&1 || true
  storage_container=""
fi

if [ "$teams" = 1 ]; then
  step "the Teams listener presents the SBC certificate for the base, a derived trunk, and no server name at all"
  # No server name is the case that matters: siphon-sip's default is what such a client gets, and the
  # default was the internal self-signed certificate before an SBC made its own the default.
  for server in "$teams_sbc" "office.$teams_sbc" ""; do
    if [ -n "$server" ]; then
      name=(-servername "$server")
    else
      name=(-noservername)
    fi
    subject="$(echo | openssl s_client -connect "127.0.0.1:$SIPHON_PBX_TEAMS_PORT" "${name[@]}" 2>/dev/null |
      openssl x509 -noout -subject 2>/dev/null || true)"
    case "$subject" in
    *"CN = $teams_sbc"* | *"CN=$teams_sbc"*) ;;
    *) fail "the Teams listener showed ${subject:-nothing} to a client naming ${server:-no server}" ;;
    esac
    printf 'server name %s: %s\n' "${server:-(none)}" "$subject"
  done
fi

step "passed"
