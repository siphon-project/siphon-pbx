#!/usr/bin/env bash
# siphon-pbx's MCP endpoint checked with the official MCP client (@modelcontextprotocol/client), in
# each protocol generation the client speaks: the revisions that begin with initialize, revision
# 2026-07-28 found by probing, and 2026-07-28 pinned. Nothing is mocked on either side.
#
# Starts siphon-pbx from a binary built beforehand (SIPHON_PBX_BINARY, by default debug/siphon-pbx in Cargo's target directory)
# against the Postgres named by SIPHON_PBX_DATABASE_URL, which should be an empty database. Creates the
# first operator, an organisation and its administrator through the API, publishes a flow, issues an
# API token, and runs mcp-client/check.mjs with that token.
#
# The operator address is loopback's IP and the organisation answers on localhost: Node's fetch cannot
# be told to send another name to loopback, as curl can.
#
# Needs curl, jq, and Node 20 or newer with the client installed (npm ci --ignore-scripts in
# deploy/e2e/mcp-client). siphon-pbx listens on free loopback ports unless MCP_E2E_PORT and
# MCP_E2E_METRICS_PORT say otherwise. KEEP=1 leaves siphon-pbx running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$(dirname "$here")")"
binary="${SIPHON_PBX_BINARY:-${CARGO_TARGET_DIR:-$root/target}/debug/siphon-pbx}"
: "${SIPHON_PBX_DATABASE_URL:?name an empty Postgres database for siphon-pbx}"
# Two free ports at once, both held until both are known, so they cannot be the same port.
read -r free_port free_metrics_port < <(node -e '
  const net = require("node:net");
  const listening = () => new Promise((resolve) => {
    const server = net.createServer().listen(0, "127.0.0.1", () => resolve(server));
  });
  Promise.all([listening(), listening()]).then((servers) => {
    console.log(servers.map((server) => server.address().port).join(" "));
    for (const server of servers) server.close();
  });
')
port="${MCP_E2E_PORT:-$free_port}"
metrics_port="${MCP_E2E_METRICS_PORT:-$free_metrics_port}"
operator_host=127.0.0.1
office_host=localhost

work="$(mktemp -d)"
server=""

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

finish() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    printf 'the log of siphon-pbx is %s/siphon-pbx.log\n' "$work" >&2
  fi
  if [ -n "$server" ] && [ "${KEEP:-0}" != 1 ]; then
    kill "$server" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
  fi
  if [ "$status" -eq 0 ] && [ "${KEEP:-0}" != 1 ]; then
    rm -rf "$work"
  fi
  exit "$status"
}
trap finish EXIT

# shellcheck source=deploy/e2e/onboard.sh
source "$here/onboard.sh"

step "starting siphon-pbx"
SIPHON_PBX_LISTEN="127.0.0.1:$port" \
  SIPHON_PBX_METRICS_LISTEN="127.0.0.1:$metrics_port" \
  SIPHON_PBX_PUBLIC_URL="http://$operator_host:$port" \
  "$binary" >"$work/siphon-pbx.log" 2>&1 &
server=$!
"$binary" probe --wait 60 "http://127.0.0.1:$metrics_port/healthz" || fail "siphon-pbx did not become ready"

step "setting siphon-pbx up through its API: the first operator, an organisation on $office_host and its administrator"
onboard "$(setup_code_from "$work/siphon-pbx.log")"

step "publishing a flow and issuing an API token that reads flows"
flow="$(publish_flow '{
  "name": "Closed line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550100"]}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}')"
token="$(api_call POST /tokens '{"name": "MCP client check", "scopes": ["flows:read"]}' | jq -r .token)"
[ -n "$token" ] && [ "$token" != null ] || fail "no API token was issued"

step "checking /mcp with the official client in each protocol generation"
MCP_URL="http://$office_host:$port/mcp" MCP_TOKEN="$token" MCP_FLOW_ID="$flow" \
  NODE_OPTIONS=--dns-result-order=ipv4first node "$here/mcp-client/check.mjs"

step "passed"
