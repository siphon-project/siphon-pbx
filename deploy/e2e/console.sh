#!/usr/bin/env bash
# The web console in a real browser, at the paths people really reach it by: a deep link, then a click.
#
# v1.0.14 to v1.0.16 read the app's base from `document.baseURI`. With no <base> element that is the page's own
# URL, so opening /calls directly (or clicking an organisation in the operator's list, which pushes a path) made
# that path the base: links doubled (/organisations/organisations/<id>), every /api/v1 request went under it, got
# the page's HTML back, and the console said the PBX could not be reached. The browser phone run starts at "/" and
# so never saw it, and the path prefix a trusted proxy serves the console under had no browser test at all.
# Headless Chromium, driven over the DevTools protocol on a pipe by console_run.py (standard library only), runs
# one stack, from the one build, in two shapes:
#
#   a  served at the root, no <base>: as the operator, /calls and /organisations are opened as deep links, then an
#      organisation in the Organisations list is clicked and one more section after it; as an organisation's
#      administrator, /calls is opened, then Flows and a flow in its list. Every page renders (no error card, no
#      script error), every /api/ request goes to /api/v1/ on the root and none is answered with a page, and
#      each click lands on the very path its link names.
#   b  the same stack restarted as one organisation behind a trusted reverse proxy that serves it under /pbx
#      (prefix_proxy.py, which strips the prefix and sends X-Forwarded-Prefix, the secret and the person it signs
#      in): /pbx/calls is opened as a deep link, then Flows and a flow in its list. The page names <base href="/pbx/">,
#      every /api/ request goes to /pbx/api/v1/, and each click lands under /pbx. The operator's console is not
#      served in that mode, so the click-through there is the organisation's own.
#
# A pass has to be able to fail: every deep link must have made /api/ requests, every click must have found its
# element and moved the page, the clicked link must be the one the list holds, and the same API route asked
# for with no proxy secret is refused where the proxy's request is served.
#
# Needs Docker with Compose 2.24 or newer, curl, jq, openssl and python3. The stack publishes on free loopback
# ports. SIPHON_PBX_E2E_PROJECT names the compose project (siphon-pbx-console-e2e unless set). KEEP=1 leaves the
# stack running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
repository="$(dirname "$deploy")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-console-e2e}"
browser_image="siphon-pbx-console-browser-e2e:$project"

# One free loopback port, held until it is known, for the console. It is fixed for the run because the stack is
# started twice and the operator address (SIPHON_PBX_PUBLIC_URL) names it.
port="$(python3 -c '
import socket
holder = socket.socket()
holder.bind(("127.0.0.1", 0))
print(holder.getsockname()[1])
')"
operator_host=pbx.test
office_host=office.test
export SIPHON_PBX_PORT="127.0.0.1:$port"
export SIPHON_PBX_HEP_PORT=127.0.0.1:
export SIPHON_PBX_PUBLIC_URL="http://$operator_host:$port"

work="$(mktemp -d)"
mkdir "$work/out"
proxy_secret_file="$work/proxy-secret"
proxy_pid=""

# The file the trusted proxy's secret is read from, mounted into siphon-pbx as a layer of this run's own.
# Mounted from the first start, so the second only has to name it. At least 32 characters, and readable by the
# image's user.
openssl rand -hex 24 | tr -d '\n' >"$proxy_secret_file"
chmod 644 "$proxy_secret_file"
printf 'services:\n  siphon-pbx:\n    volumes:\n      - %s:/run/proxy-secret:ro\n' "$proxy_secret_file" \
  >"$work/proxy-secret.yml"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.build.yml" -f "$work/proxy-secret.yml")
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

# On a failure CI keeps nothing of the stack, so what explains it is printed here: each run's document, what
# Chromium said, and the tail of siphon-pbx's log.
dump_failure() {
  printf '\n----- failure dump (%s) -----\n' "$work" >&2
  for file in "$work"/*.json "$work"/*.log; do
    [ -s "$file" ] || continue
    printf -- '--- %s (tail) ---\n' "$(basename "$file")" >&2
    tail -c 6000 "$file" >&2 || true
  done
  for file in "$work"/out/*/chromium.log; do
    [ -s "$file" ] || continue
    printf -- '--- %s (tail) ---\n' "${file#"$work"/}" >&2
    tail -n 40 "$file" >&2 || true
  done
  printf -- '--- siphon-pbx (tail) ---\n' >&2
  compose logs --no-color --tail 80 siphon-pbx >&2 2>&1 || true
  printf -- '----- end of failure dump -----\n' >&2
}

finish() {
  local status=$?
  if [ -n "$proxy_pid" ]; then
    kill "$proxy_pid" 2>/dev/null || true
    wait "$proxy_pid" 2>/dev/null || true
  fi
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

# shellcheck source=deploy/e2e/onboard.sh
source "$here/onboard.sh"

step "starting siphon-pbx at $SIPHON_PBX_PUBLIC_URL"
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
compose pull --ignore-buildable || fail "could not pull the stack's images"
build_each_image_once compose || fail "could not build the stack's images"
compose up --detach --no-build siphon-pbx

code=""
for _ in $(seq 90); do
  compose logs --no-color siphon-pbx >"$work/siphon-pbx.log" 2>&1 || true
  code="$(grep -o 'setup?code=[0-9a-f]\{16\}' "$work/siphon-pbx.log" | tail -n 1 | cut -d= -f2)" || true
  [ -z "$code" ] || break
  sleep 1
done
[ -n "$code" ] || fail "siphon-pbx logged no setup link"

step "setting siphon-pbx up over its API: an operator, an organisation on $office_host and its administrator"
onboard "$code"
organisation="$(operator_call GET /operator/organisations |
  jq -r --arg host "$office_host" '.[] | select(.hostnames | index($host)) | .id')"
[ -n "$organisation" ] && [ "$organisation" != null ] || fail "the operator's list holds no organisation"
# The organisation single-organisation mode will serve, named by the reference the deployment gives it.
reference=console-e2e
operator_call PUT "/operator/organisations/$organisation/external-ref" \
  "$(jq -cn --arg reference "$reference" '{external_ref: $reference}')" >/dev/null
# A flow to click in the organisation's list.
api_call POST /flows '{"name": "Console check"}' | jq -e '.id' >/dev/null || fail "the flow was not created"

step "building the browser image: Chromium and Python"
docker build --quiet --file "$here/browser.Dockerfile" --tag "$browser_image" "$repository" >/dev/null ||
  fail "the browser image did not build"

# browser_session <name> <flags of console_run.py>: one browser session, on the host's own network so that
# loopback is the stack's published port. The run's document is $work/<name>.json, Chromium's log is in $work/out/<name>/.
browser_session() {
  local name="$1"
  shift
  mkdir -p "$work/out/$name"
  docker run --rm --network host --volume "$here:/e2e:ro" --volume "$work:/work:ro" \
    --volume "$work/out:/out" "$browser_image" \
    python3 -I /e2e/console_run.py --keep "/out/$name" --owner "$(id -u):$(id -g)" "$@" \
    >"$work/$name.log" 2>&1 || true
  sed -n 's/^RESULT //p' "$work/$name.log" >"$work/$name.json"
  [ -s "$work/$name.json" ] || fail "the browser session $name produced no result"
  printf '%s: %s\n' "$name" "$(jq -c '[.steps[] | {step, path: .location.path, network_changed_retries}]' "$work/$name.json")"
}

# assert_session <name> <prefix> <base> <steps>: what has to hold of every page of a session, whichever path it
# was reached by. <prefix> is the path the console is under ("" at the root, "/pbx"), <base> the <base href> the
# page names (null at the root).
assert_session() {
  local name="$1" prefix="$2" base="$3" steps="$4" document="$work/$1.json"
  jq -e '.error == null' "$document" >/dev/null || fail "$name: the session stopped: $(jq -r .error "$document")"
  jq -e --argjson steps "$steps" '.steps | length == $steps' "$document" >/dev/null ||
    fail "$name: the session ran $(jq '.steps | length' "$document") steps, not $steps"
  # Each page: settled, the app rendered into its root, no error card, no script error.
  jq -e '.steps | all(.settled and .rendered and (.errors == []))' "$document" >/dev/null ||
    fail "$name: a page did not settle and render cleanly: $(jq -c '[.steps[] | {step, settled, rendered, errors}]' "$document")"
  # The start-up card by its exact titles and the exception it showed: a page's own wording (the flow editor's
  # "They cannot be reached" port) is not one.
  jq -e '.steps | all((.text | test("The PBX cannot be reached|The console could not start|Cannot read properties")) | not)' \
    "$document" >/dev/null ||
    fail "$name: a page shows an error card: $(jq -c '[.steps[] | {step, text: .text[0:160]}]' "$document")"
  # The base the server wrote into the page: none at the root, the prefix under the proxy.
  jq -e --argjson base "$base" '.steps | all(.base == $base)' "$document" >/dev/null ||
    fail "$name: a page names a <base> other than $base: $(jq -c '[.steps[] | .base]' "$document")"
  # The control for every assertion on requests below: the session made requests at all, and each deep link made
  # API requests of its own, so an empty log cannot read as "none went astray".
  jq -e '[.steps[].requests[] | select(.path != null)] | length > 0' "$document" >/dev/null ||
    fail "$name: the browser logged no request of the console's own origin"
  jq -e '.steps | map(select(.step | startswith("goto:"))) | all([.requests[] | select(.path != null and (.path | contains("/api/")))] | length > 0)' \
    "$document" >/dev/null ||
    fail "$name: a deep link made no /api/ request: $(jq -c '[.steps[] | {step, api: [.requests[].path | select(. != null and contains("/api/"))]}]' "$document")"
  # Every /api/ request is at <prefix>/api/v1/ and nowhere under the page's own path.
  jq -e --arg prefix "$prefix" '[.steps[].requests[] | select(.path != null and (.path | contains("/api/"))) | .path]
    | all(startswith($prefix + "/api/v1/"))' "$document" >/dev/null ||
    fail "$name: an API request went under another path: $(jq -c '[.steps[].requests[].path | select(. != null and contains("/api/") and (startswith($ARGS.named.prefix + "/api/v1/") | not))]' \
      --arg prefix "$prefix" "$document")"
  # None of them was answered with a page, or failed.
  jq -e '[.steps[].requests[] | select(.path != null and (.path | contains("/api/")))]
    | all(.failed == null and (.mime // "" | test("text/html") | not))' "$document" >/dev/null ||
    fail "$name: an API request failed or was answered with a page: $(jq -c '[.steps[].requests[] | select(.path != null and (.path | contains("/api/")) and (.failed != null or (.mime // "" | test("text/html"))))]' "$document")"
  # Every click found its element and moved the page, and one on a link landed on the very path the link names,
  # under the prefix. (A row of a list has no link of its own: its path is asserted by the caller.)
  jq -e '.steps | map(select(.step | startswith("click:"))) | all(.clicked and .moved
    and (.clicked_href == null or .location.path == .clicked_href))' "$document" >/dev/null ||
    fail "$name: a click did not land where its link goes: $(jq -c '[.steps[] | select(.step | startswith("click:")) | {step, clicked, moved, clicked_href, path: .location.path}]' "$document")"
  jq -e --arg prefix "$prefix" '.steps | map(select(.step | startswith("click:"))) | all(.location.path | startswith($prefix + "/"))
    and all(.location.path | contains("//") | not)' "$document" >/dev/null ||
    fail "$name: a click left the console's own paths: $(jq -c '[.steps[].location.path]' "$document")"
}

# ── a: at the root ──────────────────────────────────────────────────────────────────────────────────────────

origin="http://$operator_host:$port"
step "a: the operator at the root, no <base>: /calls and /organisations opened directly, an organisation clicked, then another section"
browser_session operator --origin "$origin" --map-host "$operator_host=127.0.0.1" --map-host "$office_host=127.0.0.1" \
  --cookie-jar /work/operator-cookies --cookie-name siphon_pbx_operator \
  --step goto:/calls --step goto:/organisations \
  --step 'click:tr.clickable a[href^="/organisations/"]' --step 'click:a.nav-item[href$="/operators"]'
assert_session operator "" null 4
# /calls is no section of the operator's console: it is taken to the organisations, and still from the root.
jq -e '.steps[0].location.path == "/organisations"' "$work/operator.json" >/dev/null ||
  fail "operator: /calls did not end at /organisations: $(jq -c '.steps[0].location' "$work/operator.json")"
jq -e '.steps[1].location.path == "/organisations"' "$work/operator.json" >/dev/null ||
  fail "operator: the deep link /organisations did not stay at /organisations"
# The organisation clicked is the one the list held, on exactly its own path, and its page is its own.
jq -e --arg id "$organisation" '.steps[2].location.path == "/organisations/" + $id
  and .steps[2].clicked_href == .steps[2].location.path and (.steps[2].text | contains("Example Office"))' \
  "$work/operator.json" >/dev/null ||
  fail "operator: the clicked organisation's page is not at /organisations/$organisation: $(jq -c '.steps[2] | {location, clicked_href, text: .text[0:160]}' "$work/operator.json")"
jq -e '.steps[3].location.path == "/operators"' "$work/operator.json" >/dev/null ||
  fail "operator: the section after the organisation is not at /operators: $(jq -c '.steps[3].location' "$work/operator.json")"

step "a: the organisation's administrator at the root: /calls opened directly, then Flows and a flow"
browser_session office --origin "http://$office_host:$port" --map-host "$operator_host=127.0.0.1" --map-host "$office_host=127.0.0.1" \
  --cookie-jar /work/office-cookies --cookie-name siphon_pbx_session \
  --step goto:/calls --step 'click:a.nav-item[href$="/flows"]' --step 'click:tr.clickable'
assert_session office "" null 3
jq -e '.steps[0].location.path == "/calls" and .steps[1].location.path == "/flows" and (.steps[2].location.path | test("^/flows/[^/]+$"))' \
  "$work/office.json" >/dev/null ||
  fail "office: the pages are not at /calls, /flows and /flows/<id>: $(jq -c '[.steps[].location.path]' "$work/office.json")"

# ── b: under a trusted proxy's prefix ───────────────────────────────────────────────────────────────────────

step "b: restarting siphon-pbx as the one organisation $reference behind a trusted proxy, and starting the proxy"
export SIPHON_PBX_SINGLE_ORGANISATION="$reference"
# Where the proxy connects from: Docker's gateway for a published port is a private address, never loopback.
export SIPHON_PBX_TRUSTED_PROXY_SOURCES="127.0.0.0/8,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16"
export SIPHON_PBX_TRUSTED_PROXY_SECRET_FILE=/run/proxy-secret
compose up --detach --no-build siphon-pbx
python3 "$here/prefix_proxy.py" --upstream "127.0.0.1:$port" --prefix /pbx --secret-file "$proxy_secret_file" \
  --port-file "$work/proxy-port" 2>"$work/proxy.log" &
proxy_pid=$!
for _ in $(seq 30); do
  [ -s "$work/proxy-port" ] && break
  sleep 0.5
done
[ -s "$work/proxy-port" ] || fail "the proxy did not start"
proxy_port="$(cat "$work/proxy-port")"

proxy_call() {
  curl --silent --show-error --fail-with-body --header "x-requested-with: siphon-pbx" "$@"
}
for _ in $(seq 60); do
  if proxy_call --output /dev/null "http://127.0.0.1:$proxy_port/pbx/api/v1/flows" 2>/dev/null; then
    break
  fi
  sleep 1
done
proxy_call "http://127.0.0.1:$proxy_port/pbx/api/v1/flows" | jq -e 'map(select(.name == "Console check")) | length == 1' >/dev/null ||
  fail "the organisation's flow is not served through the proxy"
# The control: the same route asked for straight, with no secret, is refused, so what the browser is shown below is
# the proxy's sign-in and not an open console.
status="$(curl --silent --output /dev/null --write-out '%{http_code}' --header "x-requested-with: siphon-pbx" \
  "http://127.0.0.1:$port/api/v1/flows")"
[ "$status" = 401 ] || fail "the flows route answered $status with no proxy secret, not 401"
# The page itself names its base, as the browser will read it.
page="$(proxy_call "http://127.0.0.1:$proxy_port/pbx/calls")"
case "$page" in
  *'<base href="/pbx/"'*) ;;
  *) fail "the page served under the prefix names no <base href=\"/pbx/\">" ;;
esac
page="$(proxy_call "http://127.0.0.1:$port/calls")"
case "$page" in
  *'<base'*) fail "the page served with no proxy names a <base>" ;;
  *'<div id="root"'*) ;;
  *) fail "the page served with no proxy is not the console's" ;;
esac

step "b: the console under /pbx: /pbx/calls opened directly, then Flows and a flow"
browser_session prefixed --origin "http://127.0.0.1:$proxy_port" \
  --step goto:/pbx/calls --step 'click:a.nav-item[href$="/flows"]' --step 'click:tr.clickable'
assert_session prefixed /pbx '"/pbx/"' 3
jq -e '.steps[0].location.path == "/pbx/calls" and .steps[1].location.path == "/pbx/flows" and (.steps[2].location.path | test("^/pbx/flows/[^/]+$"))' \
  "$work/prefixed.json" >/dev/null ||
  fail "prefixed: the pages are not at /pbx/calls, /pbx/flows and /pbx/flows/<id>: $(jq -c '[.steps[].location.path]' "$work/prefixed.json")"

step "passed"
