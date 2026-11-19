# Setting siphon-pbx up through its API, for the end-to-end scripts: the first operator, an
# organisation on a hostname of its own, and that organisation's administrator through an invite.
#
# Source this after setting, in the sourcing script:
#   port            the port siphon-pbx answers HTTP on
#   work            a directory for the cookie jars
#   operator_host   the host of SIPHON_PBX_PUBLIC_URL, where the operator works
#   office_host     the hostname the organisation is given
# and defining fail <message>.

operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

# request <host> <cookie jar> <method> <path> [json body]
request() {
  local host="$1" jar="$2" method="$3" path="$4" body="${5:-}"
  local arguments=(--silent --show-error --fail-with-body --cookie "$jar" --cookie-jar "$jar"
    --resolve "$host:$port:127.0.0.1" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}

# api_call <method> <path> [json body]: as the organisation's administrator, on its hostname.
api_call() { request "$office_host" "$office_cookies" "$@"; }

# operator_call <method> <path> [json body]: as the operator, at the operator address.
operator_call() { request "$operator_host" "$operator_cookies" "$@"; }

# setup_code_from <log file>: the one-time setup code siphon-pbx logs on first start, waiting up to a
# minute for it.
setup_code_from() {
  local log="$1" code=""
  for _ in $(seq 60); do
    code="$(grep -o 'setup?code=[0-9a-f]\{16\}' "$log" | tail -n 1 | cut -d= -f2)" || true
    if [ -n "$code" ]; then
      printf '%s' "$code"
      return 0
    fi
    sleep 1
  done
  fail "siphon-pbx logged no setup link"
}

# onboard <setup code>: the first operator, then an organisation on office_host with its administrator
# by invite and three extensions.
onboard() {
  local code="$1" organisation link
  operator_call POST /operator/setup "$(jq -cn --arg code "$code" '{code: $code, operator:
    {name: "Robin Hale", email: "operator@example.com", password: "correct horse battery staple"}}')" >/dev/null
  organisation="$(operator_call POST /operator/organisations \
    '{"name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
  operator_call POST "/operator/organisations/$organisation/hostnames" \
    "$(jq -cn --arg hostname "$office_host" '{hostname: $hostname}')" >/dev/null
  link="$(operator_call POST "/operator/organisations/$organisation/invite" \
    '{"email": "admin@example.com"}' | jq -r .link)"
  case "$link" in
    "http://$office_host:$port/setup?invite="*) ;;
    *) fail "the invite link is $link" ;;
  esac
  api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
    organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
    administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
    extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Reception"]}}}')" >/dev/null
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

# publish_flow <flow document>: creates, saves and publishes a flow as the administrator; prints its id.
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
