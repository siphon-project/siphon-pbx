#!/usr/bin/env bash
# Two siphon-pbx nodes on one database, end to end: each registering trunk is registered from exactly one.
#
# Two whole telephony stacks in the host-namespace shape (deploy/docker-compose.host.yml), each on a /24 of
# 127.0.0.0/8 of its own, so nothing they bind collides. The second stack's siphon-pbx and siphon-sip use the
# FIRST stack's Postgres, and the two share one secrets volume, which is what several nodes of one deployment
# do: one database, one master key. Each node has its own siphon-sip and media engine, and its own node id.
# Three fake carriers' registrars (fake_registrar.py) verify each trunk's digest and keep the contacts they
# hold, so what is asserted is what a carrier would see.
#
#   A1  three registering trunks       created through the API with both nodes running: split two and one
#                                        between the nodes, each carrier holding exactly one contact, from the
#                                        node the console names as the trunk's owner
#   O1  the System Overview lists    either node's /operator/system/cluster names both nodes with their release (one
#       both nodes                    release, so no mismatch banner), both live and each answering for its own
#                                        calls and siphon-sip; asked through the first node and the second
#   A2  the second node killed          its siphon-pbx and siphon-sip killed outright (no clean stop, so no
#                                        de-registration and its membership lapses rather than ends): its
#                                        trunk is registered from the first node within a lease and a beat,
#                                        and the console names the first node as its owner
#       (and O2)                       O2, right after: the killed node is shown as down (its heartbeat lapsed,
#                                        no live process), never live, while the first node stays live
#   A3  the second node back            one trunk moves back to it, make before break: the carrier accepts the
#                                        second node's registration BEFORE the first node sends its
#                                        de-REGISTER (Expires 0) for its own contact, and the first node does
#                                        send one. Each node's Contact carries its own rnode token.
#       (and O3)                       O3, once it is back: both live again, nothing down
#   B1  201 on the first node calls     202, registered on the second node, is rung over its own registration
#       202 on the second               by the second node's siphon-sip, and the caller's audio crosses both
#                                        engines (each engine's own per-leg counters)
#   B2  a number of the first node      a ring group of 201 and 202: both ring, 202 answers through the second
#       rings 201 and 202               node, and 201 is CANCELled
#   B2d the operator's System view   a call the first node carries, connected to 202 on the second, is listed by
#       lists and ends a call            the SECOND node's operator endpoint labelled with the first node, and
#                                        ended from the second with the node named: the answer carries the first
#                                        node's result, both legs get a BYE, and the call leaves the list
#   B2e a source blocked on both     the same source fails digest authentication against both nodes and is listed
#       nodes                            by either node's System view once per node; one lift through the first
#                                        node is reported done by both, and neither node's ban store holds it
#   B4  a blind transfer to the         201 on the first node answers a carrier-style caller and REFERs to 202 on
#       other node                       the second: the transfer goes through the second node's hop and the
#                                        caller's audio crosses both engines; 204, on the first node, is the
#                                        control and takes no hop.
#   B6  a phone on the other node     a carrier-style caller on the first node rings 202, registered on the second
#       transfers the call               node; 202 answers and REFERs to 204 (first node). The second node accepts
#                                        the REFER (202, NOTIFY 100) and asks the first, which judges it and
#                                        replaces its leg to 202 with 204: 204 rings with the caller, 202's leg is
#                                        released, the record holds the answered transfer leg, and neither node
#                                        logs the transfer as declined. B4 is the control: the same transfer from a
#                                        phone on the node that owns the call.
#   B5  a bot's warm consult of an      the same shape with a voice bot: the bot asks for a warm transfer to 202
#       extension on the other node      (second node) and then to 204 (first node). The consult is an originate
#                                        the first node places itself, so it carries the signed hop to the
#                                        second node, 202 takes it and is joined to the caller, the audio
#                                        crosses both engines and the second node counts one hop; the consult
#                                        of 204 takes none.
#   B3  forged hops                     a hop header from outside the cluster network, and one with a bad MAC
#                                        from inside it, are both dropped without an answer and counted; the
#                                        valid hops of B1 and B2 beside them are the positive control
#   A4  202 on the second node calls    through a trunk the first node registers: without the trunk's
#       out                              outbound_via_owner the INVITE reaches the carrier from the second
#                                        node, its digest answered; with it, from the first node, and never
#                                        from the second. Asserted on what the carrier saw. Run after B
#                                        because it needs 202 registered on the second node.
#   V1  a voice bot asks the wrong      a call on the first node hands the caller to a stub bot, which
#       node                             fetches its brief from and posts its report to the SECOND node's
#                                        address: the second node hands both to the first, which holds the
#                                        session, and the call leaves the bot's block by the option the bot
#                                        chose. Asserted on the call record and its path. The bot also
#                                        reads the state of its one destination (an extension of the second
#                                        node) through the second node: available, and not partial. An
#                                        extension on a call on the other node reading busy is covered by
#                                        the API tests, not here.
#   V2  202 on the other node's     a call to 202 held on the SECOND node; a bot on the first node reads its
#       call reads busy                  destinations and 202 is busy, not partial; after the call ends the
#                                        same read is available (the control). Flow side: covered by the
#                                        resolver test, not here.
#   W1  a warm transfer to a number   the caller and a voice bot on the node that does NOT own the trunk, the call
#       through the other node's trunk    recorded (a Record step); the bot consults a NUMBER through a trunk the
#                                        other node owns, so the consult crosses the owner hop as a delayed-offer
#                                        INVITE (no SDP, asserted from a capture) to a strict carrier that sends
#                                        audio only to the SDP it was given. After the join, media is counted in
#                                        all four directions on BOTH engines and by tshark at the caller. Built
#                                        to fail while siphon-rtp latches the old remote on a hop leg's re-INVITE.
#                                        SIPHON_PBX_E2E_RTP_IMAGE runs it against another siphon-rtp image.
#   W2  a warm transfer whose bridge   as W1, but the caller is a carrier siphon-sip holds no credential for, so the
#       is refused                       bridge's re-INVITE is challenged and not retried: siphon-sip reports a failed
#                                        bridge after the bridge verb answered. The bot must be told the transfer
#                                        failed with a reason, the destination must be hung up (BYE), and the
#                                        caller must be back with the bot hearing it, and get the BYE on its own
#                                        dialog once the bot finishes and the flow ends the call.
#   W3  a bot's COLD transfer, five    the caller and a voice bot on the node that does not own the trunk; the bot
#       times, through the other        asks for a COLD transfer to a number, which leaves through the other node's
#       node's trunk                     trunk over the owner hop to a strict carrier, five calls in a row. Guards
#                                        siphon-rtp's far leg latching onto a superseded port: for each call the
#                                        owner's far leg must have packets in and out and drop at most a tenth of
#                                        what it received, the legs of the caller's node count both ways, and the
#                                        carrier and the caller hear RTP (tshark). Whether the re-offer reached the
#                                        owner's engine before the first packet of the far leg (the order the fault
#                                        needs) is counted and printed; a run where it never did passes loudly
#                                        as not having exercised the fault.
#   Q1  one queue, callers on both   a queue of one agent (202, on the second node) with a caller waiting on each
#       nodes                            node: the agent's phone, which refuses every ring so the queue keeps
#                                        offering, never has two INVITEs open at once, and was rung more than
#                                        once (the control: an agent nobody rang would also pass). The queue is one
#                                        line kept by one owning node, with the callers of the other driving it.
#   Q2  the queue's owner killed       the first node (which took the queue's lease first) killed outright with a
#       outright                         caller waiting on each node: the second node's caller stays up, is
#                                        re-joined to the second node as the new owner with the time already
#                                        waited (a log line only the owner model writes, the control against a
#                                        per-node line), and the agent is rung again and never for two at once
#   R1  (valkey only) the bindings      each phone's binding is in the Valkey under the prefix of the node it
#       in the Valkey                    registered on, and no key is under any other prefix
#   R2  the second node's siphon-sip    restarted after B, then 203 registers there: with the Valkey the
#       restarted                        second node holds 202 and 203, and rings 202 for 201 again with no
#                                        new REGISTER from it; without the Valkey it holds 203 alone, which
#                                        is the control showing the store is what kept 202's binding. 202
#                                        then registers again for A4.
#
#   T1  (valkey only) a siphon-sip     the second node's siphon-sip killed outright (SIGKILL) and restarted
#       killed outright                  with its trunk no longer listed: the carrier is sent a fetch (no
#                                        Contact) on the trunk's own Call-ID with a higher CSeq, challenges it,
#                                        and answers the retry whose digest siphon-sip made from the lookup by
#                                        AoR (the carrier verifies it against the password, nothing stores
#                                        one) with the node's own Contact; then an Expires 0 on that Call-ID,
#                                        which it accepts, and the binding record leaves the Valkey. Last, because it
#                                        switches a trunk off. Before the kill, each node's rnode token in
#                                        A3's Contacts is held to FNV-1a of its node id and the AoR (so each
#                                        siphon-sip runs as its own node), and the record holds the token.
#   T1a (valkey only) the carrier      INVITEs to the tokened Contact the carrier holds, from the carrier's
#       calls the tokened Contact       address: one rings 202 on the owning node, one rings 201 on the other
#                                        node over a cluster hop; both answered.
#
#   T2  (valkey only) the same, with   the second node's siphon-sip on the DEPLOYMENT's shape: bound to the wildcard
#       the deployment's shape          (0.0.0.0:5060, which a stack on the host's namespace can hold only once, so
#                                        the first node is killed first) and advertising an address that is on no
#                                        interface of the machine. Before the kill the carrier must see that
#                                        address, with the listener's port, in the REGISTER's Via and Contact, not
#                                        the wildcard, and the binding record must hold it; then the same
#                                        kill, unlist and restart as T1 must end in an accepted Expires 0.
#                                        The Contact keeps T1's rnode: the token names the node, not its socket.
#                                        T1 stays as the control for a listener on a concrete address.
#   T3  (valkey only) a carrier        the carrier switched to one binding per AoR (a REGISTER replaces it, any
#       keeping one binding per AoR      Expires 0 clears it); the node killed, and another node registers the
#                                        trunk from its own address. On restart the fetch is answered with that
#                                        other Contact alone, so no Expires 0 goes out and the other binding is
#                                        still held; T1 and T2 are the control where the own Contact is listed.
#   T4  (valkey only) a siphon-sip     the second node's siphon-sip stopped gracefully. First the control: the
#       stopped gracefully               carrier keeps several bindings, the shutdown fetch lists the node's own
#                                        Contact, and an Expires 0 for it is accepted. Then the carrier keeps one
#                                        binding per AoR and another node registers the trunk before the stop:
#                                        the shutdown fetch is answered with that other Contact alone, no
#                                        Expires 0 goes out, and the other binding is still held.
#
#   T5  a node whose siphon-pbx       the owning node's siphon-pbx killed (its siphon-sip left running), a carrier
#       died stands down                 keeping one binding per AoR, and the other node takes the trunk over and
#                                        registers it. From then on the stranded node's siphon-sip, which can no
#                                        longer read its trunks, sends the carrier nothing for the trunk (siphon-sip
#                                        1.21.0 `hold_secs`, served as the lease left less a margin) and says it
#                                        stood down, while the node that holds the trunk keeps refreshing it: the
#                                        positive control, over the same window, at the same carrier.
#
#   L1  a line on each node            the operator's System > Logs, asked of either node, holds a line logged on
#                                        each node, labelled with its node and in time order; the node filter
#                                        narrows to one; siphon-sip's log names both nodes
#   L2  the second node killed         its siphon-pbx killed outright (still a live member for a lease): the first
#                                        node's log carries an "unreachable" entry naming it and still shows its
#                                        own lines; once it is back the entry is gone (the control)
#
# SIPHON_PBX_E2E_REGISTRAR=valkey runs both nodes with siphon-sip's registrar in one Valkey over TLS, with a
# password and a private CA (the managed-Valkey shape, through docker-compose.redis.yml); unset or `bundled`
# keeps each node's in its own stack's Valkey. Everything above runs either way, and the "held by the node it registered on" check of
# B is what shows two nodes on one server do not count each other's phones.
#
# **What A3 cannot assert: that the carrier then holds one contact.** siphon-sip (v1.15.1) sends the
# de-REGISTER for a registration it was told to drop fire-and-forget and without credentials
# (`Registrant::remove`, src/registrant/mod.rs), so a carrier that challenges it, as this one does and as a
# digest carrier will, answers 401 and keeps the old contact until it expires. That is siphon-sip's to fix;
# the registrar here is not made to accept an unauthenticated de-REGISTER to hide it.
#
# Every bind derives from the two /24s, the way telephony.sh's host-namespace run does. SIPHON_PBX_E2E_PROJECT
# names the first stack's compose project and the image it builds (siphon-pbx-cluster-e2e unless set); the
# second stack is that name with `-b`. Needs Docker with Compose 2.24 or newer (`!override`), curl and jq.
# KEEP=1 leaves both stacks running afterwards.
# SIPHON_PBX_E2E_RTP_IMAGE=<image> and SIPHON_PBX_E2E_SIP_IMAGE=<image> run both nodes' media engine and siphon-sip
# from those images instead of the pins in deploy/docker-compose.telephony.yml (a compose layer written for the
# run; the pins themselves are untouched). SIPHON_PBX_E2E_ONLY=w1 runs W1 alone.
# SIPHON_PBX_E2E_ARTIFACTS=<dir> gets, pass or fail, each node's siphon-sip, siphon-rtp and siphon-pbx logs and
# W1's capture of both nodes' SIP and media, for a CI job to upload.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-cluster-e2e}"
second_project="$project-b"
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
first_node=e2e-node-a
second_node=e2e-node-b
# The registrars listen on ports clear of every port a stack binds (see pick_address.py's list).
registrar_ports=(5095 5096 5097)
# How often the trunks re-register: siphon-sip's floor, so the run does not wait on a long interval.
registration_interval=60

pick() { # <first third octet to try>
  docker run --rm --network host --volume "$here/pick_address.py:/pick_address.py:ro" "$python_image" \
    python /pick_address.py --start "$1"
}
first_prefix="$(pick "$(($(cksum <<<"$project" | cut -d' ' -f1) % 254))")" || exit 1
second_prefix="$(pick "$((${first_prefix##*.} + 1))")" || exit 1
[ "$first_prefix" != "$second_prefix" ] || {
  printf 'FAIL: both stacks were offered %s\n' "$first_prefix" >&2
  exit 1
}
# Where a forged hop comes from in B3: an address of another /24, outside the cluster network.
outside_prefix="$(pick "$((${second_prefix##*.} + 1))")" || exit 1
first_address="$first_prefix.1"
second_address="$second_prefix.1"
outside_address="$outside_prefix.9"
# The networks the nodes send their SIP from. 127.0.0.1 beside the two /24s, because a connection one node's
# siphon-sip opens to the other may leave from the loopback's own source address rather than its bind.
cluster_network="$first_prefix.0/24,$second_prefix.0/24,127.0.0.1/32"
# The carriers, at an address of their own in the first /24, reached by both nodes over loopback.
carrier_address="$first_prefix.3"
printf 'the first node on %s, the second on %s, the carriers on %s\n' \
  "$first_address" "$second_address" "$carrier_address"

export RUST_LOG=info
export SIPHON_PBX_PUBLIC_URL=http://pbx.test:8080
port=8080

work="$(mktemp -d)"
mkdir "$work/scenarios" "$work/registrars"
cp "$here/fake_registrar.py" "$work/scenarios/fake_registrar.py"
for scenario in register_uac.xml invite_out_nat_uac.xml phone_answers_uas.xml \
  phone_rings_on_connecting_uas.xml invite_ring_answered_uac.xml invite_dropped_uac.xml voicemail.pcap \
  invite_ring_answered_held_uac.xml phone_answers_ended_uas.xml \
  invite_final_uac.xml stub_bot.py invite_voice_bot_uac.xml invite_contact_answered_uac.xml \
  stub_translator.py stub_transcriber.py invite_queue_waits_uac.xml invite_queue_waits_long_uac.xml queue_agent_counter.py \
  invite_transferred_uac.xml invite_transferred_challenged_uac.xml invite_transferred_unchallenged_uac.xml carrier_strict_media_uas.xml \
  invite_transferred_refused_uac.xml carrier_consult_hung_up_uas.xml phone_transfers_uas.xml \
  phone_transfers_through_a_hop_uas.xml \
  invite_digest_answered_uac.xml; do
  cp "$here/$scenario" "$work/scenarios/$scenario"
done
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml"
  -f "$deploy/docker-compose.host.yml")
# The media engine's and the signalling server's images for this run, when they are not the pins: a layer of its
# own, so the pins in docker-compose.telephony.yml stay what every other job and a deployment run.
rtp_image="${SIPHON_PBX_E2E_RTP_IMAGE:-}"
sip_image="${SIPHON_PBX_E2E_SIP_IMAGE:-}"
if [ -n "$rtp_image" ] || [ -n "$sip_image" ]; then
  {
    printf 'services:\n'
    [ -z "$rtp_image" ] || printf '  siphon-rtp:\n    image: %s\n' "$rtp_image"
    [ -z "$sip_image" ] || printf '  siphon-sip:\n    image: %s\n' "$sip_image"
  } >"$work/engine-images.yml"
  layers+=(-f "$work/engine-images.yml")
  printf 'both nodes run siphon-rtp from %s and siphon-sip from %s\n' "${rtp_image:-the pin}" "${sip_image:-the pin}"
fi
image="siphon-pbx:$project"

# bundled: each node keeps its registrar in its own stack's Valkey, as every deployment does by default.
# valkey: both nodes keep it in one shared Valkey over TLS (docker-compose.redis.yml), under per-node prefixes.
registrar_mode="${SIPHON_PBX_E2E_REGISTRAR:-bundled}"
case "$registrar_mode" in
  bundled | valkey) ;;
  *)
    printf 'FAIL: SIPHON_PBX_E2E_REGISTRAR is %s; it is bundled or valkey\n' "$registrar_mode" >&2
    exit 1
    ;;
esac
# SIPHON_PBX_E2E_ONLY=w1 runs only what W1 needs: both nodes up on one database, an organisation, and W1. It is
# how W1 is run on a release image older than this branch (the customer's versions), where the cases that
# follow other releases' behaviour are not the question. W1 itself is the same code, and asserts the same.
only="${SIPHON_PBX_E2E_ONLY:-}"
case "$only" in
  "" | w1) ;;
  *)
    printf 'FAIL: SIPHON_PBX_E2E_ONLY is %s; it is empty or w1\n' "$only" >&2
    exit 1
    ;;
esac
# SIPHON_PBX_E2E_W1_CHALLENGE=0 is W1's control: the caller answers the bridge's re-INVITE 200 at once instead of
# challenging it with 401 after 800 ms. The default (1) challenges, which is the case. Without the challenge the
# old endpoint may send too few packets for the straggler window; that count is then reported, not asserted.
w1_challenge="${SIPHON_PBX_E2E_W1_CHALLENGE:-1}"
case "$w1_challenge" in
  0 | 1) ;;
  *)
    printf 'FAIL: SIPHON_PBX_E2E_W1_CHALLENGE is %s; it is 0 or 1\n' "$w1_challenge" >&2
    exit 1
    ;;
esac
# SIPHON_PBX_E2E_TWO_ADDRESSES=1 gives each node a second address (.2 of its /24) for SDP and media: the engine
# relays and advertises it, while SIP, the cluster hop and siphon-sip's advertised address stay on the first.
two_addresses="${SIPHON_PBX_E2E_TWO_ADDRESSES:-}"
# The Valkey both nodes keep their registrar in, at an address of its own in the first /24 (the carriers are
# .3 and the stub bot .4), on a port clear of every port a stack binds.
valkey_image="valkey/valkey:8.0.12-alpine@sha256:19f0b3d350f5e6de618086d79ecdc9c474ab159bebb16ed95a92e4211562fee5"
valkey_address="$first_prefix.5"
valkey_port=6390
# A password with every character that has to be percent-encoded in the URL siphon-sip is given.
valkey_password='e2e p@ss:w/rd%'
valkey_container=""
redis_secrets="$work/redis"
if [ "$registrar_mode" = valkey ]; then
  layers+=(-f "$deploy/docker-compose.redis.yml")
  mkdir "$redis_secrets"
  printf '%s\n' "$valkey_password" >"$redis_secrets/password"
  # A private authority and the server's certificate for the address it is reached at, which is what
  # siphon-sip verifies an IP-literal URL against.
  openssl req -x509 -newkey rsa:2048 -nodes -keyout "$redis_secrets/ca.key" -out "$redis_secrets/ca.pem" \
    -days 2 -subj "/CN=Registrar e2e authority" 2>/dev/null
  openssl req -newkey rsa:2048 -nodes -keyout "$redis_secrets/server.key" -out "$redis_secrets/server.csr" \
    -subj "/CN=valkey" 2>/dev/null
  printf 'subjectAltName=IP:%s\nextendedKeyUsage=serverAuth\n' "$valkey_address" >"$redis_secrets/server.ext"
  openssl x509 -req -in "$redis_secrets/server.csr" -CA "$redis_secrets/ca.pem" -CAkey "$redis_secrets/ca.key" \
    -CAcreateserial -out "$redis_secrets/server.pem" -days 2 -extfile "$redis_secrets/server.ext" 2>/dev/null
  chmod 644 "$redis_secrets/"*
fi

# The environment one stack is rendered with: every bind from its own address, and its own node id.
# stack_environment <address> <node id> <media window start> [media address]
stack_environment() {
  printf '%s\n' \
    "SIPHON_PBX_SIP_BIND=$1" \
    "SIPHON_PBX_TELEPHONY_ADDRESS=$1" \
    "SIPHON_PBX_SIP_ADDRESS=$1" \
    "SIPHON_PBX_CLUSTER_ADDRESS=$1" \
    "SIPHON_PBX_CLUSTER_NETWORK=$cluster_network" \
    "SIPHON_PBX_NODE_ID=$2" \
    "SIPHON_PBX_MEDIA_PORT_MIN=$3" \
    "SIPHON_PBX_MEDIA_PORT_MAX=$(($3 + 15))"
  if [ -n "${4:-}" ]; then
    printf '%s\n' "SIPHON_PBX_MEDIA_ADDRESS=$4"
  fi
  if [ "$registrar_mode" = valkey ]; then
    printf '%s\n' \
      "SIPHON_PBX_REDIS_URL=rediss://$valkey_address:$valkey_port/0" \
      "SIPHON_PBX_REDIS_SECRETS_DIR=$redis_secrets" \
      "SIPHON_PBX_REDIS_PASSWORD_FILE=$redis_secrets/password" \
      "SIPHON_PBX_REDIS_CA_FILE=$redis_secrets/ca.pem"
  fi
}
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
# The address each node's engine relays and advertises media on: its own address, or with two addresses its second.
first_media_address="$first_address"
second_media_address="$second_address"
if [ -n "$two_addresses" ]; then
  first_media_address="$first_prefix.2"
  second_media_address="$second_prefix.2"
fi
mapfile -t first_environment < <(stack_environment "$first_address" "$first_node" "$media_base" \
  "$([ -n "$two_addresses" ] && printf '%s' "$first_media_address")")
# Windows of their own: two nodes on one window hand out the same port numbers on their own addresses, which makes
# a port seen in a capture ambiguous (a node's port and the other's read as one) and hides which engine it is on.
mapfile -t second_environment < <(stack_environment "$second_address" "$second_node" "$((media_base + 32))" \
  "$([ -n "$two_addresses" ] && printf '%s' "$second_media_address")")
if [ -n "$two_addresses" ]; then
  # The engine's command, with and without the layer that restates it: only the two addresses may differ.
  engine_command() {
    env "${first_environment[@]}" docker compose --project-name "$project" "${layers[@]}" config --format json |
      jq -c '.services["siphon-rtp"].command'
  }
  command_before="$(engine_command)"
  layers+=(-f "$here/docker-compose.two-addresses.yml")
  command_after="$(engine_command)"
  jq -en --argjson before "$command_before" --argjson after "$command_after" '
    ($before | length) == ($after | length)
    and ([range(0; $before | length) | select($before[.] != $after[.])] as $changed
      | ($changed | length) == 2 and all($changed[]; . > 0 and ($before[. - 1] | IN("--relay-bind-ip", "--advertise-ip"))))
  ' >/dev/null || {
    printf 'before: %s\nafter:  %s\n' "$command_before" "$command_after" >&2
    fail "the two-address layer's copy of the engine's command differs from the stack's by more than the two addresses; it has drifted"
  }
  printf 'each node on two addresses: SIP on %s and %s, media on %s and %s\n' \
    "$first_address" "$second_address" "$first_media_address" "$second_media_address"
fi

env "${first_environment[@]}" python3 "$here/image_override.py" --run "$project" \
  --out "$work/image.yml" -- --project-name "$project" "${layers[@]}" || exit 1
# The second stack runs the image the first built, so the two nodes are the same release.
env "${second_environment[@]}" python3 "$here/image_override.py" --run "$project" \
  --out "$work/image-b.yml" -- --project-name "$second_project" "${layers[@]}" || exit 1
# What makes the second stack a second node of the first rather than a deployment of its own: its
# siphon-pbx, its siphon-sip (whose credential backend reads the same view) and its init-telephony reach the
# FIRST stack's Postgres, and it mounts the first stack's secrets, so the master key the trunk passwords are
# sealed under, the database password and the credential role's password are the same on both nodes. The
# second stack's own Postgres still starts, because its services wait on it, and holds nothing.
cat >"$work/second-node.yml" <<EOF
services:
  siphon-pbx:
    extra_hosts: !override
      - "postgres:$first_address"
      - "prometheus:$second_address"
  siphon-sip:
    extra_hosts: !override
      - "postgres:$first_address"
  init-telephony:
    extra_hosts: !override
      - "postgres:$first_address"
volumes:
  secrets:
    external: true
    name: ${project}_secrets
EOF

first() {
  env "${first_environment[@]}" docker compose --project-name "$project" "${layers[@]}" \
    -f "$work/image.yml" "$@"
}
second() {
  env "${second_environment[@]}" docker compose --project-name "$second_project" "${layers[@]}" \
    -f "$work/image-b.yml" -f "$work/second-node.yml" "$@"
}

step() { printf '== %s\n' "$*"; }
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

registrar_containers=()
phone_containers=()
# W1's capture of both nodes' SIP and media (dumpcap on the loopback, which every address of this run is on).
# In its own directory open to everyone: dumpcap runs through sudo and cannot create a file in the run's mode
# 0700 directory where root does not bypass permissions (an unprivileged container's root, for one).
capture_directory="$work/capture"
capture_file="$capture_directory/media.pcap"
capture_started=""
stop_capture() {
  if [ -n "$capture_started" ]; then
    sudo -n pkill -INT -f "dumpcap .*$capture_file" >/dev/null 2>&1 || true
    sleep 1
    sudo -n chown "$(id -u):$(id -g)" "$capture_file" >/dev/null 2>&1 || true
    capture_started=""
  fi
}
# W2's own capture, beside W1's: what the engine sends the caller once the refused bridge has given it back.
w2_capture_file="$capture_directory/w2.pcap"
w2_capture_started=""
stop_w2_capture() {
  if [ -n "$w2_capture_started" ]; then
    sudo -n pkill -INT -f "dumpcap .*$w2_capture_file" >/dev/null 2>&1 || true
    sleep 1
    sudo -n chown "$(id -u):$(id -g)" "$w2_capture_file" >/dev/null 2>&1 || true
    w2_capture_started=""
  fi
}
# W3's own capture, beside W2's: five transfers' media in one file, read per call by its time window.
w3_capture_file="$capture_directory/w3.pcap"
w3_capture_started=""
stop_w3_capture() {
  if [ -n "$w3_capture_started" ]; then
    sudo -n pkill -INT -f "dumpcap .*$w3_capture_file" >/dev/null 2>&1 || true
    sleep 1
    sudo -n chown "$(id -u):$(id -g)" "$w3_capture_file" >/dev/null 2>&1 || true
    w3_capture_started=""
  fi
}
finish() {
  local status=$?
  stop_capture
  stop_w3_capture
  for container in "${phone_containers[@]}"; do
    docker logs "$container" >"$work/phone-$container.log" 2>&1 || true
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  for container in "${registrar_containers[@]}"; do
    docker logs "$container" >"$work/registrar-$container.log" 2>&1 || true
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  if [ -n "$valkey_container" ]; then
    docker logs "$valkey_container" >"$work/valkey.log" 2>&1 || true
    docker rm --force "$valkey_container" >/dev/null 2>&1 || true
  fi
  if [ "$status" -ne 0 ]; then
    first logs --no-color >"$work/first-stack.log" 2>&1 || true
    second logs --no-color >"$work/second-stack.log" 2>&1 || true
    printf 'logs of both stacks and of each registrar are in %s\n' "$work" >&2
  fi
  if [ -n "${SIPHON_PBX_E2E_ARTIFACTS:-}" ]; then
    # Pass or fail: what a report on the run needs, outside the work directory a pass removes.
    mkdir -p "$SIPHON_PBX_E2E_ARTIFACTS"
    for node in first second; do
      for service in siphon-sip siphon-rtp siphon-pbx; do
        "$node" logs --no-color "$service" >"$SIPHON_PBX_E2E_ARTIFACTS/$node-$service.log" 2>&1 || true
      done
    done
    cp "$capture_file" "$SIPHON_PBX_E2E_ARTIFACTS/" 2>/dev/null || true
    cp "$work"/w1-*.txt "$work"/sipp-w1*.log "$SIPHON_PBX_E2E_ARTIFACTS/" 2>/dev/null || true
    stop_w2_capture
    cp "$w2_capture_file" "$work"/w2-*.txt "$work"/sipp-w2*.log "$SIPHON_PBX_E2E_ARTIFACTS/" 2>/dev/null || true
    cp "$w3_capture_file" "$work"/w3-*.txt "$work"/sipp-w3*.log "$SIPHON_PBX_E2E_ARTIFACTS/" 2>/dev/null || true
  fi
  if [ "${KEEP:-0}" != 1 ]; then
    # The second first: it holds the first stack's secrets volume.
    second down --volumes --remove-orphans >/dev/null 2>&1 || true
    first down --volumes --remove-orphans >/dev/null 2>&1 || true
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

# request <node address> <host> <cookie jar> <method> <path> [json body]
request() {
  local address="$1" host="$2" jar="$3" method="$4" path="$5" body="${6:-}"
  local arguments=(--silent --show-error --fail-with-body --cookie "$jar" --cookie-jar "$jar"
    --resolve "$host:$port:$address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}
# As the organisation's administrator on the first node. Sessions live in the database, so the same cookie
# is good on either.
api_call() { request "$first_address" office.test "$office_cookies" "$@"; }
operator_call() { request "$first_address" pbx.test "$operator_cookies" "$@"; }

# connected <node address>: whether that node's siphon-pbx holds its siphon-sip's control plane.
wait_until_connected() {
  for _ in $(seq 90); do
    if request "$1" office.test "$office_cookies" GET /system 2>/dev/null |
      jq -e '.live_calls.connected' >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  fail "the node at $1 did not connect to its siphon-sip's control plane"
}

# The address a node registers from, by node id.
address_of() {
  case "$1" in
    "$first_node") printf '%s' "$first_address" ;;
    "$second_node") printf '%s' "$second_address" ;;
    *) printf 'nowhere' ;;
  esac
}

# estate: one line per trunk, in creation order: its owner, the node taking it over (or -), and the sources
# of every contact its carrier holds now, comma-separated.
estate() {
  local trunks index name owner handoff sources
  trunks="$(api_call GET /trunks)"
  for index in 1 2 3; do
    name="Carrier $index"
    owner="$(jq -r --arg name "$name" '.[] | select(.name == $name) | .owner_node // "-"' <<<"$trunks")"
    handoff="$(jq -r --arg name "$name" '.[] | select(.name == $name) | .handoff_node // "-"' <<<"$trunks")"
    sources="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$index.json" 2>/dev/null || true)"
    printf '%s %s %s %s\n' "$index" "$owner" "$handoff" "${sources:--}"
  done
}

# settled: every trunk owned, none being handed over, and its carrier holding exactly one contact, from the
# owner. Prints the trunks each node owns, as "<first node's count> <second node's count>".
settled() {
  local line index owner handoff sources first_count=0 second_count=0
  while read -r index owner handoff sources; do
    [ "$handoff" = - ] || return 1
    [ "$sources" = "$(address_of "$owner")" ] || return 1
    case "$owner" in
      "$first_node") first_count=$((first_count + 1)) ;;
      "$second_node") second_count=$((second_count + 1)) ;;
      *) return 1 ;;
    esac
  done < <(estate)
  printf '%s %s' "$first_count" "$second_count"
}

# The lines a registrar has logged so far, for an assertion about what it saw after a moment.
registrar_lines() { docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | grep -c . || true; }

# carrier_fetches <carrier index> <skip>: the fetches (REGISTERs with no Contact, RFC 3261 section 10.2.3) that carrier
# was sent after its first <skip> log lines, as "<digest> <call-id> <cseq> <source> <listed contacts>", the last
# being what a fetch it accepted was answered with (comma-separated, `-` for none or when it was challenged).
carrier_fetches() {
  docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | tail -n "+$(($2 + 1))" | sed -n \
    "s/^fetch .* digest=\([a-z]*\) .* call_id=\([^ ]*\) cseq=\([0-9]*\) REGISTER source=\([^ ]*\) listed=\([^ ]*\)\$/\1 \2 \3 \4 \5/p"
}
# rnode_of <contact>: the per-node token siphon-sip (since 1.19.1) puts in every trunk Contact it generates, lower-cased;
# empty for a Contact with none. The parameter name is case-insensitive (RFC 3261 section 19.1.4).
rnode_of() { sed -n 's/.*;[Rr][Nn][Oo][Dd][Ee]=\([0-9A-Fa-f]*\).*/\1/p' <<<"$1" | head -n 1 | tr 'A-F' 'a-f'; }
# expected_rnode <instance id> <aor>: that token computed here, independently of siphon-sip: 16 hex digits of
# the 64-bit FNV-1a hash of the instance id, a zero byte and the AoR. The constants are FNV's published ones,
# and the hash is first held to the published test vector for "a", so a wrong implementation here fails as
# itself rather than as a mismatch with siphon-sip.
expected_rnode() {
  python3 -I -c '
import sys
def fnv1a_64(data):
    value = 0xcbf29ce484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001b3) % (1 << 64)
    return value
assert fnv1a_64(b"") == 0xcbf29ce484222325 and fnv1a_64(b"a") == 0xaf63dc4c8601ec8c
print(f"{fnv1a_64(sys.argv[1].encode() + bytes([0]) + sys.argv[2].encode()):016x}")
' "$1" "$2"
}
# registered_contacts <carrier> <source address> [<skip>]: the Contact of every REGISTER with a non-zero expiry that
# carrier was sent from that address, after its first <skip> log lines, oldest first.
registered_contacts() {
  docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | tail -n "+$((${3:-0} + 1))" | sed -n \
    "s/^register .* expires=[1-9][0-9]* .* REGISTER source=$(escaped "$2") .*contact=\([^ ]*\) .*/\1/p"
}
escaped() { printf '%s' "${1//./\\.}"; }

# valkey_cli <args...>: the Valkey's own client, over TLS against the private authority, with the password.
valkey_cli() {
  docker exec "$valkey_container" valkey-cli -h "$valkey_address" -p "$valkey_port" --tls \
    --cacert /tls/ca.pem --pass "$valkey_password" --no-auth-warning "$@"
}

if [ "$registrar_mode" = valkey ]; then
  # Before either node: siphon-sip connects to its registrar store once, when it starts.
  step "a Valkey over TLS with a password at $valkey_address:$valkey_port, for both nodes' registrars"
  valkey_container="$(docker run --detach --network host --user "$(id -u):$(id -g)" \
    --volume "$redis_secrets:/tls:ro" "$valkey_image" valkey-server --bind "$valkey_address" --port 0 \
    --tls-port "$valkey_port" --tls-cert-file /tls/server.pem --tls-key-file /tls/server.key \
    --tls-ca-cert-file /tls/ca.pem --tls-auth-clients no --requirepass "$valkey_password" \
    --save '' --appendonly no)"
  answered=""
  for _ in $(seq 40); do
    [ "$(valkey_cli ping 2>/dev/null || true)" = PONG ] && answered=1 && break
    sleep 0.25
  done
  [ -n "$answered" ] || fail "the Valkey did not answer over TLS with its password"
fi

step "the first node: its own stack on $first_address, as $first_node"
first down --volumes --remove-orphans >/dev/null 2>&1 || true
second down --volumes --remove-orphans >/dev/null 2>&1 || true
first pull --ignore-buildable --quiet-pull 2>/dev/null || true
build_each_image_once first || fail "could not build the first node's images"
first up --detach --no-build
first run --rm --no-deps telephony-ready || fail "the first node's stack did not come up"

step "an organisation, set up through the first node"
code=""
for _ in $(seq 60); do
  code="$(first logs --no-color siphon-pbx | grep -o 'setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
  [ -n "$code" ] && break
  sleep 1
done
[ -n "$code" ] || fail "siphon-pbx printed no setup link"
operator_call POST /operator/setup "$(jq -cn --arg code "$code" '{code: $code, operator:
  {name: "Robin Hale", email: "operator@example.com", password: "correct horse battery staple"}}')" >/dev/null
organisation="$(operator_call POST /operator/organisations \
  '{"name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
operator_call POST "/operator/organisations/$organisation/hostnames" '{"hostname": "office.test"}' >/dev/null
# The SIP domain the phones of B1-B3 register in, and the realm their digests are made for.
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "office.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$organisation/invite" \
  '{"email": "admin@example.com"}' | jq -r .link)"
api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
  extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Jordan Lee"]}}}')" >/dev/null
wait_until_connected "$first_address"

step "the second node: its own stack on $second_address, as $second_node, on the first node's database"
second up --detach --no-build
second run --rm --no-deps telephony-ready || fail "the second node's stack did not come up"
wait_until_connected "$second_address"
# Both are members, each by its own id and address, and both take a share of the trunks.
operator_call GET /operator/system | jq -e --arg first "$first_node" --arg second "$second_node" \
  --arg first_address "$first_address" --arg second_address "$second_address" '
  [.instances[] | select(.registers_trunks) | {node_id, cluster_address}] | sort_by(.node_id) ==
  [{node_id: $first, cluster_address: $first_address}, {node_id: $second, cluster_address: $second_address}]
' >/dev/null || {
  operator_call GET /operator/system | jq '.instances' >&2
  fail "the System view does not list both nodes, each taking trunks, at its own address"
}

# sip_log <stack function>: that node's siphon-sip log without colour escapes.
sip_log() { "$1" logs --no-color siphon-sip | sed "s/$(printf '\033')\[[0-9;]*m//g"; }
# In both modes the registrar is in a store: the stack's own Valkey, or the shared one.
# siphon-sip that cannot reach its store at start logs one error and runs in memory for the rest of its life
# (observed on siphon-sip 1.16.0), so every step below would pass on memory alone. Each node's own
# word that it connected and restored is what makes them about the store.
# Counts rather than `grep -q`, which under pipefail fails the pipeline exactly when it matches.
for node in first second; do
  [ "$(sip_log "$node" | grep -c 'redis registrar backend connected' || true)" -ge 1 ] ||
    fail "the $node node's siphon-sip did not connect to the Valkey: $(sip_log "$node" | grep -i redis | tail -n 5)"
  [ "$(sip_log "$node" | grep -c 'restored contacts from Redis backend' || true)" -ge 1 ] ||
    fail "the $node node's siphon-sip did not restore from the Valkey"
done

# sipp <args...>: a SIPp run on the host's namespace, with the scenarios mounted.
sipp() { docker run --rm --network host --volume "$work/scenarios:/scenarios:ro" "$sipp_image" "$@"; }
# sipp_detached <args...>: the same, left running and kept for the finish trap; prints its id.
sipp_detached() {
  local container
  container="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$sipp_image" "$@")"
  phone_containers+=("$container")
  printf '%s' "$container"
}
# phone_passed <container> <what it checked>: the phone's own verdict, from its exit status.
phone_passed() {
  local status
  status="$(timeout 60 docker wait "$1" 2>/dev/null || echo "did not finish")"
  [ "$status" = 0 ] || {
    docker logs "$1" 2>&1 | tail -n 40 >&2 || true
    fail "a phone failed its own checks (exit: $status): $2"
  }
}
# register <node address> <extension> <password> <local port>: a phone registers on that node's siphon-sip.
register() {
  printf 'SEQUENTIAL\noffice.test;%s;r%s\n' "$2" "$(date +%s%N)" >"$work/scenarios/register-$2.csv"
  sipp -sf /scenarios/register_uac.xml -inf "/scenarios/register-$2.csv" -au "$2" -ap "$3" \
    -m 1 -timeout 30s -i "$1" -p "$4" "$1:5060" >"$work/sipp-register-$2.log" 2>&1 || {
    tail -n 40 "$work/sipp-register-$2.log" >&2
    fail "extension $2 did not register on the node at $1"
  }
}
# metric <stack function> <node address> <sample>: one sample from that node's siphon-pbx metrics listener.
metric() {
  "$1" exec -T siphon-pbx bash -c \
    'exec 3<>/dev/tcp/"$1"/9109; printf "GET /metrics HTTP/1.0\r\nHost: metrics\r\n\r\n" >&3; cat <&3' \
    metrics "$2" | awk -v sample="$3" '$1 == sample {print $2}'
}
# engine_log <stack function>: that node's siphon-rtp log without colour escapes.
engine_log() { "$1" logs --no-color siphon-rtp | sed "s/$(printf '\033')\[[0-9;]*m//g"; }
# leg_counter <log> <pattern> <counter>: the last value of a counter on the engine's leg lines matching.
leg_counter() {
  { printf '%s\n' "$1" | grep -E 'leg="(near|far)"' | grep -E "$2" | grep -o "$3=[0-9]\+" | cut -d= -f2 |
    tail -n 1; } || true
}

# engine_session <log> <near remote regex> <far remote regex>: the leg lines of the LAST session whose near leg
# is the first remote and whose far leg is the second. A leg line carries its session's call_id, so this is
# one bridge's two legs, never the last line of whichever session happened to end last (a bot's, a hold's).
# Regexes by environment, because awk -v would read the backslashes in them.
engine_session() {
  local log="$1" id
  id="$(printf '%s\n' "$log" | NEAR="remote=$2( |\$)" FAR="remote=$3" awk '
    /leg="(near|far)"/ {
      match($0, /call_id=[^ ]+/)
      id = substr($0, RSTART, RLENGTH)
      if ($0 ~ /leg="near"/ && $0 ~ ENVIRON["NEAR"]) near[id] = 1
      if ($0 ~ /leg="far"/ && $0 ~ ENVIRON["FAR"]) far[id] = 1
      order[++count] = id
    }
    END { for (index_ = count; index_ > 0; index_--) if (near[order[index_]] && far[order[index_]]) { print order[index_]; exit } }')"
  [ -n "$id" ] || return 0
  printf '%s\n' "$log" | grep -F -- "$id " | grep -E 'leg="(near|far)"' || true
}

uri_encoded() { jq -rn --arg value "$1" '$value | @uri'; }

if [ -z "$only" ]; then
step "three carriers, each verifying its own trunk's digest and keeping the contacts it holds"
for index in 1 2 3; do
  container="$(docker run --detach --network host --user "$(id -u):$(id -g)" \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/registrars:/state" "$python_image" \
    python /scenarios/fake_registrar.py --host "$carrier_address" \
    --port "${registrar_ports[$((index - 1))]}" --realm carrier.example --username "trunk-$index" \
    --password "the secret of trunk $index" --state "/state/$index.json" \
    --semantics "/state/$index.semantics" --seconds 1800)"
  registrar_containers+=("$container")
done
for index in 1 2 3; do
  for _ in $(seq 40); do
    [ -f "$work/registrars/$index.json" ] && break
    sleep 0.25
  done
  [ -f "$work/registrars/$index.json" ] || fail "carrier $index's registrar did not start"
done

step "A1: three registering trunks split two and one, each carrier holding one contact, from its owner"
for index in 1 2 3; do
  api_call POST /trunks "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((index - 1))]}" --arg index "$index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), password: ("the secret of trunk " + $index),
    realm: "carrier.example", registers: true, registration_interval_secs: $interval,
    source_networks: []}')" | jq -e .id >/dev/null || fail "trunk $index was not created"
done
split=""
for _ in $(seq 60); do
  split="$(settled)" && break
  split=""
  sleep 1
done
[ -n "$split" ] || {
  estate >&2
  fail "the trunks did not settle on one node each, with one contact at each carrier"
}
case "$split" in
  "2 1" | "1 2") printf '   (the first node registers %s, the second %s)\n' ${split} ;;
  *) estate >&2; fail "three trunks split $split between two nodes, not two and one" ;;
esac
for index in 1 2 3; do
  [ "$(docker logs "${registrar_containers[$((index - 1))]}" 2>&1 | grep -c 'digest=bad' || true)" = 0 ] ||
    fail "carrier $index was sent the wrong credential"
done
step "O1: either node's System Overview lists both nodes, on one release, both live"
cluster_overview() { # <node address>
  request "$1" pbx.test "$operator_cookies" GET /operator/system/cluster
}
for viewer in "$first_address" "$second_address"; do
  cluster_overview "$viewer" | jq -e --arg first "$first_node" --arg second "$second_node" '
    .value as $overview
    | ($overview.nodes | map({node_id, status}) | sort_by(.node_id)) ==
        [{node_id: $first, status: "live"}, {node_id: $second, status: "live"}]
    and ($overview.nodes | all(.release != null and .release != "" and .release == $overview.release))
    and $overview.mismatch == null
    and $overview.totals.down == 0
    and $overview.totals.unreachable == 0
    and ($overview.nodes | all(.here != null))
  ' >/dev/null || {
    cluster_overview "$viewer" | jq . >&2
    fail "the Overview served by $viewer does not list both nodes live on one release, each answering"
  }
done
# Each view says whose it is: the node that answered is named, and it is the one asked.
[ "$(cluster_overview "$first_address" | jq -r .value.serving_node)" = "$first_node" ] ||
  fail "the first node's Overview does not name the first node as the one that answered"
[ "$(cluster_overview "$second_address" | jq -r .value.serving_node)" = "$second_node" ] ||
  fail "the second node's Overview does not name the second node as the one that answered"

# Which trunk the second node registers, for the steps that take it away and give one back.
second_trunk="$(estate | awk -v node="$second_node" '$2 == node { print $1 }' | head -n 1)"
[ -n "$second_trunk" ] || fail "the second node registers no trunk"

step "A2: the second node killed outright; its trunk is registered from the first node within a lease and a beat"
killed_at="$(date +%s)"
second kill siphon-pbx siphon-sip >/dev/null
taken_over=""
for _ in $(seq 90); do
  line="$(estate | awk -v trunk="$second_trunk" '$1 == trunk')"
  read -r _ owner handoff sources <<<"$line"
  if [ "$owner" = "$first_node" ] && [ "$handoff" = - ] &&
    [[ ",$sources," == *",$first_address,"* ]]; then
    taken_over=$(($(date +%s) - killed_at))
    break
  fi
  sleep 1
done
[ -n "$taken_over" ] || {
  estate >&2
  fail "the killed node's trunk was not registered from the other node within 90s"
}
# A lease (30 s) or the membership window (30 s), whichever lapses first, then the next beat (10 s), then
# one registration round trip: well inside 75 s. Longer would mean the takeover waited on something else.
[ "$taken_over" -le 75 ] || fail "the takeover took ${taken_over}s, longer than a lease and a beat"
printf '   (registered from the first node %ss after the second was killed)\n' "$taken_over"
estate | awk -v node="$first_node" '$2 != node { found = 1 } END { exit found }' ||
  fail "a trunk is still owned by the killed node"

step "O2: the killed node is down in the first node's System Overview, and the first node is not"
node_down=""
for _ in $(seq 40); do
  if cluster_overview "$first_address" | jq -e --arg first "$first_node" --arg second "$second_node" '
    .value.nodes as $nodes
    | ($nodes | map(select(.node_id == $second)) | .[0].status) == "down"
    and ($nodes | map(select(.node_id == $first)) | .[0].status) == "live"
    and ($nodes | map(select(.node_id == $second)) | .[0].here) == null
    and .value.totals.down == 1
  ' >/dev/null; then
    node_down=1
    break
  fi
  sleep 1
done
[ -n "$node_down" ] || {
  cluster_overview "$first_address" | jq . >&2
  fail "the killed node is not shown as down in the first node's Overview"
}

step "A3: the second node back; one trunk moves to it, make before break"
before=()
for index in 1 2 3; do
  before+=("$(registrar_lines "$index")")
done
second up --detach --no-build
second run --rm --no-deps telephony-ready || fail "the second node did not come back"
moved=""
for _ in $(seq 90); do
  moved="$(estate | awk -v node="$second_node" '$2 == node && $3 == "-" { print $1 }')"
  [ -n "$moved" ] && break
  sleep 1
done
[ -n "$moved" ] || {
  estate >&2
  fail "no trunk moved back to the node that came back"
}
[ "$(wc -w <<<"$moved")" = 1 ] || fail "trunks $moved moved at once, not one"
# The carrier's own record of the move, from the moment the node came back: the second node's REGISTER is
# accepted, and only after that does the first node send its de-REGISTER. The other way round would leave the
# trunk with no contact at all between the two.
lines_since() { docker logs "${registrar_containers[$(($1 - 1))]}" 2>&1 | tail -n "+$((${before[$(($1 - 1))]} + 1))"; }
cleared=""
for _ in $(seq 30); do
  cleared="$(lines_since "$moved" |
    grep -n "^register .*expires=0 .*source=$first_address " | head -n 1 | cut -d: -f1)" || true
  [ -n "$cleared" ] && break
  sleep 1
done
[ -n "$cleared" ] || {
  lines_since "$moved" >&2
  fail "the first node never sent a de-REGISTER for the trunk that moved"
}
made="$(lines_since "$moved" |
  grep -n "^accepted .*expires=[1-9][0-9]* source=$second_address\$" | head -n 1 | cut -d: -f1)" || true
[ -n "$made" ] || fail "the second node's registration of the trunk that moved was never accepted"
[ "$made" -lt "$cleared" ] ||
  fail "the first node let go (line $cleared) before the second registered (line $made)"
printf '   (trunk %s: registered from the second node at line %s, let go by the first at line %s)\n' \
  "$moved" "$made" "$cleared"
# Since siphon-sip 1.20.1 the node letting go asks first: a fetch (no Contact) from the first node, answered
# with the contacts the carrier holds, before its Expires 0. This carrier keeps several bindings, so the
# first node's own Contact is listed and the Expires 0 above still goes out; T4 has the carrier that does not.
asked="$(lines_since "$moved" |
  grep -n "^fetch .* source=$first_address listed=[^-]" | head -n 1 | cut -d: -f1)" || true
[ -n "$asked" ] || {
  lines_since "$moved" >&2
  fail "the first node let go of the trunk that moved without fetching its bindings first"
}
[ "$asked" -lt "$cleared" ] ||
  fail "the first node's fetch (line $asked) came after its de-REGISTER (line $cleared)"
# The positive control for that ordering: the first node had been registering this very trunk until then,
# so its de-REGISTER is a node letting go of something it held, not one that never had it.
[ "$(docker logs "${registrar_containers[$((moved - 1))]}" 2>&1 |
  head -n "${before[$((moved - 1))]}" | grep -c "^accepted .*source=$first_address\$")" -ge 1 ] ||
  fail "the first node never registered the trunk it is said to have handed over"
# The two nodes registered this one AoR, so each Contact carries its node's own token: two bindings at the
# carrier, never one a node could take for its own when it is the other's. Held to their values in T1, where
# the AoR is read off the binding record.
moved_first_token="$(rnode_of "$(registered_contacts "$moved" "$first_address" | tail -n 1)")"
moved_second_token="$(rnode_of "$(registered_contacts "$moved" "$second_address" "${before[$((moved - 1))]}" | tail -n 1)")"
printf '   (trunk %s: the first node registered it with rnode=%s, the second with rnode=%s)\n' \
  "$moved" "${moved_first_token:-none}" "${moved_second_token:-none}"
[[ "$moved_first_token" =~ ^[0-9a-f]{16}$ ]] ||
  fail "the first node's Contact for trunk $moved carries no 16-hex rnode: $(registered_contacts "$moved" "$first_address" | tail -n 1)"
[[ "$moved_second_token" =~ ^[0-9a-f]{16}$ ]] ||
  fail "the second node's Contact for trunk $moved carries no 16-hex rnode: $(registered_contacts "$moved" "$second_address" | tail -n 1)"
[ "$moved_first_token" != "$moved_second_token" ] ||
  fail "both nodes registered trunk $moved with the same rnode $moved_first_token"
# Two and one again: the node that came back took its share and no more.
[ "$(estate | awk -v node="$second_node" '$2 == node' | wc -l)" = 1 ] ||
  fail "the node that came back registers more than its share"

step "both nodes, every trunk registered from exactly one: passed"

# ── B: ringing a phone registered on the other node ──────────────────────────────────────────────────────

step "B: 201 registers on the first node, 202 on the second"
password_201="$(api_call POST /extensions/201/credential | jq -r .password)"
password_202="$(api_call POST /extensions/202/credential | jq -r .password)"
[ -n "$password_201" ] && [ "$password_201" != null ] && [ -n "$password_202" ] && [ "$password_202" != null ] ||
  fail "no credentials were issued for 201 and 202"
register "$first_address" 201 "$password_201" 5071
register "$second_address" 202 "$password_202" 5081
# Each binding is held by the node its phone registered on: that is what the ring has to read.
held=""
for _ in $(seq 40); do
  held="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "201" or .number == "202") | .number + "@" + (.contacts[0].node)]
      | sort | join(",")')"
  [ "$held" = "201@$first_node,202@$second_node" ] && break
  sleep 0.5
done
[ "$held" = "201@$first_node,202@$second_node" ] ||
  fail "the phones are not held by the nodes they registered on (got: $held)"

if [ "$registrar_mode" = valkey ]; then
  step "R1: each phone's binding is in the Valkey under the prefix of the node it registered on, and only there"
  keys=""
  for _ in $(seq 40); do
    keys="$(valkey_cli --scan --pattern '*' | sort)"
    [ "$(grep -c "^siphon:reg:$first_node:sip:201@" <<<"$keys" || true)" -ge 1 ] &&
      [ "$(grep -c "^siphon:reg:$second_node:sip:202@" <<<"$keys" || true)" -ge 1 ] && break
    sleep 0.25
  done
  printf '   (keys: %s)\n' "$(tr '\n' ' ' <<<"$keys")"
  [ "$(grep -c "^siphon:reg:$first_node:sip:201@" <<<"$keys" || true)" -ge 1 ] ||
    fail "201's binding is not under the first node's prefix: $keys"
  [ "$(grep -c "^siphon:reg:$second_node:sip:202@" <<<"$keys" || true)" -ge 1 ] ||
    fail "202's binding is not under the second node's prefix: $keys"
  # Neither node wrote the other's phone, and nothing was written under a prefix no node owns (siphon-sip's
  # default `siphon:reg:` among them): the per-node keyspace is what keeps two nodes from one registrar.
  # The trunk-binding records siphon-sip keeps for its restart cleanup share one prefix by design (each node
  # must see the others' records) but carry the node as their first segment, so they are held to it too.
  [ "$(grep -c "^siphon:reg:$first_node:.*202@" <<<"$keys" || true)" = 0 ] ||
    fail "the first node wrote 202's binding: $keys"
  [ "$(grep -c "^siphon:reg:$second_node:.*201@" <<<"$keys" || true)" = 0 ] ||
    fail "the second node wrote 201's binding: $keys"
  stray="$(grep -v -e "^siphon:reg:$first_node:" -e "^siphon:reg:$second_node:" \
    -e "^siphon:presence:$first_node:" -e "^siphon:presence:$second_node:" \
    -e "^siphon:registrant:$first_node:" -e "^siphon:registrant:$second_node:" <<<"$keys" || true)"
  [ -z "$stray" ] || fail "keys outside both nodes' prefixes: $stray"
fi
hops_before="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
[ -n "$hops_before" ] || fail "the second node serves no hop counter"

step "O3: the second node back, both live again and nothing down"
node_back=""
for _ in $(seq 40); do
  if cluster_overview "$first_address" | jq -e '
    ([.value.nodes[].status] | unique) == ["live"] and .value.totals.down == 0 and .value.mismatch == null
  ' >/dev/null; then
    node_back=1
    break
  fi
  sleep 1
done
[ -n "$node_back" ] || {
  cluster_overview "$first_address" | jq . >&2
  fail "the Overview does not show both nodes live once the second is back"
}

step "B1: 201 on the first node calls 202 on the second; the caller's audio crosses both engines"
first_engine_before="$(engine_log first | wc -l)"
second_engine_before="$(engine_log second | wc -l)"
phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-b1-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_out_nat_uac.xml -i "$first_address" -p 5071 -mi "$first_address" -mp 6075 \
  -s 202 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$first_address:5060" >"$work/sipp-b1.log" 2>&1 || {
  tail -n 40 "$work/sipp-b1.log" >&2
  docker logs "$phone" 2>&1 | tail -n 40 >&2
  fail "201 on the first node could not reach 202 on the second"
}
# The phone's own scenario requires the INVITE on its registered port, shown the caller at the organisation's
# domain: the second node rang it over its own registration, with the identity the first node presented.
phone_passed "$phone" "202 is rung by the second node, shown the caller at the organisation's domain"
first_legs=""
second_legs=""
for _ in $(seq 30); do
  first_legs="$(engine_log first | tail -n +"$((first_engine_before + 1))")"
  second_legs="$(engine_log second | tail -n +"$((second_engine_before + 1))")"
  printf '%s\n' "$first_legs" | grep >/dev/null 'leg="far"' && printf '%s\n' "$second_legs" | grep >/dev/null 'leg="far"' && break
  sleep 1
done
# The caller's leg by its own tag: its SDP names a NAT'd address, so its remote is not where it sends from.
caller_in="$(leg_counter "$first_legs" 'leg="near" tag="[0-9]+SIPpTag' packets_in)"
across_out="$(leg_counter "$first_legs" "leg=\"far\".*remote=$(escaped "$second_prefix")\." packets_out)"
across_in="$(leg_counter "$second_legs" "leg=\"near\".*remote=$(escaped "$first_prefix")\." packets_in)"
phone_out="$(leg_counter "$second_legs" "remote=$(escaped "$second_address"):6081" packets_out)"
printf '   (first engine: caller in %s, to the second node %s; second engine: from the first node %s, to 202 %s)\n' \
  "${caller_in:-?}" "${across_out:-?}" "${across_in:-?}" "${phone_out:-?}"
[ "${caller_in:-0}" -gt 0 ] || fail "no audio from 201 reached the first node's engine: $first_legs"
[ "${across_out:-0}" -gt 0 ] || fail "the first node's engine sent nothing toward the second node: $first_legs"
[ "${across_in:-0}" -gt 0 ] || fail "the second node's engine received nothing from the first: $second_legs"
[ "${phone_out:-0}" -gt 0 ] || fail "the second node's engine carried nothing to 202: $second_legs"

# captured <api_call or operator_call> <captures path> <call id> <jq condition over the SIP texts captured for
# the call>: waits until what that caller reads of the exchange satisfies the condition.
captured() {
  local caller="$1" path="$2" call_id="$3" condition="$4"
  for _ in $(seq 30); do
    if "$caller" GET "$path/exchange?id=$(uri_encoded "$call_id")" |
      jq -e "[.packets[].text // empty] | $condition" >/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  fail "the capture of $call_id at $path does not satisfy: $condition"
}
# office_status <path>: the HTTP status the organisation's administrator gets for a GET of the path.
office_status() {
  curl --silent --output /dev/null --write-out '%{http_code}' --cookie "$office_cookies" \
    --resolve "office.test:$port:$first_address" "http://office.test:$port/api/v1$1"
}

# The phone rung through the second node is the organisation's traffic, and its leg is claimed on the second
# node as the hop creates it: the record lists every leg the call placed, the first node's to the second and
# the second node's to the phone, and the organisation reads the whole exchange of each. (The second
# organisation's refusal on the same Call-IDs is asserted in A5, once it exists.)
b1_record=""
for _ in $(seq 45); do
  b1_record="$(api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
  [ -n "$b1_record" ] && [ "$(jq '[.legs[].sip_call_id] | unique | length' <<<"$b1_record")" -ge 2 ] && break
  sleep 1
done
[ -n "$b1_record" ] && [ "$(jq '[.legs[].sip_call_id] | unique | length' <<<"$b1_record")" -ge 2 ] ||
  fail "B1's record does not hold both the first node's leg and the second node's: $b1_record"
b1_legs="$(jq -r '[.legs[].sip_call_id] | unique | .[]' <<<"$b1_record")"
for leg in $b1_legs; do
  captured api_call /captures "$leg" 'any(startswith("INVITE "))'
done
printf '   (the organisation reads the capture of %s legs of the call)\n' "$(wc -w <<<"$b1_legs")"

step "B2: a number of the first node rings a group of 201 and 202; 202 answers through the second node, 201 is CANCELled"
api_call POST /trunks/numbers '{"from": "+15550111"}' >/dev/null || fail "+15550111 was not added to the organisation's numbers"
flow="$(api_call POST /flows '{"name": "Both nodes"}' | jq -r .id)"
api_call PUT "/flows/$flow/draft" "$(jq -cn '{revision: 1, flow: {
  name: "Both nodes",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550111"]}},
    {id: "group", position: {x: 200, y: 0}, block: {type: "ring_group",
      extensions: ["201", "202"], strategy: "all", timeout_secs: 20}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "group"},
    {from: "group", port: "no_answer", to: "bye"},
    {from: "group", port: "busy", to: "bye"},
    {from: "group", port: "unavailable", to: "bye"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the ring group flow does not validate"
api_call POST "/flows/$flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the ring group flow was not published"
rung="$(sipp_detached -sf /scenarios/phone_rings_on_connecting_uas.xml \
  -i "$first_address" -p 5071 -mi "$first_address" -mp 6071 -m 1 -timeout 120s)"
phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-b2-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_ring_answered_uac.xml -i "$first_address" -p 5085 -mi "$first_address" -mp 6085 \
  -s +15550111 -cid_str "$call_id" -m 1 -timeout 60s -timeout_error "$first_address:5060" \
  >"$work/sipp-b2.log" 2>&1 || {
  tail -n 40 "$work/sipp-b2.log" >&2
  fail "the ring group across both nodes was not answered"
}
phone_passed "$phone" "202 answers the ring group through the second node"
phone_passed "$rung" "201 is CANCELled once 202 answered on the other node"
# The record is the first node's, which owns the call: 202's leg went to the second node and answered, 201's
# was cancelled, and the second node's own leg to 202 joined the record naming that node.
record=""
for _ in $(seq 45); do
  record="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$call_id" '$value | @uri')" | jq -c '.[0] // empty')"
  [ -n "$record" ] && [ "$(jq '.legs | length' <<<"$record")" -ge 3 ] && break
  sleep 1
done
[ -n "$record" ] || fail "the first node kept no record of the ring group call"
# Three legs: the first node's two branches, and the second node's own leg to 202, appended to this record.
[ "$(jq '.legs | length' <<<"$record")" -ge 3 ] ||
  fail "the second node's leg to 202 never joined the record: $(jq -c .legs <<<"$record")"
jq -e '.outcome.outcome == "answered" and .outcome.by == "202"' <<<"$record" >/dev/null ||
  fail "the ring group across both nodes was kept as $record"
jq -e '.legs | map(select(.extension_number == "201"))[0].outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "201's leg is not recorded as cancelled: $(jq -c .legs <<<"$record")"
jq -e '[.legs[] | select(.extension_number == "202" and .outcome == "answered")] | length >= 1' \
  <<<"$record" >/dev/null || fail "202's leg is not recorded as answered: $(jq -c .legs <<<"$record")"
hops_after="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
[ "$((hops_after - hops_before))" -ge 2 ] ||
  fail "the second node served $((hops_after - hops_before)) hops for B1 and B2, not 2"

step "B2b: a call the first node owns, connected to 202 on the second: listed and ended through the second node's API"
# The organisation's live calls span the nodes. The call is the first node's (its flow ran there, its actor
# holds it) and its far leg is a phone registered on the second; the administrator asks the SECOND node, which
# has to list the first node's call and send the end to the node that owns it, signed under the cluster key.
# Asserted on the wire as the single-node step does: both legs get a BYE, the caller's naming why.
api_call POST /trunks/numbers '{"from": "+15550114"}' >/dev/null || fail "+15550114 was not added to the organisation's numbers"
live_flow="$(api_call POST /flows '{"name": "Held across both nodes"}' | jq -r .id)"
api_call PUT "/flows/$live_flow/draft" "$(jq -cn '{revision: 1, flow: {
  name: "Held across both nodes",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550114"]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension", extension: "202", timeout_secs: 60}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the held call's flow does not validate"
api_call POST "/flows/$live_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the held call's flow was not published"
phone="$(sipp_detached -sf /scenarios/phone_answers_ended_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-live-$(date +%s%N)@example.invalid"
caller="$(sipp_detached -sf /scenarios/invite_ring_answered_held_uac.xml \
  -i "$first_address" -p 5087 -mi "$first_address" -mp 6087 \
  -s +15550114 -cid_str "$call_id" -m 1 -timeout 100s -timeout_error "$first_address:5060")"
listed=""
for _ in $(seq 80); do
  listed="$(request "$second_address" office.test "$office_cookies" GET /calls/live |
    jq -c --arg id "$call_id" --arg node "$first_node" \
      'first(.calls[] | select(.id == $id and .node == $node and .connected_to == "202")) // empty')"
  [ -n "$listed" ] && break
  sleep 0.5
done
if [ -z "$listed" ]; then
  request "$second_address" office.test "$office_cookies" GET /calls/live >&2 || true
  docker logs "$caller" 2>&1 | tail -n 30 >&2 || true
  fail "the second node's live calls do not list the first node's connected call"
fi
printf '   (%s)\n' "$listed"
request "$second_address" office.test "$office_cookies" GET /calls/live |
  jq -e '.unreachable_nodes == []' >/dev/null || fail "the second node could not reach the first for its live calls"
# A program reads the same list from the second node with a token that has `calls:live`, the first node's call
# in it. The control is the session's list above, and a token without the scope, which is refused.
live_token="$(api_call POST /tokens '{"name": "Cluster screens", "scopes": ["calls:live"]}' | jq -r .token)"
live_other_token="$(api_call POST /tokens '{"name": "Cluster records", "scopes": ["cdrs:read"]}' | jq -r .token)"
{ [ -n "$live_token" ] && [ "$live_token" != null ] && [ -n "$live_other_token" ] && [ "$live_other_token" != null ]; } ||
  fail "the tokens for reading the live calls were not issued"
live_by_token="$(curl --silent --show-error --resolve "office.test:$port:$second_address" \
  --header "authorization: Bearer $live_token" --write-out '\n%{http_code}' \
  "http://office.test:$port/api/v1/calls/live")"
[ "$(tail -n 1 <<<"$live_by_token")" = 200 ] || fail "the second node's live calls read with calls:live answered: $live_by_token"
head -n -1 <<<"$live_by_token" | jq -e --arg id "$call_id" --arg node "$first_node" \
  'any(.calls[]; .id == $id and .node == $node and .connected_to == "202") and .unreachable_nodes == []' >/dev/null ||
  fail "the token's list on the second node does not hold the first node's connected call: $live_by_token"
[ "$(curl --silent --output /dev/null --write-out '%{http_code}' --resolve "office.test:$port:$second_address" \
  --header "authorization: Bearer $live_other_token" "http://office.test:$port/api/v1/calls/live")" = 403 ] ||
  fail "a token without calls:live was not refused the second node's live calls with 403"
request "$second_address" office.test "$office_cookies" POST \
  "/calls/live/$(jq -rn --arg value "$call_id" '$value | @uri')/hang-up" >/dev/null ||
  fail "the first node's call was not ended through the second node"
[ "$(timeout 60 docker wait "$caller" 2>/dev/null || echo "did not finish")" = 0 ] || {
  docker logs "$caller" 2>&1 | tail -n 40 >&2 || true
  fail "the caller on the first node was not sent a BYE naming why"
}
phone_passed "$phone" "202, on the second node, is sent a BYE when the first node's call is ended from the second"
record=""
for _ in $(seq 30); do
  record="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$call_id" '$value | @uri')" | jq -c '.[0] // empty')"
  [ -n "$record" ] && break
  sleep 1
done
[ -n "$record" ] || fail "the first node kept no record of the call it ended"
jq -e '.ended_by == "flow" and (.trace | last | .step == "note" and (.text | startswith("ended by ")))' \
  <<<"$record" >/dev/null || fail "the call ended from the second node was kept as $record"
step "a call is listed and ended from whichever node is asked: passed"

step "B2c: a call the first node owns, connected to 202 on the second, is switched to a translator and back through the second node's API"
# The owning node's actor does it, and the second node only carries the request there, signed under the cluster
# key: so the split and its end are logged by the first node and by the first node alone, and a refusal (a call
# that is not translated cannot be switched off) comes back through the hop with its status and code. The
# translator is a stub the first node's engine dials. 202 is a phone behind SRTP, which SIPp cannot speak, so
# what this asserts is the control path across nodes; the audio of a split is the single-node step's.
translator_address="$first_prefix.4"
translator_port=9201
translator_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
api_call PUT /translator "$(jq -cn --arg endpoint "ws://$translator_address:$translator_port/calls" \
  --arg secret "$translator_secret" '{endpoint: $endpoint, secret: $secret}')" |
  jq -e '.translator.has_secret == true' >/dev/null || fail "the translator was not configured"
translator_container="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_translator.py --host "$translator_address" --port "$translator_port" \
  --pbx "http://$first_address:$port" --secret "$translator_secret" \
  --connections 1 --max-secs 30 --accept-secs 60)"
phone_containers+=("$translator_container")
listening=""
for _ in $(seq 40); do
  [ "$(docker logs "$translator_container" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub translator did not start listening"
# switch_translation <node address> <method> <call id> [json body]: the status on the first line, the body after.
switch_translation() {
  local address="$1" method="$2" call="$3" body="${4:-}" answer
  local arguments=(--silent --write-out '\n%{http_code}' --cookie "$office_cookies"
    --resolve "office.test:$port:$address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  answer="$(curl "${arguments[@]}" --output - \
    "http://office.test:$port/api/v1/calls/live/$(jq -rn --arg value "$call" '$value | @uri')/translation")"
  printf '%s\n%s' "$(tail -n 1 <<<"$answer")" "$(head -n -1 <<<"$answer")"
}
phone="$(sipp_detached -sf /scenarios/phone_answers_ended_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-translated-$(date +%s%N)@example.invalid"
caller="$(sipp_detached -sf /scenarios/invite_ring_answered_held_uac.xml \
  -i "$first_address" -p 5087 -mi "$first_address" -mp 6087 \
  -s +15550114 -cid_str "$call_id" -m 1 -timeout 100s -timeout_error "$first_address:5060")"
listed=""
for _ in $(seq 80); do
  listed="$(request "$second_address" office.test "$office_cookies" GET /calls/live |
    jq -c --arg id "$call_id" --arg node "$first_node" \
      'first(.calls[] | select(.id == $id and .node == $node and .connected_to == "202" and .translation == "off")) // empty')"
  [ -n "$listed" ] && break
  sleep 0.5
done
[ -n "$listed" ] || {
  request "$second_address" office.test "$office_cookies" GET /calls/live >&2 || true
  docker logs "$caller" 2>&1 | tail -n 30 >&2 || true
  fail "the second node's live calls do not list the first node's connected call as untranslated"
}
request "$second_address" office.test "$office_cookies" GET /calls/live | jq -e '.translator_available == true' >/dev/null ||
  fail "the live calls do not say the organisation has a translator"
switched_on_before="$(first logs --no-color siphon-pbx | grep -c "translation was switched on mid-call and the engine split the call" || true)"
switched_off_before="$(first logs --no-color siphon-pbx | grep -c "translation was switched off and the parties hear each other directly" || true)"
# Not translated yet: switching off is refused through the hop, beside the switch-on that is not.
answer="$(switch_translation "$second_address" DELETE "$call_id")"
[ "$(head -n 1 <<<"$answer")" = 409 ] && tail -n +2 <<<"$answer" | jq -e '.error.code == "not_translating"' >/dev/null ||
  fail "switching off a call that is not translated was answered $answer through the second node"
# 202 has no user with a spoken language here, so the request names the two.
languages='{"caller_language": "en", "callee_language": "nl"}'
answer=""
for _ in $(seq 40); do
  answer="$(switch_translation "$second_address" POST "$call_id" "$languages")"
  [ "$(head -n 1 <<<"$answer")" = 204 ] && break
  sleep 0.5
done
[ "$(head -n 1 <<<"$answer")" = 204 ] || {
  printf '%s\n' "$answer" >&2
  first logs --no-color siphon-pbx 2>&1 | grep -E "translat|split" | tail -n 20 >&2 || true
  fail "the first node's call was not switched to the translator through the second node: $answer"
}
on=""
for _ in $(seq 40); do
  on="$(request "$second_address" office.test "$office_cookies" GET /calls/live |
    jq -r --arg id "$call_id" 'first(.calls[] | select(.id == $id) | .translation) // empty')"
  [ "$on" = on ] && break
  sleep 0.25
done
[ "$on" = on ] || fail "the second node's live calls say the translation is '$on', not on"
[ "$(first logs --no-color siphon-pbx | grep -c "translation was switched on mid-call and the engine split the call" || true)" -gt "$switched_on_before" ] ||
  fail "the first node, which owns the call, did not report splitting it"
[ "$(second logs --no-color siphon-pbx | grep -c "translation was switched on mid-call" || true)" = 0 ] ||
  fail "the second node, which does not own the call, reported splitting it"
# Already on: refused through the hop.
answer="$(switch_translation "$second_address" POST "$call_id" "$languages")"
[ "$(head -n 1 <<<"$answer")" = 409 ] && tail -n +2 <<<"$answer" | jq -e '.error.code == "already_translating"' >/dev/null ||
  fail "switching on a call that is translated was answered $answer through the second node"
answer="$(switch_translation "$second_address" DELETE "$call_id")"
[ "$(head -n 1 <<<"$answer")" = 204 ] || fail "the translated call was not switched off through the second node: $answer"
off=""
for _ in $(seq 40); do
  off="$(request "$second_address" office.test "$office_cookies" GET /calls/live |
    jq -r --arg id "$call_id" 'first(.calls[] | select(.id == $id) | .translation) // empty')"
  [ "$off" = off ] && break
  sleep 0.25
done
[ "$off" = off ] || fail "the second node's live calls say the translation is '$off', not off"
[ "$(first logs --no-color siphon-pbx | grep -c "translation was switched off and the parties hear each other directly" || true)" -gt "$switched_off_before" ] ||
  fail "the first node, which owns the call, did not report taking the split down"
api_call GET /audit | jq -e --arg call "$call_id" \
  'any(.[]; .action == "call.translation_on" and .subject == $call and .actor == "Alex Morgan")
   and any(.[]; .action == "call.translation_off" and .subject == $call)' >/dev/null ||
  fail "switching the call's translation through the second node was not audited"
# The call is still up and still the first node's to end: through the second node, as B2b does.
request "$second_address" office.test "$office_cookies" POST \
  "/calls/live/$(jq -rn --arg value "$call_id" '$value | @uri')/hang-up" >/dev/null ||
  fail "the call that was switched to the translator and back was not ended through the second node"
[ "$(timeout 60 docker wait "$caller" 2>/dev/null || echo "did not finish")" = 0 ] || {
  docker logs "$caller" 2>&1 | tail -n 40 >&2 || true
  fail "the caller on the first node was not sent a BYE naming why"
}
phone_passed "$phone" "202 is sent a BYE when the call that was switched to the translator and back is ended"
docker rm --force "$translator_container" >/dev/null 2>&1 || true
step "a call is switched to the translator and back from whichever node is asked: passed"

step "B2d: a call the first node owns is listed in the operator's System view and ended from the second node"
# The operator's System view spans the nodes too. The same held call as B2b (the first node's flow, its far leg
# a phone registered on the second), this time read and ended through the OPERATOR endpoints of the SECOND
# node: the list names the first node as the one that carries the call, and the hang-up goes to that node,
# which sends the BYEs. Asserted on the wire as B2b does, and on the per-node result the answer carries.
phone="$(sipp_detached -sf /scenarios/phone_answers_ended_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-system-$(date +%s%N)@example.invalid"
caller="$(sipp_detached -sf /scenarios/invite_ring_answered_held_uac.xml \
  -i "$first_address" -p 5093 -mi "$first_address" -mp 6093 \
  -s +15550114 -cid_str "$call_id" -m 1 -timeout 100s -timeout_error "$first_address:5060")"
operator_on() { request "$1" pbx.test "$operator_cookies" "${@:2}"; }
# Waited for the call to be CONNECTED first, as B2b does, from siphon-pbx's own live calls: the System view lists
# a call from the moment it rings, and one ended while ringing is refused to the caller with a final response
# rather than a BYE. The phone is 202's own registered contact (5081), or nothing answers the ring at all.
connected=""
for _ in $(seq 80); do
  connected="$(request "$second_address" office.test "$office_cookies" GET /calls/live |
    jq -c --arg id "$call_id" --arg node "$first_node" \
      'first(.calls[] | select(.id == $id and .node == $node and .connected_to == "202")) // empty')"
  [ -n "$connected" ] && break
  sleep 0.5
done
[ -n "$connected" ] || fail "the call the first node carries was not connected to 202 before the System view ended it"
listed=""
for _ in $(seq 20); do
  listed="$(operator_on "$second_address" GET /operator/system/calls |
    jq -c --arg id "$call_id" --arg node "$first_node" \
      'first(.value[]? | select(.call_id == $id and .node == $node and .state == "answered")) // empty')"
  [ -n "$listed" ] && break
  sleep 0.5
done
if [ -z "$listed" ]; then
  operator_on "$second_address" GET /operator/system/calls >&2 || true
  docker logs "$caller" 2>&1 | tail -n 30 >&2 || true
  fail "the second node's System view does not list the call the first node carries, answered and labelled with the first node"
fi
printf '   (%s)\n' "$(jq -c '{node, call_id, state}' <<<"$listed")"
operator_on "$second_address" GET /operator/system/calls |
  jq -e '.unreachable == [] and (.nodes | length) == 2' >/dev/null ||
  fail "the second node could not read both nodes' calls for the System view"
ended="$(operator_on "$second_address" POST /operator/system/calls/hangup \
  "$(jq -cn --arg id "$call_id" --arg node "$first_node" '{call_id: $id, node: $node}')")" ||
  fail "the first node's call was not ended through the second node's System view"
jq -e --arg id "$call_id" --arg node "$first_node" \
  '.outcome == "call_ended" and .call_id == $id and .nodes == [{node: $node, outcome: "done"}]' \
  <<<"$ended" >/dev/null || fail "the hang-up did not report the first node's result: $ended"
[ "$(timeout 60 docker wait "$caller" 2>/dev/null || echo "did not finish")" = 0 ] || {
  docker logs "$caller" 2>&1 | tail -n 40 >&2 || true
  fail "the caller on the first node was not sent a BYE after the System view ended its call from the second node"
}
phone_passed "$phone" "202, on the second node, is sent a BYE when the first node's call is ended from the second node's System view"
gone=""
for _ in $(seq 40); do
  gone="$(operator_on "$second_address" GET /operator/system/calls |
    jq -r --arg id "$call_id" 'all(.value[]?; .call_id != $id)')"
  [ "$gone" = true ] && break
  sleep 0.5
done
[ "$gone" = true ] || fail "the call is still listed after it was ended from the second node"
step "a call is listed and ended from the operator's System view of whichever node is asked: passed"

step "B2e: a source blocked on both nodes is listed by either node and lifted on both from one"
# A source that presents the wrong digest again and again is blocked by the siphon-sip that saw it. Over UDP,
# where siphon-sip counts each failure as 1 (a UDP source can be forged; the weight of 3 is for a connection-
# oriented transport), so twelve attempts pass the threshold of ten. Not over TCP: SIPp's TCP socket leaves
# from 127.0.0.1 whatever address it is given, even with -bind_local, and loopback is never banned. Here the same
# source is made to fail against BOTH nodes, from an address of its own, so each node holds the block. A source
# no ban exempts: not a carrier, not in the cluster network, and not the address B3 forges its hops from.
# The block is provoked by wire behaviour siphon-sip scores itself, so this asserts the console's reading and
# the lift on what each node's ban store then says.
ban_address="$outside_prefix.10"
provoke_ban() { # <node address>
  local attempt
  for attempt in $(seq 12); do
    printf 'SEQUENTIAL\noffice.test;201;w%s%s\n' "$attempt" "$(date +%s%N)" >"$work/scenarios/register-ban.csv"
    sipp -sf /scenarios/register_uac.xml -inf /scenarios/register-ban.csv -au 201 -ap "not-the-password" \
      -m 1 -timeout 6s -i "$ban_address" -p 5094 "$1:5060" >/dev/null 2>&1 || true
  done
}
provoke_ban "$first_address"
provoke_ban "$second_address"
held_by_both=""
for _ in $(seq 40); do
  held_by_both="$(operator_on "$first_address" GET /operator/system/bans |
    jq -r --arg ip "$ban_address" --arg first "$first_node" --arg second "$second_node" \
      '[.value[]? | select(.ip == $ip) | .node] | sort == ([$first, $second] | sort)')"
  [ "$held_by_both" = true ] && break
  sleep 0.5
done
if [ "$held_by_both" != true ]; then
  operator_on "$first_address" GET /operator/system/bans >&2 || true
  fail "the source $ban_address is not listed as blocked by both nodes (is it exempt from the abuse controls, or did the attempts not score?)"
fi
# Either node lists the same two rows: the view does not depend on which node the operator reached.
operator_on "$second_address" GET /operator/system/bans |
  jq -e --arg ip "$ban_address" --arg first "$first_node" --arg second "$second_node" \
    '[.value[]? | select(.ip == $ip) | .node] | sort == ([$first, $second] | sort)' >/dev/null ||
  fail "the second node's System view does not list the source blocked on both nodes"
lifted="$(operator_on "$first_address" DELETE "/operator/system/bans/$ban_address")" ||
  fail "the block was not lifted through the first node's System view"
jq -e --arg ip "$ban_address" --arg first "$first_node" --arg second "$second_node" \
  '.outcome == "unbanned" and .ip == $ip
   and ([.nodes[] | select(.outcome == "done") | .node] | sort == ([$first, $second] | sort))' \
  <<<"$lifted" >/dev/null || fail "the lift did not report that both nodes took it: $lifted"
# The side effect, not the answer: neither node's own ban store holds the source any more.
for address in "$first_address" "$second_address"; do
  operator_on "$address" GET /operator/system/bans |
    jq -e --arg ip "$ban_address" 'all(.value[]?; .ip != $ip)' >/dev/null ||
    fail "$ban_address is still listed as blocked after it was lifted through the first node"
done
step "a blocked source is listed by either node and lifted on both: passed"

step "B3: a hop header from outside the cluster network and one with a bad MAC are dropped and counted"
refused_before="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop_refused"}')"
[ -n "$refused_before" ] || fail "the second node serves no refused-hop counter"
forge() { # <name> <source address> <header value>
  sed "s|^Max-Forwards: 70\$|Max-Forwards: 70\nX-Siphon-Cluster: $3|" "$here/invite_dropped_uac.xml" \
    >"$work/scenarios/$1.xml"
  sipp -sf "/scenarios/$1.xml" -i "$2" -p 5089 -s 202 -cid_str "cluster-$1-$(date +%s%N)@example.invalid" \
    -m 1 -timeout 30s "$second_address:5060" >"$work/sipp-$1.log" 2>&1 || {
    tail -n 40 "$work/sipp-$1.log" >&2
    fail "the forged hop ($1) got a final response; it should have been dropped in silence"
  }
}
now="$(date +%s)"
forge outside "$outside_address" \
  "v1;from=$first_node;kind=ext;aor=sip:202@office.test;ts=$now;n=forged1;mac=$(printf '%064d' 0)"
forge bad-mac "$first_address" \
  "v1;from=$first_node;kind=ext;aor=sip:202@office.test;ts=$now;n=forged2;mac=$(printf '%064d' 1)"
refused_after=""
for _ in $(seq 20); do
  refused_after="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop_refused"}')"
  [ "$((refused_after - refused_before))" -ge 2 ] && break
  sleep 0.5
done
[ "$((refused_after - refused_before))" = 2 ] ||
  fail "the second node counted $((refused_after - refused_before)) refused hops, not 2"
second_pbx_log() { second logs --no-color siphon-pbx | sed "s/$(printf '\033')\[[0-9;]*m//g"; }
[ "$(second_pbx_log | grep -c 'does not come from the cluster network')" -ge 1 ] ||
  fail "the hop from outside the cluster network was not refused for its source"
[ "$(second_pbx_log | grep -c "signature does not verify")" -ge 1 ] ||
  fail "the hop with a bad MAC was not refused for its signature"

step "B3b: 201, registered on the first node, calls 202 through the second on a connection of its own: 407, its digest, and 202 rings"
# The case a SIP domain served by two nodes meets on every other call: the phone's INVITE reaches the node it did
# not register on, from a connection that node holds no binding for. From the outside address, so it cannot pass
# for a node. The second node asks for 201's digest under the organisation's domain and, answered, rings 202 as a
# call of 201's. The control is B3 above: the same source with a From naming no domain of ours is still dropped.
phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-b3b-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_digest_answered_uac.xml -i "$outside_address" -p 5088 -mi "$outside_address" -mp 6088 \
  -s 202 -key caller_extension 201 -au 201 -ap "$password_201" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$second_address:5060" >"$work/sipp-b3b.log" 2>&1 || {
  tail -n 40 "$work/sipp-b3b.log" >&2
  docker logs "$phone" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone" >/dev/null 2>&1 || true
  fail "201 calling through the second node on a connection of its own was not answered after its digest"
}
phone_passed "$phone" "202 is rung by the second node for 201's call on another connection"
b3b_record=""
for _ in $(seq 20); do
  b3b_record="$(api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
  [ -n "$b3b_record" ] && break
  sleep 0.5
done
jq -e '.caller_extension == "201"' <<<"$b3b_record" >/dev/null ||
  fail "the call through the second node is not recorded as 201's: $b3b_record"

step "both nodes ring each other's phones, and refuse forged hops: passed"

# ── B4: a blind transfer to an extension registered on the other node ───────────────────────────────────

step "B4: a call answered by 201 on the first node is blind-transferred to 202 on the second, and to 204 on the first as the control"
# siphon-sip resolves an `{aor}` transfer target against its own node's registrar, so before the hop 202 here
# was refused 480. The transfer now goes to the second node's siphon-sip with the signed hop, which rings 202
# from its own registrar. 204 is registered on the first node: the same transfer there is the control, and
# takes no hop.
api_call POST /trunks/numbers '{"from": "+15550113"}' >/dev/null || fail "+15550113 was not added to the organisation's numbers"
api_call POST /extensions '{"number": "204", "name": "Casey Reed", "voicemail": false}' >/dev/null ||
  fail "extension 204 was not created"
password_204="$(api_call POST /extensions/204/credential | jq -r .password)"
[ -n "$password_204" ] && [ "$password_204" != null ] || fail "extension 204 has no SIP password"
register "$first_address" 204 "$password_204" 5072
b4_held=""
for _ in $(seq 40); do
  b4_held="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "204") | .contacts[0].node] | join(",")')"
  [ "$b4_held" = "$first_node" ] && break
  sleep 0.5
done
[ "$b4_held" = "$first_node" ] || fail "204 is not held by the first node it registered on (got: $b4_held)"
flow="$(api_call POST /flows '{"name": "Transfer line"}' | jq -r .id)"
api_call PUT "/flows/$flow/draft" "$(jq -cn '{revision: 1, flow: {
  name: "Transfer line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550113"]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension", extension: "201", timeout_secs: 30}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the transfer line flow does not validate"
api_call POST "/flows/$flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the transfer line flow was not published"
first_pbx_log() { first logs --no-color siphon-pbx | sed "s/$(printf '\033')\[[0-9;]*m//g"; }
# b4_transfer <target extension> <target node's stack function> <target address> <target sip port> <media port>:
# the caller (a carrier-style party, which stays) calls the flow, 201 answers and REFERs to the target, the target
# answers; the terminating NOTIFY carries 200, the caller is re-anchored onto the target and its audio crosses.
b4_transfer() {
  local target="$1" target_stack="$2" target_address="$3" target_port="$4" target_media="$5"
  local placed_before declined_before call_id transferor phone engine_before target_before
  sed -e "s#REFER_TARGET#sip:$target@office.test#" -e 's#EXPECTED_SIPFRAG#SIP/2\\.0 200#' \
    "$here/phone_transfers_uas.xml" >"$work/scenarios/phone_transfers_to_$target.xml"
  placed_before="$(first_pbx_log | grep -c 'a phone asked to transfer this call and the transfer was placed' || true)"
  declined_before="$(first_pbx_log | grep -c 'a phone asked to transfer this call and it was declined' || true)"
  engine_before="$(engine_log first | wc -l)"
  target_before="$(engine_log "$target_stack" | wc -l)"
  transferor="$(sipp_detached -sf "/scenarios/phone_transfers_to_$target.xml" \
    -i "$first_address" -p 5071 -mi "$first_address" -mp 6071 -m 1 -timeout 120s)"
  phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
    -i "$target_address" -p "$target_port" -mi "$target_address" -mp "$target_media" -m 1 -timeout 120s)"
  call_id="cluster-b4-$target-$(date +%s%N)@example.invalid"
  sipp -sf /scenarios/invite_transferred_uac.xml -i "$first_address" -p 5086 -mi "$first_address" -mp 6086 \
    -s +15550113 -cid_str "$call_id" -m 1 -timeout 90s -timeout_error "$first_address:5060" \
    >"$work/sipp-b4-$target.log" 2>&1 || {
    tail -n 40 "$work/sipp-b4-$target.log" >&2
    docker logs "$transferor" 2>&1 | tail -n 40 >&2
    docker logs "$phone" 2>&1 | tail -n 40 >&2
    fail "the party that stays on a call transferred to $target was not moved onto it"
  }
  # The transferor's own verdict carries the 202, the terminating sipfrag 200 (the only message that says the
  # transfer succeeded) and its own release; the target's is that it was rung and answered.
  phone_passed "$transferor" "201 transferred the call it answered to $target"
  phone_passed "$phone" "$target answers the transferred call"
  [ "$(first_pbx_log | grep -c 'a phone asked to transfer this call and the transfer was placed' || true)" \
    -eq "$((placed_before + 1))" ] ||
    fail "the first node did not record placing the transfer to $target"
  [ "$(first_pbx_log | grep -c 'a phone asked to transfer this call and it was declined' || true)" \
    -eq "$declined_before" ] || fail "the transfer to $target was also logged as declined"
  # The audio: the caller's own leg on the first engine, and the target's leg on the engine that holds it.
  local first_legs="" target_legs="" caller_in="" phone_out=""
  for _ in $(seq 30); do
    first_legs="$(engine_log first | tail -n +"$((engine_before + 1))")"
    target_legs="$(engine_log "$target_stack" | tail -n +"$((target_before + 1))")"
    caller_in="$(leg_counter "$first_legs" 'leg="near" tag="[0-9]+SIPpTag' packets_in)"
    phone_out="$(leg_counter "$target_legs" "remote=$(escaped "$target_address"):$target_media" packets_out)"
    [ "${caller_in:-0}" -gt 0 ] && [ "${phone_out:-0}" -gt 0 ] && break
    sleep 1
  done
  printf '   (to %s: caller in %s on the first engine, the engine toward the target %s)\n' \
    "$target" "${caller_in:-?}" "${phone_out:-?}"
  [ "${caller_in:-0}" -gt 0 ] || fail "no audio from the party that stays reached the first node's engine: $first_legs"
  [ "${phone_out:-0}" -gt 0 ] || fail "no audio reached $target through its node's engine: $target_legs"
  B4_CALL_ID="$call_id"
  B4_FIRST_LEGS="$first_legs"
  B4_TARGET_LEGS="$target_legs"
}
# The record names the transfer's leg at the target, answered and with a Call-ID of its own: the CDR's evidence
# that the transfer was placed and took the call.
b4_record_holds_the_transfer_to() {
  local record=""
  for _ in $(seq 45); do
    record="$(api_call GET "/calls?call_id=$(uri_encoded "$B4_CALL_ID")" | jq -c '.[0] // empty')"
    [ -n "$record" ] && jq -e --arg to "$1" '[.legs[] | select(.kind == "transfer")
      | [.extension_number, .outcome, (.sip_call_id | length > 0)]] == [[$to, "answered", true]]' \
      <<<"$record" >/dev/null && return 0
    sleep 1
  done
  fail "the record of the transfer to $1 does not hold its answered transfer leg: $record"
}

b4_hops_start="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
b4_transfer 202 second "$second_address" 5081 6081
b4_record_holds_the_transfer_to 202
# The audio crossed both engines: the first engine sent toward the second node and the second received it.
across_out="$(leg_counter "$B4_FIRST_LEGS" "leg=\"far\".*remote=$(escaped "$second_prefix")\." packets_out)"
across_in="$(leg_counter "$B4_TARGET_LEGS" "leg=\"near\".*remote=$(escaped "$first_prefix")\." packets_in)"
[ "${across_out:-0}" -gt 0 ] || fail "the first node's engine sent nothing toward the second node: $B4_FIRST_LEGS"
[ "${across_in:-0}" -gt 0 ] || fail "the second node's engine received nothing from the first: $B4_TARGET_LEGS"
for _ in $(seq 20); do
  b4_hops="$(($(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}') - b4_hops_start))"
  [ "$b4_hops" -ge 1 ] && break
  sleep 1
done
[ "${b4_hops:-0}" -ge 1 ] || fail "the second node served no hop for the transfer to 202"

# The control: the same transfer to an extension registered on the first node takes no hop, which is what makes
# the hop above the thing 202 needed rather than something every transfer does.
b4_hops_to_202="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
b4_transfer 204 first "$first_address" 5072 6072
b4_record_holds_the_transfer_to 204
sleep 2
[ "$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')" = "$b4_hops_to_202" ] ||
  fail "a transfer to 204, registered on the first node, was served as a hop by the second"

step "a blind transfer to an extension registered on the other node goes through that node, and to one here does not: passed"

# ── B6: a phone on the other node transfers the call ────────────────────────────────────────────────────

step "B6: a call the first node owns, answered by 202 on the second, is transferred by 202 to 204 on the first"
# The REFER lands on the second node, whose controller holds no flow for the call. It accepts the REFER to report
# on later and asks the first node, which judges the transfer as it would a phone of its own and replaces its leg to
# 202 with 204. Before this the second node refused every such REFER 603. B4 above is the control: the same
# transfer from a phone on the node that owns the call.
b6_number="+15550118"
api_call POST /trunks/numbers "$(jq -cn --arg number "$b6_number" '{from: $number}')" >/dev/null ||
  fail "$b6_number was not added to the organisation's numbers"
b6_flow="$(api_call POST /flows '{"name": "Transfer line through the other node"}' | jq -r .id)"
api_call PUT "/flows/$b6_flow/draft" "$(jq -cn --arg number "$b6_number" '{revision: 1, flow: {
  name: "Transfer line through the other node",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension", extension: "202", timeout_secs: 30}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the flow of B6 does not validate"
api_call POST "/flows/$b6_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the flow of B6 was not published"
b6_placed_before="$(first_pbx_log | grep -c 'a phone asked to transfer this call and the transfer was placed' || true)"
b6_asked_before="$(second_pbx_log | grep -c 'asking the node that owns the call' || true)"
b6_declined_before="$(first_pbx_log | grep -c 'a phone asked to transfer this call and it was declined' || true)"
b6_refused_before="$(second_pbx_log | grep -c 'so the transfer is refused' || true)"
sed -e "s#REFER_TARGET#sip:204@office.test#" \
  "$here/phone_transfers_through_a_hop_uas.xml" >"$work/scenarios/phone_transfers_through_a_hop_to_204.xml"
b6_transferor="$(sipp_detached -sf /scenarios/phone_transfers_through_a_hop_to_204.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
b6_target="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
  -i "$first_address" -p 5072 -mi "$first_address" -mp 6072 -m 1 -timeout 120s)"
b6_call_id="cluster-b6-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_transferred_uac.xml -i "$first_address" -p 5086 -mi "$first_address" -mp 6086 \
  -s "$b6_number" -cid_str "$b6_call_id" -m 1 -timeout 90s -timeout_error "$first_address:5060" \
  >"$work/sipp-b6.log" 2>&1 || {
  tail -n 40 "$work/sipp-b6.log" >&2
  docker logs "$b6_transferor" 2>&1 | tail -n 40 >&2
  docker logs "$b6_target" 2>&1 | tail -n 40 >&2
  fail "the party that stays on a call transferred by a phone on the other node was not moved onto 204"
}
# 202's own verdict carries the 202, the first NOTIFY and its release; 204's is that it was rung and answered.
phone_passed "$b6_transferor" "202, rung through the first node, transferred the call it answered to 204"
phone_passed "$b6_target" "204 answers the call 202 transferred"
[ "$(first_pbx_log | grep -c 'a phone asked to transfer this call and the transfer was placed' || true)" \
  -eq "$((b6_placed_before + 1))" ] || fail "the first node did not record placing the transfer 202 asked for"
[ "$(first_pbx_log | grep -c 'a phone asked to transfer this call and it was declined' || true)" \
  -eq "$b6_declined_before" ] || fail "the transfer 202 asked for was logged as declined by the first node"
[ "$(second_pbx_log | grep -c 'asking the node that owns the call' || true)" \
  -eq "$((b6_asked_before + 1))" ] || fail "the second node did not ask the first about the transfer 202 asked for"
[ "$(second_pbx_log | grep -c 'so the transfer is refused' || true)" -eq "$b6_refused_before" ] ||
  fail "the second node refused the transfer itself instead of asking the node that owns the call"
# The record on the first node names the transfer's leg at 204, answered and with a Call-ID of its own.
b6_record=""
for _ in $(seq 45); do
  b6_record="$(api_call GET "/calls?call_id=$(uri_encoded "$b6_call_id")" | jq -c '.[0] // empty')"
  [ -n "$b6_record" ] && jq -e '[.legs[] | select(.kind == "transfer")
    | [.extension_number, .outcome, (.sip_call_id | length > 0)]] == [["204", "answered", true]]' \
    <<<"$b6_record" >/dev/null && break
  b6_record=""
  sleep 1
done
[ -n "$b6_record" ] || fail "the record of the call 202 transferred does not hold its answered transfer leg to 204"

step "a phone on the other node transfers a call the first node owns, and the first node carries it out: passed"

# ── B5: a voice bot's warm consult of an extension on the other node ─────────────────────────────────────

step "B5: a voice bot on the first node consults 202 on the second through the signed hop, and 204 on the first without one"
# The consult is an `originate` this node places itself. siphon-sip resolves an `{aor}` originate against its own
# registrar, so before the hop the consult to 202 (registered on the second node) was refused and the caller was
# given back to the bot for a destination that was on. It now goes to the second node's siphon-sip with the signed
# hop, which rings 202 from its own registrar; the bot's accept joins the caller to it. 204 is registered on the
# first node: the same consult there is the control, and takes no hop.
b5_number="+15550117"
b5_bot_address="$first_prefix.4"
b5_bot_port=9004
b5_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
cp "$here/phone_takes_consult_uas.xml" "$work/scenarios/phone_takes_consult_uas.xml"
# 202 is rung by the second node's hop, which offers a desk phone the phone profile's SDES-SRTP as every ring
# there does (B4's 202 answers the same way); 204's consult on this node mirrors the engine's plain offer. So the
# destination on the far node answers in SDES, on the INVITE and on the bridge's re-INVITE alike.
sed -e 's|RTP/AVP 0 101|RTP/SAVP 0 101\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:PS1uQCVeeCFCanVmcjpPywjNWhcYD0mXXtxaVBR/|' \
  "$here/phone_takes_consult_uas.xml" >"$work/scenarios/phone_takes_consult_sdes_uas.xml"
[ "$(grep -c 'a=crypto' "$work/scenarios/phone_takes_consult_sdes_uas.xml")" -eq 2 ] ||
  fail "the SDES variant of the consult's destination does not answer with a key on both offers"
b5_bot_id="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$b5_bot_address:$b5_bot_port/stream" \
  --arg secret "$b5_bot_secret" '{name: "Consulting assistant", endpoint: $endpoint, secret: $secret}')" | jq -r .id)"
[ -n "$b5_bot_id" ] && [ "$b5_bot_id" != null ] || fail "the voice bot of B5 was not configured"
api_call PUT /settings/transfer-destinations '{"destinations": [
  {"name": "far", "description": "A desk on the other node", "target": {"extension": "202"}, "modes": ["warm"]},
  {"name": "near", "description": "A desk on this node", "target": {"extension": "204"}, "modes": ["warm"]}],
  "allow_any_number": false}' | jq -e '.destinations | length == 2' >/dev/null ||
  fail "the warm transfer destinations for the bot of B5 were not set"
api_call POST /trunks/numbers "$(jq -cn --arg number "$b5_number" '{from: $number}')" >/dev/null ||
  fail "$b5_number was not added to the organisation's numbers"
b5_flow="$(api_call POST /flows '{"name": "Assistant that consults"}' | jq -r .id)"
api_call PUT "/flows/$b5_flow/draft" "$(jq -cn --arg bot "$b5_bot_id" --arg number "$b5_number" '{revision: 1, flow: {
  name: "Assistant that consults",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to a desk if they ask.", max_secs: 90}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the consulting assistant flow does not validate"
api_call POST "/flows/$b5_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the consulting assistant flow was not published"
# b5_consult <destination name> <extension> <stack function of its node> <its address> <its sipp port> <its media
# port> <our sipp port> <the phone's scenario>: the caller reaches the bot on the first node, which asks for a warm
# transfer to the destination; the extension's phone takes the consult and the call.
b5_consult() {
  local destination="$1" extension="$2" node="$3" address="$4" phone_port="$5" media_port="$6" caller_port="$7"
  local scenario="$8"
  local phone bot call_id seen engine_before_first engine_before_node first_legs node_legs caller_in phone_out
  phone="$(sipp_detached -sf "/scenarios/$scenario.xml" \
    -i "$address" -p "$phone_port" -mi "$address" -mp "$media_port" -m 1 -timeout 150s)"
  bot="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$b5_bot_address" --port "$b5_bot_port" \
    --pbx "http://$first_address:$port" --secret "$b5_bot_secret" \
    --finish --listen-secs 2 --linger-secs 1 --calls 2 --consult accept \
    --transfer "$(jq -cn --arg destination "$destination" \
      '[{destination: $destination, mode: "warm", summary: "wants to change an order"}]')")"
  phone_containers+=("$bot")
  local listening=""
  for _ in $(seq 40); do
    [ "$(docker logs "$bot" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the stub bot of B5 did not start listening"
  engine_before_first="$(engine_log first | wc -l)"
  engine_before_node="$(engine_log "$node" | wc -l)"
  call_id="cluster-b5-$extension-$(date +%s%N)@example.invalid"
  sipp -sf /scenarios/invite_transferred_uac.xml -i "$first_address" -p "$caller_port" \
    -mi "$first_address" -mp "$((caller_port + 1000))" -s "$b5_number" -cid_str "$call_id" \
    -m 1 -timeout 120s -timeout_error "$first_address:5060" >"$work/sipp-b5-$extension.log" 2>&1 || {
    tail -n 40 "$work/sipp-b5-$extension.log" >&2
    docker logs "$phone" 2>&1 | tail -n 40 >&2
    docker logs "$bot" 2>&1 | tail -n 20 >&2
    fail "the caller of the bot was not joined to $extension by the bot's warm transfer"
  }
  phone_passed "$phone" "$extension takes the bot's consult and is joined to the caller"
  timeout 60 docker wait "$bot" >/dev/null 2>&1 || true
  docker logs "$bot" >"$work/b5-bot-$extension.txt" 2>&1 || true
  seen="$(sed -n 's/^served: //p' "$work/b5-bot-$extension.txt" | jq -s -c .)"
  # The caller's own bot is told the transfer completed and the consult's is asked once and accepts, on a
  # session of its own; a consult that was refused would have given the caller back to the bot instead.
  jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1 and (.[0]
    | .transfers[0].status == 200 and .transfers[0].body == {outcome: "completed"})' <<<"$seen" >/dev/null ||
    fail "the caller's bot was not told its warm transfer to $extension completed: $seen"
  jq -e '[.[] | select(.reattached == true)] | length == 0' <<<"$seen" >/dev/null ||
    fail "the caller was given back to the bot after the warm transfer to $extension: $seen"
  jq -e '[.[] | select(.consult == true)] | length == 1 and (.[0] | .brief.kind == "consult"
    and .report == {outcome: "accept"} and .report_status == 204)' <<<"$seen" >/dev/null ||
    fail "the consult to $extension did not reach a bot on a session of its own that accepted: $seen"
  # The audio: the caller's own leg on the first node's engine, and the extension's leg on the engine of the node
  # that holds it.
  for _ in $(seq 30); do
    first_legs="$(engine_log first | tail -n +"$((engine_before_first + 1))")"
    node_legs="$(engine_log "$node" | tail -n +"$((engine_before_node + 1))")"
    caller_in="$(leg_counter "$first_legs" 'leg="near" tag="[0-9]+SIPpTag' packets_in)"
    phone_out="$(leg_counter "$node_legs" "remote=$(escaped "$address"):$media_port" packets_out)"
    [ "${caller_in:-0}" -gt 0 ] && [ "${phone_out:-0}" -gt 0 ] && break
    sleep 1
  done
  printf '   (consult of %s: caller in %s on the first engine, the engine toward the extension %s)\n' \
    "$extension" "${caller_in:-?}" "${phone_out:-?}"
  [ "${caller_in:-0}" -gt 0 ] || fail "no audio from the caller reached the first node's engine: $first_legs"
  [ "${phone_out:-0}" -gt 0 ] || fail "no audio reached $extension through its node's engine: $node_legs"
  B5_CALL_ID="$call_id"
  B5_FIRST_LEGS="$first_legs"
  B5_NODE_LEGS="$node_legs"
}
# b5_record_holds_the_consult_to <extension> <destination>: the record's evidence that the transfer was the bot's
# warm one to that destination and that the consult leg to the extension was placed and answered.
b5_record_holds_the_consult_to() {
  local record=""
  for _ in $(seq 45); do
    record="$(api_call GET "/calls?call_id=$(uri_encoded "$B5_CALL_ID")" | jq -c '.[0] // empty')"
    [ -n "$record" ] && jq -e --arg to "$1" --arg destination "$2" \
      '.outcome == {outcome: "transferred", to: $destination, mode: "warm"}
       and ([.legs[] | select(.extension_number == $to and .outcome == "answered")] | length >= 1)' \
      <<<"$record" >/dev/null && return 0
    sleep 1
  done
  fail "the record of the warm transfer to $1 does not hold its answered consult leg: $record"
}

b5_hops_start="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
b5_consult far 202 second "$second_address" 5081 6081 5088 phone_takes_consult_sdes_uas
b5_record_holds_the_consult_to 202 far
# The audio crossed both engines: the first engine sent toward the second node and the second received it.
b5_across_out="$(leg_counter "$B5_FIRST_LEGS" "leg=\"far\".*remote=$(escaped "$second_prefix")\." packets_out)"
b5_across_in="$(leg_counter "$B5_NODE_LEGS" "leg=\"near\".*remote=$(escaped "$first_prefix")\." packets_in)"
[ "${b5_across_out:-0}" -gt 0 ] || fail "the first node's engine sent nothing toward the second node: $B5_FIRST_LEGS"
[ "${b5_across_in:-0}" -gt 0 ] || fail "the second node's engine received nothing from the first: $B5_NODE_LEGS"
for _ in $(seq 20); do
  b5_hops="$(($(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}') - b5_hops_start))"
  [ "$b5_hops" -ge 1 ] && break
  sleep 1
done
[ "${b5_hops:-0}" -ge 1 ] || fail "the second node served no hop for the consult of 202"

# The control: the same consult of an extension registered on the first node takes no hop, which is what makes the
# hop above the thing 202 needed rather than something every consult does.
b5_hops_to_202="$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
b5_consult near 204 first "$first_address" 5072 6072 5084 phone_takes_consult_uas
b5_record_holds_the_consult_to 204 near
sleep 2
[ "$(metric second "$second_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')" = "$b5_hops_to_202" ] ||
  fail "a consult of 204, registered on the first node, was served as a hop by the second"

step "a bot's warm consult of an extension on the other node goes through that node, and of one here does not: passed"

# ── Q1: one queue, callers on both nodes, one agent ──────────────────────────────────────────────────────

step "Q1: callers of one queue on both nodes are offered one agent without ringing it twice at once"
# Each node runs a queue engine of its own for an organisation's queue, and the two share nothing but the
# database. Before the offer claim, a caller waiting on each node meant two INVITEs to the one agent at the
# same moment, and an agent on a call from one node kept being rung from the other. The agent here is 202,
# registered on the second node, so the first node's engine reaches it over a cluster hop and the second
# node's directly: the two paths that used to ring it twice.
#
# The agent's phone (queue_agent_counter.py) never answers: it rings, refuses each INVITE after a few seconds,
# and counts the most INVITEs it had open at once. Refusing is what keeps the queue offering for the whole
# window, so the count has more than one chance to go wrong, and a phone that rang at all is the control: an
# agent nobody rang would also have no concurrent INVITEs.
api_call POST /trunks/numbers '{"from": "+15550150"}' >/dev/null || fail "+15550150 was not added to the organisation's numbers"
queue="$(api_call POST /queues "$(jq -cn '{
  name: "Both nodes", strategy: "linear", max_wait_secs: 120, join_when_empty: true, leave_when_empty: false,
  agent_ring_secs: 10, agent_retry_secs: 1, wrap_up_secs: 0, members: [{extension: "202", priority: 1}]
}')" | jq -r .id)"
[ -n "$queue" ] && [ "$queue" != null ] || fail "the queue of both nodes was not created"
queue_flow="$(api_call POST /flows '{"name": "Queue on both nodes"}' | jq -r .id)"
api_call PUT "/flows/$queue_flow/draft" "$(jq -cn --arg queue "$queue" '{revision: 1, flow: {
  name: "Queue on both nodes",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550150"]}},
    {id: "line", position: {x: 200, y: 0}, block: {type: "queue", queue: $queue}},
    {id: "gave-up", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "line"},
    {from: "line", port: "failover", to: "gave-up"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the queue flow does not validate"
api_call POST "/flows/$queue_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the queue flow was not published"
counter="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/queue_agent_counter.py --host "$second_address" --port 5081 --ring-seconds 3 --duration 28)"
phone_containers+=("$counter")
sleep 2
caller_first="$(sipp_detached -sf /scenarios/invite_queue_waits_uac.xml -i "$first_address" -p 5301 \
  -mi "$first_address" -mp 6301 -s +15550150 -m 1 -timeout 60s -timeout_error "$first_address:5060")"
caller_second="$(sipp_detached -sf /scenarios/invite_queue_waits_uac.xml -i "$second_address" -p 5302 \
  -mi "$second_address" -mp 6302 -s +15550150 -m 1 -timeout 60s -timeout_error "$second_address:5060")"
phone_passed "$caller_first" "a caller on the first node waited in the queue"
phone_passed "$caller_second" "a caller on the second node waited in the queue"
phone_passed "$counter" "the agent's phone counted its INVITEs"
summary="$(docker logs "$counter" 2>&1 | sed -n 's/^SUMMARY //p' | tail -n 1)"
printf '   (the agent saw: %s)\n' "$summary"
[ -n "$summary" ] || fail "the agent's phone reported nothing: $(docker logs "$counter" 2>&1 | tail -n 20)"
jq -e '.invites >= 2' <<<"$summary" >/dev/null ||
  fail "the agent was rung fewer than twice, so nothing was measured (the control): $summary"
jq -e '.max_concurrent == 1' <<<"$summary" >/dev/null ||
  fail "the agent was rung for two callers at the same moment: $summary"
step "a queue shared by callers on both nodes rings its agent once at a time: passed"

# ── Q1b: how the queue is doing, read from either node, with the caller parked on the other ──────────────

step "Q1b: a token reads the queue's line from either node while its one caller waits on the second node"
# The line of a queue is a node's own engine, so a caller waiting on the second node is invisible to the first
# node's engine and is only in the first node's answer if it asked the second. Read from both nodes: the second
# (the caller's own node) is the control that the caller was in the line at all.
queue_status_token="$(api_call POST /tokens '{"name": "Cluster wallboard", "scopes": ["queues:read"]}' | jq -r .token)"
queue_status_other="$(api_call POST /tokens '{"name": "Cluster not a wallboard", "scopes": ["cdrs:read"]}' | jq -r .token)"
{ [ -n "$queue_status_token" ] && [ "$queue_status_token" != null ] && [ -n "$queue_status_other" ] &&
  [ "$queue_status_other" != null ]; } || fail "the tokens for reading the queue status were not issued"
# queue_status_line <node address> <token>: "<waiting> <longest wait secs> <partial>" of the queue of both nodes
# as that node answers it, or "refused <status>" for anything but 200.
queue_status_line() {
  local reply
  reply="$(curl --silent --show-error --resolve "office.test:$port:$1" \
    --header "authorization: Bearer $2" --write-out '\n%{http_code}' \
    "http://office.test:$port/api/v1/queues/status")"
  if [ "$(tail -n 1 <<<"$reply")" != 200 ]; then
    printf 'refused %s' "$(tail -n 1 <<<"$reply")"
    return 0
  fi
  head -n -1 <<<"$reply" | jq -r --arg queue "$queue" \
    '.queues[] | select(.id == $queue) | "\(.waiting) \(.longest_wait_secs) \(.partial // false)"' |
    head -n 1
}
queue_status_in_both() { # <token>: the line as each node reads it, the first node's then the second's
  printf '%s | %s' "$(queue_status_line "$first_address" "$1")" "$(queue_status_line "$second_address" "$1")"
}
[ "$(queue_status_line "$first_address" "$queue_status_other")" = "refused 403" ] ||
  fail "a token without queues:read was not refused the queue status on the first node"
# The earlier callers of this queue have hung up; the line drains to nothing on both nodes before the control.
status_seen=""
for _ in $(seq 15); do
  status_seen="$(queue_status_in_both "$queue_status_token")"
  [ "$status_seen" = "0 0 false | 0 0 false" ] && break
  sleep 1
done
[ "$status_seen" = "0 0 false | 0 0 false" ] ||
  fail "the queue of both nodes was not empty on both nodes before the caller: $status_seen"
# The queue offers its caller to 202 at 5081 meanwhile, and Q1's phone there has exited: an INVITE nobody answers
# is retransmitted over UDP for 32 seconds (RFC 3261 Timer B), a CANCEL does not stop that, and the next phone
# bound at 5081 (Q3's) would count the stray copy as a ring of its own. A phone answering 180 here stops them.
status_agent="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/queue_agent_counter.py --host "$second_address" --port 5081 --ring-seconds 3 --duration 60)"
phone_containers+=("$status_agent")
status_caller="$(sipp_detached -sf /scenarios/invite_queue_waits_uac.xml -i "$second_address" -p 5305 \
  -mi "$second_address" -mp 6305 -s +15550150 -m 1 -timeout 60s -timeout_error "$second_address:5060")"
status_seen=""
first_reads=""
second_reads=""
for _ in $(seq 15); do
  first_reads="$(queue_status_line "$first_address" "$queue_status_token")"
  second_reads="$(queue_status_line "$second_address" "$queue_status_token")"
  [[ "$first_reads" =~ ^1\ ([0-9]+)\ false$ ]] && [ "${BASH_REMATCH[1]}" -gt 0 ] &&
    [[ "$second_reads" =~ ^1\ ([0-9]+)\ false$ ]] && [ "${BASH_REMATCH[1]}" -gt 0 ] && break
  sleep 1
done
[[ "$first_reads" =~ ^1\ ([0-9]+)\ false$ ]] && [ "${BASH_REMATCH[1]}" -gt 0 ] ||
  fail "the first node, with the caller parked on the second, did not read waiting 1 with a longest wait above zero, whole: '$first_reads' (the second read '$second_reads')"
[[ "$second_reads" =~ ^1\ ([0-9]+)\ false$ ]] && [ "${BASH_REMATCH[1]}" -gt 0 ] ||
  fail "the second node, which holds the caller, did not read waiting 1 with a longest wait above zero: '$second_reads'"
phone_passed "$status_caller" "the caller parked on the second node left cleanly"
for _ in $(seq 15); do
  status_seen="$(queue_status_in_both "$queue_status_token")"
  [ "$status_seen" = "0 0 false | 0 0 false" ] && break
  sleep 1
done
[ "$status_seen" = "0 0 false | 0 0 false" ] ||
  fail "the line was not empty on both nodes once the caller hung up: $status_seen"
# The line is empty, so every offer has been answered or CANCELled; the phone at 5081 is not needed past here.
docker rm --force "$status_agent" >/dev/null 2>&1 || true
step "the status of a queue read from either node counts a caller parked on the other: passed"

# ── Q2: the queue's owner killed outright ─────────────────────────────────────────────────────────────────
# Defined here beside Q1 and run LAST (see the end of this script): killing a node's siphon-pbx moves every trunk
# it owns to the other node, and the balancer hands one back when it returns, so run anywhere earlier it would
# move the trunk A3 moved, whose wire captures T1 relies on.
queue_owner_killed() {
wait_until_connected "$first_address"
wait_until_connected "$second_address"
# 202's binding from the start of the run may have lapsed by now, or gone with a restart, so it registers again
# from the contact the agent's counting phone binds; without it nothing rings and nothing is measured.
register "$second_address" 202 "$password_202" 5081
step "Q2: the first node, which owns the queue, is killed; the caller on the second node keeps their call and is re-joined to the new owner"
# A queue is one line kept by one node, the one that took its lease first. A caller on the first node joins
# first, so the first node owns the queue; a caller on the second node waits in its line, their call and hold
# music on the second node. The first node's siphon-pbx is then killed with no clean stop (its siphon-sip is left
# up), so its lease is still held and its heartbeat has not lapsed: the second node's caller must stay up through
# the lease running out, be re-joined to the second node as the new owner with the time already waited
# (the log line only the owner model writes, which is the positive control that this run was not the per-node
# line), and be offered the agent from there. The agent, 202, is registered on the second node, so the new owner
# rings it directly. The same agent's phone counts INVITEs again: it is rung (the control) and never for two at
# once, across the change of owner.
counter="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/queue_agent_counter.py --host "$second_address" --port 5081 --ring-seconds 3 --duration 45)"
phone_containers+=("$counter")
sleep 2
owners_caller="$(sipp_detached -sf /scenarios/invite_queue_waits_uac.xml -i "$first_address" -p 5303 \
  -mi "$first_address" -mp 6303 -s +15550150 -m 1 -timeout 90s -timeout_error "$first_address:5060")"
sleep 3
survivor="$(sipp_detached -sf /scenarios/invite_queue_waits_uac.xml -i "$second_address" -p 5304 \
  -mi "$second_address" -mp 6304 -s +15550150 -m 1 -timeout 90s -timeout_error "$second_address:5060")"
sleep 3
first kill siphon-pbx >/dev/null
rejoined=""
for _ in $(seq 60); do
  rejoined="$(second_pbx_log | grep -c "re-joined to the queue's owner with the time they had waited" || true)"
  [ "${rejoined:-0}" -ge 1 ] && break
  sleep 1
done
[ "${rejoined:-0}" -ge 1 ] ||
  fail "the second node's caller was not re-joined to the new owner within 60s of the owner being killed"
# The second node's caller is still on their call through all of it: the scenario hangs up itself at the end of
# its twenty seconds and fails on any BYE or timeout before.
phone_passed "$survivor" "the caller on the second node kept their call through the owner being killed"
phone_passed "$counter" "the agent's phone counted its INVITEs across the change of owner"
summary="$(docker logs "$counter" 2>&1 | sed -n 's/^SUMMARY //p' | tail -n 1)"
printf '   (the agent saw: %s)\n' "$summary"
[ -n "$summary" ] || fail "the agent's phone reported nothing: $(docker logs "$counter" 2>&1 | tail -n 20)"
jq -e '.invites >= 2' <<<"$summary" >/dev/null ||
  fail "the agent was rung fewer than twice across the change of owner, so nothing was measured: $summary"
jq -e '.max_concurrent == 1' <<<"$summary" >/dev/null ||
  fail "the agent was rung for two callers at the same moment across the change of owner: $summary"
# The first node's caller is gone with its node's controller; the scenario's own verdict on it is not asserted.
docker rm --force "$owners_caller" >/dev/null 2>&1 || true
first start siphon-pbx >/dev/null
wait_until_connected "$first_address"
step "the owner of a queue killed outright: its caller on the other node stays up and is re-joined to the new owner: passed"
}

# ── Q3: an agent who logs in, with the login made on one node and the caller waiting on the other ─────────

step "Q3: a dynamic agent is not rung while logged out or on a break, is rung once logged in or back from the break on the other node, and not after logging out"
# A queue's login is read from the database by every node's queue owner every one to three seconds, so a login made
# through the first node has to reach the engine that holds the caller on the second. The caller waits on the second
# node; the agent's phone, 202, is registered there too and counts each INVITE the moment it arrives
# (queue_agent_counter.py prints `RANG <n>`), so each phase is read off the phone and not off our own log.
#
# The three readings answer each other: nothing rang while logged out is only worth something because the same
# phone rings after the login, and "stops after the logout" only because it rang before it.
api_call POST /trunks/numbers '{"from": "+15550151"}' >/dev/null || fail "+15550151 was not added to the organisation's numbers"
login_queue="$(api_call POST /queues "$(jq -cn '{
  name: "Logins across nodes", strategy: "linear", max_wait_secs: 120, join_when_empty: true, leave_when_empty: false,
  agent_ring_secs: 10, agent_retry_secs: 1, wrap_up_secs: 0, members: [{extension: "202", priority: 1, dynamic: true}]
}')" | jq -r .id)"
[ -n "$login_queue" ] && [ "$login_queue" != null ] || fail "the queue whose agent logs in was not created"
login_flow="$(api_call POST /flows '{"name": "Queue with a login"}' | jq -r .id)"
api_call PUT "/flows/$login_flow/draft" "$(jq -cn --arg queue "$login_queue" '{revision: 1, flow: {
  name: "Queue with a login",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550151"]}},
    {id: "line", position: {x: 200, y: 0}, block: {type: "queue", queue: $queue}},
    {id: "gave-up", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "line"},
    {from: "line", port: "failover", to: "gave-up"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the login queue's flow does not validate"
api_call POST "/flows/$login_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the login queue's flow was not published"
# 202's binding may have lapsed by now; it registers from the port the counting phone binds.
register "$second_address" 202 "$password_202" 5081
# rang <container>: how many INVITEs that counting phone has been sent so far.
rang() { docker logs "$1" 2>&1 | grep -c '^RANG ' || true; }
# A login is a PUT through the first node's API: the queue's agent, logged in or out.
agent_logged() { # <true|false>
  api_call PUT "/queues/$login_queue/agents/202" "$(jq -cn --argjson on "$1" '{logged_in: $on}')" |
    jq -e --argjson on "$1" '.logged_in == $on' >/dev/null || fail "202 was not set logged_in=$1 on the first node"
}
login_counter="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/queue_agent_counter.py --host "$second_address" --port 5081 --ring-seconds 3 --duration 90)"
phone_containers+=("$login_counter")
sleep 2
login_caller="$(sipp_detached -sf /scenarios/invite_queue_waits_long_uac.xml -i "$second_address" -p 5306 \
  -mi "$second_address" -mp 6306 -s +15550151 -m 1 -timeout 90s -timeout_error "$second_address:5060")"
# Logged out (the agent has never logged in): the caller is in the line and the phone is not rung, over several
# of the queue's re-reads.
sleep 9
[ "$(rang "$login_counter")" = 0 ] ||
  fail "a dynamic agent who has not logged in was rung for the waiting caller"
agent_logged true
rung_after_login=""
for _ in $(seq 20); do
  rung_after_login="$(rang "$login_counter")"
  [ "${rung_after_login:-0}" -ge 1 ] && break
  sleep 1
done
[ "${rung_after_login:-0}" -ge 1 ] ||
  fail "202 was not rung within 20s of logging in on the first node, with the caller waiting on the second"
# A break while the caller waits: the agent stays logged in, and is offered no caller. What was on its way when the
# break was made may still arrive; after that the count must not move, and it moves again when the break ends.
agent_paused() { # <true|false>
  api_call PUT "/queues/$login_queue/agents/202" "$(jq -cn --argjson on "$1" '{paused: $on}')" |
    jq -e --argjson on "$1" '.paused == $on' >/dev/null || fail "202 was not set paused=$1 on the first node"
}
agent_paused true
sleep 6
rung_on_break="$(rang "$login_counter")"
sleep 6
[ "$(rang "$login_counter")" = "$rung_on_break" ] ||
  fail "202 was rung while on a break: $rung_on_break, then $(rang "$login_counter") INVITEs"
agent_paused false
rung_after_break=""
for _ in $(seq 20); do
  rung_after_break="$(rang "$login_counter")"
  [ "${rung_after_break:-0}" -gt "$rung_on_break" ] && break
  sleep 1
done
[ "${rung_after_break:-0}" -gt "$rung_on_break" ] ||
  fail "202 was not rung within 20s of the break ending on the first node: still $rung_on_break INVITEs"
agent_logged false
# What was on its way when the logout was made may still arrive; after that the phone must not be rung again.
sleep 6
rung_settled="$(rang "$login_counter")"
sleep 6
[ "$(rang "$login_counter")" = "$rung_settled" ] ||
  fail "202 was rung after it logged out: $rung_settled, then $(rang "$login_counter") INVITEs"
printf '   (202 was rung %s times in all, and none while logged out, on a break or after logging out)\n' "$rung_settled"
phone_passed "$login_caller" "the caller waited in the queue through the login and the logout"
# The agent is logged out and the caller gone, so nothing rings 202 any more; free 5081 for the steps after this.
docker rm --force "$login_counter" >/dev/null 2>&1 || true
api_call DELETE "/flows/$login_flow" >/dev/null || fail "the login queue's flow was not deleted"
api_call DELETE "/queues/$login_queue" >/dev/null || fail "the login queue was not deleted"
step "a dynamic agent's login, break and logout on one node reach the queue held on the other: passed"

# ── R2: the second node's siphon-sip restarted ────────────────────────────────────────────────────────────

step "R2: the second node's siphon-sip restarts and reads 202's binding back from its registrar store ($registrar_mode)"
# 201 registered once at B and siphon-sip grants at most 300 seconds, which the queue steps since have outlasted;
# it registers again on the first node, which this restart does not touch, so the check below still reads both.
register "$first_address" 201 "$password_201" 5071
second restart siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not restart"
# 203 registers as soon as the restarted siphon-sip answers, whether or not siphon-pbx's control client is
# back yet: an event siphon-sip sends while no app is connected is not kept for it, but the client announces
# its reconnect and siphon-pbx then reads the registrar again, so the registration is seen either way.
password_203="$(api_call POST /extensions/203/credential | jq -r .password)"
[ -n "$password_203" ] && [ "$password_203" != null ] || fail "extension 203 has no SIP password"
register "$second_address" 203 "$password_203" 5083
second_held() {
  api_call GET /extensions/registrations |
    jq -r --arg node "$second_node" '[.[] | select(any(.contacts[]; .node == $node)) | .number] | sort | join(",")'
}
held=""
for _ in $(seq 60); do
  held="$(second_held)"
  case ",$held," in *,203,*) break ;; esac
  sleep 0.5
done
printf '   (after the restart the second node holds: %s)\n' "${held:-nothing}"
case ",$held," in *,203,*) ;; *)
  second_pbx_log | grep -E "control|registration|siphon-sip" | tail -n 40 >&2
  sip_log second | tail -n 40 >&2
  fail "203's registration after the restart never reached the second node's rows (got: $held)" ;;
esac
[ "$(sip_log second | grep 'restored contacts from Redis backend' | tail -n 1 | grep -Ec 'aors=1 contacts=1( |$)' || true)" = 1 ] ||
  fail "the restarted siphon-sip did not restore exactly 202's binding: $(sip_log second | grep 'restored contacts' | tail -n 1)"
[ "$held" = "202,203" ] || fail "the restarted siphon-sip does not hold 202's restored binding beside 203 (got: $held)"
held="$(api_call GET /extensions/registrations |
  jq -r '[.[] | select(.number == "201" or .number == "202") | .number + "@" + (.contacts[0].node)]
    | sort | join(",")')"
[ "$held" = "201@$first_node,202@$second_node" ] ||
  fail "after the restart the phones are not held where they registered (got: $held)"
# The proof the restored binding is one siphon-sip rings, not only a record: B1 again, with no REGISTER
# from 202 since the restart.
phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
call_id="cluster-r2-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_out_nat_uac.xml -i "$first_address" -p 5071 -mi "$first_address" -mp 6075 \
  -s 202 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$first_address:5060" >"$work/sipp-r2.log" 2>&1 || {
  tail -n 40 "$work/sipp-r2.log" >&2
  docker logs "$phone" 2>&1 | tail -n 40 >&2
  fail "201 could not reach 202 through the restarted siphon-sip's restored binding"
}
phone_passed "$phone" "202 is rung by the restarted second node from the binding it restored"

step "a restarted siphon-sip comes back with its phones from its registrar store: passed"

# ── A4: a call out through a trunk another node registers ─────────────────────────────────────────────────

step "A4: 202 on the second node calls out through a trunk the first node registers"
# A trunk the first node owns now, and its id.
owned_index="$(estate | awk -v node="$first_node" '$2 == node && $3 == "-" { print $1 }' | head -n 1)"
[ -n "$owned_index" ] || {
  estate >&2
  fail "the first node owns no trunk to call out through"
}
owned_trunk="$(api_call GET /trunks | jq -r --arg name "Carrier $owned_index" '.[] | select(.name == $name) | .id')"
[ -n "$owned_trunk" ] && [ "$owned_trunk" != null ] || fail "carrier $owned_index's trunk has no id"
out_flow="$(api_call POST /flows '{"name": "Calls going out"}' | jq -r .id)"
api_call PUT "/flows/$out_flow/draft" "$(jq -cn --arg trunk "$owned_trunk" '{revision: 1, flow: {
  name: "Calls going out",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 20}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]}}')" | jq -e '.validation.issues == []' >/dev/null ||
  fail "the outbound flow does not validate"
api_call POST "/flows/$out_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the outbound flow was not published"
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$out_flow" '{flow_id: $flow}')" >/dev/null
sed 's/EXPECTED_STATUS/486/' "$here/invite_final_uac.xml" >"$work/scenarios/invite_out_refused.xml"
# set_via_owner <true|false>: the trunk's setting, everything else as it was created. Its password stays.
set_via_owner() {
  api_call PUT "/trunks/$owned_trunk" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((owned_index - 1))]}" --arg index "$owned_index" \
    --argjson interval "$registration_interval" --argjson via "$1" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: true,
    registration_interval_secs: $interval, source_networks: [], outbound_via_owner: $via}')" |
    jq -e --argjson via "$1" '.outbound_via_owner == $via' >/dev/null || fail "the trunk did not take outbound_via_owner $1"
}
# call_out <name>: 202 calls a number out from the port it registered on, so the second node knows the
# caller as its phone; the carrier's final refusal comes back to it. Prints the carrier's INVITE lines for
# that call, one "<digest> <source>" per INVITE.
call_out() {
  local call_id lines
  call_id="cluster-$1-$(date +%s%N)@example.invalid"
  sipp -sf /scenarios/invite_out_refused.xml -i "$second_address" -p 5081 -mi "$second_address" -mp 6082 \
    -s +15550188 -cid_str "$call_id" -m 1 -timeout 60s -timeout_error "$second_address:5060" \
    >"$work/sipp-$1.log" 2>&1 || {
    tail -n 40 "$work/sipp-$1.log" >&2
    docker logs "${registrar_containers[$((owned_index - 1))]}" 2>&1 | grep '^invite' | tail -n 10 >&2 || true
    fail "202's call out ($1) did not end in the carrier's refusal"
  }
  printf '%s\n' "$call_id" >"$work/$1.call-id"
}
# carrier_saw <since line>: every INVITE the carrier logged after that line, as "<digest> <source>".
carrier_saw() {
  docker logs "${registrar_containers[$((owned_index - 1))]}" 2>&1 | tail -n "+$(($1 + 1))" |
    awk '$1 == "invite" { digest = ""; source = "";
      for (field = 2; field <= NF; field++) {
        if ($field ~ /^digest=/) digest = substr($field, 8);
        if ($field ~ /^source=/) source = substr($field, 8) }
      print digest, source }'
}

step "A4 by default: a registering trunk created with no outbound_via_owner sends its calls out from its owner"
api_call GET "/trunks/$owned_trunk" | jq -e '.outbound_via_owner == true' >/dev/null ||
  fail "a registering trunk created without outbound_via_owner is not set to leave from its owner"

step "A4 without outbound_via_owner: the INVITE reaches the carrier from the second node, its digest answered"
set_via_owner false
since="$(registrar_lines "$owned_index")"
call_out a4-direct
seen="$(carrier_saw "$since")"
printf '   (the carrier saw: %s)\n' "$(tr '\n' ';' <<<"$seen")"
grep -qx "ok $second_address" <<<"$seen" ||
  fail "the call out did not reach the carrier from the second node with its digest answered: $seen"
! grep -q " $first_address\$" <<<"$seen" || fail "the call out reached the carrier from the first node: $seen"

step "A4 with outbound_via_owner: the INVITE reaches the carrier from the first node, which owns the trunk"
set_via_owner true
since="$(registrar_lines "$owned_index")"
call_out a4-via-owner
seen="$(carrier_saw "$since")"
printf '   (the carrier saw: %s)\n' "$(tr '\n' ';' <<<"$seen")"
grep -qx "ok $first_address" <<<"$seen" ||
  fail "the call out did not reach the carrier from the first node with its digest answered: $seen"
! grep -q " $second_address\$" <<<"$seen" ||
  fail "the call out still reached the carrier from the second node: $seen"
# The second node keeps the record, and the first node's leg to the carrier joins it.
via_call_id="$(cat "$work/a4-via-owner.call-id")"
record=""
for _ in $(seq 45); do
  record="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$via_call_id" '$value | @uri')" | jq -c '.[0] // empty')"
  [ -n "$record" ] && [ "$(jq '.legs | length' <<<"$record")" -ge 2 ] && break
  sleep 1
done
[ -n "$record" ] || fail "the second node kept no record of the call out through the first node"
[ "$(jq '.legs | length' <<<"$record")" -ge 2 ] ||
  fail "the first node's leg to the carrier never joined the record: $(jq -c .legs <<<"$record")"
set_via_owner false

# A call placed through the operator API leaves the same way. Asked of the SECOND node, which does not register
# the trunk, with the setting on (as a trunk is created) the carrier sees the FIRST node; with it off, the
# control, it sees the second, so the call really can leave from the node that took the request. The call is
# handed to a voice bot, which a carrier that refuses the call never reaches.
step "A4 a call placed through the operator API on the second node reaches the carrier from the first"
placed_bot="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$first_prefix.4:9002/stream" \
  --arg secret "$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')" '{name: "Placed", endpoint: $endpoint, secret: $secret}')" |
  jq -r .id)"
[ -n "$placed_bot" ] && [ "$placed_bot" != null ] || fail "the voice bot for placed calls was not configured"
# place_through_the_operator_api <name>: asks the second node to call a number out, and prints the carrier's
# INVITE lines for it once one has its digest answered.
place_through_the_operator_api() {
  local since reply
  since="$(registrar_lines "$owned_index")"
  reply="$(request "$second_address" pbx.test "$operator_cookies" POST "/operator/organisations/$organisation/calls" \
    "$(jq -cn --arg bot "$placed_bot" '{to: "+15550188", destination: {voice_bot: $bot, instructions: "Say hello."}}')")" ||
    fail "the second node did not accept the call placed through the operator API ($1): $reply"
  for _ in $(seq 45); do
    carrier_saw "$since" | grep >/dev/null '^ok ' && break
    sleep 1
  done
  carrier_saw "$since"
}
set_via_owner true
seen="$(place_through_the_operator_api placed-via-owner)"
printf '   (the carrier saw: %s)\n' "$(tr '\n' ';' <<<"$seen")"
grep -qx "ok $first_address" <<<"$seen" ||
  fail "the placed call did not reach the carrier from the first node with its digest answered: $seen"
! grep -q " $second_address\$" <<<"$seen" ||
  fail "the placed call reached the carrier from the second node, which does not register the trunk: $seen"
set_via_owner false
seen="$(place_through_the_operator_api placed-direct)"
printf '   (the carrier saw: %s)\n' "$(tr '\n' ';' <<<"$seen")"
grep -qx "ok $second_address" <<<"$seen" ||
  fail "the control: with the setting off, the placed call did not reach the carrier from the second node: $seen"

step "a call out through a trunk another node registers leaves from that node: passed"

# ── A5: the capture of a call placed through a trunk another node registers ─────────────────────────────────

step "A5: a call placed with the organisation's token through the owner of a trunk is captured whole, for the organisation"
# The call has two Call-IDs the organisation never sent itself: the leg the second node places to the first
# (the call's own Call-ID, the leg the record lists first) and the leg the first node places to the carrier.
# Both are claimed for the organisation as they are created, so the organisation reads each exchange whole, the
# call detail shows no inbound leg (nothing arrived), and the carrier exchange is the organisation's in the
# operator's list rather than nobody's. This carrier challenges the INVITE and answers the retry 486, so the
# ladder asserted is what it really sends: no 100, 180 or 200, and no BYE.
set_via_owner true
capture_token="$(api_call POST /tokens '{"name": "Capture check", "scopes": ["calls:originate"]}' | jq -r .token)"
[ -n "$capture_token" ] && [ "$capture_token" != null ] || fail "no token that may place calls was issued"
# token_call <address> <method> <path> [json body]: as a backend with the token, no cookie.
token_call() {
  local address="$1" method="$2" path="$3" body="${4:-}"
  local arguments=(--silent --show-error --resolve "office.test:$port:$address" --request "$method"
    --header "authorization: Bearer $capture_token" --write-out '\n%{http_code}')
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://office.test:$port/api/v1$path"
}
reply="$(token_call "$second_address" POST /calls "$(jq -cn --arg bot "$placed_bot" \
  '{to: "+15550188", destination: {voice_bot: $bot, instructions: "Say hello."}}')")"
[ "$(tail -n 1 <<<"$reply")" = 202 ] || fail "the call placed with the token was not accepted: $reply"
capture_call="$(head -n 1 <<<"$reply" | jq -r .id)"
# Ended, with the first node's leg to the carrier appended to the second node's record.
capture_record=""
for _ in $(seq 60); do
  capture_record="$(token_call "$second_address" GET "/calls/$capture_call" | head -n 1)"
  jq -e '.state == "ended" and (.legs | length) >= 2' <<<"$capture_record" >/dev/null 2>&1 && break
  sleep 1
done
jq -e '.state == "ended" and .origin == "api" and (.legs | length) == 2
  and ([.legs[].sip_call_id] | unique | length) == 2 and any(.legs[]; .sip_call_id == $hop)' \
  --arg hop "$(jq -r .sip_call_id <<<"$capture_record")" <<<"$capture_record" >/dev/null ||
  fail "the placed call's record does not hold two legs under two Call-IDs, the hop's and the carrier's: $capture_record"
hop_call_id="$(jq -r .sip_call_id <<<"$capture_record")"
carrier_call_id="$(jq -r --arg hop "$hop_call_id" '.legs[] | select(.sip_call_id != $hop) | .sip_call_id' <<<"$capture_record")"
[ -n "$carrier_call_id" ] || fail "the placed call's record names no leg to the carrier: $capture_record"
printf '   (hop leg %s, carrier leg %s)\n' "$hop_call_id" "$carrier_call_id"
# No inbound leg: the call detail, read as the organisation's administrator, is a call this PBX placed (the web
# console shows no leg it did not place) and lists each Call-ID once.
api_call GET "/calls?call_id=$(uri_encoded "$hop_call_id")" |
  jq -e --arg hop "$hop_call_id" --arg carrier "$carrier_call_id" 'length == 1 and .[0].origin == "api"
    and ([.[0].legs[].sip_call_id] | sort) == ([$hop, $carrier] | sort)' >/dev/null ||
  fail "the organisation's call detail is not the placed call with its two legs"

# The organisation reads the whole of each exchange.
exchange_path() { printf '/captures/exchange?id=%s' "$(uri_encoded "$1")"; }
captured api_call /captures "$hop_call_id" \
  'any(startswith("INVITE ")) and any(startswith("SIP/2.0 486")) and any(startswith("ACK ")) and (map(startswith("BYE ")) | any | not)'
captured api_call /captures "$carrier_call_id" \
  '([.[] | select(startswith("INVITE "))] | length) >= 2 and any(startswith("SIP/2.0 401")) and any(startswith("SIP/2.0 486")) and any(startswith("ACK ")) and (map(startswith("BYE ")) | any | not)'
# The list counts what the details show, for each Call-ID, read by the organisation; and the operator's list
# names the organisation on the carrier exchange, which used to read as nobody's.
detail_total=0
for leg in "$hop_call_id" "$carrier_call_id"; do
  detail="$(api_call GET "$(exchange_path "$leg")" | jq '.packets | length')"
  listed="$(api_call GET '/captures?kind=call&hours=1&limit=1000' |
    jq --arg id "$leg" '[.[] | select(.call_id == $id)][0].packets // 0')"
  [ "$detail" -gt 0 ] && [ "$detail" = "$listed" ] ||
    fail "the list counts $listed SIP packets for $leg and the detail shows $detail"
  detail_total=$((detail_total + detail))
  operator_call GET '/operator/captures?kind=call&hours=1&limit=1000' |
    jq -e --arg id "$leg" '[.[] | select(.call_id == $id)][0] | .packets == '"$detail"'
      and .attributed.organisation == "Example Office"' >/dev/null ||
    fail "the operator's list does not name the organisation on $leg with the packets the detail shows ($detail)"
done
printf '   (the organisation reads %s SIP packets over both legs)\n' "$detail_total"

# The control: another organisation reads nothing of either Call-ID, though the first organisation reads both.
rival_cookies="$work/rival-cookies"
rival="$(operator_call POST /operator/organisations \
  '{"name": "Rival Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
[ -n "$rival" ] && [ "$rival" != null ] || fail "the second organisation was not created"
operator_call POST "/operator/organisations/$rival/hostnames" '{"hostname": "rival.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$rival/invite" '{"email": "rival@example.com"}' | jq -r .link)"
request "$first_address" rival.test "$rival_cookies" POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Rival Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Jo Rival", password: "correct horse battery staple"}, extensions: null}}')" >/dev/null ||
  fail "the second organisation's administrator could not be set up"
rival_status() {
  curl --silent --output /dev/null --write-out '%{http_code}' --cookie "$rival_cookies" \
    --resolve "rival.test:$port:$first_address" "http://rival.test:$port/api/v1$1"
}
for leg in "$hop_call_id" "$carrier_call_id" $b1_legs; do
  [ "$(rival_status "$(exchange_path "$leg")")" = 404 ] ||
    fail "another organisation could read the capture of $leg"
  request "$first_address" rival.test "$rival_cookies" GET "/calls?call_id=$(uri_encoded "$leg")" |
    jq -e 'length == 0' >/dev/null || fail "another organisation was shown the call with Call-ID $leg"
  [ "$(office_status "$(exchange_path "$leg")")" = 200 ] ||
    fail "the control failed: the organisation itself cannot read the capture of $leg"
done
request "$first_address" rival.test "$rival_cookies" GET '/captures?kind=call&hours=1&limit=1000' |
  jq -e --arg hop "$hop_call_id" --arg carrier "$carrier_call_id" \
    'all(.[]; .call_id != $hop and .call_id != $carrier)' >/dev/null ||
  fail "another organisation's capture list shows the placed call's exchanges"
set_via_owner false

step "a call placed through a trunk another node registers is captured whole for its organisation: passed"

# ── V1: a voice bot's requests reaching the node that does not hold its session ──────────────────────────

step "V1: a call on the first node hands the caller to a bot, which asks the second node for everything"
# The stub bot listens at an address of its own in the first /24, which the first node's engine dials over
# loopback (the only place a caller's audio may go in the clear without a named private network).
bot_address="$first_prefix.4"
bot_port=9001
bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
bot_id="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$bot_address:$bot_port/stream" \
  --arg secret "$bot_secret" '{name: "Assistant", endpoint: $endpoint, secret: $secret}')" | jq -r .id)"
[ -n "$bot_id" ] && [ "$bot_id" != null ] || fail "the voice bot was not configured"
api_call POST /trunks/numbers '{"from": "+15550112"}' >/dev/null || fail "+15550112 was not added to the organisation's numbers"
# One destination, the extension registered on the second node, for the bot to read the state of.
api_call PUT /settings/transfer-destinations '{"destinations": [{"name": "desk", "description": "The second desk",
  "target": {"extension": "202"}, "modes": ["cold"]}], "allow_any_number": false}' |
  jq -e '.destinations | length == 1' >/dev/null || fail "the transfer destination for the bot was not set"
voice_flow="$(api_call POST /flows '{"name": "Spoken menu"}' | jq -r .id)"
api_call PUT "/flows/$voice_flow/draft" "$(jq -cn --arg bot "$bot_id" '{revision: 1, flow: {
  name: "Spoken menu",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550112"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask what the caller is calling about, and report which option fits.", max_secs: 30,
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
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the spoken menu flow does not validate"
api_call POST "/flows/$voice_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the spoken menu flow was not published"
# The bot reports `support`, not the first option, so a call that took the first port by default could not
# pass for one that took the bot's choice.
bot_container="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$bot_address" --port "$bot_port" \
  --pbx "http://$second_address:$port" --secret "$bot_secret" \
  --report support --destinations --listen-secs 3 --linger-secs 1 --calls 1)"
phone_containers+=("$bot_container")
listening=""
for _ in $(seq 40); do
  # A count rather than `grep -q`, which under pipefail fails the pipeline exactly when it matches.
  [ "$(docker logs "$bot_container" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
call_id="cluster-v1-$(date +%s%N)@example.invalid"
sipp -sf /scenarios/invite_voice_bot_uac.xml -i "$first_address" -p 5091 -mi "$first_address" -mp 6091 \
  -s +15550112 -cid_str "$call_id" -m 1 -timeout 60s -timeout_error "$first_address:5060" \
  >"$work/sipp-v1.log" 2>&1 || {
  tail -n 40 "$work/sipp-v1.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the spoken menu on the first node did not complete"
}
timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
seen="$(docker logs "$bot_container" 2>&1 | sed -n 's/^served: //p' | tail -n 1)"
[ -n "$seen" ] || {
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub bot said nothing about the call it served"
}
# The session token in the address the first node's engine dialled names the first node, and the second
# node, which the bot asked, served both requests.
jq -e --arg node "$first_node" '(.target | test("[?&]session=[0-9a-f]+[.]" + $node + "([&]|$)"))
  and .brief_status == 200 and .report_status == 204
  and (.brief.options | map(.option)) == ["sales", "support"]' <<<"$seen" >/dev/null ||
  fail "the bot's requests to the second node were not served from the first node's session: $seen"
# The state of its destinations, read from the second node too: handed to the first, which holds the session,
# and answered from the registrations in the database and the cluster-wide busy view. 202 is registered and
# on no call, so it reads available; nothing is in it but the name, the kind and the state.
jq -e '.destinations_status == 200 and .destinations.partial == false
  and .destinations.destinations == [{name: "desk", kind: "extension", state: "available"}]' <<<"$seen" >/dev/null ||
  fail "the bot's read of its destinations through the second node was not served from the first node's session: $seen"
# The call is the first node's, and it left the bot's block by the option the bot reported to the second.
record=""
for _ in $(seq 20); do
  record="$(api_call GET "/calls?call_id=$(jq -rn --arg value "$call_id" '$value | @uri')" | jq -c '.[0] // empty')"
  [ -n "$record" ] && break
  sleep 0.5
done
[ -n "$record" ] || fail "the first node kept no record of the spoken menu call"
jq -e --arg flow "$voice_flow" '.flow_id == $flow and .outcome.outcome == "hung_up"
  and .outcome.node == "chose-support"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "support"))' <<<"$record" >/dev/null ||
  fail "the spoken menu call was kept as $record"
printf '   (the bot asked the second node; the call on the first left by %s)\n' \
  "$(jq -r '[.trace[] | select(.node == "ask" and .step == "left")][0].port' <<<"$record")"

step "a voice bot is served whichever node it asks: passed"

# ── V2: an extension on a call the OTHER node carries reads busy to a bot ────────────────────────────────

step "V2: 202 is on a call the second node carries; a bot on the first node reads it busy, and available once the call ends"
# bot_reads_destinations <label> <sipp port>: one call to the spoken menu on the first node, whose stub bot reads
# the state of its destinations through the second node; prints what the bot saw. The positive control is the
# same read with nothing held.
bot_reads_destinations() {
  local label="$1" sipp_port="$2" container seen cid="cluster-$1-$(date +%s%N)@example.invalid"
  container="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$bot_address" --port "$bot_port" \
    --pbx "http://$second_address:$port" --secret "$bot_secret" \
    --report support --destinations --listen-secs 3 --linger-secs 1 --calls 1)"
  phone_containers+=("$container")
  local up=""
  for _ in $(seq 40); do
    [ "$(docker logs "$container" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && up=1 && break
    sleep 0.25
  done
  [ -n "$up" ] || fail "the stub bot of $label did not start listening"
  sipp -sf /scenarios/invite_voice_bot_uac.xml -i "$first_address" -p "$sipp_port" -mi "$first_address" \
    -mp "$((sipp_port + 1000))" -s +15550112 -cid_str "$cid" -m 1 -timeout 60s \
    -timeout_error "$first_address:5060" >"$work/sipp-$label.log" 2>&1 || {
    tail -n 40 "$work/sipp-$label.log" >&2
    docker logs "$container" 2>&1 | tail -n 20 >&2
    fail "the call to the spoken menu of $label did not complete"
  }
  timeout 30 docker wait "$container" >/dev/null 2>&1 || true
  seen="$(docker logs "$container" 2>&1 | sed -n 's/^served: //p' | tail -n 1)"
  [ -n "$seen" ] || fail "the stub bot of $label said nothing about the call it served"
  printf '%s' "$seen"
}
# The held call: the second node runs its flow and rings 202 on its own registration, so the first node, where
# the bot's session is, knows of it only through the cluster fan-out.
held_phone="$(sipp_detached -sf /scenarios/phone_answers_ended_uas.xml \
  -i "$second_address" -p 5081 -mi "$second_address" -mp 6081 -m 1 -timeout 120s)"
held_call="cluster-v2-held-$(date +%s%N)@example.invalid"
held_caller="$(sipp_detached -sf /scenarios/invite_ring_answered_held_uac.xml \
  -i "$second_address" -p 5089 -mi "$second_address" -mp 6089 \
  -s +15550114 -cid_str "$held_call" -m 1 -timeout 100s -timeout_error "$second_address:5060")"
listed=""
for _ in $(seq 80); do
  listed="$(request "$first_address" office.test "$office_cookies" GET /calls/live |
    jq -c --arg id "$held_call" --arg node "$second_node" \
      'first(.calls[] | select(.id == $id and .node == $node and .connected_to == "202")) // empty')"
  [ -n "$listed" ] && break
  sleep 0.5
done
[ -n "$listed" ] || {
  docker logs "$held_caller" 2>&1 | tail -n 30 >&2 || true
  fail "the second node's call to 202 was not listed as connected"
}
seen="$(bot_reads_destinations v2-busy 5095)"
jq -e '.destinations_status == 200 and .destinations.partial == false
  and .destinations.destinations == [{name: "desk", kind: "extension", state: "busy"}]' <<<"$seen" >/dev/null ||
  fail "202 is on a call the second node carries, and the bot on the first node read: $seen"
request "$first_address" office.test "$office_cookies" POST \
  "/calls/live/$(jq -rn --arg value "$held_call" '$value | @uri')/hang-up" >/dev/null ||
  fail "the second node's held call was not ended through the first node"
[ "$(timeout 60 docker wait "$held_caller" 2>/dev/null || echo "did not finish")" = 0 ] ||
  fail "the held caller on the second node was not sent a BYE"
phone_passed "$held_phone" "202 is sent a BYE when its call on the second node is ended"
# The positive control: the same read once the call is over is available, so busy was the call and not a
# destination that always reads so.
for _ in $(seq 20); do
  request "$first_address" office.test "$office_cookies" GET /calls/live |
    jq -e --arg id "$held_call" '[.calls[] | select(.id == $id)] | length == 0' >/dev/null && break
  sleep 0.5
done
seen="$(bot_reads_destinations v2-free 5097)"
jq -e '.destinations_status == 200
  and .destinations.destinations == [{name: "desk", kind: "extension", state: "available"}]' <<<"$seen" >/dev/null ||
  fail "202 is on no call, and the bot on the first node read: $seen"
step "a bot reads an extension on the other node's call as busy, and free after it: passed"

# ── L1, L2: the operator's logs cover every node ────────────────────────────────────────────────────────

step "L1: a line logged on each node is in one System > Logs response from either node, labelled with its node"
# A request to a cluster route whose signature is not a node's is logged as a warning by the node that
# received it. Sent to each node's own address, it puts one known line in that node's own ring. (The cluster
# routes answer 404 to it, which is the point: curl is told that is fine.)
for address in "$first_address" "$second_address"; do
  curl --silent --output /dev/null --resolve "pbx.test:$port:$address" \
    --header "x-siphon-cluster-request: not-a-signature" "http://pbx.test:$port/cluster/operator/logs/pbx" || true
done
marker_message="a request to a cluster route was not a node's"
operator_call_on() { request "$1" pbx.test "$operator_cookies" "${@:2}"; }
for asked in "$first_address" "$second_address"; do
  seen=""
  for _ in $(seq 30); do
    seen="$(operator_call_on "$asked" GET "/operator/system/pbx/log?level=warn" |
      jq -c --arg marker "$marker_message" --arg first "$first_node" --arg second "$second_node" '
        [.records[] | select(.message == $marker) | .node] | unique as $nodes
        | select($nodes == ([$first, $second] | sort)) | {nodes: $nodes}' || true)"
    [ -n "$seen" ] && break
    sleep 1
  done
  [ -n "$seen" ] || {
    operator_call_on "$asked" GET "/operator/system/pbx/log?level=warn" >&2 || true
    fail "the System log asked of $asked does not hold a line from each node, labelled with its node"
  }
  operator_call_on "$asked" GET "/operator/system/pbx/log?level=warn" | jq -e '.unreachable == []' >/dev/null ||
    fail "the System log asked of $asked says a node is unreachable while both are up"
  # The merged stream is ordered by time.
  operator_call_on "$asked" GET "/operator/system/pbx/log" |
    jq -e '[.records[].timestamp_ms] as $times | $times == ($times | sort)' >/dev/null ||
    fail "the System log asked of $asked is not in time order"
done
# The node filter, and siphon-sip's log, which each node reads from its own siphon-sip: the same two nodes.
operator_call_on "$first_address" GET "/operator/system/pbx/log?node=$second_node" |
  jq -e --arg node "$second_node" '(.records | length) > 0 and all(.records[]; .node == $node)' >/dev/null ||
  fail "the node filter did not narrow the System log to the second node"
operator_call_on "$second_address" GET /operator/system/sip/log |
  jq -e --arg first "$first_node" --arg second "$second_node" \
    '[.nodes[].node] | sort == ([$first, $second] | sort)' >/dev/null ||
  fail "siphon-sip's System log does not name both nodes"
step "a line logged on each node is in the System log of either, labelled: passed"

step "L2: the second node's siphon-pbx killed; the first node's System log says it is unreachable and still shows its own lines"
# Killed outright, so it has not left the cluster: it is still a live member for a lease, which is the window
# in which a page that covers the cluster must say a node did not answer instead of silently covering less.
second kill siphon-pbx >/dev/null
noticed=""
for _ in $(seq 30); do
  noticed="$(operator_call_on "$first_address" GET /operator/system/pbx/log |
    jq -c --arg node "$second_node" --arg first "$first_node" \
      'select(any(.unreachable[]; .node == $node) and any(.records[]; .node == $first)) | .unreachable' || true)"
  [ -n "$noticed" ] && break
  sleep 1
done
[ -n "$noticed" ] || {
  operator_call_on "$first_address" GET /operator/system/pbx/log >&2 || true
  fail "the System log did not name the killed second node as unreachable"
}
printf '   (%s)\n' "$noticed"
second start siphon-pbx >/dev/null
wait_until_connected "$second_address"
# Back, and answered again: the notice goes away once the memory of its failure (15 s) lapses.
answered=""
for _ in $(seq 60); do
  answered="$(operator_call_on "$first_address" GET /operator/system/pbx/log |
    jq -c 'select(.unreachable == []) | .unreachable' || true)"
  [ -n "$answered" ] && break
  sleep 1
done
[ -n "$answered" ] || fail "the System log still says the second node is unreachable after it came back"
step "the System log names a node that does not answer, and stops once it does: passed"

fi # [ -z "$only" ]: everything above is the cluster's own cases; W1 needs none of their state

# ── W1: a warm transfer to a number whose trunk the OTHER node owns ──────────────────────────────────────────

step "W1: a recorded call and its bot on the node that does not own the trunk; the bot's warm consult of a number crosses the owner hop"
# The shape of a customer report: two nodes, a caller who comes in on one and a voice bot that answers it on that
# node, the call recorded. The bot hands the caller on WARM to an external NUMBER, and the trunk for that number is
# owned by the other node, so with outbound_via_owner the consult leg is sent over the hop and the owner's
# controller places it out through its trunk. When the consult is accepted the caller is joined to the destination.
# Audio is then asserted in all four directions on BOTH engines (the caller node's and the owner's), and by tshark
# at the caller, because the fault this is built to catch is one way: the destination is heard by nobody.
#
# This is written to FAIL on a siphon-rtp that keeps the old remote of a hop leg after its re-INVITE. Nothing in it
# is loosened to pass: a counter at zero, or short of the threshold below, is the finding.
#
# What it is not (said here so a green run is not read as more than it is):
#  - Both nodes signal and relay media on ONE address each. A deployment that signals node to node on an internal
#    network and advertises another address in SDP cannot be built here: SIPHON_PBX_SIP_ADDRESS is a single
#    variable that is both siphon-sip's advertised address and siphon-rtp's --advertise-ip, the stack on the
#    host's namespace binds the engine's media to SIPHON_PBX_SIP_BIND (an address advertised but not bound
#    receives nothing, and loopback has no NAT to forward it), and two nodes cannot both bind 0.0.0.0:5060.
#  - The call is recorded by a Record step on the caller's node. The owner node's bridge leg is NOT recorded: the
#    owner's controller (cluster.rs call_out) has no recording verb and nothing here renders a recorder for it.
w_caller_number="+15550160"
w_destination_number="+15550189"
# The caller is a carrier of its own, at an address no other party of the run has and listed as a trunk with a
# digest credential: siphon-sip answers a challenge to the bridge's re-INVITE from the credential of the gateway
# the caller is, which is how the customer's carrier could challenge it (see invite_transferred_challenged_uac.xml).
w_caller_address="$first_prefix.6"
w_caller_sip_port=5402
w_caller_media_port=6401
w_bot_address="$first_prefix.4"
w_bot_port=9003
w_carrier_sip_port=5098
w_carrier_media_port=6498
w_hop_text="placing a call out through a trunk this node registers, for another node's call"
w_bridge_text="B2BUA bridge: media negotiated, offering the peer leg"
w_report="(no evidence collected yet)"
# w_fail <what>: the evidence block, then the failure.
w_fail() {
  printf '%s\n' "$w_report" >&2
  fail "$*"
}
for tool in dumpcap tshark; do
  command -v "$tool" >/dev/null 2>&1 || fail "W1 reads both nodes' media with $tool (the CI job installs it); it is not here"
done
sudo -n true 2>/dev/null || fail "W1 captures the loopback with dumpcap through sudo -n, which is not available here"
# The engine each node actually runs, so a report names the image the override or the pin gave it.
w_rtp_used="$(docker inspect --format '{{.Config.Image}}' "$(first ps -q siphon-rtp | head -n 1)" 2>/dev/null || echo unknown)"
w_rtp_used_second="$(docker inspect --format '{{.Config.Image}}' "$(second ps -q siphon-rtp | head -n 1)" 2>/dev/null || echo unknown)"
printf '   (siphon-rtp: first node %s, second node %s)\n' "$w_rtp_used" "$w_rtp_used_second"

# What the packet count is held to, derived from the audio streamed: voicemail.pcap is one RTP packet per 20 ms.
# Both parties stream it once after the join, and the caller's scenario stays on the call for longer than it
# lasts, so each direction carries it whole. At least half of it must arrive, and no more than twice (a second
# stream would be a second source of audio) plus a margin; a direction at zero is the one-way fault.
w_expected="$(tshark -n -r "$work/scenarios/voicemail.pcap" -T fields -e frame.number | wc -l | tr -d ' ')"
[ "$w_expected" -gt 0 ] || fail "the audio the parties stream has no packets in it"
w_minimum=$((w_expected / 2))
w_maximum=$((w_expected * 2 + 50))
printf '   (voicemail.pcap is %s packets, so every direction must count %s to %s after the join)\n' \
  "$w_expected" "$w_minimum" "$w_maximum"

# The strict carrier, listening before the trunk exists: the first thing the trunk does is register with it.
w_carrier="$(sipp_detached -sf /scenarios/carrier_strict_media_uas.xml -i "$carrier_address" -p "$w_carrier_sip_port" \
  -mi "$carrier_address" -mp "$w_carrier_media_port" -aa -m 100000 -timeout 3000s)"
w_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$carrier_address" --argjson port "$w_carrier_sip_port" \
  --arg node "$first_node" --argjson interval "$registration_interval" '{
  name: "Carrier W", direction: "both", host: $host, port: $port, transport: "udp",
  authentication: "digest", username: "trunk-w", password: "the secret of trunk w", realm: "carrier.example",
  registers: true, registration_interval_secs: $interval, source_networks: [], preferred_node: $node,
  outbound_via_owner: true}')" | jq -r .id)"
[ -n "$w_trunk" ] && [ "$w_trunk" != null ] || fail "the trunk behind the strict carrier was not created"
w_owner=""
for _ in $(seq 90); do
  w_owner="$(api_call GET /trunks | jq -r --arg id "$w_trunk" \
    '.[] | select(.id == $id) | (.owner_node // "-") + " " + (.handoff_node // "-")')" || true
  [ "$w_owner" = "$first_node -" ] && break
  sleep 1
done
[ "$w_owner" = "$first_node -" ] ||
  fail "the strict carrier's trunk is not owned by the first node, the other node from the caller's (owner and handoff: $w_owner)"
api_call GET /trunks | jq -e --arg id "$w_trunk" '.[] | select(.id == $id) | .outbound_via_owner == true' >/dev/null ||
  fail "the strict carrier's trunk does not send its calls out from its owner"

# The caller's own trunk: a gateway at the caller's address and port, digest credential, which neither registers
# nor sends anything: it is how siphon-sip knows whose challenge it is answering.
# Taken BEFORE the trunk is written: siphon-pbx asks every node's siphon-sip to re-read the gateways the moment a
# trunk is saved, so the refresh this waits for can be logged before the write's answer is back, and a mark taken
# after it would then wait for the next periodic refresh instead, which can be longer away than the wait.
w_caller_trunk_written="$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)"
api_call POST /trunks "$(jq -cn --arg host "$w_caller_address" --argjson port "$w_caller_sip_port" '{
  name: "Carrier C", direction: "both", host: $host, port: $port, transport: "udp", authentication: "digest",
  username: "trunk-c", password: "the secret of trunk c", realm: "carrier.example", registers: false,
  source_networks: [($host + "/32")]}')" | jq -e .id >/dev/null || fail "the caller's trunk was not created"
# The caller reaches the SECOND node, whose siphon-sip answers the caller's challenge from this gateway. The trunk
# was written through the first node, and the second node's siphon-sip loads gateways at its own next refresh
# (up to ~10 s later); a call placed before then has its challenge refused ("the peer is no gateway with
# credentials"), the bridge fails and the caller is left with nothing: a race of this harness, not the case.
# So wait for a gateway refresh the second node logged after the trunk was written that added a gateway (a
# periodic one between the mark and the write adds nothing).
w_gateway_loaded=""
for _ in $(seq 60); do
  w_gateway_loaded="$(sip_log second | sed -n 's/.*\([0-9]\{4\}-[0-9-]*T[0-9:.]*Z\).*admin: gateway source refreshed added=[1-9].*/\1/p' |
    awk -v after="$w_caller_trunk_written" '$1 > after' | tail -n 1)"
  [ -n "$w_gateway_loaded" ] && break
  sleep 0.5
done
[ -n "$w_gateway_loaded" ] ||
  fail "the second node's siphon-sip did not load the caller's gateway within 30 s of the trunk being written"

# The consult goes out through the organisation's outbound flow: one trunk, the strict carrier's.
api_call POST /trunks/numbers "$(jq -cn --arg number "$w_caller_number" '{from: $number}')" >/dev/null ||
  fail "$w_caller_number was not added to the organisation's numbers"
w_out_flow="$(api_call POST /flows '{"name": "Calls going out to the strict carrier"}' | jq -r .id)"
api_call PUT "/flows/$w_out_flow/draft" "$(jq -cn --arg trunk "$w_trunk" '{revision: 1, flow: {
  name: "Calls going out to the strict carrier",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 20}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]}}')" | jq -e '.validation.issues == []' >/dev/null ||
  fail "the outbound flow to the strict carrier does not validate"
api_call POST "/flows/$w_out_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the outbound flow to the strict carrier was not published"
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$w_out_flow" '{flow_id: $flow}')" >/dev/null ||
  fail "the outbound flow to the strict carrier was not made the organisation's"
# The bot may hand the caller on warm to one destination: a number, reached through that flow.
api_call PUT /settings/transfer-destinations "$(jq -cn --arg number "$w_destination_number" '{
  destinations: [{name: "desk", description: "A desk outside the office", target: {number: $number},
    modes: ["cold", "warm"]}], allow_any_number: false}')" |
  jq -e '.destinations | length == 1' >/dev/null || fail "the warm transfer destination for the bot was not set"
# The bot, of this case's own: the same stub the other cases use, on a port of its own.
w_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
w_bot_id="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$w_bot_address:$w_bot_port/stream" \
  --arg secret "$w_bot_secret" '{name: "Warm transfer bot", endpoint: $endpoint, secret: $secret}')" | jq -r .id)"
[ -n "$w_bot_id" ] && [ "$w_bot_id" != null ] || fail "the voice bot of W1 was not configured"
# The caller's flow: recorded (a Record step), then the voice bot. The recording is the shape of the report.
w_flow="$(api_call POST /flows '{"name": "Recorded assistant that transfers warm"}' | jq -r .id)"
api_call PUT "/flows/$w_flow/draft" "$(jq -cn --arg bot "$w_bot_id" --arg number "$w_caller_number" '{revision: 1, flow: {
  name: "Recorded assistant that transfers warm",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to the desk if they ask.", max_secs: 90}},
    {id: "done", position: {x: 600, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 600, y: 100}, block: {type: "hang_up"}},
    {id: "no-tape", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "tape"},
    {from: "tape", port: "next", to: "talk"},
    {from: "tape", port: "failed", to: "no-tape"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the recorded warm transfer flow does not validate"
api_call POST "/flows/$w_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the recorded warm transfer flow was not published"

# The bot serves the caller's connection and the consult's, and accepts the consult. It asks the caller's own node.
w_bot="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$w_bot_address" --port "$w_bot_port" \
  --pbx "http://$second_address:$port" --secret "$w_bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 2 --consult accept \
  --transfer '[{"destination": "desk", "mode": "warm", "summary": "wants to change an order"}]')"
phone_containers+=("$w_bot")
listening=""
for _ in $(seq 40); do
  [ "$(docker logs "$w_bot" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot of W1 did not start listening"

# Both nodes' SIP and media, from before the call: every address of this run is on the loopback, so one capture
# sees both engines. Started and waited for here, so the first packet of the call is in it.
mkdir -p "$capture_directory"
chmod 0777 "$capture_directory"
chmod 0711 "$work"
sudo -n dumpcap -q -i lo -f "udp or (tcp port 5060)" -F pcap -w "$capture_file" >/dev/null 2>"$work/w1-dumpcap.txt" &
capture_started=1
for _ in $(seq 40); do
  [ -f "$capture_file" ] && break
  sleep 0.25
done
[ -f "$capture_file" ] || fail "dumpcap did not start: $(cat "$work/w1-dumpcap.txt" 2>/dev/null)"
sleep 1

w_first_engine_before="$(engine_log first | wc -l)"
w_second_engine_before="$(engine_log second | wc -l)"
w_hop_first_before="$(first logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true)"
w_hop_second_before="$(second logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true)"
w_bridge_first_before="$(sip_log first | grep -c -F "$w_bridge_text" || true)"
w_bridge_second_before="$(sip_log second | grep -c -F "$w_bridge_text" || true)"

# The caller: a plain-RTP carrier call into the SECOND node that challenges the bridge's re-INVITE with 401 and
# stays on the call 14 s after the join, which is longer than the audio streamed lasts (12 s), so each direction
# carries it whole.
w_call_id="cluster-w1-$(date +%s%N)@example.invalid"
w_caller_scenario=invite_transferred_challenged_uac.xml
[ "$w1_challenge" = 1 ] || w_caller_scenario=invite_transferred_unchallenged_uac.xml
sipp -sf "/scenarios/$w_caller_scenario" -i "$w_caller_address" -p "$w_caller_sip_port" \
  -mi "$w_caller_address" -mp "$w_caller_media_port" -s "$w_caller_number" -cid_str "$w_call_id" \
  -m 1 -timeout 150s -timeout_error "$second_address:5060" >"$work/sipp-w1.log" 2>&1 || {
  tail -n 40 "$work/sipp-w1.log" >&2
  docker logs "$w_bot" 2>&1 | tail -n 20 >&2
  docker logs "$w_carrier" 2>&1 | tail -n 20 >&2
  fail "the recorded call on the second node was not joined to the strict carrier by the bot's warm transfer"
}
timeout 60 docker wait "$w_bot" >/dev/null 2>&1 || true
docker logs "$w_bot" >"$work/w1-bot.txt" 2>&1 || true
w_seen="$(sed -n 's/^served: //p' "$work/w1-bot.txt" | jq -s -c .)"

# The signalling verdicts first: a transfer that did not happen has no media to count.
jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1 and (.[0]
  | .transfers[0].status == 200 and .transfers[0].body == {outcome: "completed"} and .closed_by_engine == true)' \
  <<<"$w_seen" >/dev/null || fail "the caller's bot was not told its warm transfer completed: $w_seen"
jq -e '[.[] | select(.consult == true)] | length == 1 and (.[0] | .brief.kind == "consult"
  and .report == {outcome: "accept"} and .report_status == 204 and .closed_by_engine == true)' \
  <<<"$w_seen" >/dev/null || fail "the consult's bot did not consult and accept on a session of its own: $w_seen"
w_record=""
for _ in $(seq 30); do
  w_record="$(api_call GET "/calls?call_id=$(uri_encoded "$w_call_id")" | jq -c '.[0] // empty')"
  [ -n "$w_record" ] && break
  sleep 1
done
[ -n "$w_record" ] || fail "the second node kept no record of the recorded warm transfer"
# Recorded: the Record step was passed on its `next` port, the call was never taken for a failed recording.
jq -e '.outcome == {outcome: "transferred", to: "desk", mode: "warm"}
  and (.trace | any(.node == "tape" and .step == "left" and .port == "next"))
  and (.trace | any(.step == "transfer" and .mode == "warm" and .verdict == "completed"))' \
  <<<"$w_record" >/dev/null || fail "the recorded warm transfer was kept as $w_record"

# The consult crossed the owner hop: the owner (the first node) placed it out through its trunk for the second
# node's call, and the caller's node, which is not the owner, did not. The second is the positive control: the
# same line on the caller's node would mean the call left from the node that took it, and nothing here crossed.
w_hop_first=$(($(first logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true) - w_hop_first_before))
w_hop_second=$(($(second logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true) - w_hop_second_before))
printf '   (the owner node placed %s consult(s) out for another node'"'"'s call, the caller'"'"'s node %s)\n' \
  "$w_hop_first" "$w_hop_second"
[ "$w_hop_first" -ge 1 ] ||
  fail "the first node, which owns the trunk, never logged placing a call out for another node's call: the consult did not cross the owner hop"
[ "$w_hop_second" = 0 ] ||
  fail "the second node, which does not own the trunk, placed the call out itself ($w_hop_second): the consult did not cross the owner hop"
# The bridge that joined the caller to the destination is the caller's node's: siphon-sip's own word for it.
w_bridge_second=$(($(sip_log second | grep -c -F "$w_bridge_text" || true) - w_bridge_second_before))
w_bridge_first=$(($(sip_log first | grep -c -F "$w_bridge_text" || true) - w_bridge_first_before))
printf '   (siphon-sip bridges: the caller'"'"'s node %s, the owner node %s)\n' "$w_bridge_second" "$w_bridge_first"
[ "$w_bridge_second" -ge 1 ] ||
  fail "the second node's siphon-sip never logged the bridge that joined the caller to the destination ($w_bridge_text)"

# Wait for the call's two sessions to report their legs: the second node's (caller to the owner's engine) and the
# owner's (the second node's engine to the strict carrier).
w_second_session=""
w_first_session=""
for _ in $(seq 60); do
  w_second_legs="$(engine_log second | tail -n +"$((w_second_engine_before + 1))")"
  w_first_legs="$(engine_log first | tail -n +"$((w_first_engine_before + 1))")"
  w_second_session="$(engine_session "$w_second_legs" "$(escaped "$w_caller_address"):$w_caller_media_port" "$(escaped "$first_media_address"):")"
  w_first_session="$(engine_session "$w_first_legs" "$(escaped "$carrier_address"):$w_carrier_media_port" "$(escaped "$second_media_address"):")"
  [ -n "$w_second_session" ] && [ -n "$w_first_session" ] && break
  sleep 1
done
stop_capture

# The capture, read by Wireshark: the engines' own counters are the engines' word for themselves.
w_tshark() {
  tshark -n -r "$capture_file" -d "udp.port==$w_caller_sip_port,sip" -d "udp.port==$w_carrier_sip_port,sip" \
    -d "udp.port==$w_caller_media_port,rtp" -d "udp.port==$w_carrier_media_port,rtp" "$@" 2>>"$work/w1-tshark-errors.txt"
}
w_join_time="$(w_tshark -Y "sip.Method == \"INVITE\" && ip.dst == $w_caller_address && udp.dstport == $w_caller_sip_port" \
  -T fields -e frame.time_epoch | tail -n 1)"
w_rtp_to_caller=0
w_rtp_from_caller=0
if [ -n "$w_join_time" ]; then
  w_rtp_to_caller="$(w_tshark -Y "rtp && ip.dst == $w_caller_address && udp.dstport == $w_caller_media_port && frame.time_epoch > $w_join_time" \
    -T fields -e frame.number | wc -l | tr -d ' ')"
  w_rtp_from_caller="$(w_tshark -Y "rtp && ip.src == $w_caller_address && udp.srcport == $w_caller_media_port && frame.time_epoch > $w_join_time" \
    -T fields -e frame.number | wc -l | tr -d ' ')"
fi

# Each engine's four counters of the join: the leg toward the caller and the leg toward the destination, in and out.
#   caller in      the caller's audio reaching the engine           (caller to destination, first half)
#   caller out     the destination's audio leaving toward the caller (destination to caller, second half)
#   dest in        the destination's audio reaching the engine
#   dest out       the caller's audio leaving toward the destination
# On the second node's engine the caller's leg is `near` and the destination's is the leg to the first node's
# engine. On the first node's the carrier is `near`: the owner's engine call is created by the consult's answer,
# so its offerer is the strict carrier, and the leg toward the second node's engine is `far` (observed on
# siphon-rtp 1.2.0: `call created ... offerer=<carrier>`, then `re-offer ... offered_by="far"` from the hop).
second_caller_in="$(leg_counter "$w_second_session" 'leg="near"' packets_in)"
second_caller_out="$(leg_counter "$w_second_session" 'leg="near"' packets_out)"
second_dest_in="$(leg_counter "$w_second_session" 'leg="far"' packets_in)"
second_dest_out="$(leg_counter "$w_second_session" 'leg="far"' packets_out)"
first_caller_in="$(leg_counter "$w_first_session" 'leg="far"' packets_in)"
first_caller_out="$(leg_counter "$w_first_session" 'leg="far"' packets_out)"
first_dest_in="$(leg_counter "$w_first_session" 'leg="near"' packets_in)"
first_dest_out="$(leg_counter "$w_first_session" 'leg="near"' packets_out)"
# The hop, as the capture has it. The caller's node answers the owner's offer in the ACK of the consult's INVITE
# (a delayed offer) with the port of the consult's own media endpoint, and the bridge then re-offers the owner
# from the endpoint of the pair it builds: the port in that re-INVITE has to be a different one, which is what
# the customer's capture showed (the owner re-offered a new port). The nodes' media windows differ in this run,
# so a port is one node's alone and cannot be read as the other's.
w_hop_invites="$(w_tshark -Y "sip.Method == \"INVITE\" && ip.src == $second_address && ip.dst == $first_address && frame contains \"X-Siphon-Cluster\"" \
  -T fields -e frame.number -e sip.Call-ID -e sdp.media)"
w_hop_call_id="$(awk -F'\t' 'NR == 1 { print $2 }' <<<"$w_hop_invites")"
w_hop_answer_port=""
w_hop_reoffer_port=""
w_reoffer_time=""
w_old_endpoint_rtp=0
w_old_endpoint_last=""
if [ -n "$w_hop_call_id" ]; then
  w_hop_answer_port="$(w_tshark -Y "sip.Method == \"ACK\" && ip.src == $second_address && ip.dst == $first_address && sip.Call-ID == \"$w_hop_call_id\" && sdp" \
    -T fields -e sdp.media | awk 'NR == 1 { print $2 }')"
  w_reoffer="$(w_tshark -Y "sip.Method == \"INVITE\" && ip.src == $second_address && ip.dst == $first_address && sip.Call-ID == \"$w_hop_call_id\" && sdp" \
    -T fields -e frame.time_epoch -e sdp.media | awk -F'\t' 'NR == 1 { print }')"
  w_reoffer_time="$(awk -F'\t' '{ print $1 }' <<<"$w_reoffer")"
  w_hop_reoffer_port="$(awk -F'\t' '{ print $2 }' <<<"$w_reoffer" | awk '{ print $2 }')"
fi
if [[ "$w_hop_answer_port" =~ ^[0-9]+$ && -n "$w_reoffer_time" ]]; then
  # The consult's old endpoint, still sending toward the owner after the owner was re-offered: the bot's and the
  # destination's audio of the consult, up to the moment that endpoint is deleted.
  w_old_endpoint_times="$(w_tshark -Y "udp && ip.src == $second_media_address && ip.dst == $first_media_address && udp.srcport == $w_hop_answer_port && frame.time_epoch > $w_reoffer_time" \
    -T fields -e frame.time_epoch)"
  w_old_endpoint_rtp="$(grep -c . <<<"$w_old_endpoint_times" || true)"
  w_old_endpoint_last="$(tail -n 1 <<<"$w_old_endpoint_times")"
fi
w_sdp_of() { # <node address>: every INVITE and every 200 carrying SDP that node sent or received, as the capture has them
  w_tshark -Y "(sip.Method == \"INVITE\" || (sip.Status-Code == 200 && sdp)) && ip.addr == $1" \
    -T fields -e frame.number -e frame.time_relative -e ip.src -e udp.srcport -e ip.dst -e udp.dstport \
    -e sip.Method -e sip.CSeq -e sdp.connection_info -e sdp.media || true
}
w_report="$(
  printf 'W1 evidence for a report (siphon-rtp: first node %s, second node %s)\n' "$w_rtp_used" "$w_rtp_used_second"
  printf 'the caller and the bot are on the second node (%s); the trunk is owned by the first (%s)\n' \
    "$second_address" "$first_address"
  printf 'packets of the join'"'"'s session per leg; every one must be %s to %s (voicemail.pcap: %s)\n' \
    "$w_minimum" "$w_maximum" "$w_expected"
  printf '  %-34s %12s %12s %12s %12s\n' "" "caller in" "caller out" "dest in" "dest out"
  printf '  %-34s %12s %12s %12s %12s\n' "second node (caller) engine" "${second_caller_in:-none}" \
    "${second_caller_out:-none}" "${second_dest_in:-none}" "${second_dest_out:-none}"
  printf '  %-34s %12s %12s %12s %12s\n' "first node (trunk owner) engine" "${first_caller_in:-none}" \
    "${first_caller_out:-none}" "${first_dest_in:-none}" "${first_dest_out:-none}"
  printf 'tshark, on the caller'"'"'s media port %s after the join (re-INVITE to it at %s): received %s RTP, sent %s\n' \
    "$w_caller_media_port" "${w_join_time:-never seen}" "$w_rtp_to_caller" "$w_rtp_from_caller"
  printf 'hop port on the second node: %s in the ACK of the consult (CSeq 1), %s in the re-INVITE at %s\n' \
    "${w_hop_answer_port:-none}" "${w_hop_reoffer_port:-none}" "${w_reoffer_time:-never seen}"
  printf 'the consult'"'"'s old endpoint (port %s) sent the owner %s packets after that re-INVITE, the last at %s\n' \
    "${w_hop_answer_port:-none}" "$w_old_endpoint_rtp" "${w_old_endpoint_last:-never}"
  printf -- '--- the join'"'"'s session, second node engine:\n%s\n' "${w_second_session:-none found}"
  printf -- '--- the join'"'"'s session, first node engine:\n%s\n' "${w_first_session:-none found}"
  for node in second first; do
    address="$(address_of "$([ "$node" = first ] && echo "$first_node" || echo "$second_node")")"
    printf -- '--- INVITEs and 200 with SDP at the %s node (%s): frame, time, from, to, method, CSeq, c=, m=\n' "$node" "$address"
    w_sdp_of "$address"
    printf -- '--- the %s node'"'"'s siphon-sip on re-INVITEs, bridges and challenges:\n' "$node"
    sip_log "$node" | grep -i -E "re-?invite|bridge|in-dialog request challenged" | tail -n 20 || true
    printf -- '--- the %s node'"'"'s engine: offers, re-offers, answers and every passthrough drop or latch line of the call:\n' "$node"
    if [ "$node" = first ]; then w_skip="$w_first_engine_before"; else w_skip="$w_second_engine_before"; fi
    engine_log "$node" | tail -n +"$((w_skip + 1))" |
      grep -E 'DEBUG passthrough drop|latch|re-offer|answer applied|call created|call finished|verb="(offer|answer|reoffer|delete)"' |
      cut -c1-420 || true
  done
)"
printf '%s\n' "$w_report" >"$work/w1-evidence.txt"
printf '%s\n' "$w_report"

# 1. The consult really carried NO SDP over the owner hop, and the capture can see SDP on that very dialog.
[ -n "$w_hop_invites" ] || w_fail "the capture holds no INVITE over the owner hop (second node to first with X-Siphon-Cluster)"
[ -z "$(awk -F'\t' 'NR == 1 { print $3 }' <<<"$w_hop_invites")" ] ||
  w_fail "the consult's INVITE over the owner hop carried SDP, so this is not the delayed offer the report has: $w_hop_invites"
# The control: the same dialog carries SDP in its 200, so an INVITE without it is the INVITE's, not the capture's.
[ -n "$(w_tshark -Y "sip.Status-Code == 200 && ip.src == $first_address && ip.dst == $second_address && sip.Call-ID == \"$w_hop_call_id\" && sdp" \
  -T fields -e sdp.media)" ] ||
  w_fail "the owner hop's 200 carries no SDP either, so the capture cannot tell a delayed offer from a missing body"

# 1a. With two addresses per node, the SDP the caller's node writes names the MEDIA address while its SIP is
# signalled from the other: the shape this variant exists to give.
if [ -n "$two_addresses" ]; then
  [ "$(w_tshark -Y "sip.Method == \"ACK\" && ip.src == $second_address && ip.dst == $first_address && sip.Call-ID == \"$w_hop_call_id\" && sdp" \
    -T fields -e sdp.connection_info | awk 'NR == 1 { print $3 }')" = "$second_media_address" ] ||
    w_fail "the caller's node does not name its media address $second_media_address in the SDP of the hop's ACK, though it signals from $second_address"
fi
# 1b. The caller's node moved the consult's hop endpoint at the bridge, as the customer's did: the port it
# re-offers the owner from is not the one it answered the owner with, and the consult's old endpoint went on
# sending toward the owner for a while after the re-offer (at least 10 packets, 200 ms of 20 ms audio): the
# window in which the old endpoint and the new one are both sending at the owner, which the 401 beside the
# bridge's re-INVITE holds open.
[[ "$w_hop_answer_port" =~ ^[0-9]+$ ]] || w_fail "the capture holds no ACK with SDP for the consult's INVITE over the hop"
[[ "$w_hop_reoffer_port" =~ ^[0-9]+$ ]] || w_fail "the capture holds no re-INVITE with SDP from the second node over the hop"
[ "$w_hop_answer_port" != "$w_hop_reoffer_port" ] ||
  w_fail "the hop endpoint did not move at the bridge: port $w_hop_answer_port in the ACK and in the re-INVITE"
[ "$w1_challenge" = 0 ] || [ "$w_old_endpoint_rtp" -ge 10 ] ||
  w_fail "the consult's old endpoint sent the owner only $w_old_endpoint_rtp packets after the re-offer: the window of two senders is not there"

# 2. Media in all four directions on both engines, near the audio streamed.
for counter in second_caller_in second_caller_out second_dest_in second_dest_out \
  first_caller_in first_caller_out first_dest_in first_dest_out; do
  value="${!counter}"
  [[ "$value" =~ ^[0-9]+$ ]] || w_fail "no $counter on the engine's leg lines of the join's session"
  [ "$value" -ge "$w_minimum" ] && [ "$value" -le "$w_maximum" ] ||
    w_fail "$counter is $value, not $w_minimum to $w_maximum packets: the join does not carry audio both ways on both engines"
done
# 3. And the caller really hears the destination: tshark at the caller's own media port, after the join. The
# control beside it: the capture saw the caller send, so a count of nothing is the destination's silence.
[ -n "$w_join_time" ] || w_fail "the capture holds no re-INVITE to the caller, so there is no join to count after"
[ "$w_rtp_from_caller" -ge "$w_minimum" ] ||
  w_fail "the capture saw the caller send only $w_rtp_from_caller RTP packets after the join (the control for the count below)"
[ "$w_rtp_to_caller" -ge "$w_minimum" ] && [ "$w_rtp_to_caller" -le "$w_maximum" ] ||
  w_fail "the caller received $w_rtp_to_caller RTP packets after the join, not $w_minimum to $w_maximum: the destination is not heard"

# ── W2: the same warm transfer, but the caller's bridge is REFUSED ─────────────────────────────────────────────
#
# The bridge verb's reply is only the local action; the caller's carrier can still refuse the re-INVITE, and
# siphon-sip then reports BridgeFailed with both legs as they were. Here the caller is a carrier at an address
# whose trunk has NO credential, so siphon-sip cannot answer the 401 and does not retry. siphon-pbx must settle
# the transfer on that outcome and not on the verb's reply: the bot hears "failed" with a reason (never
# "completed"), the destination is hung up, and the caller is given back to the bot. Nothing here is loosened:
# a missing BYE at the destination, a bot told completed, or a caller the bot cannot hear is the finding.
step "W2: a warm transfer whose bridge the caller's carrier refuses fails, hangs the destination up and gives the caller back to the bot"
w2_caller_address="$first_prefix.7"
w2_caller_sip_port=5403
w2_caller_media_port=6402
w2_carrier_messages=/tmp/w2-carrier-messages.log
# The strict carrier of W1 expects a re-INVITE this case never sends: replaced by one that requires the BYE.
docker rm --force "$w_carrier" >/dev/null 2>&1 || true
w2_carrier="$(sipp_detached -sf /scenarios/carrier_consult_hung_up_uas.xml -i "$carrier_address" -p "$w_carrier_sip_port" \
  -mi "$carrier_address" -mp "$w_carrier_media_port" -aa -m 100000 -timeout 3000s \
  -trace_msg -message_file "$w2_carrier_messages")"
# The caller's trunk: a gateway the caller is identified by, with no digest credential.
# Taken before the write, for the reason W1 gives. Any refresh after it counts here, not only one that added a
# gateway: an inbound trunk that identifies its caller by address alone adds none to the other node (its refresh
# reads added=0), so W1's stricter match would never be met.
w2_caller_trunk_written="$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)"
api_call POST /trunks "$(jq -cn --arg host "$w2_caller_address" --argjson port "$w2_caller_sip_port" '{
  name: "Carrier D", direction: "inbound", host: $host, port: $port, transport: "udp", authentication: "ip",
  source_networks: [($host + "/32")]}')" | jq -e .id >/dev/null || fail "W2's caller trunk was not created"
w2_gateway_loaded=""
for _ in $(seq 60); do
  w2_gateway_loaded="$(sip_log second | sed -n 's/.*\([0-9]\{4\}-[0-9-]*T[0-9:.]*Z\).*admin: gateway source refreshed.*/\1/p' |
    awk -v after="$w2_caller_trunk_written" '$1 > after' | tail -n 1)"
  [ -n "$w2_gateway_loaded" ] && break
  sleep 0.5
done
[ -n "$w2_gateway_loaded" ] ||
  fail "the second node's siphon-sip did not load W2's caller gateway within 30 s of the trunk being written"
# The bot of W1's port again, one more call: the caller's connection, the consult's, and the caller given back.
w2_bot="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$w_bot_address" --port "$w_bot_port" \
  --pbx "http://$second_address:$port" --secret "$w_bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 3 --consult accept \
  --transfer '[{"destination": "desk", "mode": "warm", "summary": "wants to change an order"}]')"
phone_containers+=("$w2_bot")
listening=""
for _ in $(seq 40); do
  [ "$(docker logs "$w2_bot" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot of W2 did not start listening"
sudo -n dumpcap -q -i lo -f "udp" -F pcap -w "$w2_capture_file" >/dev/null 2>"$work/w2-dumpcap.txt" &
w2_capture_started=1
for _ in $(seq 40); do
  [ -f "$w2_capture_file" ] && break
  sleep 0.25
done
[ -f "$w2_capture_file" ] || fail "dumpcap did not start for W2: $(cat "$work/w2-dumpcap.txt" 2>/dev/null)"
sleep 1
w2_call_id="cluster-w2-$(date +%s%N)@example.invalid"
# -aa: the caller is a gateway, which siphon-sip probes with OPTIONS; unanswered, SIPp takes the probe as an
# unexpected message and aborts the call before the bridge ever reaches it.
sipp -sf /scenarios/invite_transferred_refused_uac.xml -i "$w2_caller_address" -p "$w2_caller_sip_port" \
  -mi "$w2_caller_address" -mp "$w2_caller_media_port" -s "$w_caller_number" -cid_str "$w2_call_id" -aa \
  -m 1 -timeout 150s -timeout_error "$second_address:5060" >"$work/sipp-w2.log" 2>&1 || {
  tail -n 40 "$work/sipp-w2.log" >&2
  docker logs "$w2_bot" 2>&1 | tail -n 20 >&2
  docker logs "$w2_carrier" 2>&1 | tail -n 20 >&2
  fail "W2's caller did not stay up through the refused bridge and get the flow's BYE on its own dialog"
}
timeout 60 docker wait "$w2_bot" >/dev/null 2>&1 || true
docker logs "$w2_bot" >"$work/w2-bot.txt" 2>&1 || true
w2_seen="$(sed -n 's/^served: //p' "$work/w2-bot.txt" | jq -s -c .)"
# The bot was told the transfer FAILED, with a reason that says why: not completed, and not silence.
jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1 and (.[0]
  | .transfers[0].status == 200 and .transfers[0].body.outcome == "failed"
  and ((.transfers[0].body.reason // "") | length > 0) and .given_back == true)' \
  <<<"$w2_seen" >/dev/null || fail "the caller's bot was not told its warm transfer failed with a reason: $w2_seen"
# Back with the bot on the same session (the positive control beside the failure above): the bot was attached
# again and finished, and the caller HEARS it. The direction asserted is engine to caller, not caller to bot,
# and that is SIPp's doing, not a loosening: SIPp re-aims its RTP at the SDP of any INVITE it receives, the
# re-INVITE it refused with 401 included, so after the refusal the test caller sends to the bridge's port the
# engine has already deleted. A real party that refuses an offer keeps its old session (RFC 3261 14.2).
jq -e '[.[] | select(.reattached == true)] | length == 1 and (.[0] | .audio_frames_out > 25
  and .report == {outcome: "finished"} and .report_status == 204)' <<<"$w2_seen" >/dev/null ||
  fail "the caller was not given back to the bot after the refused bridge: $w2_seen"
stop_w2_capture
w2_refused_at="$(sip_log second | sed -n 's/.*\([0-9]\{4\}-[0-9-]*T[0-9:.]*Z\).*B2BUA bridge: failed.*/\1/p' | tail -n 1)"
[ -n "$w2_refused_at" ] || fail "the second node's siphon-sip logged no refused bridge for W2"
w2_refused_epoch="$(date -u -d "$w2_refused_at" +%s.%N)"
w2_heard="$(tshark -n -r "$w2_capture_file" -Y "ip.dst == $w2_caller_address && udp.dstport == $w2_caller_media_port \
  && frame.time_epoch > $w2_refused_epoch" -T fields -e frame.number 2>"$work/w2-tshark-errors.txt" | wc -l | tr -d ' ')"
printf '   (W2: %s RTP packets reached the caller after the bridge was refused at %s)\n' "$w2_heard" "$w2_refused_at"
[ "$w2_heard" -gt 25 ] ||
  fail "the caller heard nothing after the refused bridge gave it back to the bot ($w2_heard packets)"
# The destination was hung up: its scenario requires the BYE, and its own message log has it.
w2_bye=""
for _ in $(seq 30); do
  docker cp "$w2_carrier:$w2_carrier_messages" "$work/w2-carrier-messages.log" >/dev/null 2>&1 || true
  w2_bye="$(grep -c '^BYE sip:' "$work/w2-carrier-messages.log" 2>/dev/null || true)"
  [ "${w2_bye:-0}" -ge 1 ] && break
  sleep 1
done
[ "${w2_bye:-0}" -ge 1 ] || fail "the destination of the refused bridge was never sent a BYE, so it was left up with nobody"
# The call is over, not stuck: its record was kept, the transfer is on it as failed and never as completed.
w2_record=""
for _ in $(seq 30); do
  w2_record="$(api_call GET "/calls?call_id=$(uri_encoded "$w2_call_id")" | jq -c '.[0] // empty')"
  [ -n "$w2_record" ] && break
  sleep 1
done
[ -n "$w2_record" ] || fail "the second node kept no record of the call whose bridge was refused"
jq -e '(.trace | any(.step == "transfer" and .mode == "warm" and .verdict == "failed"))
  and (.trace | any(.step == "transfer" and .verdict == "completed") | not)' <<<"$w2_record" >/dev/null ||
  fail "the call whose bridge was refused was kept as $w2_record"
# And the second node says why, in its own log: the refused bridge, with siphon-sip's stage and status.
second logs --no-color siphon-pbx | grep -F "the caller could not be joined to the destination that took the call" >/dev/null ||
  fail "the second node did not log the refused bridge that failed the transfer"
docker rm --force "$w2_carrier" >/dev/null 2>&1 || true
step "W2: passed"

# ── W3: a voice bot's COLD transfer out through the other node's trunk, five times (siphon-rtp #654) ───────────
#
# The caller and the bot are on the second node, the trunk is the first node's (outbound_via_owner), so the
# transfer's leg is placed over the owner hop and the first node's engine anchors the carrier. During the
# transfer a short-lived engine leg of the second node sends a few packets to the owner's engine from one port,
# then a re-offer moves the second node's side to another. When that re-offer reached the owner's engine BEFORE
# the first packet from the old port, siphon-rtp (before 1.5.0) latched the far leg onto the superseded port: it
# dropped everything from the new one and sent its audio to the old one. The ordering is a race, so the call is
# placed five times, and each is held to its own numbers: the owner's far leg must receive and send, and drop at
# most a tenth of what it received (in the good order about a dozen packets are dropped, in the bad one nearly
# all of them). The order itself is read from the owner's engine log and counted: a run in which no call had the
# bad order passes, but says so, because then it did not exercise the fault.
step "W3: a bot's cold transfer to a number out through the other node's trunk, five calls; the owner's far leg must not latch a superseded port"
w3_calls=5
w3_number="+15550162"
# An inbound number must be one of the organisation's, or the flow claiming it does not validate (NumberNotOwned).
api_call POST /trunks/numbers "$(jq -cn --arg number "$w3_number" '{from: $number}')" >/dev/null ||
  fail "$w3_number was not added to the organisation's numbers"
w3_minimum=50
w3_summary_lines=""
# w3_fail <what>: the per-call numbers so far, then the failure.
w3_fail() {
  printf '%s\n' "$w3_summary_lines" >&2
  fail "$*"
}
# The strict carrier again (W2 removed it): one instance per call on the trunk's port.
w3_carrier="$(sipp_detached -sf /scenarios/carrier_strict_media_uas.xml -i "$carrier_address" -p "$w_carrier_sip_port" \
  -mi "$carrier_address" -mp "$w_carrier_media_port" -aa -m 100000 -timeout 3000s)"
# The caller's flow: the voice bot, and nothing before it. The bot may hand the caller on cold to "desk" (W1 set
# that destination for both modes), which is a number reached through W1's outbound flow and the strict carrier.
w3_flow="$(api_call POST /flows '{"name": "Assistant that transfers cold"}' | jq -r .id)"
api_call PUT "/flows/$w3_flow/draft" "$(jq -cn --arg bot "$w_bot_id" --arg number "$w3_number" '{revision: 1, flow: {
  name: "Assistant that transfers cold",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to the desk if they ask.", max_secs: 90}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]}}')" > "$work/w3-draft.json"
jq -e '.validation.issues == []' "$work/w3-draft.json" >/dev/null ||
  fail "the cold transfer flow does not validate: $(jq -c '.validation.issues' "$work/w3-draft.json")"
api_call POST "/flows/$w3_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the cold transfer flow was not published"

sudo -n dumpcap -q -i lo -f "udp" -F pcap -w "$w3_capture_file" >/dev/null 2>"$work/w3-dumpcap.txt" &
w3_capture_started=1
for _ in $(seq 40); do
  [ -f "$w3_capture_file" ] && break
  sleep 0.25
done
[ -f "$w3_capture_file" ] || fail "dumpcap did not start for W3: $(cat "$work/w3-dumpcap.txt" 2>/dev/null)"
sleep 1

w3_ordered=0
w3_unobserved=0
w3_drops=""
w3_windows=()
for repeat in $(seq "$w3_calls"); do
  w3_bot="$(docker run --detach --network host --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$w_bot_address" --port "$w_bot_port" \
    --pbx "http://$second_address:$port" --secret "$w_bot_secret" \
    --finish --listen-secs 2 --linger-secs 1 --calls 1 \
    --transfer '[{"destination": "desk", "mode": "cold", "summary": "wants to change an order"}]')"
  phone_containers+=("$w3_bot")
  listening=""
  for _ in $(seq 40); do
    [ "$(docker logs "$w3_bot" 2>&1 | grep -c "is listening on" || true)" -ge 1 ] && listening=1 && break
    sleep 0.25
  done
  [ -n "$listening" ] || w3_fail "the stub bot of W3 call $repeat did not start listening"

  w3_first_engine_before="$(engine_log first | wc -l)"
  w3_second_engine_before="$(engine_log second | wc -l)"
  w3_hop_first_before="$(first logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true)"
  w3_hop_second_before="$(second logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true)"

  # A carrier call into the SECOND node: the bot answers, asks for the cold transfer, and the caller is moved
  # onto the carrier (the scenario answers the re-INVITE that moves it) and ends the call 4 s later.
  w3_call_id="cluster-w3-$repeat-$(date +%s%N)@example.invalid"
  w3_started="$(date +%s.%N)"
  sipp -sf /scenarios/invite_transferred_uac.xml -i "$w_caller_address" -p "$w_caller_sip_port" \
    -mi "$w_caller_address" -mp "$w_caller_media_port" -s "$w3_number" -cid_str "$w3_call_id" -aa \
    -m 1 -timeout 150s -timeout_error "$second_address:5060" >"$work/sipp-w3-$repeat.log" 2>&1 || {
    tail -n 40 "$work/sipp-w3-$repeat.log" >&2
    docker logs "$w3_bot" 2>&1 | tail -n 20 >&2
    docker logs "$w3_carrier" 2>&1 | tail -n 20 >&2
    w3_fail "W3 call $repeat: the caller was not moved onto the strict carrier by the bot's cold transfer"
  }
  w3_ended="$(date +%s.%N)"
  w3_windows+=("$w3_started $w3_ended")
  timeout 60 docker wait "$w3_bot" >/dev/null 2>&1 || true
  docker logs "$w3_bot" >"$work/w3-bot-$repeat.txt" 2>&1 || true
  w3_seen="$(sed -n 's/^served: //p' "$work/w3-bot-$repeat.txt" | jq -s -c .)"
  jq -e 'length == 1 and (.[0] | .transfers[0].status == 200 and .transfers[0].body.outcome == "completed"
    and .closed_by_engine == true)' <<<"$w3_seen" >/dev/null ||
    w3_fail "W3 call $repeat: the bot was not told its cold transfer completed: $w3_seen"
  w3_record=""
  for _ in $(seq 30); do
    w3_record="$(api_call GET "/calls?call_id=$(uri_encoded "$w3_call_id")" | jq -c '.[0] // empty')"
    [ -n "$w3_record" ] && break
    sleep 1
  done
  [ -n "$w3_record" ] || w3_fail "W3 call $repeat: the second node kept no record of the call"
  jq -e '.outcome == {outcome: "transferred", to: "desk", mode: "cold"}
    and (.trace | any(.step == "transfer" and .mode == "cold" and .verdict == "completed"))' \
    <<<"$w3_record" >/dev/null || w3_fail "W3 call $repeat: the call was kept as $w3_record"
  # The transfer crossed the owner hop: placed out by the first node, never by the caller's.
  w3_hop_first=$(($(first logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true) - w3_hop_first_before))
  w3_hop_second=$(($(second logs --no-color siphon-pbx | grep -c -F "$w_hop_text" || true) - w3_hop_second_before))
  [ "$w3_hop_first" -ge 1 ] ||
    w3_fail "W3 call $repeat: the first node, which owns the trunk, never logged placing a call out for another node's call"
  [ "$w3_hop_second" = 0 ] ||
    w3_fail "W3 call $repeat: the second node, which does not own the trunk, placed the call out itself ($w3_hop_second)"

  # This call's two sessions: the second node's (caller to the owner's engine) and the owner's (the second
  # node's engine to the carrier), each once its far leg has reported its summary.
  w3_second_session=""
  w3_first_session=""
  w3_far_in=""
  w3_far_dropped=""
  for _ in $(seq 60); do
    w3_first_legs="$(engine_log first | tail -n +"$((w3_first_engine_before + 1))")"
    w3_second_legs="$(engine_log second | tail -n +"$((w3_second_engine_before + 1))")"
    w3_second_session="$(engine_session "$w3_second_legs" "$(escaped "$w_caller_address"):$w_caller_media_port" "$(escaped "$first_media_address"):")"
    w3_first_session="$(engine_session "$w3_first_legs" "$(escaped "$carrier_address"):$w_carrier_media_port" "$(escaped "$second_media_address"):")"
    w3_far_in="$(leg_counter "$w3_first_session" 'leg="far"' packets_in)"
    w3_far_dropped="$(leg_counter "$w3_first_session" 'leg="far"' packets_dropped)"
    [ -n "$w3_second_session" ] && [ -n "$w3_far_in" ] && [ -n "$w3_far_dropped" ] && break
    sleep 1
  done
  [ -n "$w3_first_session" ] ||
    w3_fail "W3 call $repeat: the first node's engine reported no session between the carrier and the second node's engine"
  [ -n "$w3_second_session" ] ||
    w3_fail "W3 call $repeat: the second node's engine reported no session between the caller and the first node's engine"
  w3_far_out="$(leg_counter "$w3_first_session" 'leg="far"' packets_out)"
  for counter in w3_far_in w3_far_out w3_far_dropped; do
    [[ "${!counter}" =~ ^[0-9]+$ ]] || w3_fail "W3 call $repeat: no $counter on the owner's far leg line: $w3_first_session"
  done
  w3_drop_text="$w3_far_dropped/$w3_far_in"
  w3_drops="$w3_drops $w3_drop_text"

  # The order the fault needs: the re-offer of the far leg logged before that leg's first packet ("media started").
  w3_id="$(printf '%s\n' "$w3_first_session" | grep -o 'call_id=[^ ]*' | sed -n '1p')"
  w3_reoffer_line="$(printf '%s\n' "$w3_first_legs" | grep -n -F -- "$w3_id " | grep -F 're-offer' |
    grep -F 'offered_by="far"' | sed -n '1s/:.*//p' || true)"
  w3_started_line="$(printf '%s\n' "$w3_first_legs" | grep -n -F -- "$w3_id " | grep -F 'media started' |
    grep -F 'leg=Far' | sed -n '1s/:.*//p' || true)"
  if [[ "$w3_reoffer_line" =~ ^[0-9]+$ && "$w3_started_line" =~ ^[0-9]+$ ]]; then
    if [ "$w3_reoffer_line" -lt "$w3_started_line" ]; then
      w3_order="re-offer BEFORE media started (the order of the fault)"
      w3_ordered=$((w3_ordered + 1))
    else
      w3_order="media started before the re-offer"
    fi
  else
    w3_order="order not observed (re-offer line ${w3_reoffer_line:-absent}, media started line ${w3_started_line:-absent})"
    w3_unobserved=$((w3_unobserved + 1))
  fi
  w3_summary_lines="$w3_summary_lines
W3 call $repeat ($w3_id): far leg in $w3_far_in out $w3_far_out dropped $w3_far_dropped; $w3_order"
  printf '   (W3 call %s: owner far leg in %s, out %s, dropped %s; %s)\n' \
    "$repeat" "$w3_far_in" "$w3_far_out" "$w3_far_dropped" "$w3_order"
  [ "$w3_far_in" -gt 0 ] || w3_fail "W3 call $repeat: the owner's far leg received nothing"
  [ "$w3_far_out" -gt 0 ] || w3_fail "W3 call $repeat: the owner's far leg sent nothing"
  [ $((w3_far_dropped * 10)) -le "$w3_far_in" ] ||
    w3_fail "W3 call $repeat: the owner's far leg dropped $w3_far_dropped of the $w3_far_in packets it received, more than a tenth: it latched a superseded port (siphon-rtp #654)"

  # Audio both ways on the legs of both engines, the way W1 counts: the owner's carrier leg is `near` and the
  # hop `far`; on the caller's node the caller is `near` and the hop `far`.
  for check in "second_caller_in second near packets_in" "second_caller_out second near packets_out" \
    "second_hop_in second far packets_in" "second_hop_out second far packets_out" \
    "first_carrier_in first near packets_in" "first_carrier_out first near packets_out"; do
    read -r label node leg counter <<<"$check"
    if [ "$node" = second ]; then session="$w3_second_session"; else session="$w3_first_session"; fi
    value="$(leg_counter "$session" "leg=\"$leg\"" "$counter")"
    [[ "$value" =~ ^[0-9]+$ ]] || w3_fail "W3 call $repeat: no $label on the engine's leg lines of the call's session"
    [ "$value" -ge "$w3_minimum" ] ||
      w3_fail "W3 call $repeat: $label is $value, under $w3_minimum packets: the call does not carry audio both ways"
  done
  docker rm --force "$w3_bot" >/dev/null 2>&1 || true
done
stop_w3_capture
docker rm --force "$w3_carrier" >/dev/null 2>&1 || true

# What Wireshark saw of each call, from the capture: the carrier received RTP, and the caller heard it after
# the join (the control beside it: the caller sent audio too, so silence is the carrier's, not the capture's).
w3_tshark() {
  tshark -n -r "$w3_capture_file" -d "udp.port==$w_caller_sip_port,sip" -d "udp.port==$w_carrier_sip_port,sip" \
    -d "udp.port==$w_caller_media_port,rtp" -d "udp.port==$w_carrier_media_port,rtp" "$@" 2>>"$work/w3-tshark-errors.txt"
}
for repeat in $(seq "$w3_calls"); do
  read -r window_start window_end <<<"${w3_windows[$((repeat - 1))]}"
  within="frame.time_epoch >= $window_start && frame.time_epoch <= $window_end"
  join_time="$(w3_tshark -Y "sip.Method == \"INVITE\" && ip.dst == $w_caller_address && udp.dstport == $w_caller_sip_port && $within" \
    -T fields -e frame.time_epoch | tail -n 1)"
  [ -n "$join_time" ] || w3_fail "W3 call $repeat: the capture holds no re-INVITE to the caller, so there is no join to count after"
  to_carrier="$(w3_tshark -Y "rtp && ip.dst == $carrier_address && udp.dstport == $w_carrier_media_port && $within" \
    -T fields -e frame.number | wc -l | tr -d ' ')"
  to_caller="$(w3_tshark -Y "rtp && ip.dst == $w_caller_address && udp.dstport == $w_caller_media_port && frame.time_epoch > $join_time && frame.time_epoch <= $window_end" \
    -T fields -e frame.number | wc -l | tr -d ' ')"
  from_caller="$(w3_tshark -Y "rtp && ip.src == $w_caller_address && udp.srcport == $w_caller_media_port && frame.time_epoch > $join_time && frame.time_epoch <= $window_end" \
    -T fields -e frame.number | wc -l | tr -d ' ')"
  printf '   (W3 call %s, tshark: the carrier received %s RTP; after the join the caller received %s and sent %s)\n' \
    "$repeat" "$to_carrier" "$to_caller" "$from_caller"
  [ "$from_caller" -ge "$w3_minimum" ] ||
    w3_fail "W3 call $repeat: the capture saw the caller send only $from_caller RTP packets after the join (the control for the counts around it)"
  [ "$to_carrier" -ge "$w3_minimum" ] ||
    w3_fail "W3 call $repeat: the carrier received only $to_carrier RTP packets: the caller is not heard by the destination"
  [ "$to_caller" -ge "$w3_minimum" ] ||
    w3_fail "W3 call $repeat: the caller received only $to_caller RTP packets after the join: the destination is not heard"
done

printf 'W3: %s transfers, re-offer before first packet in %s of %s, far-leg drops/in:%s\n' \
  "$w3_calls" "$w3_ordered" "$w3_calls" "$w3_drops"
if [ "$w3_ordered" = 0 ]; then
  printf '!!! W3: THE ORDERING siphon-rtp #654 NEEDS (the re-offer reaching the owner'"'"'s engine before the far leg'"'"'s first packet) WAS NOT HIT IN THIS RUN (%s of %s calls had no readable order). THIS PASS DOES NOT PROVE THE FIX.\n' \
    "$w3_unobserved" "$w3_calls"
fi
step "W3: passed"

# Put back what the later steps ran with: the first outbound flow, and the strict carrier's trunk stops registering.
if [ -n "${out_flow:-}" ]; then
  api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$out_flow" '{flow_id: $flow}')" >/dev/null ||
    fail "the organisation's outbound flow was not put back"
fi
api_call PUT "/trunks/$w_trunk" "$(jq -cn --arg host "$carrier_address" --argjson port "$w_carrier_sip_port" \
  --argjson interval "$registration_interval" '{
  name: "Carrier W", direction: "both", host: $host, port: $port, transport: "udp",
  authentication: "digest", username: "trunk-w", realm: "carrier.example", registers: false,
  registration_interval_secs: $interval, source_networks: []}')" | jq -e '.registers == false' >/dev/null ||
  fail "the strict carrier's trunk was not set to stop registering"
docker rm --force "$w_carrier" >/dev/null 2>&1 || true

step "a warm transfer to a number through another node's trunk carries audio both ways on both engines: passed"
if [ -n "$only" ]; then
  queue_owner_killed
  exit 0
fi

# ── T1: a siphon-sip killed outright clears the trunk binding it left, when it restarts ──────────────────

if [ "$registrar_mode" = valkey ]; then
  step "T1: the second node's siphon-sip killed outright and restarted; its trunk binding is cleared on the carrier"
  # What siphon-sip does (1.18.0, the token since 1.19.1): with the registrar in the Valkey each granted trunk
  # binding is recorded (`siphon:registrant:<instance>:<aor>`, no credential), its Contact carrying the node's
  # rnode token. After a restart, once the trunk source has been read, every recorded binding with its own
  # token that no live entry owns gets an `Expires: 0` REGISTER on its Call-ID and Contact with a higher CSeq,
  # and the carrier's challenge to it is answered from `registrant.http.lookup_url`.
  # The trunk that moved in A3, by its index, not "the second node's first trunk": W1's trunk, pinned to the first
  # node, makes the balancer hand the second node another of the three while W1 runs, so by now the second node
  # can own two of them, and only the one that moved in A3 has both nodes' rnode tokens recorded.
  trunk_index="$moved"
  [ "$(estate | awk -v wanted="$trunk_index" '$1 == wanted { print $2 }')" = "$second_node" ] || {
    estate >&2
    fail "the second node no longer owns trunk $trunk_index, the one that moved to it in A3"
  }
  trunk_id="$(api_call GET /trunks | jq -r --arg name "Carrier $trunk_index" '.[] | select(.name == $name) | .id')"
  [ -n "$trunk_id" ] && [ "$trunk_id" != null ] || fail "carrier $trunk_index's trunk has no id"
  carrier="${registrar_containers[$((trunk_index - 1))]}"
  record_pattern="siphon:registrant:$second_node:*trunk-$trunk_index@*"
  # carrier_registers <skip>: the REGISTERs the second node sent this carrier after its first <skip> log
  # lines, one "<expires> <digest> <call-id> <cseq>" each.
  carrier_registers() {
    docker logs "$carrier" 2>&1 | tail -n "+$(($1 + 1))" | sed -n \
      "s/^register .* expires=\([0-9]*\) digest=\([a-z]*\) .* call_id=\([^ ]*\) cseq=\([0-9]*\) REGISTER source=$second_address .*/\1 \2 \3 \4/p"
  }

  # The positive controls, before anything is killed: the carrier holds the trunk's contact from the second
  # node, which last registered it on one Call-ID, and siphon-sip recorded that binding in the Valkey.
  held_from=""
  for _ in $(seq 60); do
    held_from="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$trunk_index.json" 2>/dev/null || true)"
    [ "$held_from" = "$second_address" ] && break
    sleep 1
  done
  [ "$held_from" = "$second_address" ] ||
    fail "carrier $trunk_index does not hold the trunk from the second node alone (got: $held_from)"
  recorded=""
  for _ in $(seq 60); do
    recorded="$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)"
    [ -n "$recorded" ] && break
    sleep 1
  done
  [ -n "$recorded" ] || fail "no binding record under siphon:registrant:$second_node: for carrier $trunk_index: $(valkey_cli --scan --pattern 'siphon:registrant:*')"
  printf '   (record: %s)\n' "$recorded"
  [ "$(valkey_cli hexists "$recorded" password 2>/dev/null || true)" = 0 ] ||
    fail "the binding record holds a password"
  # The token is the node's, computed over the node id siphon-pbx rendered as siphon-sip's server.instance_id:
  # a token that matches proves on the wire that each node's siphon-sip runs as its own node, which is what
  # keeps the clean-up from claiming another node's binding. Both nodes, for the trunk that moved in A3.
  record_aor="${recorded#"siphon:registrant:$second_node:"}"
  [ "$trunk_index" = "$moved" ] || fail "T1's trunk $trunk_index is not the one that moved in A3 ($moved)"
  for node in first second; do
    node_id_var="${node}_node" token_var="moved_${node}_token"
    want="$(expected_rnode "${!node_id_var}" "$record_aor")"
    [ "${!token_var}" = "$want" ] ||
      fail "the $node node's rnode ${!token_var} is not FNV-1a of its node id ${!node_id_var} and $record_aor ($want)"
  done
  printf '   (rnode for %s: %s on %s, %s on %s)\n' "$record_aor" "$moved_first_token" "$first_node" \
    "$moved_second_token" "$second_node"
  record_fields="$(valkey_cli hgetall "$recorded")"
  [ "$(rnode_of "$(grep -i -m 1 'rnode=' <<<"$record_fields" || true)")" = "$moved_second_token" ] ||
    fail "the binding record does not hold the second node's tokened Contact: $record_fields"
  held_contact="$(jq -r '.bindings[0].contact' "$work/registrars/$trunk_index.json")"
  [ "$(rnode_of "$held_contact")" = "$moved_second_token" ] ||
    fail "carrier $trunk_index holds $held_contact, not the second node's tokened Contact"

  step "T1a: the carrier calls the tokened Contact; the owning node rings its own phone, and the other node's over a hop"
  # What a carrier does with a registration: it sends the trunk's calls to the Contact it holds, its rnode
  # parameter included, with the called number as the user part. Once to a number ringing 202, on the node
  # that owns the trunk; once to a number ringing 201, on the other node, so the call crosses a cluster hop.
  register "$first_address" 201 "$password_201" 5071
  register "$second_address" 202 "$password_202" 5081
  contact_target="${held_contact#*@}"
  contact_target="${contact_target%%;*}"
  contact_call() { # <number> <extension> <phone address> <phone port> <phone media port> <what it proves>
    api_call POST /trunks/numbers "$(jq -cn --arg number "$1" '{from: $number}')" >/dev/null ||
      fail "$1 was not added to the organisation's numbers"
    local flow_id call_id phone
    flow_id="$(api_call POST /flows "$(jq -cn --arg number "$1" '{name: ("Contact " + $number)}')" | jq -r .id)"
    api_call PUT "/flows/$flow_id/draft" "$(jq -cn --arg number "$1" --arg extension "$2" '{revision: 1, flow: {
      name: ("Contact " + $number),
      nodes: [
        {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
        {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension", extension: $extension, timeout_secs: 30}},
        {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
      ],
      edges: [
        {from: "inbound", port: "next", to: "desk"},
        {from: "desk", port: "no_answer", to: "bye"},
        {from: "desk", port: "busy", to: "bye"},
        {from: "desk", port: "unavailable", to: "bye"}
      ]}}')" | jq -e '.validation.issues == []' >/dev/null || fail "the flow for $1 does not validate"
    api_call POST "/flows/$flow_id/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
      fail "the flow for $1 was not published"
    phone="$(sipp_detached -sf /scenarios/phone_answers_uas.xml \
      -i "$3" -p "$4" -mi "$3" -mp "$5" -m 1 -timeout 120s)"
    call_id="cluster-contact-$1-$(date +%s%N)@example.invalid"
    sipp -sf /scenarios/invite_contact_answered_uac.xml -i "$carrier_address" -p 5099 \
      -mi "$carrier_address" -mp 6099 -s "$1" -key request_uri "sip:$1@${held_contact#*@}" \
      -trace_msg -message_file /dev/stderr \
      -cid_str "$call_id" -m 1 -timeout 60s -timeout_error "$contact_target" >"$work/sipp-contact-$1.log" 2>&1 || {
      tail -n 40 "$work/sipp-contact-$1.log" >&2
      sip_log second | tail -n 30 >&2
      fail "the carrier's call to the tokened Contact (sip:$1@${held_contact#*@}) was not answered"
    }
    local status
    status="$(timeout 60 docker wait "$phone" 2>/dev/null || echo "did not finish")"
    [ "$status" = 0 ] || {
      # Everything the ladder went through, from both ends and both nodes: the caller's own view, then each
      # node's siphon-sip and siphon-pbx on this Call-ID.
      printf -- '--- the carrier (caller):\n' >&2
      cat "$work/sipp-contact-$1.log" >&2 || true
      printf -- '--- the phone:\n' >&2
      docker logs "$phone" 2>&1 | tail -n 40 >&2 || true
      for node in first second; do
        printf -- '--- the %s node, Call-ID %s:\n' "$node" "$call_id" >&2
        sip_log "$node" | grep -F -e "$call_id" -e "$1" | tail -n 40 >&2 || true
        "$node" logs --no-color siphon-pbx | grep -F -e "$call_id" -e "$1" | tail -n 40 >&2 || true
      done
      fail "a phone failed its own checks (exit: $status): $6"
    }
  }
  first_hops_before="$(metric first "$first_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
  [ -n "$first_hops_before" ] || fail "the first node serves no hop counter"
  contact_call +15550115 202 "$second_address" 5081 6081 \
    "202 answers a carrier call to the tokened Contact, on the node that owns the trunk"
  contact_call +15550116 201 "$first_address" 5071 6071 \
    "201 answers a carrier call to the tokened Contact, rung over a hop from the node that owns the trunk"
  first_hops_after="$(metric first "$first_address" 'siphon_pbx_calls_ended_total{outcome="cluster_hop"}')"
  [ "$((first_hops_after - first_hops_before))" -ge 1 ] ||
    fail "the first node served no hop for the call to 201 (hops $first_hops_before -> $first_hops_after)"
  step "a carrier's call to the tokened Contact is answered on the owning node and across a hop: passed"
  read -r _ _ registered_call_id registered_cseq < <(carrier_registers 0 | awk '$1 > 0 && $2 == "ok"' | tail -n 1)
  [ -n "${registered_call_id:-}" ] || fail "carrier $trunk_index never accepted the second node's registration"
  [ "$(carrier_registers 0 | awk -v id="$registered_call_id" '$1 == 0 && $3 == id' | wc -l)" = 0 ] ||
    fail "the trunk was de-registered before the kill, the clean-up proves nothing"

  # The kill: no shutdown, so no de-REGISTER. Then the trunk stops being listed for the node (its siphon-pbx
  # keeps serving the list and the lookup), which is what a lease that moved looks like to the restart.
  mark="$(registrar_lines "$trunk_index")"
  second kill siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip was not killed"
  api_call PUT "/trunks/$trunk_id" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((trunk_index - 1))]}" --arg index "$trunk_index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: false,
    registration_interval_secs: $interval, source_networks: []}')" |
    jq -e '.registers == false' >/dev/null || fail "the trunk was not set to stop registering"
  [ "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" = "$recorded" ] ||
    fail "the record did not survive the kill"
  [ "$(carrier_registers "$mark" | wc -l)" = 0 ] || fail "the carrier heard from the killed node: $(carrier_registers "$mark")"
  second start siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not start again"

  # The carrier then sees, from the second node and on the trunk's own Call-ID (siphon-sip 1.19.2): first a
  # fetch (no Contact, no Expires, RFC 3261 section 10.2.3) with a higher CSeq, challenged with 401 and retried
  # with a digest made from the lookup, whose 200 lists this node's own tokened Contact; only then an Expires 0
  # REGISTER with a higher CSeq still, which it accepts (200). T3 below is the other half: a 200 that lists only
  # another node's Contact gets no Expires 0 at all.
  fetch_challenged="" fetched="" authorised=""
  for _ in $(seq 120); do
    fetch_challenged="$(carrier_fetches "$trunk_index" "$mark" | awk -v id="$registered_call_id" '$1 == "none" && $2 == id' | head -n 1)"
    fetched="$(carrier_fetches "$trunk_index" "$mark" | awk -v id="$registered_call_id" '$1 == "ok" && $2 == id' | head -n 1)"
    authorised="$(carrier_registers "$mark" | awk -v id="$registered_call_id" '$1 == 0 && $2 == "ok" && $3 == id' | head -n 1)"
    [ -n "$fetched" ] && [ -n "$authorised" ] && break
    sleep 1
  done
  [ -n "$fetched" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((mark + 1))" >&2
    sip_log second | grep -i -E "restart clean-up|registrant" | tail -n 20 >&2
    fail "the carrier never answered a fetch on Call-ID $registered_call_id from the restarted node"
  }
  [ -n "$fetch_challenged" ] || fail "the restarted node's fetch was never challenged, so the lookup answered nothing"
  read -r _ _ fetch_cseq _ fetch_listed <<<"$fetched"
  [ "$(rnode_of "$fetch_listed")" = "$moved_second_token" ] ||
    fail "the fetch was answered with $fetch_listed, not the second node's tokened Contact"
  [ -n "$authorised" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((mark + 1))" >&2
    sip_log second | grep -i -E "restart clean-up|registrant" | tail -n 20 >&2
    fail "the fetch listed the node's own Contact and the carrier never accepted an Expires 0 on Call-ID $registered_call_id"
  }
  read -r _ _ _ authorised_cseq <<<"$authorised"
  [ "$fetch_cseq" -gt "$registered_cseq" ] ||
    fail "the fetch's CSeq $fetch_cseq does not outrank the registration's $registered_cseq"
  [ "$authorised_cseq" -gt "$fetch_cseq" ] ||
    fail "the accepted de-REGISTER's CSeq $authorised_cseq does not outrank the fetch's $fetch_cseq"
  # Whether the de-REGISTER itself was challenged first is the carrier's nonce and siphon-sip's business; when it
  # was, that challenge sits between the fetch and the accepted retry.
  challenged="$(carrier_registers "$mark" | awk -v id="$registered_call_id" '$1 == 0 && $2 == "none" && $3 == id' | head -n 1)"
  challenged_cseq="none"
  if [ -n "$challenged" ]; then
    read -r _ _ _ challenged_cseq <<<"$challenged"
    [ "$challenged_cseq" -gt "$fetch_cseq" ] && [ "$authorised_cseq" -gt "$challenged_cseq" ] ||
      fail "the de-REGISTER's challenge (CSeq $challenged_cseq) is not between the fetch ($fetch_cseq) and the retry ($authorised_cseq)"
  fi
  # The carrier answered that retry 200: its "accepted" line is the one written just before the 200 goes out.
  docker logs "$carrier" 2>&1 | tail -n "+$((mark + 1))" |
    grep >/dev/null "^accepted .*expires=0 source=$second_address\$" ||
    fail "the carrier did not accept the authorised de-REGISTER"
  # Nothing it was sent was wrong, and the first node, which does not own the trunk, took no part.
  [ "$(docker logs "$carrier" 2>&1 | tail -n "+$((mark + 1))" | grep -c 'digest=bad' || true)" = 0 ] ||
    fail "the carrier was answered with a wrong credential"
  [ "$(docker logs "$carrier" 2>&1 | tail -n "+$((mark + 1))" | grep -c "^register .*source=$first_address " || true)" = 0 ] ||
    fail "the first node sent the carrier a REGISTER for a trunk it never owned"
  printf '   (fetch then Expires: 0 on Call-ID %s: CSeq %s registered, %s fetched, %s challenged, %s accepted)\n' \
    "$registered_call_id" "$registered_cseq" "$fetch_cseq" "$challenged_cseq" "$authorised_cseq"
  # The record is gone once the clean-up is done with it.
  for _ in $(seq 30); do
    [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] && break
    sleep 1
  done
  [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] ||
    fail "the binding record is still in the Valkey after the clean-up"

  step "a killed siphon-sip's trunk binding is cleared on restart, its challenge answered from the lookup: passed"
fi

# ── T2: the same clean-up, from a siphon-sip bound to the wildcard and advertising an address that is not its own

if [ "$registrar_mode" = valkey ]; then
  step "T2: the second node's siphon-sip on the wildcard, advertising an address on no interface; killed outright and restarted"
  # Every other node of this run binds an address of its own, so siphon-sip holds a concrete socket and knows
  # which address its registrant binding was sent from. A deployment binds 0.0.0.0 and advertises an address
  # (a 1:1 NAT's public one) that is on no interface at all. The restart clean-up decides whether a recorded
  # binding is its own from the socket it was sent from, so this is the shape it has to work in.
  # RFC 5737 documentation range: the carrier answers to the source of the REGISTER, never to the Contact.
  advertised_address="203.0.113.50"
  advertised_sent_by="$advertised_address:5060"
  second_wildcard() {
    env "${second_environment[@]}" "SIPHON_PBX_SIP_BIND=0.0.0.0" "SIPHON_PBX_SIP_ADDRESS=$advertised_address" \
      docker compose --project-name "$second_project" "${layers[@]}" \
      -f "$work/image-b.yml" -f "$work/second-node.yml" "$@"
  }
  # The second node's own console: the first node's is killed below, and the sessions are in the database.
  second_call() { request "$second_address" office.test "$office_cookies" "$@"; }

  # Two stacks cannot both hold 0.0.0.0:5060 on the host's namespace (the SIP port is not configurable), so
  # the first node goes, as in A2: killed, its membership lapses, the second takes over the trunks.
  first kill siphon-pbx siphon-sip >/dev/null 2>&1 || fail "the first node was not killed"
  # The second node's siphon-sip and siphon-pbx again, with the wildcard bind and the advertised address
  # rendered into its configuration; siphon-pbx too, so nothing re-renders the file the concrete way.
  second stop siphon-sip siphon-pbx >/dev/null 2>&1 || fail "the second node's siphon-sip did not stop"
  second_wildcard run --rm --no-deps init-telephony >/dev/null 2>&1 || fail "the wildcard configuration was not rendered"
  second_wildcard up --detach --no-build --no-deps --force-recreate siphon-pbx siphon-sip >/dev/null 2>&1 ||
    fail "the second node did not start on the wildcard"
  wait_until_connected "$second_address"

  wildcard_trunk="$trunk_id"
  carrier="${registrar_containers[$((trunk_index - 1))]}"
  # carrier_wildcard_registers <skip>: the REGISTERs this carrier was sent after its first <skip> log lines, from
  # whichever address, as "<expires> <digest> <call-id> <cseq> <via sent-by> <contact URI>".
  carrier_wildcard_registers() {
    docker logs "$carrier" 2>&1 | tail -n "+$(($1 + 1))" | sed -n \
      "s/^register .* expires=\([0-9]*\) digest=\([a-z]*\) .* call_id=\([^ ]*\) cseq=\([0-9]*\) REGISTER source=[^ ]* via=\([^ ]*\) contact=\([^ ]*\) user_agent=.*/\1 \2 \3 \4 \5 \6/p"
  }
  wildcard_mark="$(registrar_lines "$trunk_index")"
  # The trunk is listed again, now for the node that holds it alone.
  second_call PUT "/trunks/$wildcard_trunk" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((trunk_index - 1))]}" --arg index "$trunk_index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: true,
    registration_interval_secs: $interval, source_networks: []}')" |
    jq -e '.registers == true' >/dev/null || fail "the trunk was not set to register again"

  # The positive control and the first assertion: an accepted registration from the wildcard-bound node.
  accepted_line=""
  for _ in $(seq 150); do
    accepted_line="$(carrier_wildcard_registers "$wildcard_mark" | awk '$1 > 0 && $2 == "ok"' | tail -n 1)"
    [ -n "$accepted_line" ] && break
    sleep 1
  done
  [ -n "$accepted_line" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((wildcard_mark + 1))" >&2
    sip_log second | tail -n 30 >&2
    fail "carrier $trunk_index never accepted a registration from the wildcard-bound node"
  }
  read -r _ _ wildcard_call_id wildcard_cseq observed_via observed_contact <<<"$accepted_line"
  printf '   (the carrier saw Via sent-by %s, Contact %s)\n' "$observed_via" "$observed_contact"
  # THE ASSERTION THAT WENT RED ON siphon-sip 1.18.0, which sent 0.0.0.0:5060 here (fixed in 1.19.1): the advertised
  # address is what a registrant must put in its Via and Contact (RFC 3261 sections 18.2.1 and 10.2), and a
  # recorded binding that carries the wildcard cannot be told from another node's.
  [ "$observed_via" = "$advertised_sent_by" ] || {
    sip_log second | grep -i -E "left to expire|registrant" | tail -n 20 >&2
    fail "the REGISTER's Via sent-by is $observed_via, not the advertised address with the listener's port ($advertised_sent_by)"
  }
  case "$observed_contact" in
    *"@$advertised_sent_by"*) ;;
    *)
      sip_log second | grep -i -E "left to expire|registrant" | tail -n 20 >&2
      fail "the REGISTER's Contact is $observed_contact, not at the advertised address with the listener's port ($advertised_sent_by)"
      ;;
  esac
  # The same node and AoR as in T1, after two restarts and on another address: the same token. It names the node,
  # not the socket, so a binding stays recognisably its own whatever the node is bound to.
  [ "$(rnode_of "$observed_contact")" = "$moved_second_token" ] ||
    fail "the wildcard-bound node's Contact $observed_contact does not carry its rnode from T1 ($moved_second_token)"
  # The record siphon-sip keeps for its restart holds that same Contact, so the clean-up has it to send.
  wildcard_recorded=""
  for _ in $(seq 60); do
    wildcard_recorded="$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)"
    [ -n "$wildcard_recorded" ] && break
    sleep 1
  done
  [ -n "$wildcard_recorded" ] || fail "no binding record under siphon:registrant:$second_node: for carrier $trunk_index: $(valkey_cli --scan --pattern 'siphon:registrant:*')"
  record_fields="$(valkey_cli hgetall "$wildcard_recorded")"
  case "$record_fields" in
    *"$advertised_sent_by"*) ;;
    *) fail "the binding record does not hold the advertised Contact $advertised_sent_by: $record_fields" ;;
  esac
  # Exactly the Contact the carrier saw, parameters included: the restart clean-up claims a stored Contact by
  # what it carries (siphon-sip marks each Contact it generates for a trunk with a per-node parameter), so a
  # record that differs from the wire in any parameter is one the clean-up could not match.
  grep -q -x -F -e "$observed_contact" -e "<$observed_contact>" <<<"$record_fields" ||
    fail "the binding record does not hold the Contact the carrier saw ($observed_contact): $record_fields"
  [ "$(grep -c '0\.0\.0\.0' <<<"$record_fields" || true)" = 0 ] ||
    fail "the binding record holds the wildcard address: $record_fields"
  [ "$(carrier_wildcard_registers "$wildcard_mark" | awk -v id="$wildcard_call_id" '$1 == 0 && $3 == id' | wc -l)" = 0 ] ||
    fail "the trunk was de-registered before the kill, the clean-up proves nothing"

  # The kill, the trunk unlisted, the restart: as T1, and now from the wildcard-bound socket.
  kill_mark="$(registrar_lines "$trunk_index")"
  second kill siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip was not killed"
  second_call PUT "/trunks/$wildcard_trunk" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((trunk_index - 1))]}" --arg index "$trunk_index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: false,
    registration_interval_secs: $interval, source_networks: []}')" |
    jq -e '.registers == false' >/dev/null || fail "the trunk was not set to stop registering"
  [ -n "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] || fail "the record did not survive the kill"
  second start siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not start again"

  # As T1: a fetch on the Call-ID, challenged and retried, answered with this node's own Contact (advertised
  # address, T1's token); then the Expires 0 the carrier accepts.
  wildcard_fetch_challenged="" wildcard_fetched="" wildcard_authorised=""
  for _ in $(seq 120); do
    wildcard_fetch_challenged="$(carrier_fetches "$trunk_index" "$kill_mark" | awk -v id="$wildcard_call_id" '$1 == "none" && $2 == id' | head -n 1)"
    wildcard_fetched="$(carrier_fetches "$trunk_index" "$kill_mark" | awk -v id="$wildcard_call_id" '$1 == "ok" && $2 == id' | head -n 1)"
    wildcard_authorised="$(carrier_wildcard_registers "$kill_mark" | awk -v id="$wildcard_call_id" '$1 == 0 && $2 == "ok" && $3 == id' | head -n 1)"
    [ -n "$wildcard_fetched" ] && [ -n "$wildcard_authorised" ] && break
    sleep 1
  done
  [ -n "$wildcard_fetched" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((kill_mark + 1))" >&2
    sip_log second | grep -i -E "left to expire|restart clean-up|registrant" | tail -n 20 >&2
    fail "the carrier never answered a fetch on Call-ID $wildcard_call_id from the restarted wildcard-bound node (Via $observed_via, Contact $observed_contact)"
  }
  [ -n "$wildcard_fetch_challenged" ] || fail "the wildcard-bound node's fetch was never challenged, so the lookup answered nothing"
  read -r _ _ wildcard_fetch_cseq _ wildcard_listed <<<"$wildcard_fetched"
  [ "$wildcard_listed" = "$observed_contact" ] ||
    fail "the fetch was answered with $wildcard_listed, not the Contact the node registered ($observed_contact)"
  [ -n "$wildcard_authorised" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((kill_mark + 1))" >&2
    sip_log second | grep -i -E "left to expire|restart clean-up|registrant" | tail -n 20 >&2
    fail "the fetch listed the node's own Contact and the carrier never accepted an Expires 0 on Call-ID $wildcard_call_id"
  }
  read -r _ _ _ wildcard_authorised_cseq _ <<<"$wildcard_authorised"
  [ "$wildcard_fetch_cseq" -gt "$wildcard_cseq" ] ||
    fail "the fetch's CSeq $wildcard_fetch_cseq does not outrank the registration's $wildcard_cseq"
  [ "$wildcard_authorised_cseq" -gt "$wildcard_fetch_cseq" ] ||
    fail "the accepted de-REGISTER's CSeq $wildcard_authorised_cseq does not outrank the fetch's $wildcard_fetch_cseq"
  wildcard_challenged="$(carrier_wildcard_registers "$kill_mark" | awk -v id="$wildcard_call_id" '$1 == 0 && $2 == "none" && $3 == id' | head -n 1)"
  wildcard_challenged_cseq="none"
  if [ -n "$wildcard_challenged" ]; then
    read -r _ _ _ wildcard_challenged_cseq _ <<<"$wildcard_challenged"
    [ "$wildcard_challenged_cseq" -gt "$wildcard_fetch_cseq" ] && [ "$wildcard_authorised_cseq" -gt "$wildcard_challenged_cseq" ] ||
      fail "the de-REGISTER's challenge (CSeq $wildcard_challenged_cseq) is not between the fetch ($wildcard_fetch_cseq) and the retry ($wildcard_authorised_cseq)"
  fi
  docker logs "$carrier" 2>&1 | tail -n "+$((kill_mark + 1))" | grep >/dev/null "^accepted .*expires=0 source=[^ ]*\$" ||
    fail "the carrier did not accept the authorised de-REGISTER"
  [ "$(docker logs "$carrier" 2>&1 | tail -n "+$((kill_mark + 1))" | grep -c 'digest=bad' || true)" = 0 ] ||
    fail "the carrier was answered with a wrong credential"
  printf '   (fetch then Expires: 0 on Call-ID %s: CSeq %s registered, %s fetched, %s challenged, %s accepted)\n' \
    "$wildcard_call_id" "$wildcard_cseq" "$wildcard_fetch_cseq" "$wildcard_challenged_cseq" "$wildcard_authorised_cseq"
  for _ in $(seq 30); do
    [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] && break
    sleep 1
  done
  [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] || {
    sip_log second | grep -i "left to expire" | tail -n 10 >&2
    fail "the binding record is still in the Valkey after the clean-up"
  }

  step "a killed siphon-sip on the wildcard clears its trunk binding on restart too: passed"
fi

# ── T3: a carrier that keeps one binding per AoR; the restart leaves the binding another node made alone ─────

if [ "$registrar_mode" = valkey ]; then
  step "T3: a carrier keeping one binding per AoR, re-registered by another node while this one was down"
  # A carrier that keeps one binding per address-of-record replaces it on every REGISTER and clears it on any
  # Expires 0, whichever Contact that names. A restarted ex-owner that de-registered blind (siphon-sip 1.19.1)
  # cleared the live owner's binding, leaving the trunk unreachable until that owner's next refresh. 1.19.2
  # fetches first and sends no Expires 0 when the answer lists only another Contact. T1 and T2 above are the
  # positive control: the same restart, its own Contact listed, does send it.
  semantics_file="$work/registrars/$trunk_index.semantics"
  replace_mark="$(registrar_lines "$trunk_index")"
  second_call PUT "/trunks/$wildcard_trunk" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((trunk_index - 1))]}" --arg index "$trunk_index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: true,
    registration_interval_secs: $interval, source_networks: []}')" |
    jq -e '.registers == true' >/dev/null || fail "the trunk was not set to register again"
  replace_line=""
  for _ in $(seq 150); do
    replace_line="$(carrier_wildcard_registers "$replace_mark" | awk '$1 > 0 && $2 == "ok"' | tail -n 1)"
    [ -n "$replace_line" ] && break
    sleep 1
  done
  [ -n "$replace_line" ] || fail "carrier $trunk_index never accepted the node's registration again"
  read -r _ _ replace_call_id _ _ replace_contact <<<"$replace_line"
  replace_recorded=""
  for _ in $(seq 60); do
    replace_recorded="$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)"
    [ -n "$replace_recorded" ] && break
    sleep 1
  done
  [ -n "$replace_recorded" ] || fail "no binding record for the node's registration to clean up"
  printf 'replace\n' >"$semantics_file"

  replace_kill_mark="$(registrar_lines "$trunk_index")"
  second kill siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip was not killed"
  second_call PUT "/trunks/$wildcard_trunk" "$(jq -cn --arg host "$carrier_address" \
    --argjson port "${registrar_ports[$((trunk_index - 1))]}" --arg index "$trunk_index" \
    --argjson interval "$registration_interval" '{
    name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
    authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: false,
    registration_interval_secs: $interval, source_networks: []}')" |
    jq -e '.registers == false' >/dev/null || fail "the trunk was not set to stop registering"
  [ -n "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] || fail "the record did not survive the kill"

  # The node that took the trunk over registers it from its own address, with the trunk's own credentials;
  # the carrier now holds that binding alone, the killed node's replaced.
  printf 'SEQUENTIAL\ncarrier.example;trunk-%s;r%s\n' "$trunk_index" "$(date +%s%N)" >"$work/scenarios/register-other-node.csv"
  sipp -sf /scenarios/register_uac.xml -inf /scenarios/register-other-node.csv -au "trunk-$trunk_index" \
    -ap "the secret of trunk $trunk_index" -m 1 -timeout 30s -i "$carrier_address" -p 5098 \
    "$carrier_address:${registrar_ports[$((trunk_index - 1))]}" >"$work/sipp-register-other-node.log" 2>&1 || {
    tail -n 40 "$work/sipp-register-other-node.log" >&2
    fail "the other node's REGISTER for trunk $trunk_index was not accepted"
  }
  other_held=""
  for _ in $(seq 20); do
    other_held="$(jq -c '[.bindings[] | {contact, source}]' "$work/registrars/$trunk_index.json" 2>/dev/null || true)"
    [ "$(jq -r 'length' <<<"$other_held" 2>/dev/null || true)" = 1 ] &&
      [ "$(jq -r '.[0].source' <<<"$other_held")" = "$carrier_address" ] && break
    sleep 0.5
  done
  [ "$(jq -r 'length' <<<"$other_held")" = 1 ] && [ "$(jq -r '.[0].source' <<<"$other_held")" = "$carrier_address" ] ||
    fail "carrier $trunk_index does not hold the other node's binding alone: $other_held"
  other_contact="$(jq -r '.[0].contact' <<<"$other_held")"
  [ "$other_contact" != "$replace_contact" ] || fail "the other node registered the killed node's own Contact"

  second start siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not start again"
  replace_fetched=""
  for _ in $(seq 120); do
    replace_fetched="$(carrier_fetches "$trunk_index" "$replace_kill_mark" | awk -v id="$replace_call_id" '$1 == "ok" && $2 == id' | head -n 1)"
    [ -n "$replace_fetched" ] && break
    sleep 1
  done
  [ -n "$replace_fetched" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((replace_kill_mark + 1))" >&2
    sip_log second | grep -i -E "left to expire|restart clean-up|registrant" | tail -n 20 >&2
    fail "the carrier never answered a fetch on Call-ID $replace_call_id from the restarted node"
  }
  read -r _ _ _ _ replace_listed <<<"$replace_fetched"
  [ "$replace_listed" = "$other_contact" ] ||
    fail "the fetch was answered with $replace_listed, not the other node's binding alone ($other_contact)"
  # The record goes once the clean-up has decided, whichever way: from here on nothing more is coming.
  for _ in $(seq 30); do
    [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] && break
    sleep 1
  done
  [ -z "$(valkey_cli --scan --pattern "$record_pattern" | head -n 1)" ] || {
    sip_log second | grep -i -E "left to expire|restart clean-up" | tail -n 10 >&2
    fail "the binding record is still in the Valkey after the clean-up"
  }
  # THE ASSERTION 1.19.1 FAILS (its de-REGISTER went out blind; inferred from that, not run here): no Expires 0
  # at all, and the other node's binding still held.
  [ "$(docker logs "$carrier" 2>&1 | tail -n "+$((replace_kill_mark + 1))" | grep -c '^register .* expires=0 ' || true)" = 0 ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((replace_kill_mark + 1))" >&2
    fail "the restarted node sent an Expires 0 although the carrier listed only the other node's Contact"
  }
  still_held="$(jq -c '[.bindings[] | {contact, source}]' "$work/registrars/$trunk_index.json")"
  [ "$still_held" = "$other_held" ] || fail "the other node's binding did not survive the restart: $still_held (was $other_held)"
  printf '   (fetch on Call-ID %s answered with %s; no Expires 0; still held: %s)\n' \
    "$replace_call_id" "$replace_listed" "$still_held"
  rm -f "$semantics_file"

  step "a restart leaves alone the binding another node made at a carrier keeping one per AoR: passed"
fi

# ── T4: a siphon-sip stopped gracefully; its shutdown de-REGISTER fetches first ──────────────────────────────

if [ "$registrar_mode" = valkey ]; then
  step "T4: the second node's siphon-sip stopped gracefully; the shutdown de-REGISTER fetches first"
  # siphon-sip 1.20.1: a graceful shutdown de-registers every live trunk registration the way the restart
  # clean-up of T1 does: a fetch on the registration's Call-ID, and an Expires 0 only when the answer lists
  # the node's own Contact. The carrier keeps several bindings for the control, then one per AoR.
  trunk_body() { # <registers>
    jq -cn --arg host "$carrier_address" --argjson port "${registrar_ports[$((trunk_index - 1))]}" \
      --arg index "$trunk_index" --argjson interval "$registration_interval" --argjson registers "$1" '{
      name: ("Carrier " + $index), direction: "both", host: $host, port: $port, transport: "udp",
      authentication: "digest", username: ("trunk-" + $index), realm: "carrier.example", registers: $registers,
      registration_interval_secs: $interval, source_networks: []}'
  }
  # registered_again <skip>: waits for the carrier to accept a registration of the trunk after <skip> log
  # lines and prints "<call-id> <contact URI>" of it.
  registered_again() {
    local line=""
    for _ in $(seq 150); do
      line="$(carrier_wildcard_registers "$1" | awk '$1 > 0 && $2 == "ok"' | tail -n 1)"
      [ -n "$line" ] && break
      sleep 1
    done
    [ -n "$line" ] || return 1
    awk '{ print $3, $6 }' <<<"$line"
  }
  # stop_fetch <skip> <call-id>: waits for the fetch the stopping node sent on <call-id> after <skip> log lines
  # to be answered, and prints it as carrier_fetches does. A stop returns once siphon-sip has exited; the
  # carrier's log can still be a moment behind.
  stop_fetch() {
    local line=""
    for _ in $(seq 15); do
      line="$(carrier_fetches "$trunk_index" "$1" | awk -v id="$2" '$1 == "ok" && $2 == id' | head -n 1)"
      [ -n "$line" ] && break
      sleep 1
    done
    printf '%s' "$line"
  }

  second start siphon-sip >/dev/null 2>&1 || true
  rm -f "$semantics_file"
  # The control: the carrier keeps several bindings, so the shutdown fetch lists the node's own Contact.
  stop_mark="$(registrar_lines "$trunk_index")"
  second_call PUT "/trunks/$wildcard_trunk" "$(trunk_body true)" |
    jq -e '.registers == true' >/dev/null || fail "the trunk was not set to register for T4"
  read -r stop_call_id stop_contact <<<"$(registered_again "$stop_mark")" ||
    fail "carrier $trunk_index never accepted the node's registration for T4"
  [ -n "$stop_call_id" ] || fail "carrier $trunk_index never accepted the node's registration for T4"
  stop_mark="$(registrar_lines "$trunk_index")"
  second stop siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not stop"
  stop_fetched="$(stop_fetch "$stop_mark" "$stop_call_id")"
  [ -n "$stop_fetched" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((stop_mark + 1))" >&2
    fail "the stopped node sent no fetch on Call-ID $stop_call_id before it went"
  }
  read -r _ _ _ _ stop_listed <<<"$stop_fetched"
  [[ ",$stop_listed," == *",$stop_contact,"* ]] ||
    fail "the shutdown fetch was answered with $stop_listed, without the node's own Contact $stop_contact"
  for _ in $(seq 15); do
    docker logs "$carrier" 2>&1 | tail -n "+$((stop_mark + 1))" | grep >/dev/null "^accepted .*expires=0 source=[^ ]*\$" && break
    sleep 1
  done
  docker logs "$carrier" 2>&1 | tail -n "+$((stop_mark + 1))" | grep >/dev/null "^accepted .*expires=0 source=[^ ]*\$" || {
    docker logs "$carrier" 2>&1 | tail -n "+$((stop_mark + 1))" >&2
    fail "the stopped node's Expires 0 was not accepted although the carrier listed its own Contact"
  }
  printf '   (control: fetch on Call-ID %s listed %s; Expires 0 accepted)\n' "$stop_call_id" "$stop_listed"

  # The case: one binding per AoR, and another node registered the trunk before this one stopped.
  second start siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not start again"
  second run --rm --no-deps telephony-ready >/dev/null 2>&1 || fail "the second node's siphon-sip did not come back"
  owned_mark="$(registrar_lines "$trunk_index")"
  read -r owned_call_id owned_contact <<<"$(registered_again "$owned_mark")" ||
    fail "carrier $trunk_index never accepted the node's registration after its restart"
  [ -n "$owned_call_id" ] || fail "carrier $trunk_index never accepted the node's registration after its restart"
  printf 'replace\n' >"$semantics_file"
  printf 'SEQUENTIAL\ncarrier.example;trunk-%s;s%s\n' "$trunk_index" "$(date +%s%N)" >"$work/scenarios/register-owner.csv"
  sipp -sf /scenarios/register_uac.xml -inf /scenarios/register-owner.csv -au "trunk-$trunk_index" \
    -ap "the secret of trunk $trunk_index" -m 1 -timeout 30s -i "$carrier_address" -p 5098 \
    "$carrier_address:${registrar_ports[$((trunk_index - 1))]}" >"$work/sipp-register-owner.log" 2>&1 || {
    tail -n 40 "$work/sipp-register-owner.log" >&2
    fail "the owning node's REGISTER for trunk $trunk_index was not accepted"
  }
  owner_held="$(jq -c '[.bindings[] | {contact, source}]' "$work/registrars/$trunk_index.json" 2>/dev/null || true)"
  [ "$(jq -r 'length' <<<"$owner_held")" = 1 ] && [ "$(jq -r '.[0].source' <<<"$owner_held")" = "$carrier_address" ] ||
    fail "carrier $trunk_index does not hold the owning node's binding alone: $owner_held"
  owner_contact="$(jq -r '.[0].contact' <<<"$owner_held")"
  shutdown_mark="$(registrar_lines "$trunk_index")"
  second stop siphon-sip >/dev/null 2>&1 || fail "the second node's siphon-sip did not stop"
  shutdown_fetched="$(stop_fetch "$shutdown_mark" "$owned_call_id")"
  [ -n "$shutdown_fetched" ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((shutdown_mark + 1))" >&2
    fail "the stopped node sent no fetch on Call-ID $owned_call_id before it went"
  }
  read -r _ _ _ _ shutdown_listed <<<"$shutdown_fetched"
  [ "$shutdown_listed" = "$owner_contact" ] ||
    fail "the shutdown fetch was answered with $shutdown_listed, not the owning node's binding alone ($owner_contact)"
  sleep 2 # an Expires 0 would follow the fetch at once; give the carrier's log that moment
  # THE ASSERTION 1.20.0 FAILS (its shutdown de-REGISTER went out blind; inferred from the release notes, not
  # run here): no Expires 0 at all, and the owning node's binding still held.
  [ "$(docker logs "$carrier" 2>&1 | tail -n "+$((shutdown_mark + 1))" | grep -c '^register .* expires=0 ' || true)" = 0 ] || {
    docker logs "$carrier" 2>&1 | tail -n "+$((shutdown_mark + 1))" >&2
    fail "the stopped node sent an Expires 0 although the carrier listed only the owning node's Contact"
  }
  shutdown_held="$(jq -c '[.bindings[] | {contact, source}]' "$work/registrars/$trunk_index.json")"
  [ "$shutdown_held" = "$owner_held" ] ||
    fail "the owning node's binding did not survive the stop: $shutdown_held (was $owner_held)"
  printf '   (fetch on Call-ID %s answered with %s; no Expires 0; still held: %s)\n' \
    "$owned_call_id" "$shutdown_listed" "$shutdown_held"
  rm -f "$semantics_file"

  step "a graceful stop leaves alone the binding the owning node holds at a carrier keeping one per AoR: passed"
fi

# ── T5: a node whose siphon-pbx died stands down and does not take its trunk back ───────────────────────────

step "T5: the owning node's siphon-pbx killed; its siphon-sip stands down while the node that took the trunk keeps it"
# What this is for: a node's siphon-pbx dies, its siphon-sip lives, and another node takes the trunk when the
# lease runs out. The stranded siphon-sip still holds the registration, and at a carrier that keeps one binding
# per AoR its next refresh would take the binding back from the node that holds it now. siphon-sip 1.21.0 stops
# refreshing a trunk whose source it cannot read for `hold_secs`, which siphon-pbx serves as what is left on the
# trunk's lease less a margin (trunk_ownership::HOLD_MARGIN), so it stops before the lease can have been taken.
hold_index="${trunk_index:-1}"
hold_carrier="${registrar_containers[$((hold_index - 1))]}"
stack_of() { if [ "$1" = "$first_node" ]; then printf 'first'; else printf 'second'; fi; }
# trunk_owner_via <address>: "<owner> <handoff>" of the trunk, as that node's API says; "- -" when unowned.
trunk_owner_via() {
  request "$1" office.test "$office_cookies" GET /trunks 2>/dev/null |
    jq -r --arg name "Carrier $hold_index" '.[] | select(.name == $name) | "\(.owner_node // "-") \(.handoff_node // "-")"'
}
# sent_from <skip> <address>: how many REGISTERs, challenged or not, this carrier was sent from that address
# after its first <skip> log lines.
sent_from() {
  docker logs "$hold_carrier" 2>&1 | tail -n "+$(($1 + 1))" | grep -c "^register .* REGISTER source=$(escaped "$2") " || true
}

# Both nodes whole again, on the concrete addresses: T2 left the second on the wildcard and the first killed.
second stop siphon-sip siphon-pbx >/dev/null 2>&1 || fail "the second node did not stop before T5"
second run --rm --no-deps init-telephony >/dev/null 2>&1 || fail "the second node's configuration was not rendered for T5"
second up --detach --no-build --no-deps --force-recreate siphon-pbx siphon-sip >/dev/null 2>&1 ||
  fail "the second node did not start for T5"
first up --detach --no-build --no-deps siphon-pbx siphon-sip >/dev/null 2>&1 || fail "the first node did not start for T5"
wait_until_connected "$first_address"
wait_until_connected "$second_address"

# The carrier keeps one binding per AoR from here on, so a refresh from the wrong node is a theft.
semantics_file="$work/registrars/$hold_index.semantics"
printf 'replace\n' >"$semantics_file"
# Settled: one owner, no handoff, held for several polls in a row, and the carrier holding that owner's binding
# alone. A node's first registration replaces whatever an earlier step left.
owner="" stable=0
for _ in $(seq 150); do
  read -r now_owner now_handoff <<<"$(trunk_owner_via "$first_address")"
  holder="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$hold_index.json" 2>/dev/null || true)"
  if [ "${now_handoff:--}" = - ] && [ "$now_owner" = "$owner" ] && [ "$holder" = "$(address_of "$now_owner")" ]; then
    stable=$((stable + 1))
  else
    stable=0
  fi
  owner="${now_owner:--}"
  [ "$stable" -ge 4 ] && break
  sleep 3
done
[ "$stable" -ge 4 ] || {
  docker logs "$hold_carrier" 2>&1 | tail -n 20 >&2
  fail "trunk $hold_index never settled on one owner holding the carrier's binding alone (owner $owner, carrier holds $holder)"
}
stranded="$owner"
stranded_stack="$(stack_of "$stranded")"
if [ "$stranded" = "$first_node" ]; then survivor="$second_node"; else survivor="$first_node"; fi
survivor_stack="$(stack_of "$survivor")"
stranded_address="$(address_of "$stranded")"
survivor_address="$(address_of "$survivor")"
printf '   (trunk %s is owned by %s; its siphon-pbx is killed, %s takes it)\n' "$hold_index" "$stranded" "$survivor"

# The carrier holds the stranded node's own binding (settled above), so it is registering the trunk now: a
# siphon-sip that never had it would pass for one that stood down.
"$stranded_stack" kill siphon-pbx >/dev/null 2>&1 || fail "the owning node's siphon-pbx was not killed"
# The lease runs out (30 s) or the membership lapses, then the other node's next beat takes the trunk.
taken=""
for _ in $(seq 120); do
  read -r now_owner now_handoff <<<"$(trunk_owner_via "$survivor_address")"
  if [ "$now_owner" = "$survivor" ] && [ "${now_handoff:--}" = - ]; then
    taken=1
    break
  fi
  sleep 1
done
[ -n "$taken" ] || fail "the other node never took trunk $hold_index from the node whose siphon-pbx died"
for _ in $(seq 60); do
  holder="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$hold_index.json" 2>/dev/null || true)"
  [ "$holder" = "$survivor_address" ] && break
  sleep 1
done
[ "$holder" = "$survivor_address" ] || {
  docker logs "$hold_carrier" 2>&1 | tail -n 20 >&2
  fail "carrier $hold_index does not hold the node that took the trunk alone (it holds: $holder)"
}

# From the moment the carrier holds the new owner's binding: a whole refresh interval and then some, over
# which the stranded node must send nothing and the new owner must refresh.
taken_mark="$(registrar_lines "$hold_index")"
sleep $((registration_interval + 45))
stranded_sent="$(sent_from "$taken_mark" "$stranded_address")"
survivor_sent="$(sent_from "$taken_mark" "$survivor_address")"
[ "$survivor_sent" -ge 1 ] || {
  docker logs "$hold_carrier" 2>&1 | tail -n "+$((taken_mark + 1))" >&2
  fail "the positive control failed: the node that holds trunk $hold_index sent no refresh in $((registration_interval + 45))s"
}
[ "$stranded_sent" = 0 ] || {
  docker logs "$hold_carrier" 2>&1 | tail -n "+$((taken_mark + 1))" >&2
  sip_log "$stranded_stack" | grep -i -E "registrant|hold_secs" | tail -n 20 >&2
  fail "the node whose siphon-pbx died sent the carrier $stranded_sent REGISTER(s) for trunk $hold_index after the other node took it"
}
holder="$(jq -r '[.bindings[].source] | join(",")' "$work/registrars/$hold_index.json")"
[ "$holder" = "$survivor_address" ] || fail "carrier $hold_index no longer holds the node that took the trunk alone (it holds: $holder)"
# And siphon-sip says why it went quiet, which tells standing down from a registration that merely failed.
# (a count, not `grep -q`: with pipefail an early exit of grep would fail the pipeline on SIGPIPE)
[ "$(sip_log "$stranded_stack" | grep -c "no longer registering this trunk" || true)" -ge 1 ] || {
  sip_log "$stranded_stack" | grep -i -E "registrant|hold_secs" | tail -n 20 >&2
  fail "the stranded node's siphon-sip never logged that it stood down"
}
printf '   (over %ss the stranded node sent %s, the node holding the trunk %s; the carrier holds %s)\n' \
  "$((registration_interval + 45))" "$stranded_sent" "$survivor_sent" "$holder"
rm -f "$semantics_file"
"$stranded_stack" up --detach --no-build --no-deps siphon-pbx >/dev/null 2>&1 || true

step "a node whose siphon-pbx died stands down and leaves the trunk to the node that took it: passed"

# ── Q2, last: see its definition beside Q1 ──────────────────────────────────────────────────────────────────
queue_owner_killed
