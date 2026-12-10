#!/usr/bin/env bash
# The telephony stack end to end, with nothing mocked.
#
# The siphon-sip and siphon-rtp versions are NOT named here. They were, and the line said 1.8.7 and 0.7.0
# long after the stack had moved five releases past both: a version restated in prose is a version nobody
# updates. `deploy/docker-compose.telephony.yml` pins them by digest and is the only place that says which.
#
# Brings up docker-compose.yml with docker-compose.telephony.yml under a project name of its own,
# creates the first operator at the operator address, an organisation on its own hostname and that
# organisation's administrator through an invite, all through the API, publishes two flows as the
# administrator and places calls with SIPp from inside siphon-sip's network namespace. It asserts:
#
#   a number no flow owns, from a    no final response at all, and no CANCEL. The only status line
#     source nothing here knows        against it in the operator's capture is siphon-sip's automatic
#                                      100 Trying, which precedes the handover and is not siphon-pbx's
#                                      to suppress; the drop counter goes up by one, no response
#                                      counter moves, and nothing is written to the call log
#   the same number once a carrier   404, because the addresses that name was resolved to are read from
#     is configured at a DNS name      memory when the call arrives — nothing is looked up on a call's
#     with no source network           path. Deleting that trunk drops the identical INVITE again, so the
#                                      404 turned on the trunk and not on the weather
#   the same number once a carrier   404 for a call from the address its SRV record names, and the
#     with no port is published      identical INVITE from an address in no record is still dropped, so the
#     through SRV only               host counted as resolved. Deleting the trunk drops the first again
#   the same number once a trunk     404, its SIP captured for the operator and for no organisation. The
#     is configured at its source      only thing that changed is that the source is now a configured
#                                      peer, so the pair of these two steps is what proves the rule:
#                                      a carrier offering a number we do not host needs its 404
#   a flow that hangs up             480, kept in the call history with its path, its SIP captured
#   a flow that rings an offline     480: the ring dials the extension's address-of-record over the
#     extension                        control plane's dial verb, siphon-sip finds no registered
#                                       contact, and the flow takes the unavailable port to a hang up
#   a directly-dialled extension     480: a number no stored flow claims that is an extension of the
#     no flow owns                     organisation, placed to its SIP domain, is rung as an internal
#                                       call through a synthesised flow; recorded with no flow
#   a flow that plays a prompt       200, answered with anchored media, the prompt played, then hung up
#   a flow that hands the call to    200, and the call carries on in the other flow, which claims no number
#     another flow                     and plays its own prompt: the record names the flow the call came in on
#                                      and the version it was handed to, it ends at the other flow's own
#                                      hang-up, and deleting the flow another flow hands calls to is 409
#   an IVR menu and a keypress       200: a prompt too large to carry inline plays from the shared
#                                      volume, the caller's RFC 4733 "1" reaches the flow, and the call
#                                      leaves the menu through that option's port to the branch behind it
#   siphon-pbx restarted             it reconnects, and calls reach the flows again
#   siphon-sip restarted on its own  it reaches siphon-rtp again, siphon-pbx reconnects, calls get through
#   the call log                     lists every call a flow took, newest first, and neither the 404
#                                      nor the dropped call
#   a recording with no audio        a caller who sends nothing for the whole recording ends as a flow
#                                      error naming that the engine wrote no audio, a caller who hangs
#                                      up on the beep completes with no message left, and neither
#                                      stores a message or leaves the engine's file on the volume
#   a provisioning link              returns the digest that stack just authenticated a REGISTER
#                                    with, once, and is refused a second time
#   a SUBSCRIBE it may not make      489 for a package that is not served, 406 for a body type that
#                                      cannot be taken, 403 for another extension's mailbox, 404 for an
#                                      extension that owns none, and a second 401 for a domain the
#                                      phone has no credential in
#   a call out from behind NAT        a registered phone dials an external number and a SIPp carrier
#                                      answers it with plain RTP. The caller's SDP names an address it
#                                      does not send from, the way a phone behind NAT does, and the
#                                      engine's per-leg summary has to show none of its media refused
#                                      and the carrier's leg transmitting
#   a mailbox reached from behind     the same caller, now dialling an offline extension so the call is
#     NAT                              answered and anchored at the relay rather than bridged. The engine
#                                      has to report writing real audio: an anchored leg gated on the
#                                      address the phone signalled records a WAV header and nothing else.
#                                      The record names 201 as the calling extension, where the same
#                                      call from a source nothing registered names none
#   a call forwarded out a trunk      an inbound call on one of the organisation's numbers is diverted to
#                                      a number outside, and the INVITE the SIPp carrier itself received
#                                      has to carry the History-Info chain with the cause the reason
#                                      names, the Diversion header beside it, the original caller in the
#                                      From and the same caller asserted
#   a carrier that takes one header   the same call with the trunk narrowed to History-Info only: the
#                                      carrier gets that one and no Diversion
#   an extension's outbound caller    the carrier's own INVITE for a call out whose flow shows the caller: with
#     ID                               none set it carries no number of the organisation's and not the bare
#                                      extension; with one of the organisation's own numbers set it carries
#                                      that number in the From and the P-Asserted-Identity, and a number the
#                                      organisation does not own is refused when it is set
#   a trunk's own number              the carrier's own INVITE for a call out whose flow shows the trunk's
#                                      own number: with none set on the trunk it asserts no number of
#                                      the organisation's; with one of the trunk's own numbers set it
#                                      carries it in the From and the P-Asserted-Identity; a number the
#                                      trunk does not hold is refused, and taking the number away clears it
#   an extension's own outbound      the same international call out from one extension: it reaches the
#     flow                             carrier with no flow of its own, is refused 403 and never reaches the
#                                      carrier once the extension names a flow that rejects international
#                                      numbers, while the extension's national call and another extension's
#                                      international call still reach it, and it reaches it again once cleared
#   an extension with registration   its binding is dropped, its REGISTER with the password that worked is
#     off                              refused, and a call to it ends 480 with no leg while the phone that
#                                      listens where it registered sees no INVITE; switched back on, the same
#                                      password registers and the same phone is rung and answers
#   a block of consecutive numbers    480 from the flow that claims the block, for a number inside it that
#                                      no row names, delivered with the + and without it. The numbers
#                                      either side of the block get 404, which is what stops a block from
#                                      passing this for a claim on every number
#   a number named outright inside    480 from the flow that names it, not from the block — and its
#     someone else's block             neighbour still reaches the block, so the direct line took one
#                                      number and not the block with it
#   every other number of the         480 from the catch-all, for the same number that was refused 404
#     organisation                     from the same source a few steps earlier and is refused again once
#                                      the catch-all is deleted. Everything claimed above still reaches
#                                      its own flow, and a call from a loopback address the carrier trunk
#                                      does not name is still dropped in silence: a catch-all must not
#                                      make this stack answer an enumeration sweep again
#   a spoken menu and a voice bot    200: the caller's audio is handed to a stub bot over the media
#                                      engine's WebSocket, the bot reads its brief through the session
#                                      token in the address the engine dialled, audio flows both ways,
#                                      and the call leaves the menu by the port of the option the bot
#                                      reported. The bot needs no model and no API key. The caller's
#                                      media arrives from an address its own SDP never names, the way a
#                                      phone behind NAT does, so the uplink count also proves the
#                                      takeover's ingress gate is open rather than pinned to what the
#                                      caller advertised
#   a bot reporting an option the     no_match: the PBX checks the report against the ports the block
#     menu does not declare            draws, so an option a model invented cannot route a live call.
#                                      The trace has to name the word and say it was not on offer, or
#                                      this would pass for a bot that simply failed
#   a bot that refuses the call,      the block's unavailable port in both cases. With no bot configured
#     and no bot configured at all     the port is taken at once rather than after the block's whole
#                                      deadline, and the caller is never answered — so the flow's hang up
#                                      is a 480 rather than a BYE, and nobody is billed for a call a bot
#                                      never took
#   the voice bot the operator        200: `voice-bot apply` sets a bot for the whole deployment from a
#     provides                         directory (the secret a file the YAML names), says it changed, then
#                                      says unchanged; the same unnamed block in the same organisation,
#                                      which has no bot of its own, now reaches it, and the bot reads its
#                                      brief with the operator's bot's secret. The organisation sees the
#                                      bot's name and nothing else. Set to `context: full`, the brief names
#                                      the calling organisation's external reference, the number called and
#                                      the caller's number, in the shape the published fixture pins; a
#                                      second call whose caller withheld their number (`Privacy: id`, an
#                                      anonymous From) is sent as withheld, the number nowhere in the brief
#   a new organisation starts with    200: `voice-bot apply` turns the setting on and says only that
#     a flow to that bot               changed; the organisation that existed keeps its flows unchanged; a
#                                      new one starts with one published flow on its catch-all, and a call
#                                      from its only trunk's address, for a number nobody claims, reaches
#                                      the operator's bot and is heard
#   organisations kept to the         200 through the operator's bot: `voice-bot apply` turns
#     operator's bot                   `organisations_may_add_bots` off, a second bot is refused 409, and
#                                      the call the organisation's own bot would have taken reaches the
#                                      operator's stub instead
#   a voice bot transfers the        cold to an extension: the phone is rung beside the bot, bridged on
#     caller                           answer, the bot's socket closed, the call `transferred`; nobody
#                                      answering is `no_answer` with the caller still at the bot; an
#                                      unlisted name and a number with "any number" off are each 403
#                                      with their reason; a number with it on goes out through the outbound
#                                      flow's trunk and number to a carrier, audio all four ways; a number
#                                      that is one of the organisation's own extensions rings that phone
#                                      instead and places nothing out; a REFER
#                                      the caller's side declines is `refused` and the caller stays
#   a voice bot's warm transfer      the caller is taken off the bot and hears the hold prompt looping; the
#                                      same bot consults the destination on a `kind: consult` session told the
#                                      summary and no destinations; accepted, the two are joined with audio
#                                      both ways and both bot streams closed; declined, the caller is back with
#                                      the bot within a second and it is told `declined`; unanswered, `no_answer`
#                                      with no hold prompt the caller is played the regional ringback tone
#                                      (silence only when the organisation asks for it)
#   a brief read without the         404 with nothing in it, the same answer an unknown session gets:
#     organisation's bot secret        the token in the address names a call and grants nothing, and
#                                      telling the two apart would let a bot enumerate live calls
#   a remote announcement            200 and a BYE for both calls, told apart by what the flow and the engine
#     over HTTPS                       did: the operator's YAML (remote_announcements, read from the file
#                                      SIPHON_PBX_CONFIG names) lets the PBX reach an HTTPS endpoint on this
#                                      run's address and trust the throwaway authority that signed it, and the
#                                      console's test of the endpoint is refused before that and plays after.
#                                      A call to a flow whose block names an endpoint that serves a WAV POSTs
#                                      the call id, a signature over the exact body made with the signing
#                                      secret the create showed once (verified by an independent Python
#                                      HMAC), and the context (the organisation and the
#                                      number called at `full`, none at `none`), the engine sends the caller
#                                      the audio, and the block is left by `next`. The same block on an
#                                      endpoint that answers 500 is left by `unavailable` and the caller is
#                                      sent no audio. Deleting an endpoint a flow names is refused 409
#   a SUBSCRIBE for its own mailbox  the counts of the mailbox its extension owns, then a fresh NOTIFY
#                                      when a message is left in it and another when that message is
#                                      played back, then Expires: 0 and the terminating NOTIFY
#                                      (RFC 3842 / RFC 6665)
#   a ring group a phone answers     one leg per branch on the call's record, each under the Call-ID
#                                      siphon-sip generated for it: the phone that answered (last of
#                                      the three, so the answer cannot have been guessed from the
#                                      group's order), the registered one cancelled because it did,
#                                      and no leg at all for the member nobody registered. The
#                                      answering leg's own SIP and pcap read back from the call
#   a prompt and then a ring          the caller is answered for the greeting and the phone is rung for it
#                                      anyway: the phone's INVITE carries no SDP (siphon-sip places it as
#                                      a call of its own and anchors it), and the caller gets the bridge's
#                                      re-INVITE handing it that phone. Neither message existed before —
#                                      a ring after a prompt reached nobody at all
#   the same with a ring group        both phones ring, the one that answers is bridged and named on the
#                                      record, and the one still ringing when the bridge formed is
#                                      recorded as cancelled because of it
#   a recorded call bridged to a     TWO parts, each holding real non-silent PCM when decoded by something
#     plain-RTP carrier                other than our own writer. A recording is attached to the media
#                                      engine's session for the call, and bridging a second party onto an
#                                      answered caller replaces that session and closes it — so one part
#                                      is the fault this exists to prevent: a recording that stops the
#                                      moment the two parties can hear each other, with the call record
#                                      reading perfectly healthy. The engine's own log has to report two
#                                      closures of some length, and the volume is left clean
#   the same call bridged to an      TWO parts as well, and the engine's own word that it got them by
#     SRTP phone                       tapping the plaintext of a crypto bridge. Two encrypted parties
#                                      sharing a codec used to be refused outright, because the engine
#                                      relayed their packets without decoding them; it now taps each side
#                                      of the bridge. Every phone here answers SRTP, so this is the shape a
#                                      live deployment meets most. The bridge-tap line is what keeps the
#                                      step honest: two parts alone would also appear if the phone had
#                                      quietly negotiated plain RTP. The callee's own direction is NOT
#                                      proven here — SIPp cannot encrypt, so this phone sends no media and
#                                      the second part is the caller mixed against its silence
#   a call picked up at another desk  a caller is rung at one extension and a second phone dials the
#                                      pickup code while it is still alerting. Three things have to come
#                                      out of that at once, and any two of them without the third is a
#                                      pickup that looks like it worked: the desk that was rung gets a
#                                      CANCEL (read off that phone's own exit status, so a pickup that
#                                      left it ringing on fails here), the caller is answered and
#                                      re-INVITEd onto the phone that grabbed it, and the engine's own
#                                      per-leg counters show audio crossing in BOTH directions. The call
#                                      log then reads exactly as a ring that extension answered, with the
#                                      rung leg kept as cancelled, and the picker's own call names the
#                                      code it dialled. Then the same code with nothing ringing, which has
#                                      to take the block's nothing-ringing port and NOT its failed one —
#                                      and which is also what proves the registry drained when the ring
#                                      ended, since a stale offer would be claimed here instead
#   a trunk that registers, added     it registers with the carrier while the stack runs: no re-render,
#     through the API                   no restart of siphon-sip, one binding and not two, and a digest a
#                                      fake registrar verifies against the password only the database
#                                      held. Deleted, the binding is cleared with Expires: 0. And the
#                                      route it is all served over is refused without siphon-sip's token.
#                                      Saving it also pushes: siphon-sip logs a refresh of both sources,
#                                      which its own poll never writes, so the binding exists seconds
#                                      after the save rather than up to a minute later
#   a trunk set by name with an      refused its password without the trunks:secrets scope (403) and
#     operator token                   nothing created; with it, created (201), and the fake registrar
#                                      verifies a digest over the password only that request carried. Set
#                                      again it is the same trunk (200), moving it is refused without the
#                                      scope, the audit log names the token, and deleting clears the binding
#   an extension and its             a token with extensions:write alone creates the extension (201, then
#     credential set with             200) and is refused a credential (403, naming extensions:credentials);
#     operator tokens                 with that scope too the credential is issued once, and a phone REGISTERs
#                                      with it (200) and not with a wrong password. Rotated, the old password
#                                      is refused and the new one registers; revoked, none does. The audit
#                                      log names the token and holds no password
#   numbers and the default flow    an organisation a token created is refused the default flow with no
#     set with operator tokens        voice bot (409) and given it with one (201, then 409 `flow_exists` with
#                                      its id); a number attached by the flow's name is a new version (201,
#                                      then 200 and none), a SIPp call to it reaches the flow and the
#                                      deployment's bot, and detached (204, then 404) the same call is
#                                      answered 404. Each write is refused without its scope, and the audit
#                                      log names the token
#   a greeting and then a bot        one 200 — the announcement's — and the bot is then given that
#                                      answered leg rather than answering again, with the caller's audio
#                                      crossing both ways on it. Refused outright before siphon-rtp
#                                      0.10.0, and its media is asserted to equal what the answering path
#                                      reported, not a literal of its own: the attach carries a media
#                                      profile since siphon-sip 1.12.0, and before it the same bot came up
#                                      at the line's own 8 kHz with the canceller and barge-in off
#   a bot that hands the call back   the flow leaves the bot by an option's port, takes the audio back and
#                                      then plays a prompt to the caller and records a message from it.
#                                      A stored message with real audio in it can only come from the
#                                      engine reading the caller's media off a leg it holds again
#   a bot this PBX runs itself       the flow reaches the deployment's own voice runtime, whose brief
#                                      carries the organisation's provider configuration and its key; the
#                                      runtime builds a pipeline from it, the model is asked with the
#                                      operator's own instructions and the flow's option list, the
#                                      synthesiser's audio reaches the caller (the engine's own
#                                      packets_out, not a socket that opened), and the tool call the model
#                                      makes becomes the report the flow routes on. No API key and no
#                                      request off this machine: the provider is a fake OpenAI-compatible
#                                      endpoint in the harness, which works because "any OpenAI-compatible
#                                      base URL" is a provider kind the product already offers
#   the same bot, reporting nothing  unavailable, although the model talked. The flow's option list
#                                      decides and the words do not — and it is the control showing the
#                                      step above did not pass because every hosted call reaches `sales`
#   a bot naming a local model       unavailable, with the runtime saying it was built without the models
#                                      that run in its own process, and the provider never reached at all.
#                                      Those models are shipped and configurable and have run on no host
#                                      this project has; the refusal is the half that is provable
#   a model a hosted bot uses        409 on deleting it, and 204 on deleting one nothing names
#   a transcribed conversation       the media engine dials the transcriber TWICE for one call, and the
#                                      two streams are not alike: the first carries the caller alone in
#                                      mono, because a tee on the anchored leg has no second party to
#                                      interleave, and the second carries both parties interleaved with
#                                      audio on both channels. The second exists only because the copy is
#                                      re-issued after the bridge, which detaches the first — so a
#                                      transcript taken from the first alone would be a transcript of the
#                                      greeting that reads as a transcript of the call. The stored row has
#                                      to hold both speakers, the engine's own frames_sent has to be
#                                      non-zero, and the transcript is posted on a session token only a
#                                      served call ever knows, refused for a credential that is not the
#                                      transcriber's
#   a flow with no transcribe step   nothing is copied at all, with the same transcriber still configured
#                                      and the call reaching a published flow that answers it — so the
#                                      absence is the step's and not a call that never got anywhere
#   a transcribe step run first      the step at the top of a flow, before anything has answered: it takes
#                                      its next port, the copy starts at the answer, and the bridge puts it
#                                      back. Its failed port hangs up, so the port is on the wire
#   a transcriber this PBX runs      the same conversation, with the deployment's own voice runtime on the
#                                      other end of the engine's socket instead of a service somebody else
#                                      runs. The call's assertions are deliberately the step above's — both
#                                      stretches, both speakers in the stored row, the engine's own
#                                      frames_sent — because a transcript means the same thing either way.
#                                      What is new is the leg past the runtime, asserted on the provider's
#                                      own record: a whole call's audio arrived as a WAV, under the model
#                                      the organisation configured, with the organisation's own key. And
#                                      `summarise: true` here, which the step above leaves off, so the
#                                      summariser's own leg to the language model is exercised apart from
#                                      the transcript's
#
# The offline-ring case proves the dial verb is wired end to end against the real stack (the extension is
# not registered, so siphon-sip answers "no contact"); the ring group above is the case where a registered
# phone actually answers and the legs of that call are read back.
#
# Not covered: a call arriving while siphon-pbx is away. It was written off against the release this script
# was first written for, where siphon-sip meant to answer 503, the response never left, its script executor
# stalled and siphon-sip stopped itself 30 seconds later. **That reason has not been re-checked against the
# pinned release**, so treat this as a gap in the script rather than as something the stack cannot do.
#
# Needs Docker with Compose 2.24 or newer, curl and jq. Everything the stack publishes goes to
# loopback, at a free port except for the media window, which has to keep its own numbers (see
# below), so it runs next to anything else on the machine. SIPHON_PBX_E2E_PROJECT names the
# compose project and the image it builds (siphon-pbx-e2e unless set), so two runs can share a Docker
# host. KEEP=1 leaves the stack running afterwards.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$here/build_once.sh"
deploy="$(dirname "$here")"
# HOST_NETWORK=1 runs the stack the way the deployment does: every service on the host's own network
# namespace, nothing published (deploy/docker-compose.host.yml). That shape binds the machine's own
# interfaces, so each such run takes an address in 127.0.0.0/8 of its own and derives every bind from it
# (see the address block below). Several therefore fit on one machine, which is what let the CI job for
# this shape drop its concurrency group. A developer with a WILDCARD bind on one of the stack's ports —
# 0.0.0.0:5060 is the usual one, a softphone — will still see it refuse, because a wildcard holder blocks
# every address for that port and no per-run address can get around it.
host_network="${HOST_NETWORK:-0}"
project="${SIPHON_PBX_E2E_PROJECT:-siphon-pbx-e2e}"
sipp_image="ctaloi/sipp:latest@sha256:c459f2340443ddcc159227efc798217dbdaad0dbe88b76b78b1a876aa271986a"
# The stub voice bot runs in this, because nothing in the stack has Python: the runtime image is
# debian-slim with ca-certificates and openssl, and siphon-rtp's has no shell at all. Digest-pinned like
# every other image here. The bot script itself is standard library only — no pip install, ever.
python_image="python:3.13-alpine@sha256:79e7a9b9ff1cbceff819f856fb374477792a5967759d94df266de7b7b4120e6f"
# Where the stub voice bots listen, inside the shared namespace. Free in both compose shapes, and clear of
# every port the stack binds there (5060, 5061, 8080, 8081, 8090, 8888, 9060, 9091, 9092, 9109).
#
# Two of them, because an organisation may have several bots and a flow names which one it wants. One bot
# cannot show that: a harness with a single bot passes identically with the name ignored. So both listen at
# once, at addresses of their own, each reporting a different option — and the port the call leaves by is
# what says which bot was dialled.
BOT_PORT=9101
SECOND_BOT_PORT=9102
# Where the deployment's own voice runtime listens, and where the fake AI provider its briefs point at
# does. Both inside the same shared namespace, clear of the stub bots above (9101-9103) and of every port
# the stack binds (5060, 5061, 8080, 8081, 8090, 8888, 9060, 9091, 9092, 9109).
#
# The runtime is a container of the compose project rather than one started per step, because it is what
# the voice overlay actually deploys and the point of running it here is to run the deployed thing. The
# provider is started per step, so what it was asked for is read from a file of that step's own.
VOICE_RUNTIME_PORT=9111
PROVIDER_PORT=9112
# Where the stub transcriber listens, inside the same namespace. Clear of the stub bots (9101-9103), the
# voice runtime and its provider (9111-9112), and of every port the stack binds there (5060, 5061, 8080,
# 8081, 8090, 8888, 9060, 9091, 9092, 9109).
TRANSCRIBER_PORT=9200
# Where the fake carrier's registrar listens, inside the same namespace: clear of every port the stack
# binds, of the SIPp signalling ports (5070-5086) and of the loopback carrier's 5090.
REGISTRAR_PORT=5092
# Where the recording receiver listens, inside the same namespace: clear of the stub bots (9101-9103), the voice
# runtime and its provider (9111-9112), the transcriber (9200) and every port the stack binds there.
RECEIVER_PORT=9300
# Where the call detail record receiver listens, in the same namespace and clear of the same ports.
CDR_RECEIVER_PORT=9301
run="$(date +%s)"

# The address this run's stack answers on, and the address of a caller no trunk of it names.
#
# In the published-port shape the stack has a network namespace of its own, so loopback inside it is its
# own: 127.0.0.1 is the whole of the topology and nothing below moves. On the host's own namespace loopback
# is the machine's, shared with every other stack on it — which is why only one such run used to fit, and
# why the CI job for that shape carried a global concurrency group that cancelled whoever was queued rather
# than let two run. 127.0.0.0/8 is entirely local, so a host-namespace run takes a /24 out of it and
# derives every bind from that: the stack answers on <prefix>.1, and <prefix>.2 is the stranger the
# dropped-call steps call from. Two runs on different /24s share nothing, so no group is needed.
#
# The /24 is derived from the project name, so a re-run picks the same one, then walked forward until one
# is genuinely free (pick_address.py — a checksum collides, and a silently shared address would read as a
# product fault rather than as contention). SIPHON_PBX_E2E_ADDRESS forces the prefix instead, which is how
# the collision control is written: two runs handed the same prefix must not both come up.
#
# What a per-run address does NOT buy, worth knowing before reading a bind failure: it separates runs from
# each other, not from anything on the machine holding a wildcard bind on the same port. A process on
# 0.0.0.0:5060 blocks every address for that port — which is precisely what this job used to do to its own
# successor, and why moving the SIP listener off 0.0.0.0 is the half of this that matters.
if [ "$host_network" = 1 ]; then
  address_prefix="${SIPHON_PBX_E2E_ADDRESS:-}"
  if [ -z "$address_prefix" ]; then
    address_prefix="$(docker run --rm --network host \
      --volume "$here/pick_address.py:/pick_address.py:ro" "$python_image" \
      python /pick_address.py \
      --start "$(($(cksum <<<"$project" | cut -d' ' -f1) % 254))")" || exit 1
  fi
  stack_address="$address_prefix.1"
  stranger_address="$address_prefix.2"
  # A third source, for the one organisation whose trunk is not the loopback carrier's (see `direct_dial_carrier`).
  second_carrier_address="$address_prefix.3"
  printf 'this run has %s.0/24: the stack on %s, a stranger on %s\n' \
    "$address_prefix" "$stack_address" "$stranger_address"
  # siphon-sip's SIP and metrics listeners, and the address the engine relays media on, face this run's
  # own address rather than every interface — the one way this differs from a deployment, which leaves
  # SIPHON_PBX_SIP_BIND at 0.0.0.0. docker-compose.host.yml's header says why.
  export SIPHON_PBX_SIP_BIND="$stack_address"
  # And everything internal: the database, both metrics listeners, the control plane, the admin API, the
  # HEP collector, the internal TLS hop and the names the configs resolve.
  export SIPHON_PBX_TELEPHONY_ADDRESS="$stack_address"
  # The DNS-named-trunk step needs a trunk whose host is a NAME, so that its addresses come from the sweep
  # rather than from the row, and that name has to resolve to the address this run's calls come from.
  # `localhost` does not once a run has an address of its own, so siphon-pbx is given one.
  carrier_name=carrier.test
  carrier_mapping="carrier.test:$stack_address"
else
  stack_address=127.0.0.1
  stranger_address=127.0.0.2
  second_carrier_address=127.0.0.3
  # In this shape `localhost` is exactly the address these calls come from (RFC 6761), and it has to be:
  # Docker REFUSES extra_hosts for a container that joins another's network namespace, which siphon-pbx
  # does here — "conflicting options: custom host-to-IP mapping and the network mode", and the container
  # does not start at all. So the name is forked by shape rather than the mapping being added in both.
  carrier_name=localhost
  carrier_mapping=""
fi

# Every call comes from inside the stack, so siphon-sip advertises the address that stack answers on.
export SIPHON_PBX_SIP_ADDRESS="$stack_address"
# The restart assertions observe the SDK handshake; a caller's warn-only filter hides it.
export RUST_LOG=info
# A node id that is not the default, so the System view step can tell the configured value reaching both
# siphon-pbx and the siphon-sip file it renders from a default that merely agrees with itself. Every restart
# step below runs under it too, which is what shows the media engine re-attaching by a configured identity.
export SIPHON_PBX_NODE_ID=e2e-node-a
# The SIPp phones register once and are rung again long after, never refreshing as a real phone does, and a
# part of this suite runs longer than the 300 s default ceiling. 40 minutes outlasts any part and is still below
# the hour the phones ask for, so the 1+23 step sees the ceiling applied and the setting carried end to end.
export SIPHON_PBX_REGISTRATION_MAX_EXPIRES=2400
# The compose files publish "<port>:<container port>"; the address with an empty port makes that
# "<address>::<container port>", a free port on that address which Docker picks. Nothing publishes anything
# in the host-namespace shape, so these are the published-port shape's alone.
export SIPHON_PBX_PORT="$stack_address:"
export SIPHON_PBX_SIP_PORT="$stack_address:"
export SIPHON_PBX_HEP_PORT="$stack_address:"
# Media ports cannot take a random host port the way the ports above do: the port the engine binds is
# the port it advertises, so host and container port must be the same number. The project name picks
# the window instead, keeping it below the ephemeral range, so this run, a tls.sh run and another
# run of this script can all be up on one machine.
#
# So the media window is separated by the WINDOW and not by the address, in both shapes, and that predates
# this run having an address at all. The window is what a port number has to agree on end to end; the
# address the engine relays on follows this run's own anyway, which makes two runs doubly disjoint.
media_base=$((30000 + $(cksum <<<"$project" | cut -d' ' -f1) % 160 * 16))
export SIPHON_PBX_MEDIA_BIND="$stack_address:"
export SIPHON_PBX_MEDIA_PORT_MIN=$media_base
export SIPHON_PBX_MEDIA_PORT_MAX=$((media_base + 15))
export PROMETHEUS_PORT="$stack_address:"
# The voice overlay's own settings. The runtime is built WITHOUT the models that run in its own process:
# they are gigabytes of wheels, they need a host that can run them, and what this run proves about them is
# that a runtime built without them refuses a brief asking for one rather than half-serving the call.
export SIPHON_PBX_VOICE_RUNTIME_PORT="$VOICE_RUNTIME_PORT"
export SIPHON_PBX_VOICE_LOCAL_MODELS=0
# The operator address. The organisation answers on office.test; curl sends both names to the port
# the stack is published on, so no name has to resolve.
export SIPHON_PBX_PUBLIC_URL=http://pbx.test:8080
port=""

work="$(mktemp -d)"
mkdir "$work/scenarios"
operator_cookies="$work/operator-cookies"
office_cookies="$work/office-cookies"

layers=(-f "$deploy/docker-compose.yml" -f "$deploy/docker-compose.telephony.yml"
  -f "$deploy/docker-compose.build.yml" -f "$deploy/docker-compose.telephony.build.yml")
# The voice overlay, in every run. A bot this PBX runs is the one feature here whose whole point is the
# container the overlay adds, so testing it without the overlay would test something else. It costs one
# image build, cached between runs on its pinned requirements.
#
# **Before the host-namespace layer, and that order is load-bearing.** `network_mode` is a scalar, so the
# last layer naming it wins: with these the other way round the runtime would keep
# `service:telephony-net` in the host shape, sit alone in the pause container's namespace, and every call
# to a bot this PBX runs would take the flow's unavailable port with the engine's dial reaching nothing.
layers+=(-f "$deploy/docker-compose.voice.yml")
# The geo layer, in every run, with the test databases beside this script (fixtures/geoip/README.md). With no
# rules set it decides nothing, so it changes no other step; the geo step sets rules and clears them.
export SIPHON_PBX_GEOIP_DIR="$here/fixtures/geoip"
layers+=(-f "$deploy/docker-compose.geoip.yml")
# A recorded call's upload waits a minute after its first failed attempt in production and doubles from there.
# The step that proves a receiver that is down and then up still gets the call cannot wait minutes, so this run
# shortens only that setting (SIPHON_PBX_RECORDING_DELIVERY_FIRST_RETRY_SECONDS, documented in
# docs/configuration.md): the code that retries is the one that ships, with a different first wait.
export SIPHON_PBX_RECORDING_DELIVERY_FIRST_RETRY_SECONDS=2
# A voice bot's own audio settings travel to siphon-sip per call as `media_flags` beside the profile, which
# needs a siphon-sip release that takes them. MEDIA_FLAGS_SINCE is the first one that does: left empty, the
# step proving them ("a bot's own audio setting reaches the engine per call") prints SKIPPED and the stack is
# started exactly as it always was. **To turn the step on at the pin, set it to that release's version**; it
# then runs whenever the siphon-sip image docker-compose.telephony.yml pins is that release or later, and
# fails rather than skips from then on.
MEDIA_FLAGS_SINCE="1.15.4"
pinned_siphon_sip="$(sed -n 's|.*image: ghcr.io/siphon-project/siphon-sip:\([0-9][0-9.]*\)@.*|\1|p' \
  "$deploy/docker-compose.telephony.yml")"
media_flags_supported() {
  [ -n "$MEDIA_FLAGS_SINCE" ] && [ -n "$pinned_siphon_sip" ] &&
    [ "$(printf '%s\n%s\n' "$MEDIA_FLAGS_SINCE" "$pinned_siphon_sip" | sort -V | head -n 1)" = "$MEDIA_FLAGS_SINCE" ]
}
# Only then, the media engine logs its `siphon_rtp::media` debug lines, because the one that says it built an
# echo canceller for a leg ("echo canceller built") is at debug: it is the step's evidence that a bot's own
# `echo_cancellation: false` reached the engine. A layer of this run's own, so nothing in deploy/ changes.
if media_flags_supported; then
  printf 'services:\n  siphon-rtp:\n    environment:\n      RUST_LOG: "info,siphon_rtp::media=debug"\n' \
    >"$work/engine-debug.yml"
  layers+=(-f "$work/engine-debug.yml")
fi
# The authoritative DNS the SRV-only carrier step resolves through, in the published-port shape only: the
# host-namespace shape resolves through the machine and cannot be pointed at a server of the run's own. This
# is a layer of this directory and never of deploy/, so no deployment can run it.
if [ "$host_network" != 1 ]; then
  layers+=(-f "$here/docker-compose.srv-dns.yml")
fi
# And the runtime's own host-namespace override after both, in its own layer: the host layer cannot carry
# it, since a service it names it also defines, and without the voice layer that service has no image.
if [ "$host_network" = 1 ]; then
  layers+=(-f "$deploy/docker-compose.host.yml" -f "$deploy/docker-compose.voice-host.yml")
fi

# The images go by the project's name too, so a stack never starts from an image another run built. The
# services that get one are read from the layers above by image_override.py, never listed here: a list
# kept by hand missed init-prompts, which then ran the shared tag and was recreated by an unchanged `up`
# whenever another run retagged it.
#
# In the host-namespace shape the layer also gives siphon-pbx the name the DNS-named trunk is reached by,
# pointing at this run's own address (see the address block above for why, and for why only that shape has
# it). Compose merges extra_hosts across layers, so it adds to the ones the host-namespace layer sets.
image="siphon-pbx:$project"
override_arguments=(--run "$project" --out "$work/image.yml")
if [ -n "$carrier_mapping" ]; then
  override_arguments+=(--extra-host "siphon-pbx=$carrier_mapping")
fi
python3 "$here/image_override.py" "${override_arguments[@]}" -- \
  --project-name "$project" "${layers[@]}" || exit 1

compose() {
  docker compose --project-name "$project" "${layers[@]}" -f "$work/image.yml" "$@"
}

# The arguments that put a SIPp container where it can reach the stack: inside the shared namespace
# when the stack has one, on the host's own when every service is already there.
sipp_network() {
  if [ "$host_network" = 1 ]; then
    printf '%s' "--network host"
  else
    printf '%s' "--network container:$(compose ps --quiet telephony-net)"
  fi
}

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

# The scenarios below are split into parts that run as parallel CI jobs, each on a stack of its own.
# SIPHON_PBX_E2E_PART=<part>/<parts>, e.g. 2/3, runs one part; unset it runs every scenario, in order,
# as one run always did. Every scenario is written `if step <tag> "<name>"; then ... fi`. The tag is the
# part that owns it (a scenario is owned by exactly one) and, after a +, the other parts that run it too
# because a later scenario of theirs reads a variable or calls a function it defines. Scenarios always run
# in their original order, so a part is the full run with the scenarios outside it left out.
# deploy/e2e/test_telephony_parts.py checks the tags in CI: one owner each, every part owns some, and a part
# runs whatever its scenarios take from an earlier one. A part that ends having run none of its own fails
# here, so a filter that matches nothing cannot pass.
e2e_parts=3
part_selected=""
if [ -n "${SIPHON_PBX_E2E_PART:-}" ]; then
  [[ "$SIPHON_PBX_E2E_PART" =~ ^([1-9])/([1-9])$ ]] ||
    fail "SIPHON_PBX_E2E_PART is <part>/<parts>, not '$SIPHON_PBX_E2E_PART'"
  [ "${BASH_REMATCH[2]}" = "$e2e_parts" ] ||
    fail "SIPHON_PBX_E2E_PART names ${BASH_REMATCH[2]} parts and this script has $e2e_parts"
  part_selected="${BASH_REMATCH[1]}"
  [ "$part_selected" -le "$e2e_parts" ] || fail "SIPHON_PBX_E2E_PART names part $part_selected of $e2e_parts"
fi
scenarios_seen=0
scenarios_owned=0
scenarios_setup=0
# step <tag> <name>: announces a scenario and says, by its status, whether this run takes it.
step() {
  local tag="$1" owner setup
  shift
  [[ "$tag" =~ ^([1-9])(\+([1-9]+))?$ ]] || fail "scenario '$*' has no part tag (got '$tag')"
  owner="${BASH_REMATCH[1]}"
  setup="${BASH_REMATCH[3]}"
  scenarios_seen=$((scenarios_seen + 1))
  if [ -z "$part_selected" ] || [ "$owner" = "$part_selected" ]; then
    scenarios_owned=$((scenarios_owned + 1))
  elif [[ "$setup" == *"$part_selected"* ]]; then
    scenarios_setup=$((scenarios_setup + 1))
  else
    printf -- '-- left to part %s: %s\n' "$owner" "$*"
    return 1
  fi
  printf '== %s\n' "$*"
}

# A rung phone's own verdict on the call it took, read from its exit status and nowhere else.
#
# SIPp carries on with a call whose check failed: the phone still answers, the caller's half still
# passes, and the only thing that says so is the phone's own exit status. A phone started detached and
# then removed therefore asserts nothing, however many checks its scenario holds — which is how a check
# for the From host a phone is shown passed against a release that showed it the wrong one. Every step
# that starts a phone it expects to finish its call ends with this, before the container is removed.
phone_passed() { # <container> <what the phone was there to check>
  local status
  status="$(timeout 60 docker wait "$1" 2>/dev/null || echo "did not finish")"
  if [ "$status" != 0 ]; then
    docker logs "$1" 2>&1 | tail -n 40 >&2 || true
    docker rm --force "$1" >/dev/null 2>&1 || true
    fail "a rung phone failed its own checks (exit: $status): $2"
  fi
}

finish() {
  local status=$?
  # The carrier SIPp runs detached and outside the compose project, so `compose down` never reaches it.
  if [ -n "${carrier_container:-}" ]; then
    docker rm --force "$carrier_container" >/dev/null 2>&1 || true
  fi
  # The stub voice bot, for the same reason: outside the project, so neither `compose down` nor
  # `teardown.sh` (which sweeps by compose label) would ever find it.
  if [ -n "${bot_container:-}" ]; then
    docker rm --force "$bot_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${first_bot_container:-}" ]; then
    docker rm --force "$first_bot_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${second_bot_container:-}" ]; then
    docker rm --force "$second_bot_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${operator_bot_container:-}" ]; then
    docker rm --force "$operator_bot_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${provider_container:-}" ]; then
    docker rm --force "$provider_container" >/dev/null 2>&1 || true
  fi
  # The ringing caller, for the same reason: detached and outside the project, so nothing else finds it.
  if [ -n "${ringing_container:-}" ]; then
    docker rm --force "$ringing_container" >/dev/null 2>&1 || true
  fi
  # The fake carrier's registrar, the same again.
  if [ -n "${registrar_container:-}" ]; then
    docker rm --force "$registrar_container" >/dev/null 2>&1 || true
  fi
  # The transcription steps' own containers. They are removed inline where the step completes, which is
  # what frees their ports for the step after; these are the paths where an assertion between the run and
  # the removal takes the script out, and without them a failed run leaves a detached SIPp holding 5090.
  if [ -n "${transcriber_container:-}" ]; then
    docker rm --force "$transcriber_container" >/dev/null 2>&1 || true
  fi
  # The recording receiver, outside the project like the stub bots.
  if [ -n "${receiver_container:-}" ]; then
    docker rm --force "$receiver_container" >/dev/null 2>&1 || true
  fi
  # The call detail record receiver, outside the project for the same reason.
  if [ -n "${cdr_receiver_container:-}" ]; then
    docker rm --force "$cdr_receiver_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${transcribed_carrier:-}" ]; then
    docker rm --force "$transcribed_carrier" >/dev/null 2>&1 || true
  fi
  if [ -n "${translator_container:-}" ]; then
    docker rm --force "$translator_container" >/dev/null 2>&1 || true
  fi
  if [ -n "${translated_carrier:-}" ]; then
    docker rm --force "$translated_carrier" >/dev/null 2>&1 || true
  fi
  if [ -n "${early_carrier:-}" ]; then
    docker rm --force "$early_carrier" >/dev/null 2>&1 || true
  fi
  if [ -n "${probed_carrier:-}" ]; then
    docker rm --force "$probed_carrier" >/dev/null 2>&1 || true
  fi
  if [ -n "${hosted_carrier:-}" ]; then
    docker rm --force "$hosted_carrier" >/dev/null 2>&1 || true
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
# A cancelled or timed-out job kills this script with a signal, and bash runs an EXIT trap for one
# only if the signal itself is trapped. Without these the stack is left running on the runner,
# holding volumes no prune can reclaim.
trap 'exit 130' INT
trap 'exit 143' TERM

# request <host> <cookie jar> <method> <path> [json body]
request() {
  local host="$1" jar="$2" method="$3" path="$4" body="${5:-}"
  local arguments=(--silent --show-error --fail-with-body --cookie "$jar" --cookie-jar "$jar"
    --resolve "$host:$port:$stack_address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}

# api_call <method> <path> [json body]: as the organisation's administrator, on its hostname.
api_call() { request office.test "$office_cookies" "$@"; }

# operator_call <method> <path> [json body]: as the operator, at the operator address.
operator_call() { request pbx.test "$operator_cookies" "$@"; }

uri_encoded() { jq -rn --arg value "$1" '$value | @uri'; }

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

# provisioning_token <name> <scopes>: issue an operator token with the one-shot, into a directory of its own, and
# print it. The one-shot names a token by the second it was issued, so a second one waits it out.
provisioning_token() {
  local directory="$work/operator-token-$1"
  mkdir -p "$directory"
  SIPHON_PBX_OPERATOR_TOKEN_DIR="$directory" SIPHON_PBX_OPERATOR_TOKEN_OPERATOR=operator@example.com \
    SIPHON_PBX_OPERATOR_TOKEN_SCOPES="$2" \
    compose --profile operator-token run --rm --no-deps -T operator-token >/dev/null 2>&1 ||
    fail "the operator-token one-shot could not issue the $1 token"
  SIPHON_PBX_OPERATOR_TOKEN_DIR="$directory" \
    compose --profile operator-token run --rm --no-deps -T --entrypoint cat operator-token /out/operator-token
}
# token_call <token> <method> <path> [json body]: as a program holding the token. No cookie and no
# X-Requested-With. Prints the body, then the status on its own line.
token_call() {
  local token="$1" method="$2" path="$3" body="${4:-}"
  local arguments=(--silent --show-error --resolve "pbx.test:$port:$stack_address" --request "$method"
    --header "authorization: Bearer $token" --write-out '\n%{http_code}')
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://pbx.test:$port/api/v1$path"
}

# publish_flow <flow document>: creates, saves and publishes a flow; prints its id.
publish_flow() {
  local document="$1" expect_warning="${2:-}" name id validation
  name="$(jq -r .name <<<"$document")"
  own_flow_numbers "$document"
  id="$(api_call POST /flows "$(jq -cn --arg name "$name" '{name: $name}')" | jq -r .id)"
  validation="$(api_call PUT "/flows/$id/draft" \
    "$(jq -cn --argjson flow "$document" '{revision: 1, flow: $flow}')" | jq -c .validation)"
  if [ -z "$expect_warning" ]; then
    jq -e '.issues == []' <<<"$validation" >/dev/null ||
      fail "the flow \"$name\" does not validate: $validation"
  else
    # The warning has to be there, has to be a warning rather than an error, and has to be the only thing
    # said about the flow. "Warnings are allowed" on its own would let a new one through unnoticed.
    jq -e --arg code "$expect_warning" '[.issues[] | select(.code == $code and .severity == "warning")]
      | length == 1' <<<"$validation" >/dev/null ||
      fail "the flow \"$name\" should warn $expect_warning: $validation"
    jq -e --arg code "$expect_warning" 'all(.issues[]; .code == $code)' <<<"$validation" >/dev/null ||
      fail "the flow \"$name\" says more than $expect_warning: $validation"
  fi
  api_call POST "/flows/$id/publish" '{"revision": 2}' |
    jq -e '.result == "published"' >/dev/null || fail "the flow \"$name\" was not published"
  printf '%s' "$id"
}

# upload_prompt <name> <wav file>: uploads a prompt as the organisation's administrator; prints its id.
# The prompt is the raw WAV body with an audio/wav content type, named in the query string.
upload_prompt() {
  curl --silent --show-error --fail-with-body --cookie "$office_cookies" --cookie-jar "$office_cookies" \
    --resolve "office.test:$port:$stack_address" --header "x-requested-with: siphon-pbx" \
    --header "content-type: audio/wav" --data-binary "@$2" \
    "http://office.test:$port/api/v1/prompts?name=$(uri_encoded "$1")" | jq -r .id
}

# le16 / le32 <number>: the number as little-endian bytes, for a RIFF header.
le16() { printf "$(printf '\\x%02x\\x%02x' $(($1 & 255)) $((($1 >> 8) & 255)))"; }
le32() {
  printf "$(printf '\\x%02x\\x%02x\\x%02x\\x%02x' \
    $(($1 & 255)) $((($1 >> 8) & 255)) $((($1 >> 16) & 255)) $((($1 >> 24) & 255)))"
}

# wav_file <path> <milliseconds> <sample rate> <channels>: a WAV of 16-bit PCM silence, built from the
# RIFF layout. Written here rather than committed so a prompt of any size costs the repository nothing:
# what a test needs from a prompt is its length in bytes, which the rate and channel count decide.
wav_file() {
  local path="$1" milliseconds="$2" rate="$3" channels="$4"
  local align=$((channels * 2))
  local data=$((milliseconds * rate / 1000 * align))
  {
    printf 'RIFF'
    le32 $((36 + data))
    printf 'WAVEfmt '
    le32 16
    le16 1
    le16 "$channels"
    le32 "$rate"
    le32 $((rate * align))
    le16 "$align"
    le16 16
    printf 'data'
    le32 "$data"
  } >"$path"
  head -c "$data" /dev/zero >>"$path"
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

# place_call <dialled number> <expected final status> <call id> [source address]
place_call() {
  local number="$1" status="$2" call_id="$3" from="${4:-$stack_address}"
  local scenario="invite_$status.xml" log="$work/sipp-$call_id.log"
  sed "s/EXPECTED_STATUS/$status/" "$here/invite_final_uac.xml" >"$work/scenarios/$scenario"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$scenario" -i "$from" -p 5070 -s "$number" -cid_str "$call_id" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$log" 2>&1; then
    tail -n 40 "$log" >&2
    fail "the call to $number did not end in $status"
  fi
}

# place_dropped_call <dialled number> <call id> [source address]: a call that must get no final response at
# all. Fails if one arrives, because the scenario has no recv for it and SIPp aborts the call over an
# unexpected message. siphon-sip's automatic 100 Trying is expected — see the scenario for why it is not
# ours to suppress.
#
# The source address is a parameter because whether a call is dropped turns on its source and nothing else.
# Once the loopback carrier trunk exists, the address this stack answers on is a configured peer and no
# longer a stranger — but this run holds a whole /24, so another address in it is a source that trunk does
# not name, and it is not another run's stack either.
place_dropped_call() {
  local number="$1" call_id="$2" from="${3:-$stack_address}" log="$work/sipp-$call_id.log"
  cp "$here/invite_dropped_uac.xml" "$work/scenarios/invite_dropped_uac.xml"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/invite_dropped_uac.xml" -i "$from" -p 5080 -s "$number" -cid_str "$call_id" \
    -m 1 -timeout 30s "$stack_address:5060" >"$log" 2>&1; then
    tail -n 40 "$log" >&2
    fail "the call to $number got a final response, and it should have been dropped in silence"
  fi
}

# direct_dial_carrier <api function> <address>: a trunk of the organisation that function speaks for, whose source is
# <address>, so that a call from there is a carrier's and may ring one of that organisation's extensions. The trunk's
# id is printed; the caller deletes it when its step is done.
#
# An extension is rung directly only by the organisation's own registered phones and by a trunk of that same
# organisation: siphon-pbx never challenges an INVITE, so a source nobody configured is a stranger however the
# Request-URI is written. A step that stands in for a carrier delivering a call to an extension therefore needs the
# carrier to exist, and one that runs before the loopback carrier trunk is created makes its own.
direct_dial_carrier() {
  local api="$1" address="$2" trunk
  trunk="$("$api" POST /trunks "$(jq -cn --arg host "$address" '{
    name: "Direct-dial carrier",
    direction: "inbound",
    host: $host,
    port: 5090,
    transport: "udp",
    authentication: "ip",
    source_networks: [$host]
  }')" | jq -r .id)"
  [ -n "$trunk" ] && [ "$trunk" != null ] || fail "the direct-dial carrier trunk was not created at $address"
  printf '%s' "$trunk"
}

# wait_for_binding_from <extension> <port>: until the extension's binding from that port has reached siphon-pbx
# with a source, which is what ties a call from that port to the extension. Defined here, with the other
# helpers, because steps in different shards use it.
wait_for_binding_from() {
  local source=""
  for _ in $(seq 40); do
    source="$(api_call GET /extensions/registrations |
      jq -r --arg number "$1" --arg port ":$2;" '[.[] | select(.number == $number) | .contacts[] |
        .source // empty | select(contains($port))] | first // empty')"
    if [ -n "$source" ]; then
      return 0
    fi
    sleep 0.5
  done
  fail "extension $1's binding from port $2 never reached siphon-pbx with a source"
}

# metric <sample>: one Prometheus sample's value from siphon-pbx's own metrics listener. Nothing
# publishes that port on purpose (docker-compose.yml says so), so it is read from inside the container —
# with bash's own TCP redirection, since the runtime image carries no HTTP client.
#
# The address is passed in rather than written here: on the host's own namespace the container's loopback
# is the machine's, and this run's siphon-pbx bound its own address in it, so 127.0.0.1 would reach
# whatever else is on the machine or nothing at all.
metric() {
  local sample="$1"
  compose exec -T siphon-pbx bash -c \
    'exec 3<>/dev/tcp/"$1"/9109; printf "GET /metrics HTTP/1.0\r\nHost: metrics\r\n\r\n" >&3; cat <&3' \
    metrics "$stack_address" |
    awk -v sample="$sample" '$1 == sample {print $2}'
}

# place_answered_call <dialled number> <call id>: a call that is answered, plays, and is hung up by
# siphon-pbx once the flow finishes.
place_answered_call() {
  local number="$1" call_id="$2" log="$work/sipp-$call_id.log"
  cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/invite_answered_uac.xml" -i "$stack_address" -p 5072 -s "$number" -cid_str "$call_id" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$log" 2>&1; then
    tail -n 40 "$log" >&2
    fail "the answered call to $number did not complete"
  fi
}

# register_phone <sip domain> <extension> <password> [timeout] [local port] [source address]: a phone REGISTERs with
# digest auth. Exit 0 when it gets the 200 OK, non-zero otherwise. siphon-sip challenges with the SIP
# domain as the realm (the minimal REGISTER script) and verifies the digest against the sip_credentials
# view.
#
# The local port is a parameter because the registrar keys the binding on the connection's own source, and
# a call out is placed only for a caller tied to a live registration: a phone that means to call has to
# register from the port it will call from.
register_phone() {
  local domain="$1" extension="$2" password="$3" timeout="${4:-30s}" port_local="${5:-5071}"
  local from="${6:-$stack_address}"
  cp "$here/register_uac.xml" "$work/scenarios/register_uac.xml"
  # A token unique to this run goes in the Via branch (register_uac.xml explains why SIPp's own
  # [branch] is not enough): without it, two runs from the same port are one SIP transaction and the
  # registrar replays the first run's answer to the second, so a wrong password rides a prior success.
  printf 'SEQUENTIAL\n%s;%s;r%s\n' "$domain" "$extension" "$(date +%s%N)" >"$work/scenarios/register.csv"
  # The messages go to a directory SIPp can write (it cannot write beside its read-only scenario), and are
  # printed when the register fails: the statistics screen only says that something unexpected arrived, not
  # what, and which response a registrar gave is the whole of the diagnosis.
  local trace="$work/register-trace-$extension-$port_local" status=0
  rm -rf "$trace"
  mkdir -p "$trace"
  chmod 777 "$trace"
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$trace:/trace" --workdir /trace "$sipp_image" \
    -sf /scenarios/register_uac.xml -inf /scenarios/register.csv -au "$extension" -ap "$password" \
    -m 1 -timeout "$timeout" -i "$from" -p "$port_local" "$stack_address:5060" \
    -trace_msg -message_file /trace/messages.log \
    >"$work/sipp-register-$extension-$port_local.log" 2>&1 || status=$?
  if [ "$status" != 0 ]; then
    cat "$trace"/messages.log >>"$work/sipp-register-$extension-$port_local.log" 2>/dev/null || true
  fi
  return "$status"
}

# subscribe_refused <expected status> <name> <sip domain> <resource extension> <digest username or "">
#   <its password> <scenario> [sed expression...]: a SUBSCRIBE that has to be answered with that status.
# An empty username sends no credentials, for the refusals that are answered before the digest.
subscribe_refused() {
  local status="$1" name="$2" domain="$3" resource="$4" username="$5" password="$6" scenario="$7"
  shift 7
  local program=(-e "s/EXPECTED_STATUS/$status/") expression
  for expression in "$@"; do
    program+=(-e "$expression")
  done
  sed "${program[@]}" "$here/$scenario" >"$work/scenarios/$name.xml"
  printf 'SEQUENTIAL\n%s;%s;r%s\n' "$domain" "$resource" "$(date +%s%N)" >"$work/scenarios/$name.csv"
  local arguments=(-sf "/scenarios/$name.xml" -inf "/scenarios/$name.csv" -m 1 -timeout 30s
    -i "$stack_address" -p 5078 "$stack_address:5060")
  if [ -n "$username" ]; then
    arguments+=(-au "$username" -ap "$password")
  fi
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" "${arguments[@]}" \
    >"$work/sipp-$name.log" 2>&1; then
    tail -n 40 "$work/sipp-$name.log" >&2
    fail "a SUBSCRIBE for $resource@$domain was not answered $status ($name)"
  fi
}

# call_record <call id>: prints what siphon-pbx kept of the call.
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

# jq's reading of a timestamp as seconds, fractions dropped: the record's times carry a fractional second only
# when there is one, so they cannot be compared as text.
JQ_SECONDS='def seconds: sub("\\.[0-9]+Z$"; "Z") | fromdateiso8601;'

source "$here/recorded_part.sh"

# start_receiver <signing secret> [extra receiver arguments]: the recording receiver (recording_receiver.py),
# listening on RECEIVER_PORT inside the stack's namespace, checking uploads against $receiver_token and the
# secret it is given, and keeping what it receives in $receiver_dir. Sets `receiver_container`.
start_receiver() {
  local secret="$1"
  shift
  mkdir -p "$receiver_dir"
  receiver_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$receiver_dir:/out" "$python_image" \
    python /scenarios/recording_receiver.py --host "$stack_address" --port "$RECEIVER_PORT" \
    --token "$receiver_token" --secret "$secret" --out /out "$@")"
  local listening=""
  for _ in $(seq 40); do
    if [ "$(said "$receiver_container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the recording receiver did not start listening"
}

stop_receiver() {
  if [ -n "${receiver_container:-}" ]; then
    docker rm --force "$receiver_container" >/dev/null 2>&1 || true
    receiver_container=""
  fi
}

# received <call id> <jq filter over one upload record>: how many logged uploads of that call satisfy the filter.
received() {
  local log="$receiver_dir/received.jsonl"
  [ -f "$log" ] || { echo 0; return 0; }
  jq -s --arg call "$1" "[.[] | select(.call_id == \$call) | select($2)] | length" "$log"
}

# wait_for_upload <call id> <jq filter>: waits up to a minute for an upload of the call that satisfies it.
wait_for_upload() {
  for _ in $(seq 60); do
    [ "$(received "$1" "$2")" -ge 1 ] && return 0
    sleep 1
  done
  [ -f "$receiver_dir/received.jsonl" ] && tail -n 5 "$receiver_dir/received.jsonl" >&2
  fail "the receiver was not sent an upload of the call $1 satisfying: $2"
}

# delivery_of <call id>: the organisation's upload row for the call, as the API lists it.
delivery_of() {
  api_call GET "/recording-deliveries?limit=500" | jq -c --arg call "$1" '[.[] | select(.call_id == $call)] | .[0] // empty'
}

# cdr_received <SIP Call-ID> <jq filter over one logged delivery>: how many logged deliveries of that call's
# call detail record satisfy the filter (cdr_receiver.py logs every request, whatever it answered).
cdr_received() {
  local log="$cdr_dir/received.jsonl"
  [ -f "$log" ] || { echo 0; return 0; }
  jq -s --arg call "$1" "[.[] | select(.sip_call_id == \$call) | select($2)] | length" "$log"
}

# wait_for_cdr <SIP Call-ID> <jq filter> [how many]: waits up to two minutes for that many deliveries of the
# call's record satisfying the filter. A record is frozen a settle window after its call ends, then sent.
wait_for_cdr() {
  local wanted="${3:-1}"
  for _ in $(seq 120); do
    [ "$(cdr_received "$1" "$2")" -ge "$wanted" ] && return 0
    sleep 1
  done
  [ -f "$cdr_dir/received.jsonl" ] && tail -n 5 "$cdr_dir/received.jsonl" >&2
  fail "the CDR receiver was not sent $wanted record(s) of the call $1 satisfying: $2"
}

# wait_for_delivery <call id> <jq filter>: waits up to 90 seconds for the call's upload row to satisfy it.
wait_for_delivery() {
  local row=""
  for _ in $(seq 90); do
    row="$(delivery_of "$1")"
    if [ -n "$row" ] && jq -e "$2" <<<"$row" >/dev/null; then
      return 0
    fi
    sleep 1
  done
  fail "the upload of the call $1 is $row, which does not satisfy: $2"
}

# bot_transfers_audited <call id> <expected>: the voice bot's transfers on that call as the organisation's audit
# log holds them, read over the API: `expected` is `[[action, "to (mode)"], ...]`, oldest first, and each entry
# must be under the bot's own name. Polled briefly, because siphon-pbx writes the entry on a task of its own so
# that an audit log can never hold a call up. The observed shape is printed beside the verdict.
bot_transfers_audited() {
  local call="$1" expected bot_name entries="" observed=""
  expected="$(jq -c . <<<"$2")"
  bot_name="$(api_call GET /voice-bots | jq -r --arg id "$bot_id" '.[] | select(.id == $id) | .name')"
  [ -n "$bot_name" ] || fail "no name for the voice bot $bot_id"
  for _ in $(seq 20); do
    entries="$(api_call GET "/audit?limit=500" | jq -c --arg call "$call" '[.[]
      | select(.actor_kind == "voice_bot"
          and ((.subject | split(" on call ")[1] // "" | split(": ")[0]) == $call))] | reverse')"
    observed="$(jq -c '[.[] | [.action, (.subject | split(" on call ")[0])]]' <<<"$entries")"
    [ "$observed" = "$expected" ] && break
    sleep 0.5
  done
  [ "$observed" = "$expected" ] ||
    fail "the audit log holds $observed for the bot's transfers on $call, not $expected: $entries"
  jq -e --arg name "$bot_name" 'length > 0 and all(.actor == $name)' <<<"$entries" >/dev/null ||
    fail "the bot's transfers on $call are not under its name $bot_name: $entries"
}

# engine_log: siphon-rtp's log with the ANSI escapes stripped. The engine colours its own structured
# fields, so a grep for `field=value` needs them gone; --no-color only takes care of compose's own.
engine_log() {
  compose logs --no-color siphon-rtp | sed "s/$(printf '\033')\[[0-9;]*m//g"
}

# logged <service> <text>: how many of the service's log lines contain the text.
logged() {
  compose logs --no-color "$1" | grep -c -F "$2" || true
}

# logged_field <service> <text>: the same, with the colour escapes stripped first, for matching a
# `name=value` field rather than a message.
#
# **`logged` cannot do it, and the failure is silent.** `--no-color` governs compose's own prefixes, not
# the stack's; tracing writes a field as `<esc>[3mchannels<esc>[0m<esc>[2m=<esc>[0m1`, so `channels=1` is
# not a substring of the line and `logged` answers 0. An assertion of the form `[ "$(logged ...)" -ge 1 ]`
# then fails for the wrong reason, and — worse — one of the form `-lt` passes for the wrong reason. Found
# both ways while writing the transcription step.
logged_field() {
  compose logs --no-color "$1" | sed "s/$(printf '\033')\[[0-9;]*m//g" | grep -c -F "$2" || true
}

# said <container> <text>: how many of a detached container's log lines contain the text. For the
# containers outside the compose project, where `logged` cannot reach. Counted, like `logged`, rather
# than matched with `grep -q`: that exits on the first hit and SIGPIPEs `docker logs`, and under
# `pipefail` the pipeline then reports a failure exactly when the text was found.
said() {
  docker logs "$1" 2>&1 | grep -c -F "$2" || true
}

# ── a translated call ────────────────────────────────────────────────────────────────────────────────
#
# A translator is a WebSocket service the media engine dials with BOTH parties of a connected call: channel 0
# the offerer, channel 1 the answerer, each hearing only what the service sends for them. Everything above the
# media path looks the same whether it worked or not (the verb is accepted, the split starts, the parties hear
# nothing), so what these steps assert is what the stub measured on each channel, what it was told in its brief,
# and what the call kept. The shape is the transcription step's: a greeting, the step, and a dial out to the
# plain-RTP fake carrier that streams, which is the only far end here with audio of its own to translate.
translate_call() { # <number> <call id> [sip port] [media port]: the caller's half, so the steps place it identically
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_transcribed_uac.xml \
    -i "$stack_address" -p "${3:-5076}" -mi "$stack_address" -mp "${4:-6076}" \
    -s "$1" -cid_str "$2" \
    -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$2.log" 2>&1
}
start_translator_stub() { # <extra stub arguments...>: prints the container, once it is listening
  local container listening=""
  container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_translator.py --host "$stack_address" --port "$translator_port" \
    --pbx "http://$stack_address:8080" --secret "$translator_secret" \
    --wrong-secret "a-credential-that-is-not-this-translators" "$@")"
  for _ in $(seq 40); do
    if [ "$(said "$container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || {
    docker logs "$container" 2>&1 | tail -n 20 >&2
    docker rm --force "$container" >/dev/null 2>&1 || true
    fail "the stub translator did not start listening"
  }
  printf '%s' "$container"
}
# wait_for_stub <container>: bounded, because a stub the engine never dialled is still in accept() and would
# never exit; unbounded, a run where nothing was split would hang here instead of failing.
wait_for_stub() {
  for _ in $(seq 60); do
    if [ "$(docker inspect --format '{{.State.Running}}' "$1" 2>/dev/null)" = false ]; then
      break
    fi
    sleep 1
  done
}
# translated_legs <engine log line count before>: the engine's per-leg summary of the call placed since.
translated_legs() {
  local legs=""
  for _ in $(seq 30); do
    legs="$(engine_log | tail -n +"$(($1 + 1))" | grep -E 'leg="(near|far)"' || true)"
    if printf '%s\n' "$legs" | grep -q 'leg="far"'; then
      break
    fi
    sleep 1
  done
  printf '%s' "$legs"
}
translated_leg_field() { # <legs> <leg> <field>
  printf '%s\n' "$1" | grep "leg=\"$2\"" | grep -o "$3=[0-9]\+" | cut -d= -f2 | tail -n 1
}

# switch_translation <method> <call id> [json body]: a live call's translation switched as the console does
# it, which prints "<status>" on the first line and the body after it: the refusals are what is asserted, so
# a failing status is an answer here and not an error.
switch_translation() {
  local method="$1" call="$2" body="${3:-}" answer
  local arguments=(--silent --write-out '\n%{http_code}' --cookie "$office_cookies"
    --resolve "office.test:$port:$stack_address" --request "$method" --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  answer="$(curl "${arguments[@]}" --output - "http://office.test:$port/api/v1/calls/live/$(uri_encoded "$call")/translation")"
  # The status is the last line the write-out added, after whatever body there was.
  printf '%s\n%s' "$(tail -n 1 <<<"$answer")" "$(head -n -1 <<<"$answer")"
}
# switch_translation_on_when_connected <call id> <json body>: asks until the call is connected to a second party
# and the bridge has formed, since the dial's answer reaches the call a moment after the harness sees the call
# listed. Only "not connected" is waited out (and the engine refusing a split on a pair it has not joined yet):
# any other answer is the answer. Prints what switch_translation does for the last attempt.
switch_translation_on_when_connected() {
  local answer
  for _ in $(seq 120); do
    answer="$(switch_translation POST "$1" "$2")"
    if [ "$(head -n 1 <<<"$answer")" != 409 ] ||
      ! tail -n +2 <<<"$answer" | jq -e '.error.code == "not_connected" or .error.code == "engine_refused"' >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  printf '%s' "$answer"
}
# translation_listed <call id>: what the organisation's live calls say the call's translation is.
translation_listed() {
  api_call GET /calls/live | jq -r --arg id "$1" 'first(.calls[] | select(.id == $id) | .translation) // "not listed"'
}
# wait_for_translation_listed <call id> <state>: bounded; the engine's end of a switched-off split arrives a
# moment after the verb was accepted, and the list reads what the call's actor last published.
wait_for_translation_listed() {
  for _ in $(seq 40); do
    [ "$(translation_listed "$1")" = "$2" ] && return 0
    sleep 0.25
  done
  fail "the live calls say the call's translation is $(translation_listed "$1"), not $2"
}

# translation_cap_pair <label> <streams the translator should see>: two calls of the organisation at once, under
# whatever cap on translated calls the organisation has now.
#
#   * The lead call is a plain two-party call (no Translate step in its flow) that is switched to the translator
#     through the API as soon as it is connected, and stays translated for the rest of its twelve seconds. It is
#     what holds a slot.
#   * The second call enters a flow whose Translate step sends BOTH ports to the dial out, so the call connects
#     whether or not it is translated: the difference between the two runs is only whether the translator saw it.
#     Once connected it is also asked to be switched on through the API, which is the mid-call refusal.
#
# Prints nothing and fails on the first thing that is not so; the caller's own assertions are about the cap.
translation_cap_pair() {
  local label="$1" streams="$2" lead_id second_id lead_container second_container answer
  local languages='{"caller_language": "en", "callee_language": "nl"}'
  lead_id="e2e-cap-$label-lead-$run@example.invalid"
  second_id="e2e-cap-$label-second-$run@example.invalid"
  translator_container="$(start_translator_stub --connections 2 --max-secs 40 --accept-secs 25)"
  translated_carrier="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/carrier_answers_bridged_uas.xml \
    -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
    -m 10 -l 10 -timeout 120s)"
  lead_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_translated_midcall_uac.xml \
    -i "$stack_address" -p 5076 -mi "$stack_address" -mp 6076 \
    -s +15550135 -cid_str "$lead_id" \
    -m 1 -timeout 90s -timeout_error "$stack_address:5060")"
  for _ in $(seq 120); do
    [ "$(translation_listed "$lead_id")" = off ] && break
    sleep 0.25
  done
  [ "$(translation_listed "$lead_id")" = off ] || {
    docker logs "$lead_container" 2>&1 | tail -n 30 >&2 || true
    fail "the lead call is not in the organisation's live calls as untranslated ($label)"
  }
  # The accepted twin of every refusal below: this switch-on is below the cap, and is answered 204.
  answer="$(switch_translation_on_when_connected "$lead_id" "$languages")"
  [ "$(head -n 1 <<<"$answer")" = 204 ] || {
    printf '%s\n' "$answer" >&2
    fail "the lead call was not switched to the translator ($label): $answer"
  }
  wait_for_translation_listed "$lead_id" on
  second_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_transcribed_uac.xml \
    -i "$stack_address" -p 5077 -mi "$stack_address" -mp 6077 \
    -s +15550136 -cid_str "$second_id" \
    -m 1 -timeout 90s -timeout_error "$stack_address:5060")"
  for _ in $(seq 120); do
    [ "$(translation_listed "$second_id")" != "not listed" ] && break
    sleep 0.25
  done
  [ "$(translation_listed "$second_id")" != "not listed" ] || {
    docker logs "$second_container" 2>&1 | tail -n 30 >&2 || true
    fail "the second call never reached the organisation's live calls ($label)"
  }
  if [ "$streams" = 1 ]; then
    # At the cap: asked to translate mid-call, the second call is refused with its own code, and the message names
    # which limit it is and how many it allows.
    # The deployment run is refused by the deployment's cap, every other run by the organisation's.
    local holder="organisation"
    [ "$label" = deployment ] && holder="deployment"
    answer="$(switch_translation_on_when_connected "$second_id" "$languages")"
    [ "$(head -n 1 <<<"$answer")" = 409 ] &&
      tail -n +2 <<<"$answer" | jq -e --arg expected "the $holder's limit of 1 translated call at once" \
        '.error.code == "translation_limit_reached" and (.error.message | contains($expected))' >/dev/null || {
      printf '%s\n' "$answer" >&2
      fail "switching a second call on at the cap was not refused with translation_limit_reached: $answer"
    }
    [ "$(translation_listed "$second_id")" = off ] ||
      fail "the call refused its translation is listed as $(translation_listed "$second_id")"
  else
    wait_for_translation_listed "$second_id" on
  fi
  for container in "$second_container" "$lead_container"; do
    if ! timeout 90 docker wait "$container" | grep -q '^0$'; then
      docker logs "$container" 2>&1 | tail -n 40 >&2 || true
      docker rm --force "$translator_container" "$translated_carrier" "$second_container" "$lead_container" >/dev/null 2>&1 || true
      fail "a call of the capped pair did not run to its end ($label)"
    fi
  done
  docker rm --force "$second_container" "$lead_container" >/dev/null 2>&1 || true
  wait_for_stub "$translator_container"
  docker logs "$translator_container" >"$work/translator-cap-$label-$run.log" 2>&1 || true
  docker rm --force "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
  cap_saw="$(grep -F 'summary: ' "$work/translator-cap-$label-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
  [ -n "$cap_saw" ] || {
    tail -n 40 "$work/translator-cap-$label-$run.log" >&2
    fail "the stub translator printed no summary ($label)"
  }
  jq -e --argjson streams "$streams" '.streams | length == $streams' <<<"$cap_saw" >/dev/null || {
    printf '%s\n' "$cap_saw" >&2
    fail "the translator saw $(jq -r '.streams | length' <<<"$cap_saw") stream(s), not $streams ($label)"
  }
  # Each stream it saw carried both parties, so a stream that was only opened and never fed is not counted.
  jq -e '[.streams[] | .channels == 2 and .frames > 0 and .spoke == [true, true]] | all' <<<"$cap_saw" >/dev/null || {
    printf '%s\n' "$cap_saw" >&2
    fail "a stream the translator saw did not carry both parties ($label)"
  }
  cap_lead_record="$(call_record "$lead_id")"
  cap_second_record="$(call_record "$second_id")"
  jq -e '.translated_secs > 0' <<<"$cap_lead_record" >/dev/null ||
    fail "the lead call was kept as $cap_lead_record ($label)"
}

# wait_for_logged <service> <text> <count>: waits until the text has been logged that many times.
wait_for_logged() {
  for _ in $(seq 90); do
    if [ "$(logged "$1" "$2")" -ge "$3" ]; then
      return 0
    fi
    sleep 1
  done
  fail "$1 did not log \"$2\" again"
}

# wait_for_logged_field <service> <text> <count>: the same, through `logged_field`, for a line from a
# service that colours its own output. The engine is the one that does, so anything waited on in
# siphon-rtp's log belongs here rather than in `wait_for_logged`.
wait_for_logged_field() {
  for _ in $(seq 90); do
    if [ "$(logged_field "$1" "$2")" -ge "$3" ]; then
      return 0
    fi
    sleep 1
  done
  fail "$1 did not log \"$2\" again"
}

# captured <api_call or operator_call> <captures path> <call id> <jq condition over the SIP texts
# captured for the call>: waits until what that caller reads of the exchange satisfies the condition.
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
    --resolve "office.test:$port:$stack_address" "http://office.test:$port/api/v1$1"
}

# office_status_for <method> <path> [body]: the status the organisation gets for a write. `office_status`
# is GET-only, and a refusal this asserts on is a DELETE or a POST.
office_status_for() {
  local method="$1" path="$2" body="${3:-}"
  local arguments=(--silent --output /dev/null --write-out '%{http_code}' --cookie "$office_cookies"
    --resolve "office.test:$port:$stack_address" --request "$method"
    --header "x-requested-with: siphon-pbx")
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://office.test:$port/api/v1$path"
}

# operator_status <path>: the HTTP status the operator gets for a GET of the path.
operator_status() {
  curl --silent --output /dev/null --write-out '%{http_code}' --cookie "$operator_cookies" \
    --resolve "pbx.test:$port:$stack_address" "http://pbx.test:$port/api/v1$1"
}

# reset_password <reset-password arguments>: resets a forgotten password with the command, as whoever
# runs the stack does; prints the password it gave out.
reset_password() {
  local output
  output="$(compose run --rm --no-deps -T siphon-pbx reset-password "$@")" ||
    fail "siphon-pbx reset-password $* failed"
  grep -m 1 -E '^    [^ ]+$' <<<"$output" | tr -d ' '
}

if step 1+23 "starting the telephony stack"; then
compose down --volumes --remove-orphans >/dev/null 2>&1 || true
# Pulling is its own step so it has its own exit status, and deliberately not quiet: see the same
# step in tls.sh for what --quiet-pull hid.
compose pull --ignore-buildable || fail "could not pull the stack's images"
# Built first and then started from what was built, the way a deploy starts a loaded image. `up --build`
# builds the one image once per service that names it, and the image a container records as its own can
# then be one of the earlier builds rather than the one the tag ended up on. Nothing shows until the next
# `up`, which sees every such container as out of date and recreates it, siphon-pbx included: measured, and
# not every time. The brand step below runs `up` again and asserts what it restarts, so it needs a stack
# whose containers agree with their image.
build_each_image_once compose || fail "could not build the stack's images"
if [ "$host_network" != 1 ]; then
  # The DNS server first, because the stack is pointed at its address and Docker only names that once it
  # runs (docker-compose.srv-dns.yml). The variable stays exported for every later compose command, so each
  # of them sees the same configuration and none recreates the container that holds the namespace.
  compose up --detach --no-build srv-dns || fail "the authoritative DNS server did not start"
  srv_dns_address="$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' \
    "$(compose ps --quiet srv-dns)")"
  [ -n "$srv_dns_address" ] || fail "the authoritative DNS server has no address on the stack's network"
  export SIPHON_PBX_E2E_DNS_ADDRESS="$srv_dns_address"
fi
compose up --detach --no-build
compose run --rm --no-deps telephony-ready || fail "the telephony stack did not come up"
if [ "$host_network" = 1 ]; then
  # Bound, not published, so there is no mapping to look up.
  port=8080
else
  published="$(compose port telephony-net 8080)"
  port="${published##*:}"
fi

fi
if step 1+23 "setting siphon-pbx up through its API: the first operator, then an organisation on its hostname and its administrator by invite"; then
code=""
for _ in $(seq 60); do
  code="$(compose logs --no-color siphon-pbx | grep -o 'setup?code=[0-9a-f]\{16\}' | tail -n 1 | cut -d= -f2)" || true
  if [ -n "$code" ]; then
    break
  fi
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
case "$link" in
  "http://office.test:8080/setup?invite="*) ;;
  *) fail "the invite link is $link" ;;
esac
api_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Example Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Alex Morgan", password: "correct horse battery staple"},
  extensions: {first: "201", count: 3, names: ["Alex Morgan", "Sam Carter", "Reception"]}}}')" >/dev/null
# The SIP domain the organisation's phones register in: needed to build an extension's address-of-record
# to dial, and the realm the credential's digests are made for. Set once, up front.
operator_call PUT "/operator/organisations/$organisation/sip-domain" '{"sip_domain": "office.test"}' >/dev/null

fi
if step 1+23 "the operator's call detail record receiver: set up with a signing secret shown once, so the calls below are delivered to it signed"; then
# The operator's receiver gets EVERY organisation's records. It is set here, before any call is placed, and the
# receiver is started with the secret the write showed (shown once, never in a read), so a delivery signed with
# any other key fails at the receiver, which is what proves the signature. It fails its first delivery on
# purpose: the retry (the first wait is shortened for this run, see SIPHON_PBX_RECORDING_DELIVERY_FIRST_RETRY_SECONDS)
# is what delivers that record, under the same cdr_id.
cdr_dir="$work/cdr-receiver"
cdr_token="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
cdr_external_ref="E2E-$run"
# The organisation's external reference travels in every record. It is set once and never changed, and the
# step that hands it to a bot sets the same value later, which is allowed.
operator_call PUT "/operator/organisations/$organisation/external-ref" \
  "$(jq -cn --arg ref "$cdr_external_ref" '{external_ref: $ref}')" |
  jq -e --arg ref "$cdr_external_ref" '.external_ref == $ref' >/dev/null ||
  fail "the operator could not give the organisation an external reference"
cdr_set="$(operator_call PUT /operator/cdr-delivery "$(jq -cn \
  --arg url "http://$stack_address:$CDR_RECEIVER_PORT/cdr" --arg token "$cdr_token" '{url: $url, token: $token}')")"
jq -e '.has_token == true and .has_signing_secret == true and (has("token") | not)
  and (.signing_secret | type == "string" and length == 64)' <<<"$cdr_set" >/dev/null ||
  fail "the operator's CDR receiver was not set up with a signing secret shown once: $cdr_set"
cdr_secret="$(jq -r .signing_secret <<<"$cdr_set")"
cdr_read="$(operator_call GET /operator/cdr-delivery)"
jq -e 'has("signing_secret") | not' <<<"$cdr_read" >/dev/null ||
  fail "a read of the CDR receiver carries the signing secret: $cdr_read"
if grep -q -F -e "$cdr_secret" -e "$cdr_token" <<<"$cdr_read"; then
  fail "a read of the CDR receiver carries a secret: $cdr_read"
fi
# The organisation's own address is not the operator's.
[ "$(office_status /operator/cdr-delivery)" = 404 ] ||
  fail "the operator's CDR receiver is reachable on the organisation's own address"
mkdir -p "$cdr_dir"
cp "$here/cdr_receiver.py" "$work/scenarios/cdr_receiver.py"
cdr_receiver_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$cdr_dir:/out" "$python_image" \
  python /scenarios/cdr_receiver.py --host "$stack_address" --port "$CDR_RECEIVER_PORT" \
  --token "$cdr_token" --secret "$cdr_secret" --out /out --fail-first 1)"
cdr_listening=""
for _ in $(seq 40); do
  if [ "$(said "$cdr_receiver_container" "is listening on")" -ge 1 ]; then
    cdr_listening=1
    break
  fi
  sleep 0.25
done
[ -n "$cdr_listening" ] || fail "the CDR receiver did not start listening"

fi
if step 1+23 "publishing a flow that hangs up, one that rings an extension, and one that plays a prompt"; then
prompt_id="$(upload_prompt "Welcome" "$here/prompt.wav")"
[ -n "$prompt_id" ] && [ "$prompt_id" != null ] || fail "the prompt was not created"
announcement_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Welcome line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550102"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "bye"}
  ]
}')")"
# A menu whose prompt is deliberately too large to travel inline: three seconds at 48 kHz stereo is
# 576 KB, where the control plane's blob source tops out at roughly 318 KB of WAV (it reaches the engine
# as a JSON array of decimal numbers against a 1 MiB frame ceiling — siphon-rtp R4). The shape matters
# more than the size: a studio-rate prompt of a few seconds is what an administrator uploads, and one of
# those ended a live IVR menu as a flow error. Playing it from the shared volume has no such ceiling.
#
# The branches are two hang-ups rather than one, so the keypress is what the assertion reads: only the
# key 1 reaches "chose-one", and running out of attempts reaches "nobody-chose".
wav_file "$work/menu.wav" 3000 48000 2
menu_prompt_id="$(upload_prompt "Menu" "$work/menu.wav")"
[ -n "$menu_prompt_id" ] && [ "$menu_prompt_id" != null ] || fail "the menu prompt was not created"
menu_flow="$(publish_flow "$(jq -cn --arg prompt "$menu_prompt_id" '{
  name: "Menu line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550104"]}},
    {id: "menu", position: {x: 200, y: 0}, block: {type: "ivr_menu", prompt: $prompt, attempts: 2,
      response_timeout_ms: 4000, digit_timeout_ms: 2000, options: [{port: "1", digits: "1"}]}},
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
hang_up_flow="$(publish_flow '{
  "name": "Closed line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550100"]}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}')"
ring_flow="$(publish_flow '{
  "name": "Reception line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550101"]}},
    {"id": "reception", "position": {"x": 200, "y": 0}, "block": {"type": "ring_extension", "extension": "201", "timeout_secs": 20}},
    {"id": "bye", "position": {"x": 400, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [
    {"from": "inbound", "port": "next", "to": "reception"},
    {"from": "reception", "port": "no_answer", "to": "bye"},
    {"from": "reception", "port": "busy", "to": "bye"},
    {"from": "reception", "port": "unavailable", "to": "bye"}
  ]
}')"
wait_until_connected

fi
if step 1 "a number no flow owns, from a source nothing here knows: no final response at all, and counted"; then
# No trunk exists yet and nothing has registered, so this INVITE's source has no relationship with any
# organisation — which is the whole of why it is dropped rather than refused. The step that creates the
# loopback carrier trunk later makes every loopback source a configured peer, and asserts the 404 comes
# back once it is one, so the order of these two steps is the assertion.
dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
[ -n "$dropped_before" ] || fail "siphon-pbx serves no drop counter to read"
call_id="e2e-dropped-$run@example.invalid"
place_dropped_call +15550199 "$call_id"
# SIPp only proves no final response came back, which an INVITE that reached nothing would prove too.
# siphon-sip's own capture is the witness that it arrived: the INVITE is there, and the only status line
# against it is the automatic 100 Trying that precedes the handover. A second status line of any code
# would mean the drop answered something.
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and ([.[] | select(startswith("SIP/2.0 "))] | length == 1) and any(startswith("SIP/2.0 100"))'
[ "$(office_status "/captures/exchange?id=$(uri_encoded "$call_id")")" = 404 ] ||
  fail "the organisation reads the capture of a call none of its flows took"
# And it was counted, so "nothing happened at all" cannot pass this step.
for _ in $(seq 20); do
  dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  [ "$dropped_after" != "$dropped_before" ] && break
  sleep 0.5
done
[ "$dropped_after" = "$((dropped_before + 1))" ] ||
  fail "the dropped call was not counted: the drop counter went from $dropped_before to $dropped_after"
# A dropped call answers nothing, so it must not show up among the responses either.
for code in 404 other; do
  [ "$(metric "siphon_pbx_call_final_responses_total{code=\"$code\"}")" = 0 ] ||
    fail "a dropped call was counted as a $code response"
done
# Counted, never written: a row per probe would be the denial of service the drop exists to avoid.
[ "$(api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq 'length')" = 0 ] ||
  fail "the dropped call was written to the call log"

fi
if step 1 "a carrier configured by a DNS name, with no source network declared: the same number gets its 404"; then
# The trunk shape nothing in the database names an address for. Its host is a name that resolves to the
# address these calls come from: `localhost` where the stack has a namespace to itself, and a name mapped
# onto siphon-pbx where it does not (the address block above explains why they differ). Nothing is looked
# up on the call's path: the addresses are resolved by a task of its own, which creating the trunk asks to
# run at once rather than at the end of its interval.
resolutions="$(logged siphon-pbx 'resolved the addresses of the trunks named by DNS')"
named_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$carrier_name" '{
  name: "Carrier by name",
  direction: "inbound",
  host: $host,
  port: 5091,
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  password: "carrier secret for the office",
  registers: false,
  source_networks: []
}')" | jq -r .id)"
[ -n "$named_trunk" ] && [ "$named_trunk" != null ] || fail "the trunk named by DNS was not created"
wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 1))
call_id="e2e-404-named-trunk-$run@example.invalid"
place_call +15550199 404 "$call_id"
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 404"))'
# And the other half, which is what stops this step passing for the wrong reason: with that trunk deleted
# the identical INVITE from the identical source is dropped again, so what the 404 above turned on really
# was the trunk. Deleting one asks for a resolution at once too.
api_call DELETE "/trunks/$named_trunk" >/dev/null
wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 2))
dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
call_id="e2e-dropped-again-$run@example.invalid"
place_dropped_call +15550199 "$call_id"
for _ in $(seq 20); do
  dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  [ "$dropped_after" != "$dropped_before" ] && break
  sleep 0.5
done
[ "$dropped_after" = "$((dropped_before + 1))" ] ||
  fail "the call was not dropped again once the trunk named by DNS was gone: the drop counter went from \
$dropped_before to $dropped_after"

fi
if step 1 "a carrier published only through SRV, with no port: calls from its SRV target get the 404, a source in no record is still dropped"; then
# The same shape as the step above, with a host that has no address record. `carrier.test` is served by the
# run's own DNS (docker-compose.srv-dns.yml, srv-dns/carrier.test.zone): `_sip._udp.carrier.test` names
# `sbc1.carrier.test`, and `sbc1` is 127.0.0.1, the address the calls below come from. The trunk is given no
# port, so the sweep asks for SRV and takes the target's address as the trunk's. Before it did, this host
# counted as unresolved: its own traffic was nobody's, and the drop was off for the whole box.
#
# The control that makes the 404 mean something sits in the same run, after the sweep has settled: a source
# in no record (127.0.0.2) is dropped in silence. That only holds if the host counted as resolved, so it
# also proves the SRV-only host did not switch the drop off. Published-port shape only: the host-namespace
# shape resolves through the machine and cannot be pointed at the run's own DNS server.
if [ "$host_network" = 1 ]; then
  printf '   (SKIPPED in the host-namespace shape: the stack resolves through the machine, so it cannot be pointed at the run'"'"'s own DNS server)\n'
else
  resolutions="$(logged siphon-pbx 'resolved the addresses of the trunks named by DNS')"
  unresolved_warnings="$(logged siphon-pbx 'a trunk host named by DNS could not be resolved')"
  srv_peer_trunk="$(api_call POST /trunks "$(jq -cn '{
    name: "Carrier by SRV",
    direction: "inbound",
    host: "carrier.test",
    transport: "udp",
    authentication: "digest",
    username: "office-pbx-srv",
    password: "carrier secret for the office",
    registers: false,
    source_networks: []
  }')" | jq -r .id)"
  [ -n "$srv_peer_trunk" ] && [ "$srv_peer_trunk" != null ] || fail "the trunk published through SRV was not created"
  api_call GET "/trunks/$srv_peer_trunk" | jq -e '.host == "carrier.test" and .port == null' >/dev/null ||
    fail "the trunk made without a port was stored with one: $(api_call GET "/trunks/$srv_peer_trunk")"
  wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 1))
  call_id="e2e-404-srv-peer-$run@example.invalid"
  place_call +15550199 404 "$call_id"
  captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 404"))'
  # The control: a source no record names is dropped, which needs the sweep to have resolved every host.
  [ "$(logged siphon-pbx 'a trunk host named by DNS could not be resolved')" = "$unresolved_warnings" ] ||
    fail "the sweep left the host published through SRV unresolved"
  dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  call_id="e2e-dropped-srv-stranger-$run@example.invalid"
  place_dropped_call +15550199 "$call_id" "$stranger_address"
  for _ in $(seq 20); do
    dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
    [ "$dropped_after" != "$dropped_before" ] && break
    sleep 0.5
  done
  [ "$dropped_after" = "$((dropped_before + 1))" ] ||
    fail "a source in none of the SRV records was not dropped: the drop counter went from $dropped_before to $dropped_after"
  # And with the trunk gone the SRV target is nobody's again, so what the 404 turned on was the trunk.
  api_call DELETE "/trunks/$srv_peer_trunk" >/dev/null
  wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 2))
  dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  call_id="e2e-dropped-srv-gone-$run@example.invalid"
  place_dropped_call +15550199 "$call_id"
  for _ in $(seq 20); do
    dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
    [ "$dropped_after" != "$dropped_before" ] && break
    sleep 0.5
  done
  [ "$dropped_after" = "$((dropped_before + 1))" ] ||
    fail "the SRV target was not dropped again once the trunk was gone: the drop counter went from $dropped_before to $dropped_after"
fi

fi
if step 1 "a flow that hangs up: 480, kept with its path, its SIP captured"; then
call_id="e2e-480-$run@example.invalid"
place_call +15550100 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$hang_up_flow" '.final_code == 480 and .flow_id == $flow and .flow_version == 1
  and .outcome.outcome == "hung_up" and .outcome.node == "bye" and (.trace | length > 0)' \
  <<<"$record" >/dev/null || fail "the 480 call was kept as $record"
# The facts a call keeps for a recording's receiver. Refused, never answered: no answer time, and the PBX is
# the one that ended it. The next step's answered call is the positive control for both.
jq -e '.answered_at == null and .ended_by == "flow" and .direction == "inbound"
  and .caller_withheld == false and .voice_bots == [] and .trunk_id == null' \
  <<<"$record" >/dev/null || fail "the refused call did not keep its facts: $record"
captured api_call /captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 480"))'

fi
if step 1 "a flow that rings an offline extension: the dial finds no contact, so it takes the unavailable port to a 480"; then
call_id="e2e-ring-$run@example.invalid"
place_call +15550101 480 "$call_id"
record="$(call_record "$call_id")"
# The dial verb went out and siphon-sip answered "no registered contact", so the flow left the ring by
# its unavailable port to the hang up. This proves the dial verb is wired against the real stack.
jq -e --arg flow "$ring_flow" '.final_code == 480 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "bye"
  and (.trace | map(.node) | any(. == "reception"))' \
  <<<"$record" >/dev/null || fail "the ring call was kept as $record"

fi
if step 1 "a directly-dialled extension no flow owns: it is rung as an internal call, and its own mailbox takes the message"; then
call_id="e2e-ext-$run@example.invalid"
# 202 is an extension of the organisation but no stored flow claims it. Placed to office.test, it is
# recognised as an internal call and rung; the extension is offline, so the synthesised flow falls
# through to the mailbox 202 was created with, which answers and records. The record names no flow
# (flow_id null, version 0): "Direct to extension", and the message lands in 202's own mailbox — the
# whole point of a personal mailbox, with no flow drawn for it.
own_mailbox="$(api_call GET /extensions | jq -r '.[] | select(.number == "202") | .mailbox')"
[ -n "$own_mailbox" ] && [ "$own_mailbox" != null ] || fail "extension 202 has no mailbox of its own"
# SIPp stands in for the organisation's carrier delivering the call, so the carrier is configured: an unconfigured
# source is a stranger and rings nothing (the stranger half of the pair is the step "an extension is rung only by its
# organisation's phones and carriers" below).
direct_trunk="$(direct_dial_carrier api_call "$stack_address")"
cp "$here/invite_auto_ring_voicemail_uac.xml" "$work/scenarios/invite_auto_ring_voicemail_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf "/scenarios/invite_auto_ring_voicemail_uac.xml" -i "$stack_address" -p 5073 -mi "$stack_address" -mp 6073 \
  -s 202 -cid_str "$call_id" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the directly-dialled extension did not reach its own mailbox"
fi
record="$(call_record "$call_id")"
# No phone of ours placed it (SIPp sends from a source nothing registered), so the record names no calling
# extension: the other half of the pair the NAT'd phone's call to a mailbox below completes.
jq -e --arg mailbox "$own_mailbox" '.final_code == 200 and .flow_id == null and .flow_version == 0
  and .dialled_number == "202" and .outcome.outcome == "voicemail_left"
  and .outcome.mailbox == $mailbox and .outcome.duration_ms > 1000
  and .caller_extension == null and .direction == "inbound"' \
  <<<"$record" >/dev/null || fail "the directly-dialled extension was kept as $record"
own_messages="$(api_call GET "/mailboxes/$own_mailbox/messages")"
[ "$(jq length <<<"$own_messages")" = 1 ] || fail "202's own mailbox holds $own_messages"
api_call DELETE "/mailboxes/$own_mailbox/messages/$(jq -r '.[0].id' <<<"$own_messages")" >/dev/null
api_call DELETE "/trunks/$direct_trunk" >/dev/null

fi
if step 1+23 "an extension with no mailbox of its own: a call nobody answers ends there instead of recording"; then
# The few extensions that want no mailbox (a lift, a door entry). The same internal call as above ends
# at the hang up the synthesised flow draws instead of a mailbox, so nothing answers and nothing records.
api_call POST /extensions '{"number":"204","name":"Goods lift","voicemail":false}' >/dev/null
# From the organisation's carrier, as in the step above: an unconfigured source rings nothing.
direct_trunk="$(direct_dial_carrier api_call "$stack_address")"
call_id="e2e-ext-no-mailbox-$run@example.invalid"
cp "$here/invite_auto_ring_uac.xml" "$work/scenarios/invite_auto_ring_uac.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf "/scenarios/invite_auto_ring_uac.xml" -i "$stack_address" -p 5074 -s 204 -cid_str "$call_id" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call to an extension with no mailbox did not end in 480"
fi
record="$(call_record "$call_id")"
jq -e '.final_code == 480 and .flow_id == null and .flow_version == 0 and .dialled_number == "204"
  and .outcome.outcome == "hung_up"' \
  <<<"$record" >/dev/null || fail "the call to an extension with no mailbox was kept as $record"
api_call DELETE "/trunks/$direct_trunk" >/dev/null

fi
if step 1 "a flow that answers and plays a prompt: 200, the prompt plays, then it hangs up"; then
call_id="e2e-200-$run@example.invalid"
place_answered_call +15550102 "$call_id"
record="$(call_record "$call_id")"
# 200 with the announcement reached and hung up proves the whole media path on the real stack: the
# leg was answered and anchored, siphon-rtp played the prompt, its finish drove the flow on, and the
# call was hung up. A media failure anywhere would have ended it as a flow error (500), not hung_up.
jq -e --arg flow "$announcement_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "bye"
  and (.trace | map(.node) | any(. == "greeting"))' \
  <<<"$record" >/dev/null || fail "the answered call was kept as $record"
# Answered by the flow's own answer, between the call's start and its end, and ended by the PBX hanging up.
jq -e "$JQ_SECONDS"' .answered_at != null and .ended_by == "flow" and .direction == "inbound"
  and (.answered_at | seconds) >= (.started_at | seconds) and (.answered_at | seconds) <= (.ended_at | seconds)' \
  <<<"$record" >/dev/null || fail "the answered call did not keep when it was answered and who ended it: $record"

fi
if step 1 "a flow that hands the call to another flow: the other flow plays its prompt, and the record names both"; then
# **What this proves that no unit test can:** a go-to-flow block on the real stack. The department's flow
# claims no number, so it publishes with the warning that only another flow's block reaches it, and nothing
# but the hand-over can lead a call into it. The first flow hangs up at its own node if the hand-over fails
# (the `unavailable` port), and the department's hang-up is a different node, so where the call ended says
# which flow carried it. The department's prompt is the same WAV the welcome line plays, so a 200 whose trace
# names the department's own greeting is the block having run on a call that was answered and anchored.
department_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Department line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: []}},
    {id: "department-greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "department-bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "department-greeting"},
    {from: "department-greeting", port: "next", to: "department-bye"}
  ]
}')" no_numbers)"
handing_flow="$(publish_flow "$(jq -cn --arg department "$department_flow" '{
  name: "Handing line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550153"]}},
    {id: "hand-over", position: {x: 200, y: 0}, block: {type: "go_to_flow", flow: $department}},
    {id: "handing-bye", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "hand-over"},
    {from: "hand-over", port: "unavailable", to: "handing-bye"}
  ]
}')")"
call_id="e2e-hand-over-$run@example.invalid"
place_answered_call +15550153 "$call_id"
record="$(call_record "$call_id")"
# The record keeps the flow the call came in on; the trace says it was handed on, to which version, and what
# ran there. Ending at the department's own hang-up is what shows the call was carried by that flow and not
# by the first one's `unavailable` port.
jq -e --arg handing "$handing_flow" --arg department "$department_flow" '.final_code == 200
  and .flow_id == $handing and .flow_version == 1
  and .outcome.outcome == "hung_up" and .outcome.node == "department-bye"
  and ([.trace[] | select(.step == "entered_flow")] | length == 1
       and .[0].flow == $department and .[0].version == 1)
  and (.trace | map(.node) | any(. == "department-greeting"))
  and (.trace | map(.node) | any(. == "handing-bye") | not)' \
  <<<"$record" >/dev/null || fail "the call handed to another flow was kept as $record"
# A flow another flow hands calls to is not deleted from under it. A flow nobody hands calls to is the positive
# control, deleted by the same request, so the 409 is about the hand-over and not about deleting flows.
status="$(office_status_for DELETE "/flows/$department_flow")"
[ "$status" = 409 ] || fail "deleting the flow another flow hands calls to answered $status, not 409"
api_call GET "/flows/$department_flow" | jq -e '.id != null' >/dev/null ||
  fail "the flow another flow hands calls to is gone after a refused delete"
unused_flow="$(publish_flow '{
  "name": "Unused department line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": []}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}' no_numbers)"
status="$(office_status_for DELETE "/flows/$unused_flow")"
[ "$status" = 204 ] || fail "deleting a flow nobody hands calls to answered $status, not 204"

fi
if step 1 "a caller that offers video: the engine declines the video stream rather than echoing it back"; then
call_id="e2e-video-declined-$run@example.invalid"
cp "$here/invite_with_video_uac.xml" "$work/scenarios/invite_with_video_uac.xml"
# The assertion is INSIDE the scenario: two `ereg check_it` on the 200 OK, so SIPp fails the call
# unless the answer both declines the video with `m=video 0` and answers the audio on a real port.
# The second is the positive control — an answer carrying no media at all would satisfy the first.
#
# What it guards is a fault that reached a live deployment and hid for weeks. A media section the
# engine does not carry used to be copied into the answer verbatim, which named the CALLER's own port
# as the port to send to and mirrored its own direction back at it (a `recvonly` offer answered
# `recvonly`, which RFC 3264 6.1 forbids). A softphone offering video lost its audio on an
# anchored-then-bridged call; a desk phone offering audio only never could, which is why no scenario
# here caught it — every caller in this suite offered audio alone until this one.
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf "/scenarios/invite_with_video_uac.xml" -i "$stack_address" -p 5092 -s +15550102 -cid_str "$call_id" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call offering video did not complete, or its answer did not decline the video stream"
fi
record="$(call_record "$call_id")"
# The call itself still has to work: offering a stream the engine declines must not cost the caller
# its audio path, which is the whole point.
jq -e --arg flow "$announcement_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up"' \
  <<<"$record" >/dev/null || fail "the call offering video was kept as $record"

fi
if step 1 "an IVR menu: the caller presses 1 and the call takes that option's branch"; then
call_id="e2e-menu-$run@example.invalid"
cp "$here/invite_menu_digit_uac.xml" "$work/scenarios/invite_menu_digit_uac.xml"
cp "$here/menu_digit_one.pcap" "$work/scenarios/menu_digit_one.pcap"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf "/scenarios/invite_menu_digit_uac.xml" -i "$stack_address" -p 5079 -mi "$stack_address" -mp 6079 \
  -s +15550104 -cid_str "$call_id" \
  -m 1 -timeout 40s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the IVR menu call did not complete"
fi
record="$(call_record "$call_id")"
# The branch is the assertion. The menu was left through the port the pressed key names, on to the
# hang-up only that port reaches: so the engine reported the RFC 4733 keypress, siphon-sip carried it to
# the control plane, and the flow routed on it. Running out of attempts would have reached
# "nobody-chose" instead, and a prompt the control plane could not carry would have ended the call as a
# flow error (500) at the menu — which is exactly what a prompt this size used to do.
jq -e --arg flow "$menu_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "chose-one"
  and (.trace | any(.node == "menu" and .step == "left" and .port == "1"))' \
  <<<"$record" >/dev/null || fail "the IVR menu call was kept as $record"

fi
if step 1 "the engine allocates media inside the window the stack publishes"; then
# A relayed call is passive: it forwards what it receives and never transmits first, the way a played
# prompt does, so nothing opens a return mapping on its behalf. Its RTP arrives only if the port the
# engine bound is a port the stack published, which holds only while the engine allocates from
# --port-min/--port-max and those are the numbers telephony-net publishes. Asserted on the port the
# engine says it bound, in its own call summary, rather than on the flags it was given.
bound_ports=""
escape="$(printf '\033')"
# The address the engine says it bound, which is the address it was told to relay on: every interface in
# the published-port shape, and this run's own address on the host's namespace, where every interface
# would be shared with every other run. Its dots are escaped because this goes into a regular expression,
# where an unescaped one matches any character and would quietly widen the assertion.
media_bind="${SIPHON_PBX_SIP_BIND:-0.0.0.0}"
for _ in $(seq 30); do
  # --no-color is compose's own colouring; the engine writes its fields in ANSI too.
  bound_ports="$(compose logs --no-color siphon-rtp | sed "s/${escape}\[[0-9;]*m//g" |
    grep -oE "local=${media_bind//./\\.}:[0-9]+" | cut -d: -f2 | sort -u || true)"
  [ -n "$bound_ports" ] && break
  sleep 1
done
[ -n "$bound_ports" ] || fail "siphon-rtp bound no media port for a call that carried media"
for media_port in $bound_ports; do
  if [ "$media_port" -lt "$SIPHON_PBX_MEDIA_PORT_MIN" ] ||
    [ "$media_port" -gt "$SIPHON_PBX_MEDIA_PORT_MAX" ]; then
    fail "siphon-rtp bound media port $media_port, outside the published window \
$SIPHON_PBX_MEDIA_PORT_MIN-$SIPHON_PBX_MEDIA_PORT_MAX"
  fi
done
if [ "$host_network" = 1 ]; then
  # Host namespace: the engine binds the machine's own port, so there is no mapping in front of it —
  # which is the point of that shape. The in-window assertion above is the whole check here.
  printf '   (host namespace: the window is bound, not published)\n'
else
  media_published="$(compose port --protocol udp telephony-net "$SIPHON_PBX_MEDIA_PORT_MIN" || true)"
  [ -n "$media_published" ] ||
    fail "the stack publishes no host mapping for media port $SIPHON_PBX_MEDIA_PORT_MIN"
fi

fi
if step 1 "voicemail: recording limit, hash key and caller hangup save playable messages"; then
mailbox_id="$(api_call POST /mailboxes '{"name":"Messages","max_message_secs":10}' | jq -r .id)"
publish_flow "$(jq -cn --arg mailbox "$mailbox_id" '{name:"Voicemail line",nodes:[
  {id:"inbound",position:{x:0,y:0},block:{type:"inbound",numbers:["+15550103"]}},
  {id:"message",position:{x:200,y:0},block:{type:"voicemail",mailbox:$mailbox}}],
  edges:[{from:"inbound",port:"next",to:"message"}]}')" >/dev/null
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/voicemail_hash.pcap" "$work/scenarios/voicemail_hash.pcap"
for ending in limit hash hangup; do
  scenario=invite_voicemail_uac.xml
  [ "$ending" = hangup ] && scenario=invite_voicemail_hangup_uac.xml
  [ "$ending" = hash ] && scenario=invite_voicemail_hash_uac.xml
  cp "$here/$scenario" "$work/scenarios/$scenario"
  call_id="e2e-voicemail-$ending-$run@example.invalid"
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$scenario" -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
    -s +15550103 -cid_str "$call_id" -m 1 -timeout 30s -timeout_error "$stack_address:5060" \
    >"$work/sipp-voicemail-$ending.log" 2>&1 || fail "voicemail $ending SIP call failed"
  record="$(call_record "$call_id")"
  jq -e '.outcome.outcome == "voicemail_left" and .outcome.duration_ms > 1000' <<<"$record" >/dev/null ||
    fail "voicemail $ending was kept as $record"
  if [ "$ending" = hangup ]; then
    # The caller's own BYE while the PBX held them, with no one bridged to them: the caller ended it. The
    # refused call earlier in this file is the control, a call the PBX ended itself.
    jq -e '.ended_by == "caller" and .answered_at != null' <<<"$record" >/dev/null ||
      fail "the caller who hung up on the voicemail was not recorded as having ended the call: $record"
  fi
  if [ "$ending" = hash ]; then
    jq -e '.outcome.duration_ms < 5000' <<<"$record" >/dev/null || fail "hash did not finish recording early"
  fi
done
messages="$(api_call GET "/mailboxes/$mailbox_id/messages")"
[ "$(jq length <<<"$messages")" = 3 ] || fail "expected three saved messages: $messages"
message_id="$(jq -r '.[0].id' <<<"$messages")"
api_call GET "/mailboxes/$mailbox_id/messages/$message_id/audio" >"$work/message.wav"
# Decode the served file independently of the Rust writer/parser; audio must be real, non-silent PCM.
python3 - "$work/message.wav" <<'PY'
import sys, wave
with wave.open(sys.argv[1], 'rb') as message:
    assert message.getnchannels() == 1
    assert message.getsampwidth() == 2
    assert message.getnframes() > message.getframerate()
    assert any(message.readframes(message.getnframes()))
PY
api_call DELETE "/mailboxes/$mailbox_id/messages/$message_id" >/dev/null
[ "$(office_status "/mailboxes/$mailbox_id/messages/$message_id/audio")" = 404 ] || fail "deleted message still plays"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f -name "*.wav" -print)"' || fail "completed recordings leaked engine files"

fi
if step 1 "siphon-pbx restarted: it reconnects, and calls reach the flows again"; then
compose restart siphon-pbx >/dev/null
wait_until_connected
place_call +15550100 480 "e2e-480-again-$run@example.invalid"

fi
# The way it would stop after a crash: restarted by Docker, not through compose, so nothing else is
# restarted along with it. The call waits for siphon-pbx's handshake rather than racing it — written when the
# release under test did not survive a call arriving before that handshake, and kept because waiting is what
# makes this step about the restart instead of about the race.
if step 1 "siphon-sip restarted on its own: it reaches siphon-rtp again, siphon-pbx reconnects, calls get through"; then
engine_connections="$(logged siphon-sip "siphon-rtp control connection established")"
handshakes="$(logged siphon-pbx "control: handshake complete")"
docker restart "$(compose ps --quiet siphon-sip)" >/dev/null
wait_for_logged siphon-sip "siphon-rtp control connection established" $((engine_connections + 1))
wait_for_logged siphon-pbx "control: handshake complete" $((handshakes + 1))
compose run --rm --no-deps telephony-ready || fail "the stack did not answer again after siphon-sip restarted"
place_call +15550100 480 "e2e-480-after-sip-restart-$run@example.invalid"

# options_server <expected Server value> <local port>: an OPTIONS to siphon-sip, passing only when the
# answer's Server header is exactly the value. SIPp finishes a call whose check_it failed and says so only
# in its exit status, so the exit status is what this returns.
#
# Each probe gets a branch and a Call-ID of its own. SIPp's are the same on every run from one port
# (`z9hG4bK-1-1-0`, `1-1@<ip>`), so a second probe within 32 s of the first is, by RFC 3261 §17.2.2, a
# retransmission of it, and siphon-sip rightly answers it from the server transaction: the first answer
# again, whatever siphon-sip calls itself now. A restart hid that by emptying the transaction table; a
# reload does not, which is how the rebrand step found it.
options_probes=0
options_server() {
  local expected="$1" port_local="$2" pattern
  options_probes=$((options_probes + 1))
  # Escaped for the scenario's POSIX regular expression, then for sed's replacement, then anchored.
  pattern="$(printf '%s' "$expected" | sed 's/[].()*+?^$|\\{}[]/\\&/g')"
  # The whole line: the CR LF before it, the header name, the value and nothing else up to its own CR.
  pattern="[[:cntrl:]]Server:[[:space:]]*${pattern}[[:cntrl:]]"
  sed -e "s|EXPECTED_SERVER|$(printf '%s' "$pattern" | sed 's/[&|\\]/\\&/g')|" \
    -e "s|branch=\[branch\]|branch=z9hG4bK-options-$run-$options_probes|" \
    "$here/options_server_uac.xml" >"$work/scenarios/options_server_uac.xml"
  # The Call-ID through -cid_str rather than the scenario text: SIPp matches the answer to its call by
  # [call_id], so a Call-ID written into the message by hand leaves the answer unmatched.
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/options_server_uac.xml -i "$stack_address" -p "$port_local" \
    -cid_str "options-$run-$options_probes-%u@%s" \
    -m 1 -timeout 15s -timeout_error "$stack_address:5060" >"$work/sipp-options-$port_local.log" 2>&1
}

fi
# Log shipping, both halves, on the stack that is already up: `up` again with SIPHON_PBX_LOG_FORMAT=json and the
# CDR layer, which recreates siphon-pbx and restarts siphon-sip onto the file init-telephony renders, then back
# to the stack this run started with. A step of its own rather than a stack of its own, because the knob and
# the layer are exactly what `up` is for (the S-CSCF step does the same with its variable), and a second stack
# would cost a cold start for what is two checks. It sits before every step that matches `name=value` fields in
# a log, which JSON would break, and it puts the stack back as it found it, so none of them sees it.
#
# What it asserts is read from the containers' own stdout, not from the API: every line either process wrote
# since it last started is one JSON object with a `level`, and the number of lines checked is printed and has to
# be non-zero, so an empty log cannot pass. siphon-rtp is deliberately not asserted: it has no JSON option at
# the version this stack pins (docs/architecture.md), so its lines stay text.
if step 1 "log shipping: siphon-pbx and siphon-sip write JSON lines, and one placed call writes one CDR line that carries its Call-ID"; then
# json_log_report <container id>: "<stdout lines> <of them JSON objects with a level>" since the process started.
# Counted with jq over the whole text, never `grep -q`, which would SIGPIPE `docker logs` under pipefail.
json_log_report() {
  local container="$1" started text total valid
  started="$(docker inspect --format '{{.State.StartedAt}}' "$container")"
  text="$(docker logs --since "$started" "$container" 2>/dev/null)"
  total="$(printf '%s\n' "$text" | jq -Rn '[inputs | select(. != "")] | length')"
  valid="$(printf '%s\n' "$text" | jq -Rn \
    '[inputs | select(. != "") | select(try (fromjson | type == "object" and has("level")) catch false)] | length')"
  if [ "$total" != "$valid" ]; then
    printf 'not JSON lines from %s (first five of %s):\n' "$container" "$((total - valid))" >&2
    printf '%s\n' "$text" | jq -Rr 'select(. != "") | select((try (fromjson | type == "object" and has("level")) catch false) | not)' |
      head -n 5 >&2 || true
  fi
  printf '%s %s' "$total" "$valid"
}
log_shipping_dir="$work/cdr"
mkdir -p "$log_shipping_dir"
# engine_connections_expected <container id before the up> <count before the up>: how many "control connection
# established" lines siphon-sip's logs must reach after the up. `compose logs` reads the current container only,
# so a siphon-sip compose RECREATED (a layer that changes its mounts) starts its count over at one, while a
# restarted one keeps its old lines and needs one more.
engine_connections_expected() {
  if [ "$(compose ps --quiet siphon-sip)" = "$1" ]; then
    printf '%s\n' "$(($2 + 1))"
  else
    printf '1\n'
  fi
}
# Two ups, because they take siphon-sip out of service differently and each is worth seeing. The log format
# alone changes only the file: siphon-sip's reload does not apply `log` (nor `cdr`) live, so apply-telephony
# has to restart it. The CDR layer then adds a mount to siphon-sip, which compose itself answers by recreating
# the container, so by the time apply-telephony looks, siphon-sip has already read the file and is left alone.
engine_connections="$(logged siphon-sip "siphon-rtp control connection established")"
engine_container="$(compose ps --quiet siphon-sip)"
export SIPHON_PBX_LOG_FORMAT=json
upped="$(compose up --detach --no-build 2>&1)" || {
  printf '%s\n' "$upped" >&2
  fail "docker compose up failed with SIPHON_PBX_LOG_FORMAT=json"
}
rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
case "$rendered" in
*"replaced "*) ;;
*) fail "the up with the JSON log format did not replace siphon-sip's configuration: $rendered" ;;
esac
applied="$(compose logs --no-color --no-log-prefix apply-telephony | tail -n 1)"
case "$applied" in
*"restarted onto it"*) ;;
*) fail "apply-telephony did not restart siphon-sip onto the log format, which its reload does not apply: $applied" ;;
esac
wait_for_logged siphon-sip "siphon-rtp control connection established" \
  "$(engine_connections_expected "$engine_container" "$engine_connections")"
wait_until_connected
log_shipping_started="$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")"
layers+=(-f "$deploy/docker-compose.cdr.yml")
export SIPHON_PBX_CDR_DIR="$log_shipping_dir"
engine_connections="$(logged siphon-sip "siphon-rtp control connection established")"
engine_container="$(compose ps --quiet siphon-sip)"
upped="$(compose up --detach --no-build 2>&1)" || {
  printf '%s\n' "$upped" >&2
  fail "docker compose up failed with the CDR layer"
}
rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
case "$rendered" in
*"replaced "*) ;;
*) fail "the up with the CDR directory did not replace siphon-sip's configuration: $rendered" ;;
esac
[ "$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")" != "$log_shipping_started" ] ||
  fail "siphon-sip was not restarted or recreated onto the CDR settings"
wait_for_logged siphon-sip "siphon-rtp control connection established" \
  "$(engine_connections_expected "$engine_container" "$engine_connections")"
wait_until_connected
compose run --rm --no-deps telephony-ready || fail "the stack did not answer again with JSON logs and call records on"
# The call whose record is asserted: answered, played to and hung up by the flow, so the CDR is written at its end.
call_id="e2e-cdr-$run@example.invalid"
place_answered_call +15550102 "$call_id"
record="$(call_record "$call_id")"
# The record the PBX keeps carries the Call-ID the CDR is keyed on: that is the join between the two.
jq -e --arg id "$call_id" '.sip_call_id == $id' <<<"$record" >/dev/null ||
  fail "the call history does not carry the SIP Call-ID the call was placed with: $record"
cdr_file="$log_shipping_dir/cdr.jsonl"
cdr_rows=""
for _ in $(seq 40); do
  if [ -r "$cdr_file" ]; then
    cdr_rows="$(jq -c --arg id "$call_id" 'select(.call_id == $id and .method == "INVITE")' "$cdr_file" 2>/dev/null || true)"
    [ -n "$cdr_rows" ] && break
  fi
  sleep 0.5
done
[ -n "$cdr_rows" ] || {
  ls -l "$log_shipping_dir" >&2 || true
  tail -n 5 "$cdr_file" >&2 || true
  fail "siphon-sip wrote no call detail record for $call_id into $cdr_file"
}
[ "$(printf '%s\n' "$cdr_rows" | grep -c .)" = 1 ] ||
  fail "the call $call_id has not exactly one INVITE call detail record: $cdr_rows"
jq -e '.response_code == 200 and .timestamp_answer != null and .timestamp_end != null and (.to_uri | contains("15550102"))
  and (.duration_secs >= 0) and (.source_ip | length > 0) and (.timestamp | length > 0)' <<<"$cdr_rows" >/dev/null ||
  fail "the call detail record is not the answered call's: $cdr_rows"
# Every line of the file is one JSON object with a Call-ID, and there is at least one: a file read as "all valid"
# because it is empty would pass the comparison below by being nothing.
cdr_lines="$(grep -c . "$cdr_file" || true)"
cdr_valid="$(jq -c 'select(type == "object" and (.call_id | type == "string"))' "$cdr_file" | grep -c . || true)"
[ "$cdr_lines" -ge 1 ] && [ "$cdr_lines" = "$cdr_valid" ] ||
  fail "the call detail record file is not JSON lines: $cdr_lines lines, $cdr_valid of them records"
printf 'call detail records: %s lines, %s of them records; the placed call is one\n' "$cdr_lines" "$cdr_valid"
for container_service in siphon-pbx siphon-sip; do
  report="$(json_log_report "$(compose ps --quiet "$container_service")")"
  read -r lines valid <<<"$report"
  printf 'JSON log lines from %s: %s checked, %s valid\n' "$container_service" "$lines" "$valid"
  [ "$lines" -ge 1 ] || fail "$container_service wrote no stdout lines to check"
  [ "$lines" = "$valid" ] || fail "$container_service wrote $((lines - valid)) stdout lines that are not JSON objects with a level (shown above)"
done
# The console's ring is a separate layer on the same events: its records are the same in either format.
jq -e '.records | length >= 1 and any(.[]; .level == "INFO")' \
  <<<"$(operator_call GET /operator/system/pbx/log)" >/dev/null ||
  fail "siphon-pbx's log ring held no info record with JSON logs on"
# The positive control for the JSON check above: siphon-rtp, which cannot write it, is seen not to be, so the
# check is capable of failing against this stack's own output.
rtp_lines="$(docker logs "$(compose ps --quiet siphon-rtp)" 2>&1 | grep -c . || true)"
rtp_json="$(docker logs "$(compose ps --quiet siphon-rtp)" 2>&1 | jq -Rn \
  '[inputs | select(try (fromjson | type == "object" and has("level")) catch false)] | length')"
printf 'siphon-rtp: %s lines, %s JSON (text, as documented)\n' "$rtp_lines" "$rtp_json"
[ "$rtp_lines" -gt "$rtp_json" ] || fail "siphon-rtp's lines all parse as JSON, so the check above could not have failed on text"
# Back to the stack this run started with.
unset SIPHON_PBX_LOG_FORMAT SIPHON_PBX_CDR_DIR
layers=("${layers[@]:0:$((${#layers[@]} - 2))}")
engine_connections="$(logged siphon-sip "siphon-rtp control connection established")"
engine_container="$(compose ps --quiet siphon-sip)"
log_shipping_started="$(docker inspect --format '{{.State.StartedAt}}' "$engine_container")"
compose up --detach --no-build >/dev/null 2>&1 || fail "docker compose up failed putting the log format and the CDR layer back"
# The mount goes with the layer, so compose recreates siphon-sip itself; either way it must be a new process.
[ "$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")" != "$log_shipping_started" ] ||
  fail "siphon-sip was not restarted or recreated back onto the settings without them"
wait_for_logged siphon-sip "siphon-rtp control connection established" \
  "$(engine_connections_expected "$engine_container" "$engine_connections")"
wait_until_connected
compose run --rm --no-deps telephony-ready || fail "the stack did not answer again after JSON logs and call records went off"
place_call +15550100 480 "e2e-480-after-log-shipping-$run@example.invalid"

fi
# siphon-sip reads what it calls itself from the file init-telephony renders, and since 1.15.0 it applies a
# new value of it on `POST /admin/config/reload` without a restart. So the brand is saved through the
# operator API the console uses and then `docker compose up` is run again, exactly as a deploy runs it:
# init-telephony renders a different file, siphon-sip started before it, and apply-telephony has it reload
# the file rather than restarting it. Nothing is restarted, by hand or otherwise: siphon-sip's start time is
# the same before and after, and the wire carries the new name. The step after this one is the other side,
# a change siphon-sip takes only on a restart. The brand stays set for the rest of the run: the trunk step
# reads it back off the REGISTER the carrier receives.
if step 1 "a brand saved in the console is what siphon-sip calls itself on the wire, from the next up, with no restart"; then
brand_product="Example-Voice/7.3 (e2e-$run)"
# The stock name first, so the check below is seen to pass for the right value before it is seen to fail
# for the wrong one.
options_server "SIPhon PBX" 5074 || {
  tail -n 40 "$work/sipp-options-5074.log" >&2
  fail "an unbranded siphon-sip did not answer OPTIONS as the stock product"
}
branding_body="$(operator_call GET /operator/branding | jq -c --arg product "$brand_product" \
  '{product_name, accent, gradient_start, gradient_end, show_release, sip_product: $product}')"
saved_product="$(operator_call PUT /operator/branding "$branding_body" | jq -r '.sip_product')"
[ "$saved_product" = "$brand_product" ] || fail "the brand was not saved: it reads \"$saved_product\""
sip_started() { docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)"; }
started_before="$(sip_started)"
upped="$(compose up --detach 2>&1)" || {
  printf '%s\n' "$upped" >&2
  fail "docker compose up failed after the brand changed"
}
# What the up recreated or restarted, for whoever reads a failure below.
grep -E 'Recreat|Restart|Stopp' <<<"$upped" || true
rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
case "$rendered" in
*"replaced "*) ;;
*) fail "the up after a new brand did not replace siphon-sip's configuration: $rendered" ;;
esac
applied="$(compose logs --no-color --no-log-prefix apply-telephony | tail -n 1)"
case "$applied" in
*"reloaded it, applying "*"server.server_header"*"left running"*) ;;
*) fail "apply-telephony did not have siphon-sip reload the new brand: $applied" ;;
esac
[ "$(sip_started)" = "$started_before" ] ||
  fail "siphon-sip was restarted for a new brand, which it applies on a reload"
[ "$(logged siphon-sip "config reloaded")" -ge 1 ] ||
  fail "siphon-sip did not log that it reloaded its configuration"
compose run --rm --no-deps telephony-ready || fail "the stack did not answer after the rebrand"
options_server "$brand_product" 5074 || {
  tail -n 40 "$work/sipp-options-5074.log" >&2
  fail "siphon-sip did not answer OPTIONS as the brand \"$brand_product\""
}
# The control that makes the two passes mean something: the stock name is now refused by the same check,
# so a check that passed whatever the header said would have failed here.
if options_server "SIPhon PBX" 5074; then
  fail "siphon-sip still answers OPTIONS as the stock product after the rebrand"
fi

fi
# The other side of the reload: a change siphon-sip 1.15.0 applies only on a restart. Naming an S-CSCF
# renders a header policy for it (`b2bua.default_header_policy`, `header_policies`), which siphon-sip
# reports as `restart_required`, so apply-telephony must fall back to the restart. The advertised address
# would do too, but it also moves what the engine advertises and what every later step dials. The S-CSCF is
# a documentation address nobody sends from, and it is taken away again with a second up, which restarts
# siphon-sip once more for the same reason: the rest of the run sees the stack it saw before. siphon-pbx
# reads the same variable, so each up recreates it as well, which is why the control plane is waited for by
# the connection rather than by a count of log lines a recreated container starts again from zero.
if step 1 "a change siphon-sip applies only on a restart still restarts it, from the next up"; then
restart_for() { # <S-CSCF sources, or empty>: up with them, and check siphon-sip was restarted onto it
  local started_before engine_connections upped rendered applied
  started_before="$(sip_started)"
  engine_connections="$(logged siphon-sip "siphon-rtp control connection established")"
  upped="$(SIPHON_PBX_ISC_TRUSTED_SOURCES="$1" compose up --detach 2>&1)" || {
    printf '%s\n' "$upped" >&2
    fail "docker compose up failed with S-CSCF sources \"$1\""
  }
  grep -E 'Recreat|Restart|Stopp' <<<"$upped" || true
  rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
  case "$rendered" in
  *"replaced "*) ;;
  *) fail "the up with S-CSCF sources \"$1\" did not replace siphon-sip's configuration: $rendered" ;;
  esac
  applied="$(compose logs --no-color --no-log-prefix apply-telephony | tail -n 1)"
  case "$applied" in
  *"could not take it by a reload"*"b2bua"*"restarted onto it"*) ;;
  *) fail "apply-telephony did not restart siphon-sip for a change it applies only on a restart: $applied" ;;
  esac
  [ "$(sip_started)" != "$started_before" ] ||
    fail "siphon-sip was not restarted, though the header policy it reads changed"
  wait_for_logged siphon-sip "siphon-rtp control connection established" $((engine_connections + 1))
  wait_until_connected
  compose run --rm --no-deps telephony-ready || fail "the stack did not answer again after the restart"
  # The restarted process read the same file the brand is in, so the brand is still what it says.
  options_server "$brand_product" 5074 || {
    tail -n 40 "$work/sipp-options-5074.log" >&2
    fail "siphon-sip restarted onto a file that does not carry the brand \"$brand_product\""
  }
}
restart_for 192.0.2.10
restart_for ""

fi
# And the other side: `up` again with nothing changed leaves siphon-sip running, its registrations and
# calls with it. Beside the restart above, so a check that could not see a restart cannot pass here.
if step 1 "docker compose up with nothing changed leaves siphon-sip running"; then
started_before="$(sip_started)"
upped="$(compose up --detach 2>&1)" || {
  printf '%s\n' "$upped" >&2
  fail "docker compose up failed with nothing changed"
}
if grep -E 'Recreat|Restart|Stopp' <<<"$upped"; then
  fail "docker compose up recreated or restarted a container (above) with nothing changed"
fi
rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
case "$rendered" in
*"is up to date"*) ;;
*) fail "an up with nothing changed did not find siphon-sip's configuration up to date: $rendered" ;;
esac
applied="$(compose logs --no-color --no-log-prefix apply-telephony | tail -n 1)"
case "$applied" in
*"left running"*) ;;
*) fail "apply-telephony did not leave siphon-sip running with nothing changed: $applied" ;;
esac
[ "$(sip_started)" = "$started_before" ] ||
  fail "siphon-sip restarted on an up that changed nothing"
place_call +15550100 480 "e2e-480-after-rebrand-$run@example.invalid"

fi
# The brand one-shot is profiled out of `up`, so nothing else in this run starts it, and in the
# host-namespace shape it is the one place a database client could be left on a network where `postgres`
# resolves to nothing. So it is run here, in both shapes, against the brand the step above saved: naming
# that same SIP product is unchanged, naming another would change it. The second is the control, since a
# command that printed "unchanged" without reaching the database would pass the first alone. --check
# throughout, so the brand the later steps read back is left exactly as the step above set it.
if step 1 "the brand one-shot reaches the database and reads the brand the console saved"; then
brand_check() { # <sip product>: what `brand apply --check` prints for a brand.yaml naming that product
  mkdir -p "$work/brand"
  jq -cn --arg product "$1" '{sip_product: $product}' >"$work/brand/brand.yaml"
  SIPHON_PBX_BRAND_DIR="$work/brand" compose --profile brand run --rm --no-deps -T brand-apply \
    brand apply /brand --as operator@example.com --check 2>&1
}
checked="$(brand_check "$brand_product")" || {
  printf '%s\n' "$checked" >&2
  fail "brand apply could not check the brand"
}
[ "$(tail -n 1 <<<"$checked")" = "brand: unchanged" ] || {
  printf '%s\n' "$checked" >&2
  fail "brand apply did not find the brand the console saved unchanged"
}
checked="$(brand_check "Another-Product/1.0")" || {
  printf '%s\n' "$checked" >&2
  fail "brand apply could not check a different brand"
}
[ "$(tail -n 1 <<<"$checked")" = "brand: would change (sip_product)" ] || {
  printf '%s\n' "$checked" >&2
  fail "brand apply did not see that a different SIP product would change the brand"
}
[ "$(operator_call GET /operator/branding | jq -r '.sip_product')" = "$brand_product" ] ||
  fail "brand apply --check changed the brand"

fi
if step 1 "the call log lists the calls flows took, newest first, and neither the refused nor the dropped one"; then
expected="$(jq -cn --arg run "$run" '[
  ["e2e-480-after-rebrand-\($run)@example.invalid", "Closed line"],
  ["e2e-480-after-log-shipping-\($run)@example.invalid", "Closed line"],
  ["e2e-cdr-\($run)@example.invalid", "Welcome line"],
  ["e2e-480-after-sip-restart-\($run)@example.invalid", "Closed line"],
  ["e2e-480-again-\($run)@example.invalid", "Closed line"],
  ["e2e-voicemail-hangup-\($run)@example.invalid", "Voicemail line"],
  ["e2e-voicemail-hash-\($run)@example.invalid", "Voicemail line"],
  ["e2e-voicemail-limit-\($run)@example.invalid", "Voicemail line"],
  ["e2e-menu-\($run)@example.invalid", "Menu line"],
  ["e2e-video-declined-\($run)@example.invalid", "Welcome line"],
  ["e2e-hand-over-\($run)@example.invalid", "Handing line"],
  ["e2e-200-\($run)@example.invalid", "Welcome line"],
  ["e2e-ext-no-mailbox-\($run)@example.invalid", null],
  ["e2e-ext-\($run)@example.invalid", null],
  ["e2e-ring-\($run)@example.invalid", "Reception line"],
  ["e2e-480-\($run)@example.invalid", "Closed line"]
]')"
listed=""
for _ in $(seq 20); do
  listed="$(api_call GET /calls | jq -c '[.[] | [.sip_call_id, .flow_name]]')"
  if [ "$listed" = "$expected" ]; then
    break
  fi
  sleep 0.5
done
[ "$listed" = "$expected" ] || fail "the call log lists $listed, not $expected"

fi
if step 2 "leak: calls through the real engine leave no live registry behind and no memory in it"; then
# The media-engine leak gate (deploy/e2e/leak_gate.py says what it can and cannot see: a leak of a few hundred
# bytes a call, not the ~20 B the engine's own four-hour soak found). Placed in part 2 for its headroom, and
# after the call-log step because that one lists every call the stack has kept and would see these.
#
#   (a) registries: after a burst, every engine gauge of what is alive, siphon-sip's open dialogs and
#       siphon-pbx's calls in progress are back at their baseline within a deadline.
#   (b) memory: siphon-rtp's jemalloc `stats.allocated` at rest after a warm-up burst, after a measured burst
#       and after a second one. A leak must grow it in both, by more than the budget a call.
#
# The positive control comes first: a call kept up on purpose (the menu waits for a key nobody presses) must
# put the registries above their baseline, and the drain check must refuse it, before any of the below can be
# believed to be able to fail.
leak_gate="$here/leak_gate.py"
leak_calls=400
leak_budget=1024
leak_warm_calls=240

# leak_reading: one JSON line of everything the gate reads, through the operator API and siphon-pbx's own
# metrics: the engine's series, siphon-sip's open dialogs and siphon-pbx's calls.
leak_reading() {
  local engine_state sip_state in_progress
  engine_state="$(operator_call GET /operator/system/media)" || fail "the media engine's state could not be read"
  sip_state="$(operator_call GET /operator/system/sip)" || fail "siphon-sip's state could not be read"
  in_progress="$(metric siphon_pbx_calls_in_progress)"
  [[ "$in_progress" =~ ^[0-9]+$ ]] || fail "siphon-pbx's calls in progress did not read: '$in_progress'"
  jq -cn --argjson engine_state "$engine_state" --argjson sip_state "$sip_state" --argjson in_progress "$in_progress" \
    '{engine: $engine_state.state.value.series, sip_dialogs: $sip_state.metrics.value.sip.dialogs_active,
      calls_in_progress: $in_progress}'
}

# leak_drained <baseline file> <what>: waits until every registry is back at its baseline, or fails naming
# the ones that are not.
leak_drained() {
  local reason="" _
  for _ in $(seq 60); do
    leak_reading >"$work/leak-now.json"
    if reason="$(python3 -I "$leak_gate" stuck "$1" "$work/leak-now.json")"; then
      return 0
    fi
    sleep 1
  done
  fail "$2: still live a minute later: $reason (now $(cat "$work/leak-now.json"))"
}

# leak_rest <stage file>: waits until the stack is at rest (no call, registries unchanged for three seconds),
# then reads three times two seconds apart into the stage file, which is what a memory figure is taken from.
leak_rest() {
  local _ settled=0
  leak_reading >"$work/leak-before.json"
  for _ in $(seq 90); do
    sleep 1
    leak_reading >"$work/leak-now.json"
    if python3 -I "$leak_gate" same "$work/leak-before.json" "$work/leak-now.json"; then
      settled=$((settled + 1))
    else
      settled=0
    fi
    cp "$work/leak-now.json" "$work/leak-before.json"
    [ "$settled" -ge 3 ] && break
  done
  [ "$settled" -ge 3 ] || fail "the stack never came to rest: $(cat "$work/leak-now.json")"
  : >"$1"
  for _ in 1 2 3; do
    leak_reading >>"$1"
    sleep 2
  done
}

# leak_burst <calls> <name>: that many answered calls, six at a time, to the announcement flow. The
# engine's media window is sixteen ports wide and a call holds one pair, so six at once is well inside it.
leak_burst() {
  local calls="$1" log="$work/sipp-leak-$2.log"
  cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_answered_uac.xml -i "$stack_address" -p 5072 -s +15550102 \
    -cid_str "e2e-leak-$run-$2-%u@example.invalid" \
    -m "$calls" -l 6 -r 10 -rp 1000 -timeout 300s -timeout_error "$stack_address:5060" >"$log" 2>&1; then
    tail -n 40 "$log" >&2
    fail "the $2 burst of $calls calls did not complete"
  fi
}

leak_rest "$work/leak-baseline.jsonl"
tail -n 1 "$work/leak-baseline.jsonl" >"$work/leak-baseline.json"
printf '   at rest: %s\n' "$(cat "$work/leak-baseline.json")"

# The positive control. The menu plays three seconds and then waits for a key for several more: the call is
# up for many seconds, answered, with media allocated. It is started detached and not waited for.
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
unfinished="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml -i "$stack_address" -p 5073 -s +15550104 \
  -cid_str "e2e-leak-unfinished-$run@example.invalid" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060")"
leak_up=""
for _ in $(seq 60); do
  leak_reading >"$work/leak-up.json"
  # Not merely any registry: the call reaches siphon-pbx before it reaches the engine, so the engine's own
  # session gauge is what has to rise, and that is what a media leak would leave behind.
  if ! python3 -I "$leak_gate" stuck "$work/leak-baseline.json" "$work/leak-up.json" >"$work/leak-up.txt" &&
    grep -q '^siphon_rtp_sessions' "$work/leak-up.txt"; then
    leak_up=yes
    break
  fi
  sleep 0.25
done
if [ -z "$leak_up" ]; then
  docker rm --force "$unfinished" >/dev/null 2>&1 || true
  fail "a call held up on purpose never showed in the engine's session gauge, so the gate cannot see a live call: $(cat "$work/leak-up.json")"
fi
printf '   a call kept up is seen: %s\n' "$(tr '\n' ';' <"$work/leak-up.txt")"
phone_passed "$unfinished" "a caller that waited out the menu and was hung up on by the flow"
docker rm --force "$unfinished" >/dev/null 2>&1 || true
leak_drained "$work/leak-baseline.json" "the held call has ended"

# The warm-up: the same burst shape and the same concurrency (before siphon-rtp 1.0.0 what an engine keeps after
# draining follows the peak of calls alive at once, so a lower warm-up peak would be measured as a leak), so the engine's tables and the allocator's caches have grown to what this
# load needs before the first figure is taken.
leak_burst "$leak_warm_calls" warm
leak_drained "$work/leak-baseline.json" "after the warm-up burst"
leak_rest "$work/leak-stage-0.jsonl"
for burst in 1 2; do
  leak_burst "$leak_calls" "measured-$burst"
  leak_drained "$work/leak-baseline.json" "after measured burst $burst"
  leak_rest "$work/leak-stage-$burst.jsonl"
done
leak_verdict="$(python3 -I "$leak_gate" judge "$leak_calls" "$leak_budget" \
  "$work/leak-stage-0.jsonl" "$work/leak-stage-1.jsonl" "$work/leak-stage-2.jsonl")" || {
  printf '%s\n' "$leak_verdict" >&2
  fail "the media engine kept memory across the bursts, or a burst never reached it (see LEAK_GATE above)"
}
printf '   %s\n' "$leak_verdict"

fi
if step 1 "a call to the DID without its leading + still reaches the flow that claims the + form"; then
# The hang-up flow claims +15550100; a carrier delivering 15550100 (no +) must reach it, not 404.
call_id="e2e-noplus-$run@example.invalid"
place_call 15550100 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$hang_up_flow" '.final_code == 480 and .flow_id == $flow and .dialled_number == "15550100"' \
  <<<"$record" >/dev/null || fail "the +-less DID was kept as $record"

fi
if step 1 "a caller delivered without its leading + matches a Match case written in E.164, and another caller does not"; then
# caller.number is the caller's number read into E.164 against the organisation's plan, so a carrier that
# leaves the + off its From still reaches the case written +15550142. Each port ends at its own hang-up, so
# the node the record names is the port the Match block took. The control is a different number delivered
# the same way, which must take no_match: a case that matched everything would pass the first call too.
caller_match_flow="$(publish_flow '{
  "name": "Known caller line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550125"]}},
    {"id": "who", "position": {"x": 200, "y": 0}, "block": {"type": "match_variable", "name": "caller.number",
      "cases": [{"port": "known", "matcher": {"kind": "equals", "value": "+15550142"}}]}},
    {"id": "known-caller", "position": {"x": 400, "y": 0}, "block": {"type": "hang_up"}},
    {"id": "stranger", "position": {"x": 400, "y": 200}, "block": {"type": "hang_up"}}
  ],
  "edges": [
    {"from": "inbound", "port": "next", "to": "who"},
    {"from": "who", "port": "known", "to": "known-caller"},
    {"from": "who", "port": "no_match", "to": "stranger"}
  ]
}')"
for caller in 15550142 15550143; do
  sed -e "s/EXPECTED_STATUS/480/" -e "s/sip:+15550142@/sip:$caller@/" "$here/invite_final_uac.xml" \
    >"$work/scenarios/invite_from_$caller.xml"
  grep -q "sip:$caller@" "$work/scenarios/invite_from_$caller.xml" ||
    fail "the scenario for a caller delivered as $caller does not carry that caller"
  call_id="e2e-caller-$caller-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/invite_from_$caller.xml" -i "$stack_address" -p 5070 -s 15550125 -cid_str "$call_id" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call from $caller did not end in 480"
  fi
  record="$(call_record "$call_id")"
  expected_node="$([ "$caller" = 15550142 ] && echo known-caller || echo stranger)"
  # The record keeps the caller exactly as delivered: the E.164 reading is the flow's, not the record's.
  jq -e --arg flow "$caller_match_flow" --arg node "$expected_node" --arg caller "$caller" \
    '.flow_id == $flow and .outcome.node == $node and .caller_number == $caller' <<<"$record" >/dev/null ||
    fail "the call from $caller should have ended at $expected_node, and was kept as $record"
done

fi
if step 1 "a voicemail recording with no audio in it: a caller who left nothing, and one whose message went missing"; then
# The two ends of the same empty WAV. A media engine that writes no audio for a caller whose packets are
# arriving produces exactly this file, and so does a caller who hangs up on the beep; nothing on the
# control rail says which, so the flow reads it from how long the recording was open. Neither may leave
# the engine's file on the volume, and neither may be reported as a message that failed to save, which
# sends whoever reads the call log to the database and the disk, where nothing is wrong.
empty_mailbox="$(api_call POST /mailboxes '{"name":"Quiet callers","max_message_secs":10}' | jq -r .id)"
publish_flow "$(jq -cn --arg mailbox "$empty_mailbox" '{name:"Quiet line",nodes:[
  {id:"inbound",position:{x:0,y:0},block:{type:"inbound",numbers:["+15550105"]}},
  {id:"message",position:{x:200,y:0},block:{type:"voicemail",mailbox:$mailbox}}],
  edges:[{from:"inbound",port:"next",to:"message"}]}')" >/dev/null
cp "$here/invite_voicemail_silent_uac.xml" "$work/scenarios/invite_voicemail_silent_uac.xml"
cp "$here/invite_voicemail_no_message_uac.xml" "$work/scenarios/invite_voicemail_no_message_uac.xml"

# Nothing sent for the whole recording. The mailbox's limit ends it, so the recording was open
# ten seconds with not one packet written: well past the window in which a quiet caller explains it.
call_id="e2e-voicemail-silent-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voicemail_silent_uac.xml -i "$stack_address" -p 5078 -mi "$stack_address" -mp 6078 \
  -s +15550105 -cid_str "$call_id" -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
  >"$work/sipp-voicemail-silent.log" 2>&1 || {
  tail -n 40 "$work/sipp-voicemail-silent.log" >&2
  fail "the silent voicemail call failed"
}
record="$(call_record "$call_id")"
jq -e '.outcome.outcome == "flow_error" and .outcome.node == "message"
  and (.outcome.message | contains("recorded no audio"))' <<<"$record" >/dev/null ||
  fail "a recording that lost a message was kept as $record"
jq -e '.outcome.message | contains("could not be saved") | not' <<<"$record" >/dev/null ||
  fail "nothing failed to save; there was nothing to save: $record"

# The caller who heard the beep and thought better of it. Same empty file, ordinary outcome.
call_id="e2e-voicemail-nothing-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voicemail_no_message_uac.xml -i "$stack_address" -p 5079 -mi "$stack_address" -mp 6079 \
  -s +15550105 -cid_str "$call_id" -m 1 -timeout 30s -timeout_error "$stack_address:5060" \
  >"$work/sipp-voicemail-nothing.log" 2>&1 || {
  tail -n 40 "$work/sipp-voicemail-nothing.log" >&2
  fail "the call that leaves no message failed"
}
record="$(call_record "$call_id")"
jq -e --arg mailbox "$empty_mailbox" '.outcome.outcome == "no_message_left"
  and .outcome.mailbox == $mailbox and .final_code == 200' <<<"$record" >/dev/null ||
  fail "a caller who left no message was kept as $record"

# Neither stored a message, and neither left the engine's file behind.
api_call GET "/mailboxes/$empty_mailbox/messages" | jq -e 'length == 0' >/dev/null ||
  fail "an empty recording was stored as a message"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f -name "*.wav" -print)"' ||
  fail "an empty recording left its engine file on the volume"

fi
if step 2+13 "a spoken menu hands the caller's audio to a bot and routes on what the bot reports"; then
# The bot is a stub: it speaks the media engine's WebSocket wire, reads its brief from siphon-pbx and
# answers with a fixed option. No model, no API key, no network beyond this stack — what is being proved
# is the path, which is the part that breaks.
#
# It runs inside the shared network namespace, like every SIPp container, for two reasons: the media
# engine has to be able to dial *it*, and the endpoint it is reached at has to be loopback, because a
# caller's voice may only cross a network in the clear to a written-out loopback address. A host process
# would satisfy neither in the published-port shape.
#
# Two bots, each with a secret of its own. The second is not a spare: it is what makes "the flow reached the
# bot it names" a claim rather than a coincidence, and its own secret is what makes "one bot's secret does
# not open another bot's session" testable on the wire.
bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
second_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
bot_id=""
second_bot_id=""

# Point the organisation's two voice bots at the two stubs, and check siphon-pbx took them. Idempotent, and
# called by every step that needs a bot rather than once: one step deletes them on purpose, so a step that
# assumed an earlier one had configured them would fail for a reason that has nothing to do with what it
# tests. Sets `bot_id` and `second_bot_id`, which is what a flow's voice block names.
configure_stub_bots() {
  bot_id="$(upsert_stub_bot Assistant "$BOT_PORT" "$bot_secret")"
  second_bot_id="$(upsert_stub_bot "After hours" "$SECOND_BOT_PORT" "$second_bot_secret")"
  [ -n "$bot_id" ] && [ -n "$second_bot_id" ] || fail "a voice bot was configured without an id"
}

# Create the bot named $1 at port $2 with secret $3, or move the one already named that, and print its id.
# A name is unique within an organisation, so finding one already named that is what says it is there.
upsert_stub_bot() {
  # NOT `local port`: `request` reads the global $port for the stack's own API, and a local of that name
  # would mask it for every call made from here. Cost half an e2e run to find.
  local name="$1" listening_on="$2" secret="$3" body existing stored
  body="$(jq -cn --arg name "$name" --arg endpoint "ws://$stack_address:$listening_on/stream" \
    --arg secret "$secret" '{name: $name, endpoint: $endpoint, secret: $secret}')"
  existing="$(api_call GET /voice-bots | jq -r --arg name "$name" '.[] | select(.name == $name) | .id')"
  if [ -n "$existing" ]; then
    stored="$(api_call PUT "/voice-bots/$existing" "$body")"
  else
    stored="$(api_call POST /voice-bots "$body")"
  fi
  jq -e --arg host "$stack_address" --arg name "$name" \
    '.name == $name and .endpoint_host == $host and .has_secret == true and .is_protected == true' \
    <<<"$stored" >/dev/null || fail "the voice bot $name was not configured: $stored"
  jq -r .id <<<"$stored"
}

configure_stub_bots

# Every port its own hang-up, so the path trace says which one the call took rather than only that it
# ended. `unavailable` is wired like the rest: a bot that cannot be reached is a thing flows cope with.
voice_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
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

cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/invite_voice_bot_uac.xml" "$work/scenarios/invite_voice_bot_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"

# Serve one call with the stub bot reporting `$1`, place a call to the menu, and print the bot's own
# summary of what it saw. The bot container is detached and outside the compose project, so `finish`
# removes it; it is not `--rm`, because its log is read after it exits.
serve_one_bot_call() {
  local reported="$1" call_id="$2" flags="$3" scenario="${4:-invite_voice_bot_uac.xml}"
  # Each of the bot flows claims a number of its own, and the scenario names which one the call is for: the
  # scenarios differ in what the caller signals and how long it waits, so the two travel together.
  local number
  case "$scenario" in
    invite_greeting_then_bot_uac.xml) number="+15550107" ;;
    invite_bot_then_mailbox_uac.xml) number="+15550108" ;;
    *) number="+15550106" ;;
  esac
  # The sibling bot's secret travels with it, and the stub tries it against its own live session. That is
  # the cross-bot refusal on the wire, on a token only a served call ever knows.
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "${stub_bot_host:-$stack_address}" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" \
    --other-secret "$second_bot_secret" \
    --report "$reported" $flags --listen-secs 4 --linger-secs 1 --calls 1)"
  local listening=""
  for _ in $(seq 40); do
    if docker logs "$bot_container" 2>&1 | grep -q "is listening on"; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || {
    docker logs "$bot_container" 2>&1 | tail -n 20 >&2
    fail "the stub bot did not start listening"
  }
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$scenario" -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6083 \
    -s "$number" -cid_str "$call_id" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker logs "$bot_container" 2>&1 | tail -n 20 >&2
    fail "the call to the spoken menu did not complete"
  fi
  # The bot exits after one call; wait for it so its whole log is there to read. **Bounded**, because a
  # bot the engine never dialled is still blocked in `accept()` and would never exit: unbounded, a step
  # whose attach the engine refused hangs here instead of failing, and a hang in CI is a timeout somebody
  # has to go and read rather than a named assertion. Found by running these steps against an engine that
  # refuses the attach, which is exactly the regression this has to report.
  timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
  docker logs "$bot_container" >"$work/bot-$call_id.log" 2>&1 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  sed -n 's/^served: //p' "$work/bot-$call_id.log" | tail -n 1
}

# 1. The bot reports an option the menu declares, and the call takes that option's port.
call_id="e2e-voice-sales-$run@example.invalid"
seen="$(serve_one_bot_call sales "$call_id" "")"
[ -n "$seen" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot said nothing about the call it served"
}
# The bot read its brief through the session token in the address the engine dialled, and was told exactly
# the options the flow draws — no more, and nothing about the caller.
jq -e '.brief_status == 200 and .report_status == 204
  and (.brief.options | map(.option)) == ["sales", "support"]
  and (.brief.instructions | contains("Ask what the caller is calling about"))
  and (.brief | has("caller_number") | not)' <<<"$seen" >/dev/null ||
  fail "the stub bot's view of its session was $seen"
# The description of each option reaches the bot as well as its name. It is what lets a model tell two
# options apart, so a description that was stored, validated and then dropped on the way out would be a
# setting connected to nothing — which is what it was until this asserted it.
jq -e '(.brief.options[0].means == "buying something new")
  and (.brief.options[1].means == "a problem with something they already have")' <<<"$seen" >/dev/null ||
  fail "the options' descriptions did not reach the bot: $seen"
# The engine really carried audio both ways: the caller's frames reached the bot, and the bot's reached
# the engine. A socket that opens and carries nothing is the failure this asserts against.
#
# And it is the uplink half that proves the takeover's ingress gate is open, because this caller sends from
# an address its own SDP never names (see the scenario). Narrow that gate to the advertised address and
# `audio_frames_in` is zero while everything else here still passes — which is exactly what happened when
# the gate flag was dropped on the strength of a comment about a different code path.
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25' <<<"$seen" >/dev/null ||
  fail "the bot's socket carried no audio: $seen"
# The wire ran at the rate the rendered profile asks for, over a narrowband call.
jq -e '.start.media.sampleRate == 16000 and .start.media.encoding == "L16"' <<<"$seen" >/dev/null ||
  fail "the bot's wire was not the 16 kHz L16 the profile asks for: $seen"
# Kept, because the greeting-then-bot step below is asserted against THIS number rather than against a
# literal of its own. The two paths giving the same bot the same media is the claim; comparing each to 16000
# separately would still pass if both drifted together, and would say nothing about them agreeing.
answering_path_media="$(jq -c '.start.media' <<<"$seen")"
# And the address carried the call's real SIP Call-ID, expanded by siphon-sip, not the literal placeholder.
jq -e --arg id "$call_id" '.call_id == $id' <<<"$seen" >/dev/null ||
  fail "the engine did not expand the call id into the bot's address: $seen"

record="$(call_record "$call_id")"
jq -e --arg flow "$voice_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "chose-sales"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "sales"))' \
  <<<"$record" >/dev/null || fail "the spoken-menu call was kept as $record"
# What the call kept of the bot it was handed to: its name, and the option it chose. The flow's own hang-up
# block ended the call after that, so the bot did not.
jq -e --arg bot "$bot_id" '.voice_bots == [{id: $bot, name: "Assistant", report: {kind: "chose", option: "sales"}}]
  and .ended_by == "flow" and .direction == "inbound" and .answered_at != null' \
  <<<"$record" >/dev/null || fail "the spoken-menu call did not keep its bot and who ended it: $record"
# The engine says it opened the bridge, which is the line that tells a broken bot from a broken media path.
wait_for_logged siphon-pbx "the media engine opened the voice bot's socket" 1
printf '   (the bot heard %s frames and spoke %s, at %s Hz; the call left by %s)\n' \
  "$(jq -r '.audio_frames_in' <<<"$seen")" \
  "$(jq -r '.audio_frames_out' <<<"$seen")" \
  "$(jq -r '.start.media.sampleRate' <<<"$seen")" \
  "$(jq -r '[.trace[] | select(.node == "ask" and .step == "left")][0].port' <<<"$record")"

# 2. The caller presses "1" while talking to the bot. The engine reports a press on a bot's leg as a `dtmf`
# text message on the bot's socket, once per press (siphon-rtp 0.30.0), so the bot is told exactly one digit,
# and that message in the middle of the audio does not stop the call: the flow still leaves by the port the
# bot reports. Case 1 is the control: the same bot and flow with no press, and no digit.
cp "$here/invite_voice_bot_dtmf_uac.xml" "$work/scenarios/invite_voice_bot_dtmf_uac.xml"
cp "$here/menu_digit_one.pcap" "$work/scenarios/menu_digit_one.pcap"
jq -e '(.digits // []) == [] and (.events.dtmf // 0) == 0' <<<"$seen" >/dev/null ||
  fail "a call with no key press told the bot about one, so the press below proves nothing: $seen"
call_id="e2e-voice-dtmf-$run@example.invalid"
pressed="$(serve_one_bot_call sales "$call_id" "" invite_voice_bot_dtmf_uac.xml)"
[ -n "$pressed" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot said nothing about the call with a key press"
}
jq -e '.digits == ["1"] and .events.dtmf == 1 and .audio_frames_in > 25 and .report_status == 204' \
  <<<"$pressed" >/dev/null || fail "the bot was not told the one key the caller pressed: $pressed"
record="$(call_record "$call_id")"
jq -e '.final_code == 200 and .outcome.node == "chose-sales"' <<<"$record" >/dev/null ||
  fail "the call with a key press to the bot was kept as $record"
printf '   (the bot was told the digits %s and the call left by sales)\n' "$(jq -c '.digits' <<<"$pressed")"

fi
if step 2 "a bot set to run its own turns gets no speech events from the engine, and one the engine runs does"; then
# Two calls with the same bot, the same flow and the same caller, who speaks: voiced audio the engine's
# neural detector takes for speech (`speech_like.pcap`; the tone the other steps play is one it is built to
# ignore). The first, under `engine_turns`, is the positive control and has to carry the engine's speech
# edges: without it, "no speech_started" under `bot_turns` would pass just as well against an engine that
# never heard this caller speak.
cp "$here/invite_voice_bot_speech_uac.xml" "$work/scenarios/invite_voice_bot_speech_uac.xml"
cp "$here/speech_like.pcap" "$work/scenarios/speech_like.pcap"
set_bot_media() {
  local stored
  stored="$(api_call PUT "/voice-bots/$bot_id" "$(jq -cn \
    --arg endpoint "ws://$stack_address:$BOT_PORT/stream" --arg media "$1" \
    '{name: "Assistant", endpoint: $endpoint, media: $media}')")"
  jq -e --arg media "$1" '.media == $media' <<<"$stored" >/dev/null ||
    fail "the bot's media setting did not become $1: $stored"
}
bot_turns_profiles() {
  # tracing quotes a string field's value, so the quotes are part of what is matched.
  echo $(($(logged_field siphon-pbx 'profile="voice_bot_bot_turns"') + \
    $(logged_field siphon-pbx 'profile="phone_voice_bot_bot_turns"')))
}
call_id="e2e-voice-engine-turns-$run@example.invalid"
engine_turns_seen="$(serve_one_bot_call sales "$call_id" "" invite_voice_bot_speech_uac.xml)"
[ -n "$engine_turns_seen" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot said nothing about the engine_turns call it served"
}
jq -e '.brief.media == "engine_turns" and (.events.speech_started // 0) >= 1' \
  <<<"$engine_turns_seen" >/dev/null ||
  fail "an engine_turns bot was sent no speech_started for a speaking caller, so the bot_turns check below proves nothing: $engine_turns_seen"

bot_turns_profiles_before="$(bot_turns_profiles)"
set_bot_media bot_turns
call_id="e2e-voice-bot-turns-$run@example.invalid"
bot_turns_seen="$(serve_one_bot_call sales "$call_id" "" invite_voice_bot_speech_uac.xml)"
# Put the bot back before asserting anything, so a failure here cannot leave every later bot step running
# under the other profile: the bot is shared by the whole run.
set_bot_media engine_turns
[ -n "$bot_turns_seen" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot said nothing about the bot_turns call it served"
}
# The brief says which treatment the leg has, so the bot can check it is what it was built for.
jq -e '.brief.media == "bot_turns"' <<<"$bot_turns_seen" >/dev/null ||
  fail "the bot_turns bot's brief did not say so: $bot_turns_seen"
# No speech edges at all, while the same speaking caller still reached the bot (so the silence is the
# setting, not a dead uplink), at the same 16 kHz wire.
jq -e '(.events.speech_started // 0) == 0 and (.events.speech_stopped // 0) == 0
  and .audio_frames_in > 25 and .audio_frames_out > 25
  and .start.media.sampleRate == 16000' <<<"$bot_turns_seen" >/dev/null ||
  fail "a bot_turns bot was sent speech events or no audio: $bot_turns_seen"
# And the leg was answered under a bot_turns profile: siphon-pbx names it, and siphon-sip refuses a profile
# it was not started with, so an answered call is one that profile exists for.
[ "$(bot_turns_profiles)" -gt "$bot_turns_profiles_before" ] ||
  fail "the bot_turns call was not answered under a bot_turns profile"
record="$(call_record "$call_id")"
jq -e '.final_code == 200 and .outcome.node == "chose-sales"' <<<"$record" >/dev/null ||
  fail "the bot_turns call was kept as $record"
printf '   (engine_turns events %s; bot_turns events %s)\n' "$(jq -c '.events' <<<"$engine_turns_seen")" \
  "$(jq -c '.events' <<<"$bot_turns_seen")"

fi
if step 2 "a bot's own audio setting reaches the engine per call, with no siphon-sip restart"; then
# The acceptance of the per-bot Advanced settings: a bot on `bot_turns` that turns the canceller off is
# answered under the `bot_turns` profile with `media_flags` carrying that one key, the engine builds no echo
# canceller for its leg and sends no speech events, and siphon-sip is the same process before and after.
# Gated on the pinned siphon-sip (MEDIA_FLAGS_SINCE, above): a release without per-call media_flags refuses
# the argument, so before the pin this step cannot pass and is skipped by name rather than left to fail.
if ! media_flags_supported; then
  printf '   SKIPPED: the pinned siphon-sip %s takes no per-call media_flags (MEDIA_FLAGS_SINCE is %s)\n' \
    "${pinned_siphon_sip:-of unknown version}" "${MEDIA_FLAGS_SINCE:-unset}"
else
  set_bot_audio() {
    local stored
    stored="$(api_call PUT "/voice-bots/$bot_id" "$(jq -cn \
      --arg endpoint "ws://$stack_address:$BOT_PORT/stream" --arg media "$1" --argjson audio "$2" \
      '{name: "Assistant", endpoint: $endpoint, media: $media, audio: $audio}')")"
    jq -e --argjson audio "$2" '.audio == $audio' <<<"$stored" >/dev/null ||
      fail "the bot's audio did not become $2: $stored"
  }
  cancellers() { engine_log | grep -c -F 'echo canceller built' || true; }
  sip_container="$(compose ps --quiet siphon-sip)"
  sip_started_before="$(docker inspect --format '{{.State.StartedAt}} {{.RestartCount}}' "$sip_container")"
  # The positive control: the same bot on `bot_turns` with nothing changed gets a canceller, so "no canceller
  # built" below is the setting and not a log that never says so.
  set_bot_audio bot_turns '{}'
  cancellers_before="$(cancellers)"
  call_id="e2e-voice-audio-control-$run@example.invalid"
  control_seen="$(serve_one_bot_call sales "$call_id" "" invite_voice_bot_speech_uac.xml)"
  cancellers_after_control="$(cancellers)"
  set_bot_audio bot_turns '{"echo_cancellation": false}'
  flags_sent_before="$(logged_field siphon-pbx 'media_flags={"echo_cancellation":false}')"
  call_id="e2e-voice-audio-echo-off-$run@example.invalid"
  audio_seen="$(serve_one_bot_call sales "$call_id" "" invite_voice_bot_speech_uac.xml)"
  cancellers_after="$(cancellers)"
  # Put the bot back before asserting anything, as the step above does: the bot is shared by the whole run.
  set_bot_audio engine_turns '{}'
  [ -n "$control_seen" ] && [ -n "$audio_seen" ] || fail "the stub bot said nothing about a call it served"
  [ "$cancellers_after_control" -gt "$cancellers_before" ] ||
    fail "the engine built no echo canceller for a bot_turns leg, so the check below proves nothing"
  [ "$cancellers_after" -eq "$cancellers_after_control" ] ||
    fail "the engine built an echo canceller for a bot that turned it off"
  # Sent as the one key the bot changes, beside the bot_turns profile; and the bot told what it runs.
  [ "$(logged_field siphon-pbx 'media_flags={"echo_cancellation":false}')" -gt "$flags_sent_before" ] ||
    fail "the hand-over did not carry the bot's media_flags"
  jq -e '.brief.media == "bot_turns" and .brief.audio.echo_cancellation == false
    and .brief.audio.noise_suppression == false and .brief.audio.ws_vad == false
    and (.events.speech_started // 0) == 0 and .audio_frames_in > 25
    and .start.media.sampleRate == 16000' <<<"$audio_seen" >/dev/null ||
    fail "the bot that turned the canceller off was told or sent something else: $audio_seen"
  record="$(call_record "$call_id")"
  jq -e '.final_code == 200 and .outcome.node == "chose-sales"' <<<"$record" >/dev/null ||
    fail "the call with the bot's own audio setting was kept as $record"
  # And no restart: the per-call setting is the whole point of not rendering a profile per combination.
  [ "$(docker inspect --format '{{.State.StartedAt}} {{.RestartCount}}' "$sip_container")" = "$sip_started_before" ] ||
    fail "siphon-sip restarted while a bot's audio setting changed"
  printf '   (cancellers built: %s before, %s after the control, %s after the bot turned it off)\n' \
    "$cancellers_before" "$cancellers_after_control" "$cancellers_after"
fi

fi
if step 2+13 "a bot on a private network the operator names is reached over plain ws://, and refused while none is named"; then
# A deployment whose bot runs on another machine on its own private subnet, with no certificate, names that
# subnet in SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS. Proved here with the stub bot listening on the shared
# namespace's own address on the compose network (a private address Docker assigned, read rather than
# written down), so the media engine dials a ws:// address that is not loopback.
#
# The refusal goes first, with nothing named, so the acceptance after is the setting and not a check that
# lets everything through. siphon-pbx is recreated with the variable and then without it, so no later step
# runs under the weaker rule. In the host-namespace shape there is no compose network address in the
# namespace to listen on, so that shape proves the accept and the refusals on the API and the one-shot
# against a network written out, and places no call; the bridge shape places the call.
office_response() {
  local method="$1" path="$2" body="$3"
  curl --silent --cookie "$office_cookies" --resolve "office.test:$port:$stack_address" \
    --request "$method" --header "x-requested-with: siphon-pbx" \
    --header "content-type: application/json" --data "$body" \
    --write-out '\n%{http_code}' "http://office.test:$port/api/v1$path"
}
# Recreate siphon-pbx with the private networks set to $1 (empty for none), and wait for the control plane.
with_private_networks() {
  export SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS="$1"
  compose up --detach --no-build --no-deps siphon-pbx >/dev/null 2>&1 ||
    fail "siphon-pbx could not be recreated with SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS=$1"
  wait_until_connected
}
if [ "$host_network" = 1 ]; then
  private_address=10.123.45.67
  private_network=10.123.0.0/16
else
  private_interface="$(docker inspect --format \
    '{{range .NetworkSettings.Networks}}{{.IPAddress}}/{{.IPPrefixLen}}{{"\n"}}{{end}}' \
    "$(compose ps --quiet telephony-net)" | sed -n '/./{p;q}')"
  [ -n "$private_interface" ] || fail "the shared namespace has no address on the compose network"
  private_address="${private_interface%/*}"
  private_network="$(python3 -c 'import ipaddress, sys; print(ipaddress.ip_interface(sys.argv[1]).network)' \
    "$private_interface")"
fi
# An address in another private range, outside the one named: refused while that one is named.
case "$private_network" in
  10.*) outside_address=192.168.254.1 ;;
  *) outside_address=10.254.254.1 ;;
esac
private_endpoint="ws://$private_address:$BOT_PORT/stream"
private_body="$(jq -cn --arg endpoint "$private_endpoint" --arg secret "$bot_secret" \
  '{name: "Assistant", endpoint: $endpoint, secret: $secret}')"
printf '   (the bot at %s, the network named %s)\n' "$private_endpoint" "$private_network"

# The one-shot, in --check, against the same endpoint: it must give the server's verdict on both settings.
private_bot_dir="$work/voice-bot-private"
mkdir -p "$private_bot_dir"
printf '%s\n' "$bot_secret" >"$private_bot_dir/secret"
chmod 0600 "$private_bot_dir/secret"
printf 'name: Operator receptionist\nendpoint: %s\nsecret_file: secret\n' "$private_endpoint" \
  >"$private_bot_dir/voice-bot.yaml"
apply_private_check() {
  SIPHON_PBX_VOICE_BOT_DIR="$private_bot_dir" compose --profile voice-bot run --rm --no-deps -T \
    voice-bot-apply voice-bot apply /voice-bot --as operator@example.com --check 2>&1
}

# 1. Nothing named: refused by the console route and by the one-shot, each pointing at the setting.
unset SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS
response="$(office_response PUT "/voice-bots/$bot_id" "$private_body")"
[ "$(tail -n 1 <<<"$response")" = 422 ] ||
  fail "a ws:// bot at a private address was not refused with no network named: $response"
grep -q "SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS" <<<"$response" ||
  fail "the refusal does not say how to allow a private network: $response"
if applied="$(apply_private_check)"; then
  fail "voice-bot apply accepted a ws:// private address with no network named: $applied"
fi
grep -q "clear text" <<<"$applied" || fail "voice-bot apply refused it for another reason: $applied"

# 2. The network named: the same request is accepted by both, and the bot reads back as in the clear.
with_private_networks "$private_network"
response="$(office_response PUT "/voice-bots/$bot_id" "$private_body")"
[ "$(tail -n 1 <<<"$response")" = 200 ] ||
  fail "a ws:// bot inside the named network was refused: $response"
sed '$d' <<<"$response" | jq -e --arg endpoint "$private_endpoint" \
  '.endpoint == $endpoint and .is_protected == false' >/dev/null ||
  fail "the private bot did not read back as stored and in the clear: $response"
applied="$(apply_private_check)" ||
  fail "voice-bot apply refused what the console accepted: $applied"
grep -q "^voice-bot: would change" <<<"$applied" ||
  fail "voice-bot apply did not say it would set the private bot: $applied"

# 3. Still refused under the same setting: an address outside it, and a name.
for refused_endpoint in "ws://$outside_address:$BOT_PORT/stream" "ws://bot.internal.example:$BOT_PORT/stream"; do
  response="$(office_response PUT "/voice-bots/$bot_id" \
    "$(jq -cn --arg endpoint "$refused_endpoint" '{name: "Assistant", endpoint: $endpoint}')")"
  [ "$(tail -n 1 <<<"$response")" = 422 ] ||
    fail "$refused_endpoint was accepted with only $private_network named: $response"
done

# 4. The call: the engine dials the private address over plain ws:// and the bot routes the call.
if [ "$host_network" != 1 ]; then
  call_id="e2e-voice-private-$run@example.invalid"
  seen="$(stub_bot_host="$private_address" serve_one_bot_call sales "$call_id" "")"
  [ -n "$seen" ] || {
    cat "$work/bot-$call_id.log" >&2
    fail "the stub bot on the private address said nothing about the call it served"
  }
  jq -e --arg id "$call_id" '.brief_status == 200 and .report_status == 204 and .call_id == $id
    and .audio_frames_in > 25 and .audio_frames_out > 25' <<<"$seen" >/dev/null ||
    fail "the bot on the private address saw $seen"
  record="$(call_record "$call_id")"
  jq -e '.final_code == 200 and .outcome.node == "chose-sales"' <<<"$record" >/dev/null ||
    fail "the call to the bot on the private address was kept as $record"
else
  printf '   (host-namespace shape: the call half runs in the bridge shape only)\n'
fi

# Back to loopback and to no network named, so every later step runs under today's rule.
configure_stub_bots
with_private_networks ""
unset SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS

fi
if step 2 "a remote announcement: the PBX POSTs the call's context over HTTPS, plays the WAV or Ogg Opus that comes back, and takes unavailable when the endpoint fails"; then
# **What this proves that no unit test can:** the whole path of a remote announcement block on the real
# stack. The operator's YAML (`remote_announcements`, read from the file SIPHON_PBX_CONFIG names) lets the PBX
# reach an endpoint on this run's own address and trust the throwaway authority that signed its certificate;
# a flow's block names an endpoint created through the API; a call reaches it, the PBX POSTs the call id and
# the context over TLS signed with the endpoint's secret, the endpoint answers a WAV, the engine plays it to the caller,
# and only then does the flow leave by `next`. A second endpoint answers 500 and the same block leaves by
# `unavailable`. The endpoint the deployment provides is then set with the compose one-shot, named by a flow,
# called and refused removal while the flow names it.
#
# **What tells the two calls apart.** Both are answered first (the block answers the call, as an announcement
# does), so both end `200` then a BYE from the PBX, and the wire's status line cannot tell them apart. What can
# is what the flow did and what the engine sent the caller: the hang-up the call ended at, the port the block
# was left by, and the packets the engine transmitted to the caller, which are the audio the WAV carries.
announcement_dir="$work/announcement-endpoint"
announcement_config="$work/remote-announcements"
announcement_port=9400
mkdir "$announcement_dir" "$announcement_config"
chmod 0755 "$announcement_dir" "$announcement_config"
cp "$here/remote_announcement_endpoint.py" "$work/scenarios/remote_announcement_endpoint.py"
cp "$here/invite_answered_media_uac.xml" "$work/scenarios/invite_answered_media_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"

# A throwaway authority and an endpoint certificate for this run's address, which the URL below names. The key
# is readable by anyone: it secures nothing outside this run.
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Announcement e2e authority" \
  -keyout "$announcement_dir/ca.key" -out "$announcement_config/ca.pem" >/dev/null 2>&1 ||
  fail "could not make the throwaway authority for the announcement endpoint"
openssl req -newkey rsa:2048 -nodes -subj "/CN=announcement-endpoint" \
  -keyout "$announcement_dir/endpoint.key" -out "$announcement_dir/endpoint.csr" >/dev/null 2>&1 ||
  fail "could not make the announcement endpoint's key"
printf 'subjectAltName=IP:%s\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n' "$stack_address" \
  >"$announcement_dir/endpoint.ext"
openssl x509 -req -in "$announcement_dir/endpoint.csr" -CA "$announcement_config/ca.pem" \
  -CAkey "$announcement_dir/ca.key" -CAcreateserial -out "$announcement_dir/endpoint.pem" -days 2 \
  -extfile "$announcement_dir/endpoint.ext" >/dev/null 2>&1 ||
  fail "could not sign the announcement endpoint's certificate"
chmod 0644 "$announcement_dir/"* "$announcement_config/"*
# Two seconds of 8 kHz mono audio, which is 100 packets of 20 ms: far more than anything the engine sends a
# caller who is played nothing.
wav_file "$announcement_dir/announcement.wav" 2000 8000 1
# The Ogg Opus answer: written by an independent encoder (fixtures/ogg_opus/README.md: ffmpeg with libopus, mono,
# 48 kHz, 4 s of a 440 Hz tone), served on its own path by an endpoint of its own. It is 4 s so that what the engine
# sends for the audio stands well clear of what it sends for nothing (see the packet arithmetic below).
cp "$here/fixtures/ogg_opus/announcement_4s.opus" "$announcement_dir/announcement.opus" ||
  fail "could not copy the Ogg Opus announcement fixture"
printf 'remote_announcements:\n  allow_private_networks: true\n  trust_anchors_file: /remote-announcements/ca.pem\n' \
  >"$announcement_config/config.yaml"
chmod 0644 "$announcement_config/config.yaml"

# The refusal first, with nothing allowed: the endpoint is on this run's own address, which is not a public one,
# so saving it is refused by the operator's policy and nothing is kept. The same create succeeding after the
# YAML is applied is then the setting, and not a policy that lets everything through.
refused="$(office_response POST /announcement-endpoints "$(jq -cn --arg url "https://$stack_address:$announcement_port/audio" \
  '{name: "E2E weather", url: $url, context: "full"}')")"
[ "$(tail -n 1 <<<"$refused")" = 422 ] ||
  fail "an endpoint on a private address was saved while the operator allowed none: $refused"
api_call GET /announcement-endpoints | jq -e 'length == 0' >/dev/null ||
  fail "a refused endpoint was kept"

# Apply the operator's YAML: a layer of this run's own that mounts it and names it, then recreate siphon-pbx.
printf 'services:\n  siphon-pbx:\n    environment:\n      SIPHON_PBX_CONFIG: /remote-announcements/config.yaml\n    volumes:\n      - %s:/remote-announcements:ro\n' \
  "$announcement_config" >"$work/remote-announcements.yml"
layers+=(-f "$work/remote-announcements.yml")
compose up --detach --no-build --no-deps siphon-pbx >/dev/null 2>&1 ||
  fail "siphon-pbx could not be recreated with the remote announcement settings"
wait_until_connected
[ "$(logged siphon-pbx "remote_announcements.allow_private_networks")" -ge 1 ] ||
  fail "siphon-pbx did not read remote_announcements from the file SIPHON_PBX_CONFIG names"

# The endpoints are made now: the weather one is given its signing secret by the create, once, and the
# container is then started with it.
weather_endpoint="$(api_call POST /announcement-endpoints "$(jq -cn --arg url "https://$stack_address:$announcement_port/audio" \
  '{name: "E2E weather", url: $url, context: "full"}')")"
weather_id="$(jq -r .id <<<"$weather_endpoint")"
[ -n "$weather_id" ] && [ "$weather_id" != null ] || fail "the announcement endpoint was not created: $weather_endpoint"
jq -e '.has_signing_secret == true and .context == "full" and (.context_sends | length > 0)
  and (.signing_secret | test("^[0-9a-f]{64}$")) and (has("bearer_token") | not)' <<<"$weather_endpoint" >/dev/null ||
  fail "the endpoint did not come back with its signing secret, shown once, and its context: $weather_endpoint"
# The secret is shown once: it is kept here to hand to the endpoint, and no other read carries it.
announcement_secret="$(jq -r .signing_secret <<<"$weather_endpoint")"
api_call GET "/announcement-endpoints/$weather_id" >"$work/weather-read.json"
jq -e '.has_signing_secret == true and (has("signing_secret") | not)' "$work/weather-read.json" >/dev/null ||
  fail "a read of the endpoint carried or lacked its signing secret flag: $(cat "$work/weather-read.json")"
grep -q -F "$announcement_secret" "$work/weather-read.json" && fail "the endpoint's signing secret came back out in a read"
broken_endpoint="$(api_call POST /announcement-endpoints "$(jq -cn --arg url "https://$stack_address:$announcement_port/broken" \
  '{name: "E2E broken", url: $url, context: "none"}')")"
broken_id="$(jq -r .id <<<"$broken_endpoint")"
[ -n "$broken_id" ] && [ "$broken_id" != null ] || fail "the second announcement endpoint was not created: $broken_endpoint"
# The endpoint that answers Ogg Opus, which has a signing secret of its own like every endpoint.
opus_endpoint="$(api_call POST /announcement-endpoints "$(jq -cn --arg url "https://$stack_address:$announcement_port/opus" \
  '{name: "E2E opus", url: $url, context: "full"}')")"
opus_id="$(jq -r .id <<<"$opus_endpoint")"
[ -n "$opus_id" ] && [ "$opus_id" != null ] || fail "the Ogg Opus announcement endpoint was not created: $opus_endpoint"
opus_secret="$(jq -r .signing_secret <<<"$opus_endpoint")"
[ -n "$opus_secret" ] && [ "$opus_secret" != null ] || fail "the Ogg Opus announcement endpoint has no signing secret: $opus_endpoint"
api_call GET /announcement-endpoints | jq -e --arg weather "$weather_id" --arg broken "$broken_id" --arg opus "$opus_id" \
  'map(.id) | (index($weather) != null) and (index($broken) != null) and (index($opus) != null)' >/dev/null ||
  fail "the announcement endpoints are not listed"

announcement_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$announcement_dir:/out" "$python_image" \
  python /scenarios/remote_announcement_endpoint.py --host "$stack_address" --port "$announcement_port" \
  --cert /out/endpoint.pem --key /out/endpoint.key --wav /out/announcement.wav \
  --opus /out/announcement.opus --opus-secret "$opus_secret" \
  --secret "$announcement_secret" --out /out)"
announcement_listening=""
for _ in $(seq 40); do
  if [ "$(said "$announcement_container" "is listening on")" -ge 1 ]; then
    announcement_listening=1
    break
  fi
  sleep 0.25
done
[ -n "$announcement_listening" ] || {
  docker logs "$announcement_container" >&2 || true
  fail "the announcement endpoint did not start listening"
}
announcement_requests() { # <jq filter over one logged request>: how many requests the endpoint logged that satisfy it
  [ -f "$announcement_dir/requests.jsonl" ] || { echo 0; return 0; }
  jq -s "[.[] | select($1)] | length" "$announcement_dir/requests.jsonl"
}

# The console's own test of an endpoint: the same request a call makes, now reaching it and verified against
# the authority the YAML named. The broken one answers 500, which is a status and not a play.
tried="$(api_call POST "/announcement-endpoints/$weather_id/test")"
jq -e '.ok == true and .status_code == 200 and .sample_rate == 8000 and .channels == 1
  and .duration_ms >= 1900 and .duration_ms <= 2100' <<<"$tried" >/dev/null ||
  fail "the test of the endpoint that serves a WAV did not say it plays: $tried"
[ "$(announcement_requests '.path == "/audio" and .signature_ok == true and .timestamp_ok == true and .status == 200')" -ge 1 ] ||
  fail "the endpoint was not sent a signature that verifies by the console's test"
# The same test of the endpoint that answers Ogg Opus: decoded to the 48 kHz mono WAV a call would play, which is
# the 4 s the stream holds.
tried="$(api_call POST "/announcement-endpoints/$opus_id/test")"
jq -e '.ok == true and .status_code == 200 and .sample_rate == 48000 and .channels == 1
  and .duration_ms >= 3900 and .duration_ms <= 4100' <<<"$tried" >/dev/null ||
  fail "the test of the endpoint that serves Ogg Opus did not say it plays: $tried"
tried="$(api_call POST "/announcement-endpoints/$broken_id/test")"
jq -e '.ok == false and .status_code == 500 and (.error | type == "string")' <<<"$tried" >/dev/null ||
  fail "the test of the endpoint that answers 500 did not say so: $tried"

# Two flows that differ in the endpoint they name and in nothing else: `next` and `unavailable` each lead to a
# hang-up of its own, so the node a call ends at says which port the block was left by.
remote_flow() { # <name> <number> <endpoint id>
  publish_flow "$(jq -cn --arg name "$1" --arg number "$2" --arg endpoint "$3" '{
    name: $name,
    nodes: [
      {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
      {id: "remote", position: {x: 200, y: 0}, block: {type: "remote_announcement", endpoint: $endpoint}},
      {id: "played", position: {x: 400, y: 0}, block: {type: "hang_up"}},
      {id: "unavailable", position: {x: 400, y: 200}, block: {type: "hang_up"}}
    ],
    edges: [
      {from: "inbound", port: "next", to: "remote"},
      {from: "remote", port: "next", to: "played"},
      {from: "remote", port: "unavailable", to: "unavailable"}
    ]
  }')"
}
weather_flow="$(remote_flow "Remote weather line" +15550123 "$weather_id")"
broken_flow="$(remote_flow "Remote broken line" +15550124 "$broken_id")"
# +15550128 is claimed by no other flow in this script (grep the whole file before choosing another: a number
# two flows share is refused 409 on publish).
opus_flow="$(remote_flow "Remote Ogg Opus line" +15550128 "$opus_id")"

# remote_call <number> <call id> <SIPp port> <media port>: a call that sends RTP and is hung up by the PBX,
# and the engine's count of the packets it sent the caller, which is left in `remote_packets_out`.
remote_call() {
  local number="$1" call_id="$2" signalling_port="$3" media_port="$4" lines_before legs=""
  lines_before="$(engine_log | wc -l)"
  local statistics="sipp-remote-$signalling_port.csv"
  rm -f "$work/$statistics"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$sipp_image" \
    -sf /scenarios/invite_answered_media_uac.xml -i "$stack_address" -p "$signalling_port" \
    -mi "$stack_address" -mp "$media_port" -s "$number" -cid_str "$call_id" \
    -trace_stat -stf "/out/$statistics" \
    -m 1 -timeout 40s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call to $number did not complete: a 200 and then a BYE from the PBX"
  fi
  # No failed call and no retransmission, from SIPp's statistics file: semicolon-separated, a header row
  # naming the cumulative columns, the last row the run's totals. A column that is missing fails the step
  # rather than passing it, so a change in SIPp's output cannot turn this check into nothing.
  [ -s "$work/$statistics" ] || fail "SIPp wrote no statistics for the call to $number"
  for counter in "FailedCall(C)" "Retransmissions(C)"; do
    counted="$(awk -F';' -v column="$counter" '
      NR == 1 { for (i = 1; i <= NF; i++) if ($i == column) index_of = i; next }
      index_of { last = $index_of }
      END { if (index_of && last != "") print last }
    ' "$work/$statistics")"
    [ -n "$counted" ] || fail "SIPp's statistics for the call to $number have no $counter column"
    echo "call to $number: $counter = $counted"
    if [ "$counted" != 0 ]; then
      tail -n 40 "$work/sipp-$call_id.log" >&2
      fail "SIPp counted $counted for $counter on the call to $number"
    fi
  done
  # The engine writes a leg's counters when the call is deleted, which is after the PBX's BYE.
  for _ in $(seq 30); do
    legs="$(engine_log | tail -n +"$((lines_before + 1))" | grep 'leg="near"' || true)"
    [ -n "$legs" ] && break
    sleep 1
  done
  [ -n "$legs" ] || fail "siphon-rtp reported no leg for the call to $number"
  remote_packets_out="$(printf '%s\n' "$legs" | grep -o 'packets_out=[0-9]\+' | cut -d= -f2 | tail -n 1)"
  [ -n "$remote_packets_out" ] || fail "siphon-rtp's summary of the call to $number has no packets_out: $legs"
}

call_id="e2e-remote-announcement-$run@example.invalid"
remote_call +15550123 "$call_id" 5108 6196
played_packets="$remote_packets_out"
record="$(call_record "$call_id")"
# Left by `next`, which the executor takes only when the engine reports the playback finished, so the audio
# played to its end; and the hang-up it reached is the played one.
jq -e --arg flow "$weather_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "played"
  and (.trace | any(.node == "remote" and .step == "left" and .port == "next"))' \
  <<<"$record" >/dev/null || fail "the call to the endpoint that serves audio was kept as $record"
# What the PBX really sent: the call's own id, a signature that verifies, and the context at the endpoint's level, which
# is `full`, so the organisation and the number called are in it.
[ "$(announcement_requests '.body.call_id == "'"$call_id"'" and .path == "/audio"')" = 1 ] ||
  fail "the endpoint was not asked for audio exactly once for the call $call_id"
asked="$(jq -c --arg call "$call_id" 'select(.body.call_id == $call)' "$announcement_dir/requests.jsonl")"
jq -e --arg organisation "$organisation" '.path == "/audio" and .signature_ok == true and .timestamp_ok == true and .json_ok == true and .status == 200
  and .body.context.version == 1 and .body.context.organisation.id == $organisation
  and .body.context.called != null and (.body.context.called.uri | length > 0)
  and (.body.context.called.number == "+15550123" or .body.context.called.number == "15550123")' \
  <<<"$asked" >/dev/null || fail "the PBX's request to the endpoint was not as promised: $asked"

# The endpoint that answers Ogg Opus: the engine plays WAV only, so what the caller hears is the PBX's decode of
# the file. Left by `next` (the playback finished) and the endpoint asked exactly once, over the path that serves
# Ogg Opus and with a signature that verifies. How many packets that sent is judged below, against the failed
# call's baseline.
opus_call_id="e2e-remote-announcement-opus-$run@example.invalid"
remote_call +15550128 "$opus_call_id" 5111 6208
opus_packets="$remote_packets_out"
record="$(call_record "$opus_call_id")"
jq -e --arg flow "$opus_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "played"
  and (.trace | any(.node == "remote" and .step == "left" and .port == "next"))
  and (.trace | any(.node == "remote" and .step == "left" and .port == "unavailable") | not)' \
  <<<"$record" >/dev/null || fail "the call to the endpoint that serves Ogg Opus was kept as $record"
[ "$(announcement_requests '.body.call_id == "'"$opus_call_id"'" and .path == "/opus" and .signature_ok == true and .timestamp_ok == true and .status == 200')" = 1 ] ||
  fail "the endpoint was not asked for Ogg Opus audio exactly once, signed, for the call $opus_call_id"

# The endpoint that fails: answered, the block leaves by unavailable, and the caller is played nothing.
broken_call_id="e2e-remote-announcement-broken-$run@example.invalid"
remote_call +15550124 "$broken_call_id" 5109 6200
unplayed_packets="$remote_packets_out"
record="$(call_record "$broken_call_id")"
jq -e --arg flow "$broken_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "unavailable"
  and (.trace | any(.node == "remote" and .step == "left" and .port == "unavailable"))
  and (.trace | any(.node == "remote" and .step == "left" and .port == "next") | not)' \
  <<<"$record" >/dev/null || fail "the call to the endpoint that answers 500 was kept as $record"
# What the packet counts can prove. The engine keeps sending while a call is up, so even the call that plays
# nothing has a baseline (about 76 packets in CI), and a count compared with a constant, or with half of itself,
# proves nothing. The audio shows as what a call sent ABOVE the failed call's baseline: a packet is 20 ms, so 2 s
# of WAV is 100 packets and 4 s of Ogg Opus is 200. The floors are 75 and 150, three quarters of that, which leaves
# room for the call being a little shorter or the engine a little late and still fails a call that played nothing
# (0 above the baseline). The WAV one was `unplayed < played / 2`, which held by 12 packets and no more.
packets_above_baseline() { # <packets> <floor> <what played>
  local above=$(($1 - unplayed_packets))
  [ "$above" -ge "$2" ] ||
    fail "the engine sent the caller $1 packets for $3, only $above above the $unplayed_packets it sent when the endpoint failed; at least $2 are the audio"
}
packets_above_baseline "$played_packets" 75 "two seconds of the WAV endpoint's audio"
packets_above_baseline "$opus_packets" 150 "four seconds of the Ogg Opus endpoint's audio"
[ "$(announcement_requests '.body.call_id == "'"$broken_call_id"'" and .path == "/broken" and .status == 500')" = 1 ] ||
  fail "the endpoint that fails was not asked exactly once for the call $broken_call_id"
# A `none` endpoint is told nothing about the call: the context is left out of the body altogether, beside the
# `full` request above that carries it.
[ "$(announcement_requests '.body.call_id == "'"$broken_call_id"'" and (.body | has("context") | not)')" = 1 ] ||
  fail "the request to the endpoint whose context is none carried a context"
printf '   (the caller was sent %s packets when the endpoint played, %s when it played Ogg Opus and %s when it failed)\n' \
  "$played_packets" "$opus_packets" "$unplayed_packets"

# Deleting an endpoint a flow still names is refused and says so; once the flow is gone it goes.
response="$(office_response DELETE "/announcement-endpoints/$weather_id" "")"
[ "$(tail -n 1 <<<"$response")" = 409 ] ||
  fail "an endpoint a published flow names was removed: $response"
api_call DELETE "/flows/$weather_flow" >/dev/null
api_call DELETE "/flows/$broken_flow" >/dev/null
api_call DELETE "/flows/$opus_flow" >/dev/null
api_call DELETE "/announcement-endpoints/$weather_id" >/dev/null
api_call DELETE "/announcement-endpoints/$broken_id" >/dev/null
api_call DELETE "/announcement-endpoints/$opus_id" >/dev/null
api_call GET /announcement-endpoints | jq -e 'length == 0' >/dev/null ||
  fail "the announcement endpoints were not removed once no flow named them"

# The endpoint the deployment provides, set the way a deployment sets it: the compose one-shot, from a directory,
# with the secret in a file and never in the YAML. It is pointed at the same endpoint container with the same
# signing secret, so the signature the container verifies is the real one the PBX made with the secret it holds
# sealed for the deployment endpoint, which is what makes this more than the apply reporting a change.
# The switch is off first: an organisation may then add none, and the deployment endpoint cannot be removed.
deployment_endpoint_dir="$work/announcement-endpoint-apply"
mkdir -p "$deployment_endpoint_dir"
printf '%s\n' "$announcement_secret" >"$deployment_endpoint_dir/signing-secret"
chmod 0600 "$deployment_endpoint_dir/signing-secret"
write_deployment_endpoint() { # <organisations may add endpoints: true|false>
  printf 'name: E2E deployment weather\nurl: https://%s:%s/audio\nsigning_secret_file: signing-secret\ncontext: full\norganisations_may_add_endpoints: %s\n' \
    "$stack_address" "$announcement_port" "$1" >"$deployment_endpoint_dir/announcement-endpoint.yaml"
}
# Exported rather than prefixed: compose reads them to interpolate the one-shot's mount and its `--as`, and the
# one-shot reads the policy the same way the server's file does (the private address of the stack is allowed).
export SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_DIR="$deployment_endpoint_dir" \
  SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_OPERATOR="operator@example.com" \
  SIPHON_PBX_REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS=true
apply_deployment_endpoint() {
  compose --profile announcement-endpoint run --rm --no-deps -T announcement-endpoint-apply \
    2>"$work/announcement-endpoint-apply.log"
}
write_deployment_endpoint false
applied="$(apply_deployment_endpoint)" || {
  cat "$work/announcement-endpoint-apply.log" >&2
  fail "announcement-endpoint apply refused the directory: $applied"
}
case "$(tail -n 1 <<<"$applied")" in
  "announcement-endpoint: changed ("*) ;;
  *) fail "announcement-endpoint apply did not say it set the endpoint: $applied" ;;
esac
applied="$(apply_deployment_endpoint)" ||
  fail "announcement-endpoint apply refused the same directory the second time: $applied"
[ "$(tail -n 1 <<<"$applied")" = "announcement-endpoint: unchanged" ] ||
  fail "announcement-endpoint apply wrote an unchanged endpoint again: $applied"

operator_response() { # <method> <path>: the body, then the status on a line of its own
  curl --silent --cookie "$operator_cookies" --resolve "pbx.test:$port:$stack_address" \
    --request "$1" --header "x-requested-with: siphon-pbx" \
    --write-out '\n%{http_code}' "http://pbx.test:$port/api/v1$2"
}
operator_call GET /operator/announcement-endpoint >"$work/deployment-endpoint.json"
deployment_id="$(jq -r .id "$work/deployment-endpoint.json")"
jq -e --arg host "$stack_address" '.name == "E2E deployment weather" and .host == $host
  and .has_signing_secret == true and .context == "full" and .organisations_may_add_endpoints == false
  and (has("signing_secret") | not)' "$work/deployment-endpoint.json" >/dev/null ||
  fail "the operator does not read the deployment endpoint back as applied: $(cat "$work/deployment-endpoint.json")"
grep -q -F "$announcement_secret" "$work/deployment-endpoint.json" &&
  fail "the deployment endpoint's signing secret came back out in the operator's read"
# The organisation sees an id, a name and the switch, and nothing of where it is or how it is signed.
api_call GET /provided-announcement-endpoint |
  jq -e --arg id "$deployment_id" '. == {id: $id, name: "E2E deployment weather", organisations_may_add_endpoints: false}' >/dev/null ||
  fail "the organisation does not see the deployment endpoint by id and name alone: $(api_call GET /provided-announcement-endpoint)"
api_call GET /announcement-endpoints | jq -e 'length == 0' >/dev/null ||
  fail "the deployment endpoint appeared among the organisation's own: $(api_call GET /announcement-endpoints)"
# With the switch off an organisation cannot add one, and the deployment endpoint cannot be removed.
response="$(office_response POST /announcement-endpoints "$(jq -cn --arg url "https://$stack_address:$announcement_port/audio" \
  '{name: "E2E refused", url: $url}')")"
[ "$(tail -n 1 <<<"$response")" = 409 ] && grep -q "organisation_endpoints_not_allowed" <<<"$response" ||
  fail "an organisation added an endpoint while the operator's switch was off: $response"
response="$(operator_response DELETE /operator/announcement-endpoint)"
[ "$(tail -n 1 <<<"$response")" = 409 ] ||
  fail "the deployment endpoint was removed while organisations may not add their own: $response"
# The switch on again, by the same one-shot, so the removal below is refused for the flow and nothing else.
write_deployment_endpoint true
applied="$(apply_deployment_endpoint)" ||
  fail "announcement-endpoint apply refused the switch being turned on: $applied"
case "$(tail -n 1 <<<"$applied")" in
  "announcement-endpoint: changed ("*) ;;
  *) fail "announcement-endpoint apply did not say it turned the switch on: $applied" ;;
esac

# A flow naming the deployment endpoint by its id, on a call that plays: left by `next`, packets sent, and the
# request carried a signature that verifies and the calling organisation.
deployment_flow="$(remote_flow "Remote deployment line" +15550126 "$deployment_id")"
deployment_call_id="e2e-remote-announcement-deployment-$run@example.invalid"
remote_call +15550126 "$deployment_call_id" 5110 6204
deployment_packets="$remote_packets_out"
record="$(call_record "$deployment_call_id")"
jq -e --arg flow "$deployment_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "played"
  and (.trace | any(.node == "remote" and .step == "left" and .port == "next"))' \
  <<<"$record" >/dev/null || fail "the call to the deployment endpoint was kept as $record"
packets_above_baseline "$deployment_packets" 75 "two seconds of the deployment endpoint's audio"
[ "$(announcement_requests '.body.call_id == "'"$deployment_call_id"'" and .path == "/audio"')" = 1 ] ||
  fail "the endpoint was not asked for audio exactly once for the call $deployment_call_id"
asked="$(jq -c --arg call "$deployment_call_id" 'select(.body.call_id == $call)' "$announcement_dir/requests.jsonl")"
jq -e --arg organisation "$organisation" '.signature_ok == true and .timestamp_ok == true and .json_ok == true and .status == 200
  and .body.context.organisation.id == $organisation' <<<"$asked" >/dev/null ||
  fail "the PBX's request to the deployment endpoint was not signed and told the organisation: $asked"
printf '   (the caller was sent %s packets by the deployment endpoint)\n' "$deployment_packets"

# Removing it is refused while the flow names it, and goes once the flow does.
response="$(operator_response DELETE /operator/announcement-endpoint)"
[ "$(tail -n 1 <<<"$response")" = 409 ] ||
  fail "the deployment endpoint was removed while a flow names it: $response"
api_call DELETE "/flows/$deployment_flow" >/dev/null
response="$(operator_response DELETE /operator/announcement-endpoint)"
[ "$(tail -n 1 <<<"$response")" = 204 ] ||
  fail "the deployment endpoint was not removed once no flow named it: $response"
operator_call GET /operator/announcement-endpoint | jq -e '. == null' >/dev/null ||
  fail "the operator still reads a deployment endpoint after it was removed"
api_call GET /provided-announcement-endpoint | jq -e '. == null' >/dev/null ||
  fail "the organisation still sees a deployment endpoint after it was removed"
unset SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_DIR SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_OPERATOR \
  SIPHON_PBX_REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS

# Put the stack back as it was: the endpoint stopped and siphon-pbx without the operator's file, so every later
# step runs under the default policy.
docker rm --force "$announcement_container" >/dev/null 2>&1 || true
layers=("${layers[@]:0:$((${#layers[@]} - 2))}")
compose up --detach --no-build --no-deps siphon-pbx >/dev/null 2>&1 ||
  fail "siphon-pbx could not be recreated without the remote announcement settings"
wait_until_connected

fi
if step 2+13 "a flow naming one of two configured bots reaches that bot and not the other"; then
# **The assertion that routing is by name rather than by luck.** Both bots listen at once, at ports of their
# own, and each reports a different option; the option the call routes on is which bot was dialled. With one
# bot configured this step would pass with the name ignored altogether, which is why there are two.
#
# A second flow, identical to the first but for its number and the bot it names, so the only difference
# between the two calls below is that name.
second_voice_flow="$(publish_flow "$(jq -cn --arg bot "$second_bot_id" '{
  name: "After hours line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550109"]}},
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

# Both bots up together, one saying `sales` and the other `support`, each also trying its sibling's secret
# on its own live session. Each stub serves one call and writes what it saw, so both halves of this step are
# read from the same two files.
first_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" --other-secret "$second_bot_secret" \
  --report sales --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-one.json)"
second_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$SECOND_BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$second_bot_secret" --other-secret "$bot_secret" \
  --report support --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-two.json)"
for container in "$first_bot_container" "$second_bot_container"; do
  listening=""
  for _ in $(seq 40); do
    if docker logs "$container" 2>&1 | grep "is listening on" >/dev/null; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || {
    docker logs "$container" 2>&1 | tail -n 20 >&2
    fail "one of the two stub bots did not start listening"
  }
done

# One call to each flow, each expecting its own bot's option. They run one after the other, because each
# stub serves exactly one call.
for which in first second; do
  case "$which" in
    first)
      number="+15550106"
      expected_port=sales
      expected_node=chose-sales
      expected_flow="$voice_flow"
      ;;
    *)
      number="+15550109"
      expected_port=support
      expected_node=chose-support
      expected_flow="$second_voice_flow"
      ;;
  esac
  call_id="e2e-voice-by-name-$which-$run@example.invalid"
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5084 -mi "$stack_address" -mp 6084 \
    -s "$number" -cid_str "$call_id" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call to the $which bot's flow did not complete"
  }
  record="$(call_record "$call_id")"
  jq -e --arg flow "$expected_flow" --arg port "$expected_port" --arg node "$expected_node" \
    '.final_code == 200 and .flow_id == $flow and .outcome.node == $node
     and (.trace | any(.node == "ask" and .step == "left" and .port == $port))' \
    <<<"$record" >/dev/null ||
    fail "the flow naming the $which bot did not reach it: $record"
done
for container in "$first_bot_container" "$second_bot_container"; do
  timeout 30 docker wait "$container" >/dev/null 2>&1 || true
  docker logs "$container" >"$work/bot-two-bots-$container.log" 2>&1 || true
  docker rm --force "$container" >/dev/null 2>&1 || true
done
first_bot_container=""
second_bot_container=""
# Each bot really served a call, so neither assertion above passed because a bot was never dialled at all.
for result in "$work/bot-one.json" "$work/bot-two.json"; do
  [ -s "$result" ] || fail "a stub bot wrote no summary: $result"
  jq -e 'length == 1 and .[0].brief_status == 200 and .[0].report_status == 204' <"$result" >/dev/null ||
    fail "a stub bot did not serve its call: $(cat "$result")"
done
printf '   (the flow naming Assistant routed on sales; the one naming After hours routed on support)\n'

# **And one bot's secret does not open another bot's session.** Read off those same two calls: each stub
# also re-read its own live session with the *other* bot's secret. Both bots belong to this one
# organisation, so a check that asked only which organisation a token belongs to would have let it through.
# The 200 beside it is the positive control, on the same session and the same URL with the bot's own secret.
for result in "$work/bot-one.json" "$work/bot-two.json"; do
  jq -e '.[0].brief_status == 200 and .[0].other_secret_status == 404' <"$result" >/dev/null ||
    fail "a sibling bot's secret was not refused on this bot's session: $(cat "$result")"
done
printf '   (each bot read its own session with its own secret, and got 404 with its sibling secret)\n'

fi
if step 2 "an option the menu does not declare cannot route a live call, and takes its no-match port"; then
# THE POINT OF THE BLOCK, on the wire: the bot answers with a department that exists in the world and not
# in this flow. The PBX checks the answer against the ports the block draws, so the call leaves by
# `no_match` — the same path it would take for a caller nobody understood.
call_id="e2e-voice-invented-$run@example.invalid"
seen="$(serve_one_bot_call finance "$call_id" "")"
jq -e '.report_status == 204' <<<"$seen" >/dev/null ||
  fail "the stub bot's invented option was not delivered: $seen"
record="$(call_record "$call_id")"
jq -e --arg flow "$voice_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "not-offered"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "no_match"))' \
  <<<"$record" >/dev/null || fail "an undeclared option routed the call: $record"
# It is refused as a word, not as a failure: the bot was reached and answered, and the trace says what it
# said. If this read "unavailable" the test would be passing for the wrong reason.
jq -e '.trace | any(.step == "left" and .port == "no_match"
  and (.reason | contains("finance") and contains("does not offer")))' <<<"$record" >/dev/null ||
  fail "the trace does not say the bot's answer was not on offer: $record"
printf '   (the bot reported an option the menu does not draw; the call left by %s, not %s)\n' \
  "$(jq -r '[.trace[] | select(.node == "ask" and .step == "left")][0].port' <<<"$record")" \
  "finance"

fi
if step 2 "a bot that cannot serve the call takes the block's unavailable port"; then
call_id="e2e-voice-failed-$run@example.invalid"
seen="$(serve_one_bot_call sales "$call_id" "--fail")"
record="$(call_record "$call_id")"
jq -e --arg flow "$voice_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "no-bot"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "unavailable"))' \
  <<<"$record" >/dev/null || fail "a bot that refused the call was kept as $record"

fi
if step 2+13 "a greeting plays and then the bot is given the leg the media engine already holds"; then
# siphon-rtp 0.10.0's `attach_ws_bridge`, live. Before it, the engine refused a takeover of any leg it had
# answered itself (`ws-takeover-not-answered`), so a voice block had to be the block that answered the
# call and the commonest flow anybody draws — greet the caller, then let the assistant take over — could
# not be served at all. There is one `200` on the wire, the announcement's, and the bot gets that leg.
cp "$here/invite_greeting_then_bot_uac.xml" "$work/scenarios/invite_greeting_then_bot_uac.xml"
configure_stub_bots
greeting_bot_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg bot "$bot_id" '{
  name: "Greeted, then the assistant",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550107"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "ask", position: {x: 400, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask what the caller is calling about, and report which option fits.",
      max_secs: 30,
      options: [{port: "sales", description: "buying something new"}]}},
    {id: "chose-sales", position: {x: 600, y: 0}, block: {type: "hang_up"}},
    {id: "not-offered", position: {x: 600, y: 100}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 600, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "ask"},
    {from: "ask", port: "sales", to: "chose-sales"},
    {from: "ask", port: "no_match", to: "not-offered"},
    {from: "ask", port: "unavailable", to: "no-bot"}
  ]
}')")"
call_id="e2e-greeting-then-bot-$run@example.invalid"
seen="$(serve_one_bot_call sales "$call_id" "" invite_greeting_then_bot_uac.xml)"
[ -n "$seen" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot said nothing about the call it served behind a greeting"
}
# The bot was reached and answered through a leg the engine handed it, and the caller's audio really
# crossed. A socket that opens and carries nothing is what this asserts against — with the attach refused
# the block takes its unavailable port instead and the call ends at `no-bot`.
jq -e '.brief_status == 200 and .report_status == 204
  and .audio_frames_in > 25 and .audio_frames_out > 25' <<<"$seen" >/dev/null ||
  fail "the bot behind a greeting did not serve the call: $seen"
record="$(call_record "$call_id")"
jq -e --arg flow "$greeting_bot_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "chose-sales"
  and (.trace | any(.node == "greeting" and .step == "left"))
  and (.trace | any(.node == "ask" and .step == "left" and .port == "sales"))' \
  <<<"$record" >/dev/null || fail "the greeted call to the bot was kept as $record"
# The greeting is not decoration here: it is what makes this an attach rather than an answer, so the trace
# has to show the prompt was entered and left before the bot was given anything.
jq -e '[.trace[] | select(.step == "entered") | .node] | index("greeting") < index("ask")' \
  <<<"$record" >/dev/null || fail "the bot was not behind the greeting: $record"
# **THE POINT OF THE UPGRADE, asserted on the wire: the attached bot gets the media the answering one gets.**
# Until siphon-sip 1.12.0 and siphon-rtp 0.11.0 a runtime attach carried no media profile at all, so this
# same bot came up at the leg's own 8 kHz with noise suppression, echo cancellation, VAD and barge-in off,
# while the step above got all of them — measured, 8000 here against 16000 there. `stream_start` now takes a
# `profile`, siphon-sip resolves it to the named profile's answer half and the engine reads the bridge's wire
# rate and uplink processing off it exactly as `answer_local` does, so naming the same profile on both paths
# is what closes it.
#
# Compared against what the answering path actually reported rather than against 16000, so this fails if the
# two ever diverge — including the case a pair of separate literals would miss, both changing together.
[ -n "$answering_path_media" ] || fail "the answering path's media was not captured"
jq -e --argjson answering "$answering_path_media" '.start.media == $answering' <<<"$seen" >/dev/null ||
  fail "a bot behind a greeting got $(jq -c '.start.media' <<<"$seen") where the answering path got $answering_path_media"
# And named, so a reader of the log sees the number rather than only that two things matched.
jq -e '.start.media.sampleRate == 16000 and .start.media.encoding == "L16"' <<<"$seen" >/dev/null ||
  fail "the attached bot's wire was not the 16 kHz L16 the profile asks for: $seen"
printf '   (greeted, then attached: the bot heard %s frames at %s Hz — the same media as the answering path)\n' \
  "$(jq -r '.audio_frames_in' <<<"$seen")" "$(jq -r '.start.media.sampleRate' <<<"$seen")"

fi
if step 2+13 "a Prepare bot block rings the caller while the bot gets ready, and the bot then takes the call on the session it was told about"; then
# The Prepare bot block keeps the call unanswered and ringing (a bare 180) while the bot is told about the call
# over a signed POST and gets ready. Only when the bot says so does the flow go on, and the Voice bot block
# after it dials the same bot on the SAME session token, so its brief, its ready callback and a load balancer
# hashing on `session` all name one thing.
#
# The stub bot is both halves: its prepare handler verifies the signature with the standard library's HMAC
# (never the PBX's own code), waits as long as it is told to, reads the brief the PBX served it while the
# caller was still ringing, and posts ready; its WebSocket side is the media connection the engine dials.
#
# **What SIPp cannot assert, the harness does from SIPp's own message log**: SIPp stamps every message it
# logs (`-trace_msg`), so the arrival time of the 180 and of the 200 are compared with the time the stub says
# it was ready. A 200 that came before the bot was ready, or a 180 that came after, fails.
cp "$here/invite_prepare_bot_uac.xml" "$work/scenarios/invite_prepare_bot_uac.xml"
cp "$here/invite_prepare_bot_timeout_uac.xml" "$work/scenarios/invite_prepare_bot_timeout_uac.xml"
mkdir -p "$work/sipp-out"
configure_stub_bots

# Say where the Assistant is told about calls (`$5`, or nothing to clear it) and how much of the call it is told
# (`$6`). A PUT without the secret would keep it, but it is sent anyway: the stub verifies the signature with it.
set_stub_bot_prepare() {
  local id="$1" name="$2" listening_on="$3" secret="$4" url="$5" context="$6" stored
  stored="$(api_call PUT "/voice-bots/$id" "$(jq -cn --arg name "$name" \
    --arg endpoint "ws://$stack_address:$listening_on/stream" --arg secret "$secret" \
    --arg url "$url" --arg context "$context" \
    '{name: $name, endpoint: $endpoint, secret: $secret, prepare_url: $url, context: $context}')")"
  jq -e --arg url "$url" --arg context "$context" \
    '((.prepare_url // "") == $url) and .context == $context' <<<"$stored" >/dev/null ||
    fail "the voice bot's prepare address was not set to '$url': $stored"
}

# The epoch second SIPp logged the first message of `$2` (the start of a message, such as "SIP/2.0 180"), read
# from the message log `$1`. The message log (`-trace_msg`, unlike the error log) heads each message with a
# rule of dashes and the wall clock, `----- 2026-01-01 12:00:00.123456` (UTC in the container) or, from newer
# SIPp, `----- 2026-01-01T12:00:00.123456Z`; either is turned into an epoch to compare with the stub's. Prints
# nothing when no such message was logged.
sipp_logged_epoch() {
  local stamp
  stamp="$(awk -v want="$2" '
    /^-+ [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9][ T]/ { stamp = $0; sub(/^-+ /, "", stamp); next }
    index($0, want) == 1 { print stamp; exit }' "$1")"
  [ -n "$stamp" ] || return 0
  date -u -d "$stamp" +%s.%N
}

# Run the stub bot with `$4` flags for `$5` connections, place the call `$1` to `$2` as `$3`, and leave SIPp's
# message log in $work/sipp-out and the bot's own log beside it. The stub serves the PBX's POSTs as well as the
# engine's media connection, which is why it is told how many connections to expect.
serve_prepared_call() {
  local scenario="$1" number="$2" call_id="$3" flags="$4" connections="$5"
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "${stub_bot_host:-$stack_address}" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" \
    $flags --listen-secs 4 --linger-secs 1 --calls "$connections")"
  local listening=""
  for _ in $(seq 40); do
    if docker logs "$bot_container" 2>&1 | grep -q "is listening on"; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || {
    docker logs "$bot_container" 2>&1 | tail -n 20 >&2
    fail "the stub bot did not start listening"
  }
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/sipp-out:/out" "$sipp_image" \
    -sf "/scenarios/$scenario" -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6083 \
    -s "$number" -cid_str "$call_id" -trace_msg -message_file "/out/$call_id.log" \
    -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker logs "$bot_container" 2>&1 | tail -n 20 >&2
    fail "the call through the Prepare bot block did not complete"
  fi
  # Bounded, for the reason `serve_one_bot_call` is: a bot nothing ever connected to is still in accept().
  timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
  docker logs "$bot_container" >"$work/bot-$call_id.log" 2>&1 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
}

# One bot summary per connection the stub served, as the lines of its log.
stub_summaries() { sed -n 's/^served: //p' "$work/bot-$1.log"; }

prepare_url="http://$stack_address:$BOT_PORT/prepare"
set_stub_bot_prepare "$bot_id" Assistant "$BOT_PORT" "$bot_secret" "$prepare_url" full

prepare_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg bot "$bot_id" '{
  name: "Prepared, greeted, then the assistant",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550126"]}},
    {id: "prepare", position: {x: 200, y: 0}, block: {type: "prepare_voice_bot", bot: $bot, max_wait_secs: 20}},
    {id: "greeting", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "talk", position: {x: 600, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Greet the caller by name and ask how you can help.", max_secs: 30}},
    {id: "done", position: {x: 800, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "prepare"},
    {from: "prepare", port: "ready", to: "greeting"},
    {from: "prepare", port: "unavailable", to: "no-bot"},
    {from: "greeting", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"

# 1. The bot is told, takes four seconds to get ready, says so; only then is the call answered.
call_id="e2e-prepare-bot-$run@example.invalid"
serve_prepared_call invite_prepare_bot_uac.xml +15550126 "$call_id" \
  "--finish --prepare ready --prepare-delay-secs 4" 2
told="$(stub_summaries "$call_id" | jq -c 'select(.prepare_post == true and .event == "prepare")')"
media="$(stub_summaries "$call_id" | jq -c 'select(.target != null)')"
[ -n "$told" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot was never told about the call before it was answered"
}
[ -n "$media" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the engine never dialled the stub bot's media connection after it was ready"
}
# The notice: signed, with a signature the stub verified itself and without the secret, carrying the call and
# where the bot reads its brief and says it is ready. With the bot set to `full` it carries whose call it is.
session="$(jq -r '.payload.session' <<<"$told")"
[ -n "$session" ] && [ "$session" != "null" ] || fail "the prepare notice named no session: $told"
jq -e --arg id "$call_id" --arg session "$session" '.signature_valid == true and .secret_sent == false
  and .answered == 200 and .payload.event == "prepare" and .payload.call_id == $id
  and .payload.deadline_secs == 20
  and (.payload.brief_url | endswith("/voice/sessions/" + $session))
  and (.payload.ready_url | endswith("/voice/sessions/" + $session + "/ready"))
  and .payload.context.caller.number == "+15550142" and .payload.context.called.number == "+15550126"' \
  <<<"$told" >/dev/null || fail "the prepare notice was not what a bot is owed: $told"
# The bot read its brief while the caller was still ringing: it is complete about whose call it is and empty
# of what the Voice bot block has yet to say, and ready was accepted.
jq -e '.brief_status == 200 and .brief.instructions == "" and .brief.context.caller.number == "+15550142"
  and .ready_status == 204' <<<"$told" >/dev/null ||
  fail "the bot's early read of its brief, or its ready callback, was refused: $told"
# **The same session on the media connection**: the engine dialled the bot with the token the bot was told about,
# so the brief it then read is the finished one (the Voice bot block's own words), and audio crossed both ways.
jq -e --arg session "$session" '(.target | contains("session=" + $session))
  and .brief_status == 200 and (.brief.instructions | contains("Greet the caller by name"))
  and .report_status == 204 and .audio_frames_in > 25 and .audio_frames_out > 25' <<<"$media" >/dev/null ||
  fail "the media connection was not on the prepared session, or carried nothing: $media"
# The wire: the SIPp scenario passed (a 180 with no body, then one 200), and the log says WHEN. The bot said
# it was ready four seconds after it was told, so the ring came before that and the answer after it.
sipp_log="$work/sipp-out/$call_id.log"
rang_at="$(sipp_logged_epoch "$sipp_log" "SIP/2.0 180")"
answered_at="$(sipp_logged_epoch "$sipp_log" "SIP/2.0 200")"
ready_at="$(jq -r '.prepared_at' <<<"$told")"
[ -n "$rang_at" ] && [ -n "$answered_at" ] || {
  head -n 30 "$sipp_log" >&2
  fail "SIPp's message log had no timestamped 180 and 200 to read"
}
awk -v ring="$rang_at" -v ready="$ready_at" -v answer="$answered_at" \
  'BEGIN { exit !(ring < ready && ready < answer && answer - ring >= 3) }' ||
  fail "the call was not rung until the bot was ready: 180 at $rang_at, bot ready at $ready_at, 200 at $answered_at"
printf '   (rung at +0.0 s, the bot ready at +%.1f s, answered at +%.1f s, on the same session)\n' \
  "$(awk -v a="$ready_at" -v b="$rang_at" 'BEGIN { print a - b }')" \
  "$(awk -v a="$answered_at" -v b="$rang_at" 'BEGIN { print a - b }')"
record="$(call_record "$call_id")"
jq -e --arg flow "$prepare_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "done"
  and (.trace | any(.node == "prepare" and .step == "left" and .port == "ready"))
  and (.trace | any(.node == "talk" and .step == "left" and .port == "completed"))' \
  <<<"$record" >/dev/null || fail "the prepared call was kept as $record"
jq -e '[.trace[] | select(.step == "entered") | .node] | index("prepare") < index("greeting")' \
  <<<"$record" >/dev/null || fail "the greeting was not behind the Prepare bot block: $record"

# 1b. **A bot that asks for the call to be recorded** (`{"record": true}` in its ready post) leaves the block by
# `ready_record` when the flow drew it, which here goes through the greeting; the same flow with a bot that does
# not ask leaves by `ready` and is not greeted. The greeting is what tells the two apart on the call's own path.
ready_record_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg bot "$bot_id" '{
  name: "Prepared, with a way out for a recorded call",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550129"]}},
    {id: "prepare", position: {x: 200, y: 0}, block: {type: "prepare_voice_bot", bot: $bot, max_wait_secs: 20}},
    {id: "greeting", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "talk", position: {x: 600, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Greet the caller by name and ask how you can help.", max_secs: 30}},
    {id: "done", position: {x: 800, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "prepare"},
    {from: "prepare", port: "ready", to: "talk"},
    {from: "prepare", port: "ready_record", to: "greeting"},
    {from: "prepare", port: "unavailable", to: "no-bot"},
    {from: "greeting", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"
for asks in yes no; do
  if [ "$asks" = yes ]; then
    flags="--finish --prepare ready --prepare-delay-secs 1 --record"
  else
    flags="--finish --prepare ready --prepare-delay-secs 1"
  fi
  call_id="e2e-prepare-bot-record-$asks-$run@example.invalid"
  serve_prepared_call invite_prepare_bot_uac.xml +15550129 "$call_id" "$flags" 2
  told="$(stub_summaries "$call_id" | jq -c 'select(.prepare_post == true and .event == "prepare")')"
  [ -n "$told" ] || {
    cat "$work/bot-$call_id.log" >&2
    fail "the stub bot was never told about the call (record: $asks)"
  }
  record="$(call_record "$call_id")"
  if [ "$asks" = yes ]; then
    # The ready post carried the request and was accepted, and the call left by ready_record, through the greeting.
    jq -e '.ready_said.record == true and .ready_status == 204' <<<"$told" >/dev/null ||
      fail "the bot's ready post did not ask for a recording, or was refused: $told"
    jq -e --arg flow "$ready_record_flow" '.final_code == 200 and .flow_id == $flow
      and .outcome.node == "done"
      and (.trace | any(.node == "prepare" and .step == "left" and .port == "ready_record"))
      and ((.trace | any(.node == "prepare" and .step == "left" and .port == "ready")) | not)
      and (.trace | any(.node == "greeting" and .step == "entered"))' <<<"$record" >/dev/null ||
      fail "a bot that asked for a recording did not take ready_record: $record"
  else
    # The positive control: the same flow and bot, not asking, takes ready and is never greeted, so the branch
    # above is the request and not the flow always going that way.
    jq -e '(.ready_said | has("record") | not) and .ready_status == 204' <<<"$told" >/dev/null ||
      fail "the bot that does not ask for a recording said so anyway: $told"
    jq -e --arg flow "$ready_record_flow" '.final_code == 200 and .flow_id == $flow
      and .outcome.node == "done"
      and (.trace | any(.node == "prepare" and .step == "left" and .port == "ready"))
      and ((.trace | any(.node == "prepare" and .step == "left" and .port == "ready_record")) | not)
      and ((.trace | any(.node == "greeting" and .step == "entered")) | not)' <<<"$record" >/dev/null ||
      fail "a bot that did not ask for a recording did not take ready: $record"
  fi
done
api_call DELETE "/flows/$ready_record_flow" >/dev/null || fail "the ready_record flow could not be removed"

# 2. A bot that refuses the notice: the block leaves by `unavailable` at once, without waiting out its wait.
call_id="e2e-prepare-bot-refused-$run@example.invalid"
serve_prepared_call invite_prepare_bot_timeout_uac.xml +15550126 "$call_id" \
  "--finish --prepare refuse" 1
told="$(stub_summaries "$call_id" | jq -c 'select(.prepare_post == true and .event == "prepare")')"
jq -e '.signature_valid == true and .answered == 500' <<<"$told" >/dev/null ||
  fail "the refusing stub bot was not told about the call, signed: $told"
record="$(call_record "$call_id")"
jq -e --arg flow "$prepare_flow" '.flow_id == $flow and .outcome.node == "no-bot"
  and (.trace | any(.node == "prepare" and .step == "left" and .port == "unavailable"))' \
  <<<"$record" >/dev/null || fail "the call to a bot that refused to prepare was kept as $record"
rang_at="$(sipp_logged_epoch "$work/sipp-out/$call_id.log" "SIP/2.0 180")"
refused_at="$(sipp_logged_epoch "$work/sipp-out/$call_id.log" "SIP/2.0 480")"
[ -n "$rang_at" ] && [ -n "$refused_at" ] || fail "SIPp's message log had no timestamped 180 and 480 to read"
awk -v ring="$rang_at" -v refused="$refused_at" 'BEGIN { exit !(refused - ring < 10) }' ||
  fail "a bot that refused to prepare was waited on anyway: 180 at $rang_at, refusal at $refused_at"

# 3. A bot that takes the notice and never says it is ready: the wait runs out with the caller ringing, then the
# call is refused, and the bot is told the call is not coming. The block waits five seconds here.
timeout_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Prepared, and the bot never answers",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550127"]}},
    {id: "prepare", position: {x: 200, y: 0}, block: {type: "prepare_voice_bot", bot: $bot, max_wait_secs: 5}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Greet the caller.", max_secs: 30}},
    {id: "done", position: {x: 600, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "prepare"},
    {from: "prepare", port: "ready", to: "talk"},
    {from: "prepare", port: "unavailable", to: "no-bot"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"
call_id="e2e-prepare-bot-silent-$run@example.invalid"
serve_prepared_call invite_prepare_bot_timeout_uac.xml +15550127 "$call_id" \
  "--finish --prepare silent" 2
told="$(stub_summaries "$call_id" | jq -c 'select(.prepare_post == true and .event == "prepare")')"
cancelled="$(stub_summaries "$call_id" | jq -c 'select(.prepare_post == true and .event == "cancelled")')"
session="$(jq -r '.payload.session' <<<"$told")"
[ -n "$told" ] && [ -n "$cancelled" ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the silent bot was not both told about the call and told it was not coming"
}
jq -e --arg session "$session" --arg id "$call_id" '.signature_valid == true and .secret_sent == false
  and .payload.session == $session and .payload.call_id == $id' <<<"$cancelled" >/dev/null ||
  fail "the notice that the call is not coming was not signed, or named another session: $cancelled"
record="$(call_record "$call_id")"
jq -e --arg flow "$timeout_flow" '.flow_id == $flow and .outcome.node == "no-bot"
  and (.trace | any(.node == "prepare" and .step == "left" and .port == "unavailable"))' \
  <<<"$record" >/dev/null || fail "the call to a bot that never answered was kept as $record"
rang_at="$(sipp_logged_epoch "$work/sipp-out/$call_id.log" "SIP/2.0 180")"
refused_at="$(sipp_logged_epoch "$work/sipp-out/$call_id.log" "SIP/2.0 480")"
[ -n "$rang_at" ] && [ -n "$refused_at" ] || fail "SIPp's message log had no timestamped 180 and 480 to read"
awk -v ring="$rang_at" -v refused="$refused_at" 'BEGIN { exit !(refused - ring >= 4) }' ||
  fail "the wait for a bot that never answers was cut short: 180 at $rang_at, refusal at $refused_at"
# Once the wait is over the session is dead: the token names nothing, so the bot's late "ready" is the 404 of any
# stranger's. The same call as a positive control would need a live session, which the first call shows worked.
late="$(curl --silent --output /dev/null --write-out '%{http_code}' --request POST \
  --resolve "office.test:$port:$stack_address" \
  --header "authorization: Bearer $bot_secret" --header 'content-type: application/json' --data '{}' \
  "http://office.test:$port/voice/sessions/$session/ready")"
[ "$late" = "404" ] || fail "a ready callback for a call that was given up on answered $late, not 404"

# Both flows name the Assistant, and a bot a live flow names cannot be deleted, which a later step does.
api_call DELETE "/flows/$prepare_flow" >/dev/null || fail "the prepared flow could not be removed"
api_call DELETE "/flows/$timeout_flow" >/dev/null || fail "the never-ready prepared flow could not be removed"
set_stub_bot_prepare "$bot_id" Assistant "$BOT_PORT" "$bot_secret" "" none

fi
if step 2+13 "the bot hands the caller back, and the flow plays and then records on the leg it gets"; then
# siphon-rtp 0.10.0's `detach_ws_bridge`, live. Until it, a negotiated takeover could not be handed back at
# all, so nothing could follow a voice block but another one or the end of the call. Both blocks after the
# bot here are chosen because they cannot pass without the hand-back: a prompt has to play to something,
# and a recording has to have audio in it. The stored message is the assertion that cannot be faked.
cp "$here/invite_bot_then_mailbox_uac.xml" "$work/scenarios/invite_bot_then_mailbox_uac.xml"
configure_stub_bots
# Ten seconds is the shortest a message may be (`mailboxes::MESSAGE_SECS`), and the caller's audio runs
# well past the point the recording opens, so the limit is what ends the call.
handback_mailbox="$(api_call POST /mailboxes '{"name":"After the assistant","max_message_secs":10}' |
  jq -r .id)"
handback_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg mailbox "$handback_mailbox" \
  --arg bot "$bot_id" '{
  name: "The assistant, then a message",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550108"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask what the caller is calling about, and report which option fits.",
      max_secs: 30,
      options: [{port: "sales", description: "buying something new"}]}},
    {id: "thanks", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "box", position: {x: 600, y: 0}, block: {type: "voicemail", mailbox: $mailbox}},
    {id: "not-offered", position: {x: 400, y: 100}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "ask"},
    {from: "ask", port: "sales", to: "thanks"},
    {from: "thanks", port: "next", to: "box"},
    {from: "ask", port: "no_match", to: "not-offered"},
    {from: "ask", port: "unavailable", to: "no-bot"}
  ]
}')")"
call_id="e2e-bot-handback-$run@example.invalid"
seen="$(serve_one_bot_call sales "$call_id" "" invite_bot_then_mailbox_uac.xml)"
jq -e '.report_status == 204' <<<"$seen" >/dev/null ||
  fail "the bot did not report on the call it was to hand back: $seen"
record="$(call_record "$call_id")"
jq -e --arg flow "$handback_flow" --arg mailbox "$handback_mailbox" '.final_code == 200
  and .flow_id == $flow and .outcome.outcome == "voicemail_left" and .outcome.mailbox == $mailbox
  and (.trace | any(.node == "ask" and .step == "left" and .port == "sales"))' \
  <<<"$record" >/dev/null || fail "the call the bot handed back was kept as $record"
# The announcement really played on the leg the bot gave back: it left by `next`, which happens only when
# the engine reports the playback finished. With the leg still the bot's there is no media actor to play on.
jq -e '.trace | any(.node == "thanks" and .step == "left" and .port == "next")' <<<"$record" >/dev/null ||
  fail "the prompt after the bot did not finish playing: $record"
# And the message has audio in it. This is the whole step: the engine read the caller's own media off a leg
# it holds again, which nothing but a hand-back can produce.
messages="$(api_call GET "/mailboxes/$handback_mailbox/messages")"
jq -e 'length == 1 and (.[0].duration_ms > 500)' <<<"$messages" >/dev/null ||
  fail "the bot handed the call back but nothing was recorded: $messages"
printf '   (the bot let go; the prompt played and %s ms of the caller was recorded)\n' \
  "$(jq -r '.[0].duration_ms' <<<"$messages")"

fi
if step 2 "a bot cannot read or report on a call without its own secret"; then
# The session token in the address names a call and grants nothing; the secret is the credential. Both
# halves are checked here, and a wrong one is answered exactly as an unknown token is — otherwise a bot
# could tell which tokens exist. That a *sibling* bot's real secret is refused too is asserted on a live
# session in the two-bot step above, which is the only place a real token exists to try it on.
configure_stub_bots
for attempt in "no-secret" "wrong-secret"; do
  case "$attempt" in
    no-secret) authorization="" ;;
    *) authorization="Authorization: Bearer not-the-secret" ;;
  esac
  status="$(curl --silent --output /dev/null --write-out '%{http_code}' \
    --resolve "office.test:$port:$stack_address" ${authorization:+--header "$authorization"} \
    "http://office.test:$port/voice/sessions/0123456789abcdef0123456789abcdef")"
  [ "$status" = 404 ] || fail "a brief read with $attempt answered $status, not 404"
done

fi
if step 2 "a bot a flow names cannot be deleted, and a bot nothing names can"; then
# What happens to a flow whose bot is deleted, on the wire: it does not happen. A published version is
# immutable, so a bot taken out from under one could never be put back into it, and every call reaching that
# block would take its unavailable port with nothing on the canvas saying why.
refused="$(office_status_for DELETE "/voice-bots/$bot_id")"
[ "$refused" = 409 ] || fail "deleting a bot a flow names answered $refused, not 409"
api_call GET "/voice-bots/$bot_id" >/dev/null || fail "the bot a flow names was removed anyway"
# THE POSITIVE CONTROL, on the same route: a bot nothing names deletes. Without it this step would pass
# against a DELETE that refused everything.
spare_bot_id="$(upsert_stub_bot Spare 9103 "$bot_secret")"
api_call DELETE "/voice-bots/$spare_bot_id" >/dev/null ||
  fail "a voice bot nothing names could not be deleted"

fi
if step 2+13 "with no bot at all, a voice block that names none takes the unavailable port without waiting"; then
# The ordinary state of a PBX that does not use this. Nothing is dialled, and the caller is not left through
# the block's whole deadline to find out.
#
# The flows that name a bot go first, because the step above is the reason they have to: a named bot cannot
# be deleted while one of them is live. Then both bots go, and the flow published here names none — which is
# the shape of a version published before a flow could say which bot, and the case the compatibility rule is
# about. It publishes with a warning rather than an error, because a bot can still be set up afterwards.
for named in "$voice_flow" "$second_voice_flow" "$greeting_bot_flow" "$handback_flow"; do
  api_call DELETE "/flows/$named" >/dev/null
done
for bot in $(api_call GET /voice-bots | jq -r '.[].id'); do
  api_call DELETE "/voice-bots/$bot" >/dev/null
done
api_call GET /voice-bots | jq -e 'length == 0' >/dev/null || fail "a voice bot was left configured"
unnamed_voice_flow="$(publish_flow '{
  "name": "Unnamed assistant line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550110"]}},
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
}' no_voice_bot)"
call_id="e2e-voice-none-$run@example.invalid"
# 480, not 200: with nowhere to send the audio the block takes its unavailable port without answering, so
# the flow's hang-up is a final response rather than a BYE. That the caller is never answered is the point
# — an organisation with no bot should not be billing for calls a bot never took.
place_call +15550110 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$unnamed_voice_flow" '.final_code == 480 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "no-bot"' \
  <<<"$record" >/dev/null || fail "a voice block with no bot configured was kept as $record"
# It took the port because there is no bot, and said so, rather than sitting out the block's 30 seconds and
# reporting a bot that did not answer. Both halves are asserted: the reason, and that the call really was
# over at once. `fromdateiso8601` cannot read the fractional seconds these timestamps carry, so they are
# truncated to the second first.
jq -e '.trace | any(.step == "left" and .port == "unavailable"
  and (.reason | contains("no voice bot is configured")))' <<<"$record" >/dev/null ||
  fail "a voice block with no bot configured did not say so: $record"
seconds() { jq -r "$1 | sub(\"[.][0-9]+\"; \"\") | fromdateiso8601" <<<"$record"; }
[ "$(( $(seconds .ended_at) - $(seconds .started_at) ))" -lt 20 ] ||
  fail "a voice block with no bot configured waited for one: $record"

fi
if step 2+3 "an organisation with no bot of its own reaches the voice bot the operator set with voice-bot apply"; then
# The same organisation, the same unnamed flow, the same number as the step above, which took the unavailable
# port. The one thing that changes is the operator setting a bot for the whole deployment, through the
# configuration-management one-shot rather than the console, so the call reaching it proves both the command
# and the resolution on the wire.
#
# The secret is a file the YAML names, never a value in it and never an argument, and the stub serves the call
# presenting that secret: a session minted for the operator's bot opens with the operator's bot's secret.
#
# Set to tell the bot whose call it is (`context: full`), so the brief a real call hands it is checked too:
# the organisation's external reference, set by the operator first, the number called, and the caller.
operator_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
external_ref="E2E-$run"
operator_call PUT "/operator/organisations/$organisation/external-ref" \
  "$(jq -cn --arg ref "$external_ref" '{external_ref: $ref}')" |
  jq -e --arg ref "$external_ref" '.external_ref == $ref' >/dev/null ||
  fail "the operator could not give the organisation an external reference"
# And a language of its own, so every field of the organisation half carries a value to check.
api_call PUT /organisation/default-locale '{"locale": "nl"}' >/dev/null ||
  fail "the organisation's language could not be set"
voice_bot_dir="$work/voice-bot"
mkdir -p "$voice_bot_dir"
printf '%s\n' "$operator_bot_secret" >"$voice_bot_dir/secret"
chmod 0600 "$voice_bot_dir/secret"
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\ncontext: full\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
# Exported rather than prefixed: compose reads them to interpolate the one-shot's mount and its `--as`.
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose --profile voice-bot run --rm --no-deps -T voice-bot-apply 2>"$work/voice-bot-apply.log")" || {
  cat "$work/voice-bot-apply.log" >&2
  fail "voice-bot apply refused the directory: $applied"
}
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: changed (name, endpoint, secret, context)" ] ||
  fail "voice-bot apply did not say it set the bot: $applied"
# Idempotent: the same directory again is no change, and the same line a playbook reads says so.
applied="$(compose --profile voice-bot run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" ||
  fail "voice-bot apply refused the same directory the second time: $applied"
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: unchanged" ] ||
  fail "voice-bot apply wrote an unchanged bot again: $applied"
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
# The organisation sees the name and nothing else, and its own list of bots is still empty.
api_call GET /provided-voice-bot |
  jq -e '. == {name: "Operator receptionist", organisations_may_add_bots: true}' >/dev/null ||
  fail "the organisation does not see the operator's bot by name alone: $(api_call GET /provided-voice-bot)"
api_call GET /voice-bots | jq -e 'length == 0' >/dev/null ||
  fail "the operator's bot appeared among the organisation's own: $(api_call GET /voice-bots)"

operator_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$operator_bot_secret" --other-secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 2 --result /out/bot-operator.json)"
listening=""
for _ in $(seq 40); do
  if docker logs "$operator_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub standing in for the operator's bot did not start listening"
}
call_id="e2e-voice-operator-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6083 \
  -s +15550110 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the unnamed voice block did not complete with the operator's bot set"
}
# The same call again from a caller who withheld their number. The INVITE still carries it, in the
# P-Asserted-Identity a carrier sends, so its absence from the brief is the PBX withholding it.
cp "$here/invite_voice_bot_withheld_uac.xml" "$work/scenarios/invite_voice_bot_withheld_uac.xml"
withheld_call_id="e2e-voice-operator-withheld-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_withheld_uac.xml -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6083 \
  -s +15550110 -cid_str "$withheld_call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$withheld_call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$withheld_call_id.log" >&2
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the withheld caller's call to the operator's bot did not complete"
}
timeout 30 docker wait "$operator_bot_container" >/dev/null 2>&1 || true
docker logs "$operator_bot_container" >"$work/bot-operator.log" 2>&1 || true
docker rm --force "$operator_bot_container" >/dev/null 2>&1 || true
operator_bot_container=""
record="$(call_record "$call_id")"
# 200 this time, where the step above was 480: the block reached a bot, it answered, and the call left by
# the block's own completed port after the bot finished.
jq -e --arg flow "$unnamed_voice_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "done"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "completed"))' \
  <<<"$record" >/dev/null || fail "the unnamed voice block did not reach the operator's bot: $record"
# The bot finished the conversation and the flow hung up on that report, so the bot ended the call. The
# operator's bot is named by the operator's own name for it, though it is in no organisation's list.
jq -e '.ended_by == "bot" and .caller_withheld == false and .trunk_id == null
  and (.voice_bots | map(.name) == ["Operator receptionist"]) and .voice_bots[0].report == {kind: "finished"}' \
  <<<"$record" >/dev/null || fail "the operator's bot's call did not keep the bot's name and report: $record"
[ -s "$work/bot-operator.json" ] || fail "the stub standing in for the operator's bot wrote no summary"
# The bot read its brief and reported with the operator's bot's secret, on a token only a served call knows,
# and carried audio. A secret that is not the operator's bot's is refused on that same live session; its own
# 200 beside it is the positive control.
jq -e 'length == 2 and .[0].brief_status == 200 and .[0].report_status == 204
  and .[0].other_secret_status == 404
  and .[0].audio_frames_in > 25 and (.[0].brief | has("runtime") | not)
  and .[1].brief_status == 200 and .[1].report_status == 204' \
  <"$work/bot-operator.json" >/dev/null ||
  fail "the operator's bot did not serve the calls on its own secret: $(cat "$work/bot-operator.json")"
# What it was told about the first call: the organisation the call belongs to, by the operator's own reference,
# the number dialled, and the caller, from the INVITE as it arrived.
jq -e --arg org "$organisation" --arg ref "$external_ref" --arg call "$call_id" '.[0].brief
  | .call_id == $call and .context.version == 1
  and .context.organisation.id == $org and .context.organisation.external_ref == $ref
  and .context.organisation.name == "Example Office" and .context.organisation.locale == "nl"
  and .context.called.number == "+15550110" and .context.called.national == "15550110"
  and (.context.called.uri | startswith("sip:+15550110@"))
  and .context.caller == {number: "+15550142", national: "15550142", display_name: "Test Caller", privacy: "none"}
  and .context.direction == "inbound"' \
  <"$work/bot-operator.json" >/dev/null ||
  fail "the operator's bot was not told whose call it was: $(jq -c '.[0].brief' <"$work/bot-operator.json")"
# In the shape the server's own test pins in the fixture: the same keys, each holding the same kind of value.
# The trunk is the one part a call from the harness has none of (it came from no trunk of the organisation),
# so it is left out of both sides rather than letting its absence pass for a match.
brief_shape='def shape: if type == "object" then with_entries(.value |= shape) elif type == "array" then "array" else type end;
  del(.context.trunk) | shape'
[ "$(jq -c '.[0].brief' <"$work/bot-operator.json" | jq -cS "$brief_shape")" = \
  "$(jq -cS "$brief_shape" <"$here/voice-brief.fixture.json")" ] ||
  fail "the brief a real call handed the bot is not the published shape: $(jq -c '.[0].brief' <"$work/bot-operator.json")"
# The withheld caller: sent as withheld, and the real number nowhere in the brief although the INVITE carried
# it. The first call above is the positive control: the same bot, the same number, told the caller.
jq -e --arg call "$withheld_call_id" '.[1].brief | .call_id == $call
  and .context.caller == {privacy: "id"}
  and .context.called.number == "+15550110"
  and (tostring | contains("15550142") | not) and (tostring | contains("Test Caller") | not)' \
  <"$work/bot-operator.json" >/dev/null ||
  fail "a withheld caller's number reached the bot: $(jq -c '.[1].brief' <"$work/bot-operator.json")"
[ "$(call_record "$withheld_call_id" | jq -r '.final_code')" = "200" ] ||
  fail "the withheld caller's call was not answered by the operator's bot"
# And the record says it was withheld, where the first call above, from the same number, says it was not.
call_record "$withheld_call_id" | jq -e '.caller_withheld == true' >/dev/null ||
  fail "the withheld caller's call was not kept as withheld: $(call_record "$withheld_call_id")"
# Once set, an external reference is neither changed nor removed: other systems find the organisation by it.
# So clearing it is refused, and it stays; the set above, on this same path, is the control.
cleared_status="$(curl --silent --output /dev/null --write-out '%{http_code}' --cookie "$operator_cookies" \
  --resolve "pbx.test:$port:$stack_address" --request PUT --header "x-requested-with: siphon-pbx" \
  --header "content-type: application/json" --data '{"external_ref": null}' \
  "http://pbx.test:$port/api/v1/operator/organisations/$organisation/external-ref")"
[ "$cleared_status" = 409 ] || fail "clearing a set external reference was answered $cleared_status, not 409"
[ "$(operator_call GET "/operator/organisations/$organisation" | jq -r .external_ref)" = "$external_ref" ] ||
  fail "the refused clear changed the organisation's external reference"
api_call PUT /organisation/default-locale '{"locale": null}' >/dev/null ||
  fail "the organisation's language could not be cleared"
printf '   (no bot of its own: the unnamed block reached the operator'"'"'s bot, which heard %s frames)\n' \
  "$(jq -r '.[0].audio_frames_in' <"$work/bot-operator.json")"

fi
if step 2 "an organisation created with the setting on answers its first number through the operator's bot"; then
# Nobody draws a flow here. The operator turns the setting on with the YAML key, creates an organisation, and
# that organisation's administrator only adds a trunk. A call from the trunk's address, for a number no flow
# of anybody's names, then has to reach the operator's bot through the flow the organisation started with.
#
# The trunk sits at the stranger address, which no trunk names until now: so the call is recognised as this
# organisation's only because of the trunk, and the organisation that existed before (whose carrier is on the
# stack's own address) cannot be the one answering. The trunk is removed at the end, so the stranger steps
# below still see a stranger.
office_flows_before="$(api_call GET /flows)"
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\ndefault_flow_for_new_organisations: true\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" || {
  cat "$work/voice-bot-apply.log" >&2
  fail "voice-bot apply refused the setting: $applied"
}
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: changed (default_flow_for_new_organisations)" ] ||
  fail "voice-bot apply did not say it turned the setting on, and nothing else: $applied"
operator_call GET /operator/voice-bot | jq -e '.default_flow_for_new_organisations == true' >/dev/null ||
  fail "the setting does not read back on: $(operator_call GET /operator/voice-bot)"
# The organisation that already existed is exactly as it was.
[ "$(api_call GET /flows)" = "$office_flows_before" ] ||
  fail "turning the setting on changed an organisation that already existed: $(api_call GET /flows)"

fresh_cookies="$work/fresh-cookies"
fresh_call() { request fresh.test "$fresh_cookies" "$@"; }
fresh="$(operator_call POST /operator/organisations \
  '{"name": "Fresh Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
[ -n "$fresh" ] && [ "$fresh" != null ] || fail "the second organisation was not created"
operator_call POST "/operator/organisations/$fresh/hostnames" '{"hostname": "fresh.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$fresh/invite" '{"email": "fresh@example.com"}' |
  jq -r .link)"
fresh_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Fresh Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Jo Fresh", password: "correct horse battery staple"}, extensions: null}}')" \
  >/dev/null || fail "the second organisation's administrator could not be set up"
fresh_flows="$(fresh_call GET /flows)"
jq -e 'length == 1 and .[0].name == "Every call to the voice bot" and .[0].live_version == 1
  and .[0].catch_all == true and .[0].numbers == [] and .[0].draft_changed == false' \
  <<<"$fresh_flows" >/dev/null ||
  fail "the new organisation did not start with one published flow on its catch-all: $fresh_flows"
fresh_flow="$(jq -r '.[0].id' <<<"$fresh_flows")"

fresh_trunk="$(fresh_call POST /trunks "$(jq -cn --arg host "$stranger_address" '{
  name: "Fresh carrier",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  source_networks: [$host]
}')" | jq -r .id)"
[ -n "$fresh_trunk" ] && [ "$fresh_trunk" != null ] || fail "the new organisation's trunk was not created"

operator_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$operator_bot_secret" --other-secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-fresh.json)"
listening=""
for _ in $(seq 40); do
  if docker logs "$operator_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub standing in for the operator's bot did not start listening for the new organisation"
}
# +15550199: the number this run uses for "nobody's", refused 404 from the first organisation's carrier.
call_id="e2e-fresh-catch-all-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stranger_address" -p 5083 -mi "$stranger_address" -mp 6083 \
  -s +15550199 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the new organisation's catch-all did not complete through the operator's bot"
}
timeout 30 docker wait "$operator_bot_container" >/dev/null 2>&1 || true
docker logs "$operator_bot_container" >"$work/bot-fresh.log" 2>&1 || true
docker rm --force "$operator_bot_container" >/dev/null 2>&1 || true
operator_bot_container=""
record=""
for _ in $(seq 20); do
  record="$(fresh_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
  [ -n "$record" ] && break
  sleep 0.5
done
[ -n "$record" ] || fail "the new organisation kept no record of the call $call_id"
jq -e --arg flow "$fresh_flow" '.final_code == 200 and .flow_id == $flow and .flow_version == 1
  and .outcome.outcome == "hung_up" and .outcome.node == "bot-finished"
  and (.trace | any(.node == "voice-bot" and .step == "left" and .port == "completed"))' \
  <<<"$record" >/dev/null || fail "the new organisation's call did not reach the operator's bot: $record"
# The call arrived from the trunk's address, so the record names that trunk (the same resolution a bot's
# call context uses). The first organisation's call above, from no trunk, is the control: it names none.
jq -e --arg trunk "$fresh_trunk" '.origin == "sip" and .trunk_id == $trunk and .trunk_name == "Fresh carrier"' \
  <<<"$record" >/dev/null || fail "the call from the new organisation's trunk did not keep the trunk: $record"
[ -s "$work/bot-fresh.json" ] || fail "the stub standing in for the operator's bot wrote no summary"
jq -e 'length == 1 and .[0].brief_status == 200 and .[0].report_status == 204
  and .[0].other_secret_status == 404 and .[0].audio_frames_in > 25' \
  <"$work/bot-fresh.json" >/dev/null ||
  fail "the operator's bot did not serve the new organisation's call: $(cat "$work/bot-fresh.json")"
# And the first organisation never saw it: the call is the new organisation's alone.
api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -e 'length == 0' >/dev/null ||
  fail "the new organisation's call was recorded against the first organisation as well"
printf '   (a new organisation with only a trunk: its catch-all reached the operator'"'"'s bot, which heard %s frames)\n' \
  "$(jq -r '.[0].audio_frames_in' <"$work/bot-fresh.json")"
fresh_call DELETE "/trunks/$fresh_trunk" >/dev/null || fail "the new organisation's trunk could not be removed"

fi
if step 2 "an organisation created with recording on plays the operator's notice, records the call, and still reaches the operator's bot"; then
# The operator asks for new organisations' calls to be recorded: `voice-bot apply` carries the notice (a WAV
# file the YAML names, held to the rules of a prompt upload) and turns the setting on, in one write. An
# organisation created after that starts with its own copy of the notice as a prompt and a flow that plays it,
# records the call and only then hands it to the bot. Nothing is drawn; the organisation's administrator adds a
# trunk and nothing else.
#
# What is proven: the apply says what changed and nothing else; the organisation that existed before, and the
# one created before the setting, keep the flow they had and no notice prompt; the new organisation has the
# prompt and a flow whose path is inbound, notice, record, bot; a call from its trunk is answered once, the
# notice is played to its end (the executor leaves the announcement by `next` only when the engine reports the
# playback finished), the bot hears the caller, and the stored recording is ONE stereo Ogg Opus part with sound
# on both channels, listed by GET /recordings with the call it belongs to.
cp "$here/prompt.wav" "$voice_bot_dir/notice.wav"
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\ndefault_flow_for_new_organisations: true\nrecord_new_organisations: true\nrecording_notice_file: notice.wav\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" || {
  cat "$work/voice-bot-apply.log" >&2
  fail "voice-bot apply refused the recording notice and setting: $applied"
}
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: changed (record_new_organisations, recording_notice_file)" ] ||
  fail "voice-bot apply did not say it set the notice and turned recording on, and nothing else: $applied"
# Applied again with nothing different: unchanged, so the notice is not written twice.
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" ||
  fail "voice-bot apply refused the same recording notice a second time: $applied"
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: unchanged" ] ||
  fail "applying the same notice again was not reported unchanged: $applied"
operator_call GET /operator/voice-bot | jq -e '.record_new_organisations == true
  and .default_flow_for_new_organisations == true and .recording_notice.duration_ms > 0
  and .recording_notice.channels == 1' >/dev/null ||
  fail "the recording setting and notice do not read back: $(operator_call GET /operator/voice-bot)"
# The console's own read of the notice: served as a WAV file, 16-bit PCM.
notice_type="$(curl --silent --show-error --output "$work/operator-notice.wav" --write-out '%{content_type}' \
  --cookie "$operator_cookies" --resolve "pbx.test:$port:$stack_address" \
  "http://pbx.test:$port/api/v1/operator/voice-bot/notice" || true)"
[ "$notice_type" = "audio/wav" ] || fail "the recording notice was served as '$notice_type', not audio/wav"
[ "$(head -c 4 "$work/operator-notice.wav")" = RIFF ] || fail "the recording notice served is not a WAV file"
# Organisations that existed before the setting are untouched: the first has the flows it had, and the one
# created under the setting off (the step above) still has its single plain flow and no prompt.
[ "$(api_call GET /flows)" = "$office_flows_before" ] ||
  fail "turning recording on changed an organisation that already existed: $(api_call GET /flows)"
fresh_call GET /prompts | jq -e 'length == 0' >/dev/null ||
  fail "an organisation created before recording was turned on was given the notice: $(fresh_call GET /prompts)"

recorded_cookies="$work/recorded-cookies"
recorded_org_call() { request recorded.test "$recorded_cookies" "$@"; }
recorded_org="$(operator_call POST /operator/organisations \
  '{"name": "Recorded Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
[ -n "$recorded_org" ] && [ "$recorded_org" != null ] || fail "the recorded organisation was not created"
operator_call POST "/operator/organisations/$recorded_org/hostnames" '{"hostname": "recorded.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$recorded_org/invite" '{"email": "recorded@example.com"}' |
  jq -r .link)"
recorded_org_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Recorded Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Jo Recorded", password: "correct horse battery staple"}, extensions: null}}')" \
  >/dev/null || fail "the recorded organisation's administrator could not be set up"
# Its own copy of the notice, an ordinary prompt with the operator's audio.
recorded_prompts="$(recorded_org_call GET /prompts)"
jq -e 'length == 1 and .[0].name == "Recording notice" and .[0].duration_ms > 0' <<<"$recorded_prompts" >/dev/null ||
  fail "the recorded organisation did not start with its own copy of the notice: $recorded_prompts"
notice_prompt="$(jq -r '.[0].id' <<<"$recorded_prompts")"
recorded_org_call GET "/prompts/$notice_prompt/audio" >"$work/organisation-notice.wav"
cmp -s "$work/operator-notice.wav" "$work/organisation-notice.wav" ||
  fail "the organisation's copy of the notice is not the operator's audio"
# The flow: published, on the catch-all, and in the order notice, record, bot.
recorded_flows="$(recorded_org_call GET /flows)"
jq -e 'length == 1 and .[0].name == "Every call to the voice bot" and .[0].live_version == 1
  and .[0].catch_all == true and .[0].draft_changed == false' <<<"$recorded_flows" >/dev/null ||
  fail "the recorded organisation did not start with one published flow on its catch-all: $recorded_flows"
recorded_flow="$(jq -r '.[0].id' <<<"$recorded_flows")"
recorded_org_call GET "/flows/$recorded_flow" | jq -e --arg prompt "$notice_prompt" '
  [.draft.nodes[] | .block.type] == ["inbound", "announcement", "record_call", "voice_bot", "hang_up", "hang_up"]
  and (.draft.nodes[] | select(.block.type == "announcement") | .block.prompt) == $prompt
  and (.draft.nodes[] | select(.block.type == "record_call") | .block.announcement) == null
  and ([.draft.edges[] | select(.from == "record-call") | .port] | sort) == ["failed", "next"]
  and ([.draft.edges[] | select(.from == "record-call") | .to] | unique) == ["voice-bot"]' >/dev/null ||
  fail "the recorded organisation's flow is not notice, record, bot: $(recorded_org_call GET "/flows/$recorded_flow")"

recorded_trunk="$(recorded_org_call POST /trunks "$(jq -cn --arg host "$stranger_address" '{
  name: "Recorded carrier",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  source_networks: [$host]
}')" | jq -r .id)"
[ -n "$recorded_trunk" ] && [ "$recorded_trunk" != null ] || fail "the recorded organisation's trunk was not created"

operator_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$operator_bot_secret" --other-secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-recorded-new.json)"
listening=""
for _ in $(seq 40); do
  if docker logs "$operator_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub standing in for the operator's bot did not start listening for the recorded organisation"
}
cp "$here/invite_greeting_then_bot_uac.xml" "$work/scenarios/invite_greeting_then_bot_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
call_id="e2e-recorded-new-organisation-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_greeting_then_bot_uac.xml -i "$stranger_address" -p 5083 -mi "$stranger_address" -mp 6083 \
  -s +15550199 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the recorded organisation's catch-all did not complete through the notice, the recording and the bot"
}
timeout 30 docker wait "$operator_bot_container" >/dev/null 2>&1 || true
docker logs "$operator_bot_container" >"$work/bot-recorded-new.log" 2>&1 || true
docker rm --force "$operator_bot_container" >/dev/null 2>&1 || true
operator_bot_container=""
record=""
for _ in $(seq 20); do
  record="$(recorded_org_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
  [ -n "$record" ] && break
  sleep 0.5
done
[ -n "$record" ] || fail "the recorded organisation kept no record of the call $call_id"
jq -e --arg flow "$recorded_flow" --arg trunk "$recorded_trunk" '.final_code == 200 and .flow_id == $flow
  and .trunk_id == $trunk and .outcome.outcome == "hung_up" and .outcome.node == "bot-finished"
  and (.trace | any(.node == "recording-notice" and .step == "left" and .port == "next"))
  and (.trace | any(.node == "record-call" and .step == "left" and .port == "next"))
  and (.trace | any(.node == "record-call" and .step == "left" and .port == "failed") | not)
  and (.trace | any(.node == "voice-bot" and .step == "left" and .port == "completed"))
  and ([.trace[] | select(.step == "entered") | .node] as $order
       | ($order | index("recording-notice")) < ($order | index("record-call"))
         and ($order | index("record-call")) < ($order | index("voice-bot")))' \
  <<<"$record" >/dev/null || fail "the call did not go notice, record, bot: $record"
[ -s "$work/bot-recorded-new.json" ] || fail "the stub standing in for the operator's bot wrote no summary"
jq -e 'length == 1 and .[0].brief_status == 200 and .[0].report_status == 204
  and .[0].audio_frames_in > 25' <"$work/bot-recorded-new.json" >/dev/null ||
  fail "the operator's bot did not serve the recorded call: $(cat "$work/bot-recorded-new.json")"
# The recording: one part, stereo Ogg Opus, sound on both channels, decoded by ffmpeg, which does not share the
# code that wrote it. The first organisation never saw the call.
recorded_call="$(jq -r .id <<<"$record")"
parts="$(recorded_org_call GET "/calls/$recorded_call/recording")"
[ "$(jq length <<<"$parts")" = 1 ] ||
  fail "the recorded call must be kept as one part, not $(jq length <<<"$parts"): $parts"
jq -e '.[0].position == 1 and .[0].format == "ogg_opus" and .[0].channels == 2 and .[0].duration_ms > 1000' \
  <<<"$parts" >/dev/null || fail "the part is not stereo Ogg Opus of some length: $parts"
recorded_org_call GET "/calls/$recorded_call/recording/1" >"$work/recorded-new-part-1.opus"
assert_recorded_part "$work/recorded-new-part-1.opus" "$(jq -r '.[0].duration_ms' <<<"$parts")" 2 every
recorded_org_call GET "/recordings?limit=200" | jq -e --arg call "$recorded_call" \
  'any(.recordings[]; .call.id == $call and .format == "ogg_opus" and .channels == 2)' >/dev/null ||
  fail "the recorded call is not among the organisation's recordings: $(recorded_org_call GET "/recordings?limit=200")"
api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -e 'length == 0' >/dev/null ||
  fail "the recorded organisation's call was recorded against the first organisation as well"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "the recorded organisation's call left engine files on the volume"
recorded_org_call DELETE "/calls/$recorded_call/recording" >/dev/null
printf '   (a new organisation with only a trunk: the notice played, the call was recorded as one stereo part of %s ms, and the bot heard %s frames)\n' \
  "$(jq -r '.[0].duration_ms' <<<"$parts")" "$(jq -r '.[0].audio_frames_in' <"$work/bot-recorded-new.json")"
recorded_org_call DELETE "/trunks/$recorded_trunk" >/dev/null || fail "the recorded organisation's trunk could not be removed"

# Recording off again with the notice kept, so the steps below create organisations as they always did.
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\ndefault_flow_for_new_organisations: true\nrecord_new_organisations: false\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" ||
  fail "voice-bot apply could not turn recording off again: $applied"
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: changed (record_new_organisations)" ] ||
  fail "voice-bot apply did not say it turned recording off, and nothing else: $applied"
operator_call GET /operator/voice-bot | jq -e '.record_new_organisations == false and (.recording_notice | type == "object")' >/dev/null ||
  fail "recording is not off with the notice kept: $(operator_call GET /operator/voice-bot)"

fi
if step 2 "with organisations kept to the operator's bot, a call to a block its own bot would take reaches the operator's"; then
# The first organisation adds a bot of its own while it may, so its unnamed voice block (the step above's
# flow) now resolves to that bot. Then the operator turns "organisations may add their own voice bot" off with
# the YAML key, and the same call on the same published version reaches the operator's stub instead. Adding a
# second bot is refused with its own code. Everything is put back at the end: the setting on, the bot gone,
# so the second-bot step below starts from an organisation with none.
# Its address is the second stub port, where nothing listens during this step: had the call been handed to
# it, the dial would have reached nothing and the block would have left by unavailable.
own_bot="$(api_call POST /voice-bots "$(jq -cn --arg endpoint "ws://$stack_address:$SECOND_BOT_PORT/stream" \
  '{name: "Office own bot", endpoint: $endpoint}')" | jq -r .id)"
[ -n "$own_bot" ] && [ "$own_bot" != null ] || fail "the organisation could not add a bot while it may"
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\norganisations_may_add_bots: false\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" || {
  cat "$work/voice-bot-apply.log" >&2
  fail "voice-bot apply refused organisations_may_add_bots: $applied"
}
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
[ "$(tail -n 1 <<<"$applied")" = "voice-bot: changed (organisations_may_add_bots)" ] ||
  fail "voice-bot apply did not say it turned organisations_may_add_bots off, and nothing else: $applied"
api_call GET /provided-voice-bot |
  jq -e '. == {name: "Operator receptionist", organisations_may_add_bots: false}' >/dev/null ||
  fail "the organisation is not told it may not add bots: $(api_call GET /provided-voice-bot)"
# The bot it added before stays; a second one is refused. The add above, on this same path, is the control.
second_status="$(office_status_for POST /voice-bots "$(jq -cn --arg endpoint "ws://$stack_address:$BOT_PORT/second" \
  '{name: "Office second bot", endpoint: $endpoint}')")"
[ "$second_status" = 409 ] || fail "adding a bot with organisations kept to the operator's was answered $second_status"

operator_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$operator_bot_secret" --other-secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-locked.json)"
listening=""
for _ in $(seq 40); do
  if docker logs "$operator_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub standing in for the operator's bot did not start listening for the locked call"
}
call_id="e2e-voice-locked-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6083 \
  -s +15550110 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$operator_bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the voice block did not complete with organisations kept to the operator's bot"
}
timeout 30 docker wait "$operator_bot_container" >/dev/null 2>&1 || true
docker logs "$operator_bot_container" >"$work/bot-locked.log" 2>&1 || true
docker rm --force "$operator_bot_container" >/dev/null 2>&1 || true
operator_bot_container=""
record="$(call_record "$call_id")"
jq -e --arg flow "$unnamed_voice_flow" '.final_code == 200 and .flow_id == $flow
  and (.trace | any(.node == "ask" and .step == "left" and .port == "completed"))' \
  <<<"$record" >/dev/null || fail "the locked call did not complete through a bot: $record"
# The operator's stub served it, on the operator's bot's secret, and the block left by completed: the
# organisation's own bot, on a port nothing listens on, was never dialled.
jq -e 'length == 1 and .[0].brief_status == 200 and .[0].report_status == 204
  and .[0].other_secret_status == 404 and .[0].audio_frames_in > 25' \
  <"$work/bot-locked.json" >/dev/null ||
  fail "the operator's bot did not serve the call the organisation's own bot would have: $(cat "$work/bot-locked.json")"
printf 'name: Operator receptionist\nendpoint: ws://%s:%s/stream\nsecret_file: secret\norganisations_may_add_bots: true\n' \
  "$stack_address" "$BOT_PORT" >"$voice_bot_dir/voice-bot.yaml"
export SIPHON_PBX_VOICE_BOT_DIR="$voice_bot_dir" SIPHON_PBX_VOICE_BOT_OPERATOR="operator@example.com"
applied="$(compose run --rm --no-deps -T voice-bot-apply 2>>"$work/voice-bot-apply.log")" ||
  fail "voice-bot apply could not turn organisations_may_add_bots on again: $applied"
unset SIPHON_PBX_VOICE_BOT_DIR SIPHON_PBX_VOICE_BOT_OPERATOR
api_call DELETE "/voice-bots/$own_bot" >/dev/null || fail "the organisation's own bot could not be removed"
printf '   (organisations kept to the operator'"'"'s bot: the block its own bot would take reached the operator'"'"'s, which heard %s frames)\n' \
  "$(jq -r '.[0].audio_frames_in' <"$work/bot-locked.json")"

# Removed again through the console's own route, so the steps below see the deployment they always did.
operator_call DELETE /operator/voice-bot >/dev/null ||
  fail "the operator's bot could not be removed"
api_call GET /provided-voice-bot | jq -e '. == null' >/dev/null ||
  fail "the operator's bot was still offered after it was removed"

fi
if step 2+13 "a second bot is refused while a live flow leaves a voice block unnamed"; then
# The other half of the compatibility rule. That flow resolves to the organisation's bot while there is
# exactly one to mean; adding a second would send every call reaching it to the unavailable port, and the
# operator adding the bot is not watching those calls. So it is refused where somebody is looking.
one_again="$(upsert_stub_bot Assistant "$BOT_PORT" "$bot_secret")"
[ -n "$one_again" ] || fail "the first bot could not be configured again"
ambiguous="$(office_status_for POST /voice-bots \
  "$(jq -cn --arg endpoint "ws://$stack_address:$SECOND_BOT_PORT/stream" --arg secret "$second_bot_secret" \
    '{name: "After hours", endpoint: $endpoint, secret: $secret}')")"
[ "$ambiguous" = 409 ] || fail "a second bot beside an unnamed voice block answered $ambiguous, not 409"
# THE POSITIVE CONTROL: with that flow gone, the identical request goes through. So the refusal is about the
# unnamed block and not about second bots being refused in general.
api_call DELETE "/flows/$unnamed_voice_flow" >/dev/null
upsert_stub_bot "After hours" "$SECOND_BOT_PORT" "$second_bot_secret" >/dev/null ||
  fail "with no unnamed voice block left, a second bot was still refused"
api_call GET /voice-bots | jq -e 'length == 2' >/dev/null || fail "the second bot was not stored"

fi
if step 2 "a voice bot this PBX runs itself: the brief carries the organisation's own providers and their key"; then
# **The whole vertical slice of a hosted bot, with no API key and no call off this machine.**
#
# It is provable because one of the provider kinds the PBX offers is *any* OpenAI-compatible base URL — that
# is what lets an organisation point a role at its own hardware — so the harness stands one up and points
# all three jobs of a conversation at it. What that shows, in one call: the flow reaches a bot the
# deployment runs, the brief carries the organisation's provider configuration **and its credential**, the
# runtime builds a pipeline from it, the caller's audio crosses the engine's WebSocket, the model decides
# what to say, the synthesiser's audio reaches the caller, and the tool call the model makes becomes a
# report the flow routes on.
#
# The credential half is a test rather than a hope because the fake provider is started with
# `--expect-key` and answers 401 to anything else: take the key out of the brief and every request it makes
# is refused, the pipeline errors, the runtime reports `failed` and the call takes the unavailable port.
provider_key="e2e-provider-key-$run"
cp "$here/fake_provider.py" "$work/scenarios/fake_provider.py"
cp "$here/invite_voice_bot_quick_uac.xml" "$work/scenarios/invite_voice_bot_quick_uac.xml"
start_fake_provider() {
  local result="$1"
  shift
  provider_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
    python /scenarios/fake_provider.py --host "$stack_address" --port "$PROVIDER_PORT" \
    --expect-key "$provider_key" --sample-rate 16000 --result "/out/$result" "$@")"
  local listening=""
  for _ in $(seq 40); do
    if docker logs "$provider_container" 2>&1 | grep "is listening on" >/dev/null; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || {
    docker logs "$provider_container" 2>&1 | tail -n 20 >&2
    fail "the fake AI provider did not start listening"
  }
}
stop_fake_provider() {
  docker logs "$provider_container" >"$work/provider-$1.log" 2>&1 || true
  docker rm --force "$provider_container" >/dev/null 2>&1 || true
  provider_container=""
}

# `--tool-delay` because the flow hangs the call up the moment the report lands: a model that decides in a
# millisecond leaves the synthesiser no time to be heard, and the assertion below that the caller heard the
# bot would then be measuring the gap rather than the audio.
start_fake_provider provider-menu.json --choose sales --tool-delay 3 \
  --transcript "I want to buy something"

# The organisation's own AI provider, as an administrator would set one up: a base URL and one key, sealed
# on the way in and never readable again. `local` hosting, because this endpoint is on this machine — which
# is also what lets the key travel to it at all, since a key may only cross TLS or loopback.
ai_provider="$(api_call POST /ai/providers "$(jq -cn \
  --arg url "http://$stack_address:$PROVIDER_PORT" --arg key "$provider_key" '{
    name: "Own endpoint", kind: "openai-compatible", hosting: "local",
    base_url: $url, api_key: $key
  }')" | jq -r .id)"
[ -n "$ai_provider" ] && [ "$ai_provider" != null ] || fail "the AI provider was not created"
api_call GET /ai/providers | jq -e --arg id "$ai_provider" \
  '[.[] | select(.id == $id)] | length == 1 and .[0].has_api_key == true' >/dev/null ||
  fail "the AI provider did not keep its key"

# One row per job, which is what a hosted bot names: a language model, a recogniser and a voice, all on the
# one account and the one key. That is the shape the whole feature rests on — a bot gets no credential of
# its own and no copy of anything.
ai_model="$(api_call POST /ai/models "$(jq -cn --arg provider "$ai_provider" '{
  name: "Own model", capability: "language-model", provider_id: $provider, model: "a-small-model"
}')" | jq -r .id)"
ai_recogniser="$(api_call POST /ai/models "$(jq -cn --arg provider "$ai_provider" '{
  name: "Own recogniser", capability: "speech-to-text", provider_id: $provider,
  model: "whisper-1", language: "en"
}')" | jq -r .id)"
# `alloy` rather than a name of the harness's own, and that is a real constraint rather than a detail:
# pipecat's `v1`-shaped synthesiser checks the voice against the hosted vendor's own list and refuses
# anything else outright, so a self-hosted endpoint serving a voice of its own cannot be reached through
# that dialect at all. Cartesia and Deepgram take whatever identifier the account has.
ai_voice="$(api_call POST /ai/voices "$(jq -cn --arg provider "$ai_provider" '{
  name: "Own voice", provider_id: $provider, model: "a-voice-model", voice: "alloy"
}')" | jq -r .id)"
for identifier in "$ai_model" "$ai_recogniser" "$ai_voice"; do
  [ -n "$identifier" ] && [ "$identifier" != null ] || fail "an AI model or voice was not created"
done

# The deployment says it runs bots, which is what makes the hosted kind offerable at all. Without the
# overlay this answers false and creating one is refused — the air-gap half of the feature.
api_call GET /voice-runtime | jq -e '.runs_bots == true
  and (.roles | length == 3)
  and (.roles | map(select(.role == "speech_to_text")) | .[0].sends | contains("continuously"))
  and (.roles | map(select(.role == "language_model")) | .[0].can_be_local == false)' >/dev/null ||
  fail "the deployment does not say it runs voice bots: $(api_call GET /voice-runtime)"

hosted_bot="$(api_call POST /voice-bots "$(jq -cn \
  --arg model "$ai_model" --arg recogniser "$ai_recogniser" --arg voice "$ai_voice" '{
    name: "Hosted assistant", kind: "hosted",
    language_model: $model, speech_to_text: $recogniser, voice: $voice
  }')" | jq -r .id)"
[ -n "$hosted_bot" ] && [ "$hosted_bot" != null ] || fail "the hosted voice bot was not created"
# What the console reads back: no address of its own, no secret of its own, and one role per job naming
# where that job's audio or text goes. The disclosure sentence comes from the API, so the browser cannot
# drift from what the code sends.
api_call GET "/voice-bots/$hosted_bot" | jq -e --arg host "$stack_address" '
  .kind == "hosted" and (has("endpoint") | not) and .has_secret == false and .is_protected == true
  and (.roles | length == 3)
  and (.roles | map(select(.role == "speech_to_text")) | .[0] |
       .name == "Own recogniser" and .is_local == false and .endpoint_host == $host
       and (.sends | contains("caller’s voice as audio")))
  and (.roles | map(select(.role == "text_to_speech")) | .[0].name == "Own voice")' >/dev/null ||
  fail "the hosted bot did not read back as one: $(api_call GET "/voice-bots/$hosted_bot")"

# The same flow shape the stub bots are tested with, naming the hosted bot instead. One test definition,
# two kinds of bot: a flow cannot tell them apart, and this is where that claim is paid for.
hosted_voice_flow="$(publish_flow "$(jq -cn --arg bot "$hosted_bot" '{
  name: "Hosted spoken menu",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550120"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask the caller whether this is about buying or about a problem, and report which.",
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

engine_lines_before="$(engine_log | wc -l)"
call_id="e2e-hosted-bot-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5087 -mi "$stack_address" -mp 6087 \
  -s "+15550120" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  compose logs --no-color voice-runtime | tail -n 60 >&2
  fail "the call to the hosted bot's flow did not complete"
fi

fi
if step 2 "the caller heard the hosted bot, and the bot's audio came from the organisation's own provider"; then
# **The assertion that this is a working bot and not a socket that opened.** The engine's own per-leg
# summary counts what it sent to the caller, and on this leg the bot is the only thing that can produce a
# byte: there is no prompt, no tone and no ringback on a leg a voice block answered with a bot. So
# `packets_out` is audio the runtime wrote to the WebSocket, and the only source of that is the
# synthesiser — whose every request is at the fake provider below, with the organisation's key on it.
hosted_leg=""
for _ in $(seq 30); do
  hosted_leg="$(engine_log | tail -n +"$((engine_lines_before + 1))" | grep -E 'leg="near"' || true)"
  [ -n "$hosted_leg" ] && break
  sleep 1
done
[ -n "$hosted_leg" ] || {
  compose logs --no-color voice-runtime | tail -n 60 >&2
  fail "siphon-rtp reported no leg summary for the hosted bot's call"
}
hosted_field() { printf '%s\n' "$hosted_leg" | grep -o "$1=[0-9]\+" | cut -d= -f2 | tail -n 1; }
hosted_in="$(hosted_field packets_in)"
hosted_out="$(hosted_field packets_out)"
[ -n "$hosted_in" ] && [ -n "$hosted_out" ] ||
  fail "siphon-rtp's leg summary is missing the counters this step reads: $hosted_leg"
[ "$hosted_in" -gt 25 ] ||
  fail "the caller's audio did not reach the bot at all, so nothing below means anything: $hosted_leg"
# One spoken turn is over a second of audio at a 20 ms ptime, so a working bot is dozens of packets and a
# bot that produced nothing is zero. The floor is well under one turn and far above nothing.
[ "$hosted_out" -gt 25 ] ||
  fail "the caller heard nothing from the hosted bot: siphon-rtp sent $hosted_out packets to it. A socket \
that opens and carries no audio is exactly the failure this asserts against: $hosted_leg"

stop_fake_provider menu
[ -s "$work/provider-menu.json" ] || {
  compose logs --no-color voice-runtime | tail -n 60 >&2
  fail "the hosted bot never reached the organisation's AI provider at all"
}
provider_seen="$(cat "$work/provider-menu.json")"
# **Every request carried the key the organisation configured.** This is what makes "credentials reach the
# bot" proven rather than assumed: the provider was started expecting exactly this key and answers 401 to
# anything else, so a brief that carried no key, a stale key or somebody else's would show as a 401 here
# and as silence on the call.
jq -e --arg key "$provider_key" 'length > 0
  and all(.[]; .key_presented == $key and .answered != 401)' <<<"$provider_seen" >/dev/null ||
  fail "the organisation's own key did not reach its provider: $provider_seen"
# The model was asked, and asked with the operator's own instructions and the flow's own option list. The
# instructions are the prompt an operator writes, so a bot that ran on a default persona would show here.
jq -e '[.[] | select(.path == "/v1/chat/completions")] | length > 0
  and (.[0].model == "a-small-model")
  and (.[0].system | contains("whether this is about buying or about a problem"))
  and (.[0].system | contains("buying something new"))
  and (.[0].tools | index("choose_option") != null)' <<<"$provider_seen" >/dev/null ||
  fail "the language model was not asked with the block's instructions and options: $provider_seen"
# And the synthesiser was asked, with the voice the organisation set up, for the words the model chose.
jq -e '[.[] | select(.path == "/v1/audio/speech")] | length > 0
  and all(.[]; .voice == "alloy" and .model == "a-voice-model")' <<<"$provider_seen" >/dev/null ||
  fail "the voice the organisation set up was not the one used: $provider_seen"

fi
if step 2 "the hosted bot's report routes the call, and it is the report the flow acts on rather than the words"; then
record="$(call_record "$call_id")"
jq -e --arg flow "$hosted_voice_flow" '.final_code == 200 and .flow_id == $flow
  and .outcome.outcome == "hung_up" and .outcome.node == "chose-sales"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "sales"))' \
  <<<"$record" >/dev/null || fail "the hosted bot's call was kept as $record"
wait_for_logged siphon-pbx "the caller's audio is on its way to the voice bot" 1
printf '   (the caller sent %s packets and heard %s; the bot asked its provider %s times and the call left by %s)\n' \
  "$hosted_in" "$hosted_out" "$(jq -r 'length' <<<"$provider_seen")" \
  "$(jq -r '[.trace[] | select(.node == "ask" and .step == "left")][0].port' <<<"$record")"

fi
if step 2 "a hosted bot whose model names no option leaves by no-match, not by whichever port ran first"; then
# The other half of "the flow's option list decides, not the model". The provider is told to answer in
# words and call nothing, so the model has plenty to say and reports nothing: the deadline passes and the
# block takes its unavailable port rather than a port the conversation happened to be about.
#
# It is also the control for the step above: with a tool call the same flow reached `sales`, so that step
# did not pass because every hosted call reaches `sales`.
start_fake_provider provider-silent.json --no-tool-call --say "Certainly, sales can help with that."
silent_flow="$(publish_flow "$(jq -cn --arg bot "$hosted_bot" '{
  name: "Hosted menu with a short deadline",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550121"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask the caller whether this is about buying or about a problem, and report which.",
      max_secs: 5,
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
call_id="e2e-hosted-no-report-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5088 -mi "$stack_address" -mp 6088 \
  -s "+15550121" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call to the silent hosted bot did not complete"
}
stop_fake_provider silent
record="$(call_record "$call_id")"
jq -e --arg flow "$silent_flow" '.flow_id == $flow and .outcome.node == "no-bot"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "unavailable"))' \
  <<<"$record" >/dev/null ||
  fail "a hosted bot that reported nothing did not take the unavailable port: $record"
# It really talked: the model was asked and the synthesiser spoke, so this is a bot that said something and
# chose nothing rather than a bot that never ran.
jq -e '[.[] | select(.path == "/v1/chat/completions")] | length > 0' \
  <"$work/provider-silent.json" >/dev/null ||
  fail "the silent hosted bot never asked its model: $(cat "$work/provider-silent.json")"

fi
if step 2 "the local models are not in this image, and a bot asking for one says so instead of half-serving the call"; then
# **The honest half of the local-model story, live.** The models that run inside the runtime's own process
# are shipped and configurable and have never held a call on any host this project has. What is provable
# without one is the refusal: this image is built without them, so a bot whose voice is a local model is
# refused by name, the block takes its unavailable port, and nobody gets a call that sounds half-working.
#
# The positive control is the step above: the same bot with a configured voice reached `sales` on the same
# flow shape, so this does not pass because every hosted call fails.
local_bot="$(api_call POST /voice-bots "$(jq -cn \
  --arg model "$ai_model" --arg recogniser "$ai_recogniser" '{
    name: "Hosted assistant with a local voice", kind: "hosted",
    language_model: $model, speech_to_text: $recogniser, local_voice: "af_heart"
  }')" | jq -r .id)"
[ -n "$local_bot" ] && [ "$local_bot" != null ] || fail "a bot with a local voice was not created"
api_call GET "/voice-bots/$local_bot" | jq -e '
  (.roles | map(select(.role == "text_to_speech")) | .[0] |
    .is_local == true and .name == "af_heart" and (has("endpoint_host") | not)
    and (.sends | contains("leave this machine")))' >/dev/null ||
  fail "a local voice did not read back as one that sends nothing: $(api_call GET "/voice-bots/$local_bot")"
start_fake_provider provider-local.json --choose sales
local_flow="$(publish_flow "$(jq -cn --arg bot "$local_bot" '{
  name: "Hosted menu with a local voice",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550122"]}},
    {id: "ask", position: {x: 200, y: 0}, block: {type: "voice_menu", bot: $bot,
      instructions: "Ask the caller whether this is about buying or about a problem, and report which.",
      max_secs: 10,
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
call_id="e2e-hosted-local-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_quick_uac.xml -i "$stack_address" -p 5089 -mi "$stack_address" -mp 6089 \
  -s "+15550122" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call to the hosted bot with a local voice did not complete"
}
stop_fake_provider local
record="$(call_record "$call_id")"
jq -e --arg flow "$local_flow" '.flow_id == $flow and .outcome.node == "no-bot"
  and (.trace | any(.node == "ask" and .step == "left" and .port == "unavailable"))' \
  <<<"$record" >/dev/null ||
  fail "a bot asking for a model this image does not carry did not take the unavailable port: $record"
compose logs --no-color voice-runtime | grep -q "built without the models that run in its own process" ||
  fail "the runtime did not say why it could not serve a local model"
# And it refused before reaching the provider for anything, which is what "instead of half-serving" means.
[ ! -s "$work/provider-local.json" ] ||
  jq -e 'length == 0' <"$work/provider-local.json" >/dev/null ||
  fail "a call the runtime refused still reached the provider: $(cat "$work/provider-local.json")"
api_call DELETE "/voice-bots/$local_bot" >/dev/null 2>&1 || true
api_call DELETE "/flows/$local_flow" >/dev/null 2>&1 || true

fi
if step 2 "a model a hosted bot uses cannot be deleted out from under it, and one nothing uses can"; then
# The reference guard, with its control. A bot whose recogniser vanished would be a bot with nothing to
# hear the caller with, and the refusal names the bots rather than surfacing a constraint.
used="$(office_status_for DELETE "/ai/models/$ai_recogniser" "")"
[ "$used" = 409 ] || fail "deleting a recogniser a hosted bot uses answered $used, not 409"
api_call GET "/ai/models" | jq -e --arg id "$ai_recogniser" \
  '[.[] | select(.id == $id)] | length == 1' >/dev/null ||
  fail "the recogniser was removed despite the refusal"
# THE POSITIVE CONTROL: a model nothing names is deleted. So the refusal is about the reference.
spare_model="$(api_call POST /ai/models "$(jq -cn --arg provider "$ai_provider" '{
  name: "Spare recogniser", capability: "speech-to-text", provider_id: $provider, model: "whisper-1"
}')" | jq -r .id)"
spare_status="$(office_status_for DELETE "/ai/models/$spare_model" "")"
[ "$spare_status" = 204 ] ||
  fail "a model no bot uses answered $spare_status rather than being deleted"

fi
if step 1+23 "a phone registers with digest auth against the sip_credentials view; a wrong password is refused"; then
password_201="$(api_call POST /extensions/201/credential | jq -r .password)"
[ -n "$password_201" ] && [ "$password_201" != null ] || fail "no credential was issued for extension 201"
register_phone office.test 201 "$password_201" || {
  tail -n 40 "$work/sipp-register-201-5071.log" >&2
  fail "extension 201 did not register"
}
# The phone asked for an hour (Expires: 3600 in register_uac.xml); the 200 OK's Contact says what it was
# granted, which is the ceiling this run configured (the 300 s default is pinned by the render's unit test).
granted_201="$(awk '/^SIP\/2\.0 200/ { answer = 1 } answer && tolower($0) ~ /^(contact|m):/ && match($0, /expires=[0-9]+/) {
  print substr($0, RSTART + 8, RLENGTH - 8); exit }' "$work/register-trace-201-5071/messages.log")"
echo "extension 201 asked for 3600 s and was granted ${granted_201:-nothing}"
[ -n "$granted_201" ] && [ "$granted_201" -gt 0 ] &&
  [ "$granted_201" -le "$SIPHON_PBX_REGISTRATION_MAX_EXPIRES" ] || {
  cat "$work/register-trace-201-5071/messages.log" >&2
  fail "extension 201 was granted ${granted_201:-no} expires, not at most the configured $SIPHON_PBX_REGISTRATION_MAX_EXPIRES s"
}
if register_phone office.test 201 "not-the-password" 5s; then
  fail "a wrong password registered extension 201"
fi

fi
if step 1 "a changed credential is the one siphon-sip checks at once, with its cache on: a number deleted and created again, then a reset password"; then
# Each change is followed straight away by a REGISTER with the new password, with no wait in between, and
# then by the old password being refused. Every change comes after a REGISTER that succeeded with the old
# password, because that success is what filled siphon-sip's credential cache.
#
# The cache is ON here (the rendered length is read back below, and must be above zero), so the two halves
# prove different things. The new password registering is siphon-sip's re-read of a cached hash a digest
# failed against. The old password being refused is siphon-pbx's flush: a digest that MATCHES the cached
# hash is never re-read, so without the flush the old password would still register until the entry ran
# out. Each refusal has its 200 beside it, so a refusal cannot come from the phone not registering at all.
#
# The number is derived and kept afterwards rather than deleted: registrations are shared state for the run,
# and a later step that takes `max + 1` would otherwise inherit this one's binding.
rotate_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$rotate_extension" ] || fail "no numeric extension to derive a free one from"
rotate_issue() {
  local password
  password="$(api_call POST "/extensions/$rotate_extension/credential" | jq -r .password)"
  [ -n "$password" ] && [ "$password" != null ] || fail "no credential was issued for extension $rotate_extension"
  printf '%s' "$password"
}
rotate_registers() {
  register_phone office.test "$rotate_extension" "$1" 10s 5107 || {
    tail -n 40 "$work/sipp-register-$rotate_extension-5107.log" >&2
    fail "extension $rotate_extension did not register with $2"
  }
}
rotate_refuses() {
  if register_phone office.test "$rotate_extension" "$1" 5s 5107; then
    fail "extension $rotate_extension still registered with $2"
  fi
}
rotate_cache="$(compose run --rm --no-deps -T --entrypoint sh init-telephony \
  -c 'sed -n "/^auth:/,/^[a-z]/p" /siphon-sip/siphon.yaml' | sed -n 's/^ *cache_ttl_secs: *//p')" ||
  fail "siphon-sip's rendered configuration could not be read back"
[ -n "$rotate_cache" ] && [ "$rotate_cache" -gt 0 ] ||
  fail "siphon-sip's credential cache is not on (cache_ttl_secs '$rotate_cache'), so this step proves no flush"
rotate_flushes_before="$(logged siphon-pbx "siphon-sip dropped the cached credentials that changed")"
api_call POST /extensions "$(jq -cn --arg number "$rotate_extension" \
  '{number: $number, name: "Rotated", voicemail: false}')" >/dev/null
rotate_first="$(rotate_issue)"
rotate_registers "$rotate_first" "its first password"
rotate_delete_status="$(office_status_for DELETE "/extensions/$rotate_extension")"
[ "$rotate_delete_status" = 204 ] || fail "deleting extension $rotate_extension answered $rotate_delete_status"
api_call POST /extensions "$(jq -cn --arg number "$rotate_extension" \
  '{number: $number, name: "Rotated", voicemail: false}')" >/dev/null
rotate_second="$(rotate_issue)"
rotate_registers "$rotate_second" "the password of the extension created again under its number"
rotate_refuses "$rotate_first" "the password of the extension that was deleted"
rotate_third="$(rotate_issue)"
rotate_registers "$rotate_third" "the password it was just reset to"
rotate_refuses "$rotate_second" "the password it had before the reset"
# The two refusals above come AFTER the new password registered, so the cache already held the new hash and
# siphon-sip's re-read alone refuses the old one. The two below come FIRST, while the cache still holds the
# hash the old password matches: a matching digest is never re-read, so only the flush refuses them. Each has
# its positive control after it.
#
# A reset: the third password registers (so it is what is cached), a fourth is issued, and the third is
# refused at once while the fourth is taken.
rotate_registers "$rotate_third" "the password it was reset to, once more, so the cache holds it"
rotate_fourth="$(rotate_issue)"
rotate_refuses "$rotate_third" "the password the cache held when it was reset"
rotate_registers "$rotate_fourth" "the password it was reset to after that"
# A delete: the fourth password is cached, the extension goes, and the fourth is refused at once. Created
# again afterwards with a password of its own, which registers, so the number is left as it was.
rotate_delete_status="$(office_status_for DELETE "/extensions/$rotate_extension")"
[ "$rotate_delete_status" = 204 ] || fail "deleting extension $rotate_extension answered $rotate_delete_status"
rotate_refuses "$rotate_fourth" "the password the cache held when the extension was deleted"
api_call POST /extensions "$(jq -cn --arg number "$rotate_extension" \
  '{number: $number, name: "Rotated", voicemail: false}')" >/dev/null
rotate_fifth="$(rotate_issue)"
rotate_registers "$rotate_fifth" "the password of the extension created again after that"
# siphon-pbx says so for each flush it made of this node's siphon-sip, and none was answered "no cache".
rotate_flushes="$(( $(logged siphon-pbx "siphon-sip dropped the cached credentials that changed") - rotate_flushes_before ))"
[ "$rotate_flushes" -ge 1 ] ||
  fail "siphon-pbx never flushed siphon-sip's credential cache while the credentials changed"
[ "$(logged siphon-pbx "siphon-sip caches no credentials")" -eq 0 ] ||
  fail "siphon-sip answered that it caches no credentials, so nothing above exercised a flush"

fi
if step 1 "the phone's registration reaches siphon-pbx and shows for the organisation"; then
# siphon-sip reports the binding over the control plane as a numbered RegistrationChanged, which
# siphon-pbx applies asynchronously, so poll until the organisation's API shows extension 201 registered.
registered=""
for _ in $(seq 30); do
  registered="$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')"
  if [ "$registered" = true ]; then
    break
  fi
  sleep 0.5
done
[ "$registered" = true ] || fail "extension 201's registration did not reach siphon-pbx"
api_call GET /extensions/registrations |
  jq -e 'any(.[]; .number == "201" and (.contacts | length) >= 1)' >/dev/null ||
  fail "extension 201's registration reached siphon-pbx with no contact"

fi
if step 1 "registration state comes over the control plane: each binding names its node, the whole state is read again on reconnecting, and the old push route is gone"; then
# siphon-pbx read siphon-sip's whole registration state when it connected, which only an app subscribed to
# the class may: siphon-sip answers `forbidden` otherwise, and this line is never written.
[ "$(logged siphon-pbx "read every registration siphon-sip holds")" -ge 1 ] ||
  fail "siphon-pbx never read siphon-sip's registrations over the control plane"
psql_rows() {
  compose exec -T postgres psql -U siphon_pbx -d siphon_pbx -Atc "$1"
}
bound_nodes="$(psql_rows "SELECT DISTINCT node_id FROM extension_registrations WHERE number = '201'")"
[ "$bound_nodes" = "$SIPHON_PBX_NODE_ID" ] ||
  fail "extension 201's binding is not recorded as this node's ($SIPHON_PBX_NODE_ID): '$bound_nodes'"
# The script pushes nothing any more, and the routes it pushed to are gone: answered, with the very token the
# script holds, exactly as a path that was never a route is. The provisioning route beside them, read with
# the same token, is the positive control, so that answer is the routes and not a token or a listener that is
# not there.
rail_token="$(compose exec -T siphon-pbx cat /secrets/registration_token | tr -d '\r\n')"
[ -n "$rail_token" ] || fail "the stack has no registration token"
# Asked on siphon-pbx's internal listener (9109), where siphon-sip asks: the main listener answers every
# /internal path 404, which is checked right after. From inside siphon-pbx's container, with bash's own
# TCP redirection as metric() does, since the image carries no HTTP client and 9109 is published nowhere.
internal_status() { # <method> <body or empty> <path>: the status of one internal request carrying the token
  local body=""
  [ -n "$2" ] && body='{"aor":"sip:201@office.test","contacts":[]}'
  compose exec -T siphon-pbx bash -c \
    'exec 3<>/dev/tcp/"$1"/9109
     printf "%s %s HTTP/1.0\r\nHost: internal\r\nAuthorization: Bearer %s\r\nContent-Type: application/json\r\nContent-Length: %s\r\n\r\n%s" \
       "$2" "$3" "$4" "${#5}" "$5" >&3
     head -n 1 <&3' \
    internal "$stack_address" "$1" "$3" "$rail_token" "$body" | awk '{print $2}'
}
internal_get() { # <token or empty> <path>: the status of a GET to the internal listener, as siphon-sip sends it
  compose exec -T siphon-pbx bash -c \
    'exec 3<>/dev/tcp/"$1"/9109
     if [ -n "$3" ]; then
       printf "GET %s HTTP/1.0\r\nHost: internal\r\nAuthorization: Bearer %s\r\n\r\n" "$2" "$3" >&3
     else
       printf "GET %s HTTP/1.0\r\nHost: internal\r\n\r\n" "$2" >&3
     fi
     head -n 1 <&3' \
    internal "$stack_address" "$2" "$1" | awk '{print $2}'
}
never_status="$(internal_status POST body /internal/never-a-route)"
for gone_route in /internal/registrations /internal/trunk-registrations; do
  [ "$(internal_status POST body "$gone_route")" = "$never_status" ] ||
    fail "$gone_route is answered differently from a path that was never a route: it is still served"
done
[ "$(internal_status GET "" /internal/gateways)" = 200 ] ||
  fail "the internal provisioning route did not answer with the token, so the 404 above proves nothing"
# And the main listener, the one the stack publishes, does not serve it, with the same token.
main_status="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --header "authorization: Bearer $rail_token" "http://$stack_address:$port/internal/gateways")"
[ "$main_status" = 404 ] ||
  fail "siphon-pbx's published main listener answered /internal/gateways $main_status, not 404"
# Take this node's copy away behind its back and restart siphon-pbx while siphon-sip, and the phone's
# binding in its registrar, carry on. Nothing re-registers, so 201 is listed again only if siphon-pbx read
# the whole state over the control plane when it connected. Checked absent first, so the deletion is real.
psql_rows "DELETE FROM extension_registrations" >/dev/null
[ "$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')" = false ] ||
  fail "extension 201 was still listed after its rows were deleted"
whole_reads="$(logged siphon-pbx "read every registration siphon-sip holds")"
compose restart siphon-pbx >/dev/null
wait_until_connected
wait_for_logged siphon-pbx "read every registration siphon-sip holds" $((whole_reads + 1))
reread=""
for _ in $(seq 30); do
  reread="$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')"
  [ "$reread" = true ] && break
  sleep 0.5
done
[ "$reread" = true ] || fail "after reconnecting, siphon-pbx did not read 201's binding back from siphon-sip"

fi
if step 1 "the operator console's System view reads the rendered admin API, and it is the rendered file that says so"; then
# Read the block back off the volume siphon-sip actually loads, rather than trusting the renderer's own
# tests: the file is written by init-telephony into a volume only siphon-sip mounts, so the only honest
# check is to open the file that is there. The siphon-sip image has no shell, so siphon-pbx's image reads
# the volume instead — it is the same one init-telephony writes with.
rendered_admin="$(compose run --rm --no-deps -T --entrypoint sh init-telephony \
  -c 'sed -n "/^admin:/,/^[a-z]/p" /siphon-sip/siphon.yaml')" ||
  fail "siphon-sip's rendered configuration could not be read back"
printf '%s\n' "$rendered_admin" >"$work/rendered-admin.yaml"
grep -q "listen: $stack_address:9093" <<<"$rendered_admin" ||
  fail "the rendered admin block does not listen where siphon-pbx looks: $rendered_admin"
# The one field whose absence would leave every read open. It defaults to false upstream, so a token
# without it gates the DELETEs alone and hands the registration list to anything in the namespace.
grep -q 'protect_reads: true' <<<"$rendered_admin" ||
  fail "the rendered admin block does not protect its reads: $rendered_admin"
grep -qE '^\s+enabled: true' <<<"$rendered_admin" ||
  fail "the rendered admin block does not enable the log tail: $rendered_admin"
# siphon-sip's own dashboard stays off: the release image is built with the `ui` feature, so this is a real
# decision rather than a default. Read into a variable rather than piped into `grep -q`, for the SIGPIPE
# reason spelled out below.
rendered_ui="$(grep -A 1 '^  ui:' <<<"$rendered_admin")"
grep -q 'enabled: false' <<<"$rendered_ui" ||
  fail "siphon-sip's own dashboard is not turned off: $rendered_admin"
# And the token is a literal, never a `${VAR}`: an unset variable expands to the empty string there, and
# siphon-sip treats an empty token as no authentication at all.
if grep -q '\${' <<<"$rendered_admin"; then
  fail "the rendered admin block expands an environment variable: $rendered_admin"
fi

# siphon-sip says it started the tail, which it refuses to do without a token — so these two lines are
# proof the token reached it, not merely that the field was written. Counted with `logged` rather than
# matched with `grep -q`: that closes the pipe as soon as it matches, the producer dies of SIGPIPE, and
# `set -o pipefail` then fails the check at exactly the moment it should have passed.
[ "$(logged siphon-sip 'admin log tail enabled')" -ge 1 ] ||
  fail "siphon-sip did not enable its log tail; it refuses to without admin.auth.token"
# And it bound the listener. An admin.listen siphon-sip cannot parse makes it log and start nothing while
# the rest of the process comes up healthy, so this is the line that separates a working admin API from a
# System view that is blank for a reason nobody can see.
[ "$(logged siphon-sip 'Admin API listening')" -ge 1 ] ||
  fail "siphon-sip started no admin listener"

# protect_reads, proven on the wire rather than read off the file: an unauthenticated GET of a read route
# is refused. siphon-pbx's own
# image carries no HTTP client, so the python image the rest of this script already uses does the asking.
# admin_probe <method> <path> [bearer token]: the status siphon-sip's admin API answers with.
admin_probe() {
  docker run --rm $(sipp_network) \
    --volume "$here/admin_probe.py:/admin_probe.py:ro" "$python_image" \
    python3 /admin_probe.py "http://$stack_address:9093" "$1" "$2" "${3:-}"
}
unauthenticated="$(admin_probe GET /admin/registrations)"
[ "$unauthenticated" = 401 ] ||
  fail "siphon-sip's admin API answered $unauthenticated to an unauthenticated read; protect_reads is not in effect"
# The positive control on the same path: with the token it is 200. Without this the 401 above would pass
# just as well if the admin API were not running, or if the path did not exist.
admin_token="$(compose run --rm --no-deps -T --entrypoint sh init-telephony -c 'cat /secrets/admin_token' | tr -d '\r\n ')"
[ -n "$admin_token" ] || fail "init-secrets created no admin token"
authenticated="$(admin_probe GET /admin/registrations "$admin_token")"
[ "$authenticated" = 200 ] ||
  fail "siphon-sip's admin API answered $authenticated to a read carrying the token"

fi
if step 1 "the System view reports each component's real state, and says so where a component has nothing to report"; then
sip_system="$(operator_call GET /operator/system/sip)"
jq -e '.health.configured == true and .health.value.status == "ok"' <<<"$sip_system" >/dev/null ||
  fail "siphon-sip's health did not come back: $sip_system"
jq -e '.draining.value == false' <<<"$sip_system" >/dev/null ||
  fail "siphon-sip reports itself draining: $sip_system"
# The curated snapshot, with its nulls intact. `version` is siphon-sip's own, which is the one value that
# proves this came from the running image rather than from anything siphon-pbx holds.
jq -e '.metrics.value.version | type == "string"' <<<"$sip_system" >/dev/null ||
  fail "siphon-sip's metrics did not come back: $sip_system"
# An unconfigured subsystem is null and not zero. This deployment runs no Diameter, so that key is the
# one to read: a zero here would be indistinguishable from a configured and idle subsystem.
jq -e '.metrics.value.diameter == null' <<<"$sip_system" >/dev/null ||
  fail "an unconfigured subsystem is not null: $sip_system"
# And a subsystem this deployment DOES run is an object rather than null, which is what shows the null
# above is the subsystem being absent and not every key being dropped.
jq -e '.metrics.value.control | type == "object"' <<<"$sip_system" >/dev/null ||
  fail "the control plane is not reported although it is configured: $sip_system"
jq -e '.metrics.value.sip.dialogs_active | type == "number"' <<<"$sip_system" >/dev/null ||
  fail "siphon-sip reports no dialog count: $sip_system"

media_system="$(operator_call GET /operator/system/media)"
jq -e '.state.configured == true and .state.value.alive == true' <<<"$media_system" >/dev/null ||
  fail "the media engine's state did not come back: $media_system"
jq -e '.state.value.ready == true and .state.value.draining == false' <<<"$media_system" >/dev/null ||
  fail "the media engine is not ready: $media_system"
jq -e '.state.value.series["siphon_rtp_sessions"] | type == "number"' <<<"$media_system" >/dev/null ||
  fail "the media engine reports no session gauge: $media_system"
# The engine emits no packet counter and no port-window gauge at all, so the API says so rather than any
# tile drawing a zero. Asserted live, because the tempting mistake is to read the WS-tee frame counters as
# packets: those are zero on every call that has no bot attached.
jq -e '.no_packet_counters == true and .no_log_surface == true' <<<"$media_system" >/dev/null ||
  fail "the media engine's gaps are not reported: $media_system"
jq -e '[.state.value.series | keys[] | select(test("packet|port"))] | length == 0' <<<"$media_system" >/dev/null ||
  fail "the media engine emitted something packet-shaped after all: $media_system"

pbx_system="$(operator_call GET /operator/system/pbx)"
jq -e '.instances.value | length >= 1' <<<"$pbx_system" >/dev/null ||
  fail "siphon-pbx reports none of its own instances: $pbx_system"
jq -e '.live_calls.configured == true and .live_calls.connected == true' <<<"$pbx_system" >/dev/null ||
  fail "siphon-pbx does not report itself connected to the control plane: $pbx_system"
jq -e '.counts.value.schema_version == .schema_version' <<<"$pbx_system" >/dev/null ||
  fail "the schema siphon-pbx expects and the one in the database disagree: $pbx_system"

fi
if step 1 "the node siphon-pbx runs as is the identity siphon-sip claims, and that node leads"; then
# Read off the volume siphon-sip loads, like the admin block above: the renderer's own tests cannot show the
# variable crossed from the compose file into init-telephony.
rendered_server="$(compose run --rm --no-deps -T --entrypoint sh init-telephony \
  -c 'sed -n "/^server:/,/^[a-z]/p" /siphon-sip/siphon.yaml')" ||
  fail "siphon-sip's rendered configuration could not be read back"
grep -qx "  instance_id: $SIPHON_PBX_NODE_ID" <<<"$rendered_server" ||
  fail "siphon-sip is not rendered with the node id as its instance_id: $rendered_server"
# Exactly one live process leads, and it is this node. Polled, because a siphon-pbx restarted by an earlier
# step claims the lease at its start only if its predecessor deregistered; otherwise at its next beat.
leader_seen=""
for _ in $(seq 1 30); do
  pbx_system="$(operator_call GET /operator/system/pbx)"
  leaders="$(jq -c --arg node "$SIPHON_PBX_NODE_ID" \
    '[.instances.value[] | select(.leader)] | {count: length, ours: ([.[] | select(.node_id == $node)] | length)}' \
    <<<"$pbx_system")"
  if [ "$leaders" = '{"count":1,"ours":1}' ]; then
    leader_seen=1
    break
  fi
  sleep 1
done
[ -n "$leader_seen" ] ||
  fail "this node does not hold the leader lease alone (leaders: $leaders): $pbx_system"

fi
if step 1 "siphon-sip's retained log and siphon-pbx's own both reach the console, filtered"; then
sip_log="$(operator_call GET /operator/system/sip/log)"
jq -e '.records.configured == true and (.records.value.records | type == "array")' <<<"$sip_log" >/dev/null ||
  fail "siphon-sip's log did not come back: $sip_log"
# **It holds more than warnings now, and that is the whole of what `retain_level: info` buys.** Until
# siphon-sip 1.12.0 this ring was WARN-and-above with no way to widen it, so a call that went perfectly left
# nothing behind at all. A node this far into the run has certainly logged at info — the handover of every
# call in it is an info line.
jq -e 'any(.records.value.records[]; .level == "INFO")' <<<"$sip_log" >/dev/null ||
  fail "siphon-sip's log holds nothing at info, so retain_level did not reach it: $sip_log"
# And it says which level it kept, which is what makes an EMPTY answer readable rather than ambiguous: there
# is nothing at that level, as against nothing having been retained at all.
jq -e '.records.value.retained_level == "INFO"' <<<"$sip_log" >/dev/null ||
  fail "siphon-sip did not report the level it retained: $sip_log"
# The ceiling is both rings, and the count it reports is its own rather than the length of the page.
jq -e '.capacity == 4608 and (.records.value.retained | type == "number")' <<<"$sip_log" >/dev/null ||
  fail "siphon-sip's log is not described as the rings it is: $sip_log"
jq -e '(.records.value.records | length) <= 512' <<<"$sip_log" >/dev/null ||
  fail "siphon-pbx handed on more of siphon-sip's log than one page: $sip_log"
# The filter reaches siphon-sip, so the warnings can still be read on their own — without this the info
# lines above would be a regression rather than a feature, because a busy node's warnings would sit under
# them with no way to isolate them.
sip_warnings="$(operator_call GET '/operator/system/sip/log?level=warn')"
jq -e '[.records.value.records[] | select(.level != "WARN" and .level != "ERROR")] | length == 0' \
  <<<"$sip_warnings" >/dev/null ||
  fail "a level filter on siphon-sip's log let an info record through: $sip_warnings"
# The positive control for that: the same request unfiltered still has the info lines, so the filter selected
# rather than emptied, and there was something for it to exclude.
jq -e 'any(.records.value.records[]; .level == "INFO")' \
  <<<"$(operator_call GET /operator/system/sip/log)" >/dev/null ||
  fail "filtering siphon-sip's log consumed the records it filtered out"
# A warning really is in there, so "no info records" above is a filter working and not an empty ring: this
# stack logs the TLS-certificate warning at start-up, every run.
jq -e 'any(.records.value.records[]; .level == "WARN" or .level == "ERROR")' <<<"$sip_warnings" >/dev/null ||
  fail "siphon-sip's filtered log is empty, so the filter proves nothing: $sip_warnings"

pbx_log="$(operator_call GET /operator/system/pbx/log)"
# This process has certainly logged at `info` by now: it printed its setup link and its handshake.
jq -e '.records | length >= 1' <<<"$pbx_log" >/dev/null ||
  fail "siphon-pbx's own log ring is empty: $pbx_log"
jq -e 'any(.records[]; .level == "INFO")' <<<"$pbx_log" >/dev/null ||
  fail "siphon-pbx's own ring holds no info record, so it is not carrying more than warnings: $pbx_log"
# Bounded by construction, and it says what the bound is rather than leaving a reader to guess.
jq -e '.capacity == 500 and (.records | length) <= 500' <<<"$pbx_log" >/dev/null ||
  fail "siphon-pbx's log ring is not bounded: $pbx_log"
# Filtered on the way out, so asking for warnings cannot lose the rest.
jq -e '[.records[] | select(.level == "INFO")] | length == 0' \
  <<<"$(operator_call GET '/operator/system/pbx/log?level=warn')" >/dev/null ||
  fail "a level filter let an info record through"
jq -e 'any(.records[]; .level == "INFO")' <<<"$(operator_call GET /operator/system/pbx/log)" >/dev/null ||
  fail "filtering the log consumed the records it filtered out"

fi
if step 1 "a phone stays registered across a siphon-sip restart: the registrar is kept in the stack's own Valkey"; then
# 201 registers afresh, so its binding is well inside its granted interval whatever ran before, and nothing
# registers it again after this: SIPp has exited.
register_phone office.test 201 "$password_201" || fail "extension 201 did not register before the restart"
# The binding is in the stack's Valkey, under this node's prefix, read with the password init-secrets made.
valkey_keys="$(compose exec -T valkey sh -c 'REDISCLI_AUTH="$(cat /secrets/valkey_password)" \
  valkey-cli -h "$VALKEY_LISTEN_ADDRESS" -p "$VALKEY_LISTEN_PORT" --scan --pattern "siphon:reg:*"')"
grep -q "siphon:reg:$SIPHON_PBX_NODE_ID:.*201" <<<"$valkey_keys" ||
  fail "extension 201's binding is not in the stack's Valkey under this node's prefix: $valkey_keys"
# Take siphon-pbx's copy away, then restart siphon-sip the way a crash or an upgrade would. 201 is listed
# again only if siphon-sip came back holding it and siphon-pbx read it on reconnecting: an in-memory
# registrar comes back empty. Checked absent first, so the deletion is real; the step above is the positive
# control that the same re-read finds a binding siphon-sip still holds.
compose exec -T postgres psql -U siphon_pbx -d siphon_pbx -Atc "DELETE FROM extension_registrations" >/dev/null
[ "$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')" = false ] ||
  fail "extension 201 was still listed after its rows were deleted"
handshakes="$(logged siphon-pbx "control: handshake complete")"
whole_reads="$(logged siphon-pbx "read every registration siphon-sip holds")"
restores="$(logged siphon-sip "restored contacts from Redis backend")"
docker restart "$(compose ps --quiet siphon-sip)" >/dev/null
# siphon-sip's own word that it read the bindings back from the store as it started.
wait_for_logged siphon-sip "restored contacts from Redis backend" $((restores + 1))
wait_for_logged siphon-pbx "control: handshake complete" $((handshakes + 1))
wait_for_logged siphon-pbx "read every registration siphon-sip holds" $((whole_reads + 1))
kept=""
for _ in $(seq 30); do
  kept="$(api_call GET /extensions/registrations | jq -r 'any(.[]; .number == "201")')"
  [ "$kept" = true ] && break
  sleep 0.5
done
[ "$kept" = true ] || fail "extension 201 was not registered after siphon-sip restarted: its registrar forgot it"

fi
if step 1 "a ringing call is listed with the leg it is ringing, and an operator ends it from the console"; then
# The one thing a list of live calls is for, and the one thing `dial` never reports: which leg is being rung
# and what it answered. Exercised on a real ringing call rather than asserted about a shape, because a panel
# that renders a field nothing has ever produced is the shape this repository keeps being bitten by.
#
# Extension 201 is registered (the step above) and nothing is answering for it, so a call to the reception
# number rings for the flow's 20 s and gives a window with a live call in it. The call is then ended through
# siphon-pbx's own endpoint, so the teardown is proven on a call that exists rather than on a 404.
sed 's/EXPECTED_STATUS/603/' "$here/invite_final_uac.xml" >"$work/scenarios/invite_ringing.xml"
ringing_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_ringing.xml -i "$stack_address" -p 5079 -s "+15550101" \
  -cid_str "e2e-live-$run" -m 1 -timeout 40s -timeout_error "$stack_address:5060")"

live_call=""
for _ in $(seq 60); do
  live_call="$(operator_call GET /operator/system/calls |
    jq -c --arg id "e2e-live-$run" 'first(.value[] | select(.call_id == $id)) // empty')"
  # Wait for the branch as well as the call: the call appears the moment it is handed over, and the leg
  # only once the flow has reached the ring block, so asserting on the call alone would race.
  if [ -n "$live_call" ] && [ "$(jq '.branches | length' <<<"$live_call")" -ge 1 ]; then
    break
  fi
  sleep 0.5
done
[ -n "$live_call" ] || fail "the ringing call is not in siphon-sip's live call list"
printf '   (%s)\n' "$(jq -c '{state, a_party, b_party, branches}' <<<"$live_call")"
jq -e '.branches | length >= 1' <<<"$live_call" >/dev/null ||
  fail "the ringing call carries no branch: $live_call"
# The branch names the extension being rung, which is the whole of the ring-group diagnosis.
jq -e '.branches[0].target | test("201")' <<<"$live_call" >/dev/null ||
  fail "the branch does not name the extension it is ringing: $live_call"
# `code` is null while the branch has not ended. It is not a code that is missing, and a view that drew it
# as a failure would report every ringing leg as failed.
jq -e '.branches[0].code == null' <<<"$live_call" >/dev/null ||
  fail "a branch that has not ended carries a status code: $live_call"
jq -e '.branches[0].status | test("trying|ringing")' <<<"$live_call" >/dev/null ||
  fail "the branch is not trying or ringing: $live_call"
# Not answered yet, so there is no talk time. Null rather than zero, for the same reason.
jq -e '.talk_secs == null and (.state | test("calling|ringing"))' <<<"$live_call" >/dev/null ||
  fail "a call that is still ringing reports itself answered: $live_call"

ended="$(operator_call POST /operator/system/calls/hangup \
  "$(jq -cn --arg id "e2e-live-$run" '{call_id: $id}')")"
jq -e --arg id "e2e-live-$run" '.outcome == "call_ended" and .call_id == $id' <<<"$ended" >/dev/null ||
  fail "the call was not ended: $ended"
# The side effect, not the answer: the caller really got a final response and the call really left the list.
# An endpoint that answered this and tore nothing down is the stub shape.
if ! docker wait "$ringing_container" | grep -q '^0$'; then
  docker logs "$ringing_container" 2>&1 | tail -n 30 >&2
  fail "the caller did not get the 603 the teardown sends"
fi
docker rm --force "$ringing_container" >/dev/null 2>&1 || true
ringing_container=""
gone=""
for _ in $(seq 40); do
  gone="$(operator_call GET /operator/system/calls |
    jq -r --arg id "e2e-live-$run" 'all(.value[]; .call_id != $id)')"
  [ "$gone" = true ] && break
  sleep 0.5
done
[ "$gone" = true ] || fail "the call is still listed after it was ended"
# And ending it again says siphon-sip's own reason rather than claiming success a second time.
again="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --cookie "$operator_cookies" --resolve "pbx.test:$port:$stack_address" \
  --request POST --header 'x-requested-with: siphon-pbx' --header 'content-type: application/json' \
  --data "$(jq -cn --arg id "e2e-live-$run" '{call_id: $id}')" \
  "http://pbx.test:$port/api/v1/operator/system/calls/hangup")"
[ "$again" = 404 ] || fail "ending a call that is over answered $again"

fi
if step 1+2 "the registration extension 201 holds is listed through siphon-sip, and an operator can drop it"; then
listed_aor="$(operator_call GET /operator/system/registrations |
  jq -r 'first(.value[] | select(.aor | test("201")) | .aor) // empty')"
[ -n "$listed_aor" ] || fail "extension 201's binding is not in siphon-sip's registration list"
# Take the address of record verbatim from the list: it is siphon-sip's own normalised key, and the drop
# route matches on that.
dropped="$(operator_call DELETE /operator/system/registrations \
  "$(jq -cn --arg aor "$listed_aor" '{aor: $aor}')")"
jq -e '.outcome == "registration_dropped"' <<<"$dropped" >/dev/null ||
  fail "the registration was not dropped: $dropped"
# Gone from siphon-sip, which is the side effect rather than the answer: an endpoint that returned this
# and removed nothing would be the stub shape.
operator_call GET /operator/system/registrations |
  jq -e --arg aor "$listed_aor" 'all(.value[]; .aor != $aor)' >/dev/null ||
  fail "the binding is still registered after it was dropped"
# Dropping it again says siphon-sip's own reason, with its own status, rather than claiming success.
again="$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --cookie "$operator_cookies" --resolve "pbx.test:$port:$stack_address" \
  --request DELETE --header 'x-requested-with: siphon-pbx' --header 'content-type: application/json' \
  --data "$(jq -cn --arg aor "$listed_aor" '{aor: $aor}')" \
  "http://pbx.test:$port/api/v1/operator/system/registrations")"
[ "$again" = 404 ] || fail "dropping a binding nobody holds answered $again"

fi
if step 1 "the three actions are the only ones, and nothing in the console can drain siphon-sip"; then
# siphon-sip really serves POST and DELETE /admin/drain: a drain stops it admitting new calls, which is
# every inbound call for as long as nobody notices. Proven reachable with the token here, so that the
# absence from siphon-pbx's own surface below is a decision and not an accident of the API being smaller
# than it looks. Read with GET, which that route does not serve, so nothing is drained: a 405 is the
# route answering.
drain_direct="$(admin_probe GET /admin/drain "$admin_token")"
[ "$drain_direct" = 405 ] ||
  fail "siphon-sip's drain route answered $drain_direct to a GET; the premise of the next check has changed"
# And siphon-pbx offers no path that reaches it, under any spelling.
for path in /operator/system/drain /operator/system/sip/drain /operator/system/script/reload \
  /operator/system/gateways/refresh; do
  status="$(operator_status "$path")"
  [ "$status" = 404 ] || fail "siphon-pbx serves $path, answering $status"
done
# The positive control for those four: the three actions the view does offer are NOT 404 for the operator,
# so the 404s above are routes that do not exist rather than the operator being refused everything.
for path in /operator/system/registrations /operator/system/bans /operator/system/calls; do
  status="$(operator_status "$path")"
  [ "$status" = 200 ] || fail "$path answered $status for the operator"
done
# Nothing above drained siphon-sip, read from siphon-sip rather than assumed.
jq -e '.draining.value == false' <<<"$(operator_call GET /operator/system/sip)" >/dev/null ||
  fail "siphon-sip is draining after the System view was exercised"

fi
if step 1 "a graph comes from Prometheus, and a series nobody defined is refused"; then
window="$(operator_call GET '/operator/system/series/calls_started?hours=1')"
jq -e '.configured == true and (.value.points | type == "array")' <<<"$window" >/dev/null ||
  fail "a graph did not come back from Prometheus: $window"
jq -e '.value.series == "calls_started" and .value.step_secs >= 15' <<<"$window" >/dev/null ||
  fail "the graph does not describe itself: $window"
refused="$(operator_status '/operator/system/series/up')"
[ "$refused" = 422 ] || fail "a series nobody defined answered $refused"

fi
if step 2+13 "a call out from a phone behind NAT: its media arrives from an address its SDP never named, and the relay carries it both ways"; then
# The one property no other scenario here has, and the whole of a week's one-way audio: the caller's
# media arrives from a source address its own SDP does not name. A desk phone signals its LAN address in
# `c=` and sends from its NAT's public binding; a call out anchors the caller's leg as well as the
# carrier's, so gating the caller on the address it signalled refuses every packet it sends and the
# called party hears silence for the whole call, with the SIP ladder and the call record both healthy.
# Asserted on the engine's own per-leg counters, which is the only place it shows.
grep -q 'c=IN IP4 192\.0\.2\.50' "$here/invite_out_nat_uac.xml" ||
  fail "invite_out_nat_uac.xml no longer signals an address it does not send from, so this step proves nothing"
# A call out is tied to the phone that placed it by the source its binding was registered from, so the
# phone registers from the very port it is about to call from, and that binding has to reach siphon-pbx
# before the INVITE does or the caller is a stranger and the call is refused.
register_phone office.test 201 "$password_201" 30s 5075 || {
  tail -n 40 "$work/sipp-register-201-5075.log" >&2
  fail "extension 201 did not register from the port it calls out from"
}
registered_source=""
for _ in $(seq 40); do
  registered_source="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "201") | .contacts[] | .source // empty |
      select(test(":5075;"))] | first // empty')"
  if [ -n "$registered_source" ]; then
    break
  fi
  sleep 0.5
done
[ -n "$registered_source" ] ||
  fail "extension 201's binding from port 5075 never reached siphon-pbx with a source, so no call out can \
be tied to the phone placing it"
api_call PUT /organisation/dialling-plan \
  '{"plan":{"country_code":"1","national_prefix":"1","international_prefix":"011"}}' >/dev/null
carrier_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" '{
  name: "Loopback carrier",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  source_networks: [$host]
}')" | jq -r .id)"
[ -n "$carrier_trunk" ] && [ "$carrier_trunk" != null ] || fail "the loopback carrier trunk was not created"

fi
if step 2+13 "the same unclaimed number, now that a trunk is configured at its source: 404 comes back"; then
# The trunk above declares this run's own address as a source network, so every call in this stack comes from a
# configured peer. The identical INVITE that was dropped at the top of this run must be refused properly
# now: a carrier offering a number we do not host needs the 404, or it retries and then marks us down.
# This is the same assertion the drop step makes, with only the relationship changed.
call_id="e2e-404-known-peer-$run@example.invalid"
place_call +15550199 404 "$call_id"
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 404"))'
[ "$(metric 'siphon_pbx_call_final_responses_total{code="404"}')" != 0 ] ||
  fail "the 404 to a configured peer was not counted as a response"
# The dial out's four ports are all optional: a carrier's answer is final, so an unconnected port relays
# it rather than asking the flow to decide. The ring is long enough that the caller is what ends the call.
outbound_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out over the loopback carrier",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
cp "$here/carrier_uas.xml" "$work/scenarios/carrier_uas.xml"
cp "$here/invite_out_nat_uac.xml" "$work/scenarios/invite_out_nat_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
# The carrier has to be listening before the INVITE reaches it. Not --rm: its log is read afterwards and a
# container that removes itself races that.
#
# `-m 10` rather than 1, because siphon-sip health-probes a gateway with an OPTIONS on the same port and
# SIPp's default is to abort that call instance rather than answer it (its `-nd` help lists the rule). The
# probe is left unanswered deliberately: a dial names its own next hop, so the probe's result changes
# nothing about where the INVITE goes, and this step is about the media. The allowance is only so a probe
# does not use up the one call the carrier is here for. Its exit code is meaningless after that, and is not
# read — the caller getting its 200 is what proves the carrier answered, and the far leg's counters below
# prove which socket it answered from.
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 \
  -m 10 -timeout 120s)"
call_id="e2e-out-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550188 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$carrier_container" >"$work/sipp-carrier.log" 2>&1 || true
  tail -n 40 "$work/sipp-carrier.log" >&2
  fail "the call out from a phone behind NAT did not complete"
fi
docker logs "$carrier_container" >"$work/sipp-carrier.log" 2>&1 || true
# The engine's per-leg summary for this call, from the log it wrote after the call started. A bridged
# call is the only shape with two legs, so `leg="far"` names it; everything before it here is a single
# anchored leg.
call_legs=""
for _ in $(seq 30); do
  call_legs="$(engine_log | tail -n +"$((engine_lines_before + 1))" | grep -E 'leg="(near|far)"' || true)"
  if printf '%s\n' "$call_legs" | grep -q 'leg="far"'; then
    break
  fi
  sleep 1
done
printf '%s\n' "$call_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the call out: $call_legs"
leg_field() { printf '%s\n' "$call_legs" | grep "leg=\"$1\"" | grep -o "$2=[0-9]\+" | cut -d= -f2 | tail -n 1; }
near_in="$(leg_field near packets_in)"
near_dropped="$(leg_field near packets_dropped)"
far_in="$(leg_field far packets_in)"
far_out="$(leg_field far packets_out)"
[ -n "$near_in" ] && [ -n "$near_dropped" ] && [ -n "$far_in" ] && [ -n "$far_out" ] ||
  fail "siphon-rtp's per-leg summary is missing the counters this step reads: $call_legs"
# The far leg is the SIPp carrier's own media socket, so the call this step reads is the call it placed.
# The carrier was started on this run's address, so that is the address to expect; its dots are escaped
# because this is a regular expression, where an unescaped one matches any character.
printf '%s\n' "$call_legs" | grep 'leg="far"' | grep -q "remote=${stack_address//./\\.}:6090" ||
  fail "the far leg of the call out is not the carrier's media socket: $call_legs"
[ "$far_in" -gt 0 ] ||
  fail "the carrier sent no media, so the reverse direction proves nothing: $call_legs"
# Without the caller's media there is nothing for the counters below to mean.
[ "$near_in" -gt 0 ] ||
  fail "no media from the caller reached the relay at all, so this step proves nothing: $call_legs"
[ "$near_dropped" = 0 ] ||
  fail "the relay refused $near_dropped of the caller's $near_in packets: a call out gates the caller's \
own leg too, and a phone behind NAT sends from an address its SDP does not name"
[ "$far_out" -gt 0 ] ||
  fail "the relay forwarded none of the caller's media to the carrier: $call_legs"
printf '   (caller sent %s, refused %s; carrier received %s, sent %s)\n' \
  "$near_in" "$near_dropped" "$far_out" "$far_in"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
# The record names the trunk the call left through, which is what a call detail record is priced by.
jq -e --arg flow "$outbound_flow" --arg trunk "$carrier_trunk" \
  '.flow_id == $flow and .dialled_number == "+15550188" and .trunk_id == $trunk' \
  <<<"$record" >/dev/null || fail "the call out was kept as $record"

fi
if step 2 "the default outbound flow a flows:write token applies places a phone's call out over the outbound trunk"; then
# A provisioning system gives an organisation its outbound flow with an operator token and never names a trunk:
# the flow dials over every trunk of the organisation that carries calls out, which here is the loopback carrier
# alone (every other trunk this run has made so far is inbound). The call proves what a 201 cannot: the flow was
# published and made the organisation's outbound flow, and its dial out found the trunk at call time.
#
# The office already has an outbound flow of its own, so the first request must leave it alone and say which it
# is: that is the 409 a provisioning system treats as done. Only with the office's choice unset is a flow made.
outbound_token="$(provisioning_token default-outbound flows:write)"
[[ "$outbound_token" == spbx_op_* ]] || fail "the flows:write token was not issued"
outbound_office="$(operator_call GET /operator/organisations |
  jq -r '.[] | select(.hostnames | index("office.test")) | .id')"
outbound_path="/operator/organisations/$outbound_office/default-outbound-flow"
kept="$(token_call "$outbound_token" POST "$outbound_path" '{}')"
[ "$(tail -n 1 <<<"$kept")" = 409 ] || fail "the default outbound flow replaced the office's own: $kept"
head -n -1 <<<"$kept" | jq -e --arg flow "$outbound_flow" '.error.code == "flow_exists" and .error.flow_id == $flow' \
  >/dev/null || fail "the refusal did not name the office's own outbound flow: $kept"
api_call PUT /organisation/outbound-flow '{"flow_id": null}' >/dev/null
made="$(token_call "$outbound_token" POST "$outbound_path" '{}')"
[ "$(tail -n 1 <<<"$made")" = 201 ] || fail "the default outbound flow was not made: $made"
default_outbound="$(head -n -1 <<<"$made" | jq -r .flow_id)"
api_call GET /organisation/outbound-flow | jq -e --arg flow "$default_outbound" '.flow_id == $flow' >/dev/null ||
  fail "the default outbound flow is not the office's outbound flow: $(api_call GET /organisation/outbound-flow)"
api_call GET "/flows/$default_outbound" |
  jq -e '[.draft.nodes[].block | select(.type == "dial_out")] | length == 1 and
    (.[0].every_outbound_trunk == true) and (.[0].trunks == [])' >/dev/null ||
  fail "the default outbound flow names a trunk: $(api_call GET "/flows/$default_outbound")"
mkdir -p "$work/default-outbound-carrier"
rm -f "$work"/default-outbound-carrier/carrier_uas_*_messages.log
cp "$here/carrier_uas.xml" "$work/default-outbound-carrier/carrier_uas.xml"
# `-m 10` for the reason the first call out gives: siphon-sip probes a gateway with an OPTIONS on this port.
# The scenarios are mounted because carrier_uas.xml plays /scenarios/voicemail.pcap: without it SIPp exits
# at start-up and nothing answers on this port.
default_outbound_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/default-outbound-carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-default-outbound-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550188 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$default_outbound_carrier" 2>&1 | tail -n 40 >&2 || true
  docker rm --force "$default_outbound_carrier" >/dev/null 2>&1 || true
  fail "the call out through the default outbound flow did not complete"
fi
docker rm --force "$default_outbound_carrier" >/dev/null 2>&1 || true
default_outbound_received="$(cat "$work"/default-outbound-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
grep -qE '^INVITE sip:\+15550188@' <<<"$default_outbound_received" ||
  fail "the carrier never received the call out through the default outbound flow: $default_outbound_received"
call_record "$call_id" | jq -e --arg flow "$default_outbound" '.flow_id == $flow' >/dev/null ||
  fail "the call out did not run the default outbound flow: $(call_record "$call_id")"
# Back to the office's own flow for the scenarios that follow, and the made one removed.
api_call PUT /organisation/outbound-flow "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
api_call DELETE "/flows/$default_outbound" >/dev/null
printf '   (the office kept its own flow; the one made with the token placed the call over the loopback carrier)\n'

fi
if step 2 "a phone dialling a short number that is nobody's extension is refused 404 and never sent to the carrier"; then
# 250 is shaped like an extension (two to six digits, no leading 0) and no extension, flow or feature code owns
# it, so it is a wrong extension, not a call out: the outbound flow, which is real and published above, must not
# take it. Asserted on the wire at the carrier rather than in a log: the carrier is listening, logs every
# message it receives, and must have received the control call and not this one.
#
# The control is the same phone, the same carrier and the same outbound flow dialling a number too long to be
# an extension: it is answered and the carrier sees it. Without it, a carrier that saw nothing could be a
# carrier that was never reachable.
mkdir -p "$work/short-carrier"
rm -f "$work"/short-carrier/carrier_uas_*_messages.log
cp "$here/carrier_uas.xml" "$work/short-carrier/carrier_uas.xml"
sed "s/EXPECTED_STATUS/404/" "$here/invite_out_final_uac.xml" >"$work/scenarios/invite_out_404_uac.xml"
# `-m 10` for the reason the call out above gives: siphon-sip probes a gateway with an OPTIONS on this port.
short_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/short-carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-short-unknown-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_404_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s 250 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "a phone's call to the unknown short number 250 did not end in 404"
fi
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 404"))'
# The control: a number too long to be an extension, from the same phone, still goes out and is answered.
control_call_id="e2e-short-control-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550188 -cid_str "$control_call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$control_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$control_call_id.log" >&2
  fail "the control call out, to a number too long to be an extension, did not complete"
fi
docker logs "$short_carrier" >"$work/sipp-short-carrier.log" 2>&1 || true
docker rm --force "$short_carrier" >/dev/null 2>&1 || true
short_received="$(cat "$work"/short-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
grep -qE '^INVITE sip:\+15550188@' <<<"$short_received" ||
  fail "the carrier never received the control call, so its silence about 250 proves nothing: $short_received"
if grep -qE '^INVITE sip:\+?250@' <<<"$short_received"; then
  fail "the carrier was offered the unknown short number 250: $short_received"
fi
printf '   (250 was refused 404; the carrier received the control call and nothing for 250)\n'

fi
if step 2 "an extension is rung only by its organisation's phones and carriers: a stranger addressing its domain rings nothing, the carrier's identical call rings"; then
# siphon-pbx never challenges an INVITE, so the only thing that says who is calling is the source, and the
# Request-URI host and the From are the sender's to write. An INVITE to sip:<extension>@office.test from a source
# that is neither a registered phone of the organisation nor a trunk of it rings nothing, and is owed nothing: the
# same drop an enumeration sweep gets. The same INVITE from the loopback carrier (a trunk of this organisation,
# this stack's own address) rings the phone, which is what makes the silence mean something.
#
# And the other half of the toll gate, on the wire at the carrier: an unregistered INVITE to an outside number
# never reaches a trunk, from a stranger or from the configured carrier itself; the registered phone's call to
# the same number does, which is the control for a carrier that saw nothing because nothing could reach it.
ring_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$ring_extension" ] || fail "no numeric extension to derive a free one from"
api_call POST /extensions "$(jq -cn --arg number "$ring_extension" \
  '{number: $number, name: "Stranger test desk", voicemail: false}')" >/dev/null
ring_password="$(api_call POST "/extensions/$ring_extension/credential" | jq -r .password)"
[ -n "$ring_password" ] && [ "$ring_password" != null ] || fail "no credential was issued for extension $ring_extension"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@office.test/' -e 's/@\[remote_ip\]/@office.test/' \
  "$here/invite_dropped_uac.xml" >"$work/scenarios/invite_dropped_office_uac.xml"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@office.test/' -e 's/@\[remote_ip\]/@office.test/' \
  "$here/invite_ring_answered_uac.xml" >"$work/scenarios/invite_ring_answered_office_uac.xml"
grep -q 'sip:\[service\]@office.test SIP/2.0' "$work/scenarios/invite_dropped_office_uac.xml" ||
  fail "the dropped-call scenario was not addressed to the organisation's SIP domain"
register_phone office.test "$ring_extension" "$ring_password" 10s 5196 || {
  tail -n 40 "$work/sipp-register-$ring_extension-5196.log" >&2
  fail "extension $ring_extension did not register"
}
wait_for_binding_from "$ring_extension" 5196
rm -rf "$work/stranger-phone"
mkdir -p "$work/stranger-phone"
chmod 777 "$work/stranger-phone"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/stranger-phone:/phone" --workdir /phone \
  "$sipp_image" -sf /scenarios/phone_answers_uas.xml \
  -i "$stack_address" -p 5196 -mi "$stack_address" -mp 6335 \
  -m 1 -timeout 120s -trace_msg -message_file /phone/phone_messages.log)"
dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
[ -n "$dropped_before" ] || fail "siphon-pbx serves no drop counter to read"
call_id="e2e-ext-stranger-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_dropped_office_uac.xml -i "$stranger_address" -p 5197 -s "$ring_extension" \
  -cid_str "$call_id" -m 1 -timeout 30s "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a stranger's INVITE to extension $ring_extension at the organisation's domain got a final response"
fi
# It arrived (the capture holds the INVITE and the one automatic 100 Trying and nothing else) and it was counted.
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and ([.[] | select(startswith("SIP/2.0 "))] | length == 1) and any(startswith("SIP/2.0 100"))'
for _ in $(seq 20); do
  dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  [ "$dropped_after" != "$dropped_before" ] && break
  sleep 0.5
done
[ "$dropped_after" = "$((dropped_before + 1))" ] ||
  fail "the stranger's call to an extension was not dropped: the drop counter went from $dropped_before to $dropped_after"
# And the desk phone never rang: it listens on the port it registered from and logs what reaches it.
sleep 2
if cat "$work"/stranger-phone/*_messages.log 2>/dev/null | grep -q '^INVITE sip:'; then
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "extension $ring_extension's phone was rung by a stranger writing the organisation's SIP domain"
fi
[ "$(api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq 'length')" = 0 ] ||
  fail "the stranger's call to an extension was written to the call log"
# The positive control: the identical INVITE from the loopback carrier, a trunk of this organisation, rings the
# same phone, which answers.
call_id="e2e-ext-carrier-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_ring_answered_office_uac.xml \
  -i "$stack_address" -p 5198 -mi "$stack_address" -mp 6330 \
  -s "$ring_extension" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "the carrier's call to extension $ring_extension was not answered by its phone"
fi
phone_passed "$phone_container" "extension $ring_extension rung from the organisation's own carrier"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
[ "$(jq -r '.legs | length' <<<"$(call_record "$call_id")")" = 1 ] ||
  fail "the carrier's call to extension $ring_extension did not ring its one phone"
# Who ended it, as siphon-sip names the party on the BYE. The caller hung up (scenario invite_ring_answered)
# while the phone it was bridged to stayed: `caller`, and not `bridged_party`, which is all a bridged call's
# BYE could be told as before siphon-sip said which side sent it. A BYE has no SIP status of its own.
jq -e '.ended_by == "caller" and .hangup_reason == "bye" and .hangup_sip_code == null
  and .answered_at != null' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the caller who hung up a bridged call was not recorded as having ended it: $(call_record "$call_id")"
# The positive control beside it, the other party: the same call with the phone hanging up. The caller is
# bridged to it the same way, and only the side that sent the BYE differs.
cp "$here/phone_answers_hangs_up_uas.xml" "$work/scenarios/phone_answers_hangs_up_uas.xml"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@office.test/' -e 's/@\[remote_ip\]/@office.test/' \
  "$here/invite_ring_answered_callee_hangup_uac.xml" >"$work/scenarios/invite_ring_answered_callee_hangup_office_uac.xml"
rm -rf "$work/stranger-phone"
mkdir -p "$work/stranger-phone"
chmod 777 "$work/stranger-phone"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/stranger-phone:/phone" --workdir /phone \
  "$sipp_image" -sf /scenarios/phone_answers_hangs_up_uas.xml \
  -i "$stack_address" -p 5196 -mi "$stack_address" -mp 6335 \
  -m 1 -timeout 120s -trace_msg -message_file /phone/phone_messages.log)"
call_id="e2e-ext-callee-hangup-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_ring_answered_callee_hangup_office_uac.xml \
  -i "$stack_address" -p 5198 -mi "$stack_address" -mp 6330 \
  -s "$ring_extension" -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "extension $ring_extension's phone hanging up a bridged call did not reach the caller as a BYE"
fi
phone_passed "$phone_container" "extension $ring_extension hanging up a call it answered"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
jq -e '.ended_by == "bridged_party" and .hangup_reason == "bye" and .hangup_sip_code == null
  and .answered_at != null' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the phone that hung up a bridged call was not recorded as having ended it: $(call_record "$call_id")"

# An unregistered INVITE to an outside number is never sent to a trunk.
mkdir -p "$work/stranger-carrier"
rm -f "$work"/stranger-carrier/carrier_uas_*_messages.log
cp "$here/carrier_uas.xml" "$work/stranger-carrier/carrier_uas.xml"
unregistered_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/stranger-carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
place_dropped_call +15550188 "e2e-out-stranger-$run@example.invalid" "$stranger_address"
place_call +15550188 404 "e2e-out-unregistered-carrier-$run@example.invalid"
control_call_id="e2e-out-registered-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550188 -cid_str "$control_call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$control_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$control_call_id.log" >&2
  docker rm --force "$unregistered_carrier" >/dev/null 2>&1 || true
  fail "the registered phone's call out, the control for the two refused ones, did not complete"
fi
docker rm --force "$unregistered_carrier" >/dev/null 2>&1 || true
carrier_received="$(cat "$work"/stranger-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
[ "$(grep -cE '^INVITE sip:\+15550188@' <<<"$carrier_received")" = 1 ] ||
  fail "the carrier did not receive exactly the registered phone's call to +15550188: $carrier_received"
printf '   (a stranger rang nothing; the carrier rang the phone; two unregistered calls out reached no trunk, the phone'"'"'s did)\n'

fi
if step 2 "a trunk set to carry extensions takes an unclaimed short number out, and no other trunk is offered one"; then
# The option's whole claim, on the wire. The phone, the number (250, shaped like an extension, owned by nobody)
# and the carrier listening are the step above's; what changes is a second trunk, to "another phone system",
# set to carry extensions.
#
# Two things are asserted. With it set, the phone's 250 is no longer refused 404 at the door: the outbound flow
# runs and decides. A flow that dials it through a trunk that does NOT carry extensions takes its `no_route`
# port, which this flow leaves unconnected, so the call ends 500 as a flow error and nothing reaches that carrier; a flow that dials it through the trunk that does carries it
# out, and that far end receives the INVITE for 250 and answers. Then the setting is turned off and the same
# phone is refused 404 again, so the open door was the setting's doing and not something else's.
link_trunk_settings() {
  jq -cn --arg host "$stack_address" --argjson carries "$1" '{
    name: "Other phone system",
    direction: "outbound",
    host: $host,
    port: 5094,
    transport: "udp",
    authentication: "ip",
    carries_extensions: $carries
  }'
}
link_trunk="$(api_call POST /trunks "$(link_trunk_settings true)" | jq -r .id)"
[ -n "$link_trunk" ] && [ "$link_trunk" != null ] || fail "the trunk to another phone system was not created"
as_dialled_flow() {
  publish_flow "$(jq -cn --arg trunk "$1" --arg name "$2" '{
    name: $name,
    nodes: [
      {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
      {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
        number: {form: "as_dialled"}, caller_id: {from: "trunk"}, ring_secs: 30}}
    ],
    edges: [{from: "start", port: "next", to: "carrier"}]
  }')"
}
sed "s/EXPECTED_STATUS/500/" "$here/invite_out_final_uac.xml" >"$work/scenarios/invite_out_500_uac.xml"
mkdir -p "$work/link-carrier"
# The call out of 250 through the carrier that does not carry extensions: refused by the flow, never placed.
rm -f "$work"/short-carrier/carrier_uas_*_messages.log
refused_flow="$(as_dialled_flow "$carrier_trunk" "Extension numbers through a plain carrier")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$refused_flow" '{flow_id: $flow}')" >/dev/null
plain_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/short-carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-link-plain-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_500_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s 250 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "250 through a trunk that does not carry extensions was not stopped by the flow with 500"
fi
# The control: a number that is not an extension goes out through the same flow, trunk and phone.
control_call_id="e2e-link-plain-control-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s +15550188 -cid_str "$control_call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$control_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$control_call_id.log" >&2
  fail "the control call out through the plain carrier did not complete"
fi
docker rm --force "$plain_carrier" >/dev/null 2>&1 || true
plain_received="$(cat "$work"/short-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
grep -qE '^INVITE sip:\+15550188@' <<<"$plain_received" ||
  fail "the plain carrier never received the control call, so its silence about 250 proves nothing: $plain_received"
if grep -qE '^INVITE sip:\+?250@' <<<"$plain_received"; then
  fail "the carrier that does not carry extensions was offered 250: $plain_received"
fi
# The call out of 250 through the trunk that carries extensions: placed, and answered by that far end.
linked_flow="$(as_dialled_flow "$link_trunk" "Extension numbers to the other phone system")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$linked_flow" '{flow_id: $flow}')" >/dev/null
cp "$here/carrier_uas.xml" "$work/link-carrier/carrier_uas.xml"
link_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/link-carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5094 -mi "$stack_address" -mp 6094 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-link-carried-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s 250 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "250 through the trunk that carries extensions was not placed and answered"
fi
docker logs "$link_carrier" >"$work/sipp-link-carrier.log" 2>&1 || true
docker rm --force "$link_carrier" >/dev/null 2>&1 || true
link_received="$(cat "$work"/link-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
grep -qE '^INVITE sip:250@' <<<"$link_received" ||
  fail "the other phone system was never offered 250: $link_received"
# Turned off, the same phone is refused 404 again: the number was let through by the setting alone.
api_call PUT "/trunks/$link_trunk" "$(link_trunk_settings false)" |
  jq -e '.carries_extensions == false' >/dev/null ||
  fail "the trunk would not stop carrying extensions"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
call_id="e2e-link-off-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_404_uac.xml \
  -i "$stack_address" -p 5075 -mi "$stack_address" -mp 6075 \
  -s 250 -cid_str "$call_id" -key caller_extension 201 \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "250 was not refused 404 once no trunk carried extensions"
fi
printf '   (250: stopped by the flow through a plain carrier, carried to the other system, refused 404 once off)\n'

fi
if step 2+13 "what a carrier is offered for its media comes from its own trunk, and the trunk can override the inference"; then
# The structural claim of the trunk media setting, asserted on what the carrier actually received rather
# than on the rendered YAML: those are two different claims and only the second is what a carrier sees.
# The renderer's own halves are covered by the unit tests in `siphon_sip.rs`; this is the wire.
#
# **Both calls go out over UDP trunks, and the TLS half of the inference is NOT exercised here.** A TLS
# trunk would need a TLS-speaking fake carrier, which this harness has no listener for, so what is proven
# live is that the trunk's setting reaches the engine and changes the transport it emits. That TLS implies
# SRTP, and that the override can say otherwise, is `the_media_a_carrier_is_offered_follows_its_signalling_unless_the_trunk_says_otherwise`
# in core. Stated rather than papered over.
media_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$media_extension" ] || fail "no numeric extension to derive a free one from"
api_call POST /extensions "$(jq -cn --arg number "$media_extension" \
  '{number: $number, name: "Trunk media", voicemail: false}')" >/dev/null
media_password="$(api_call POST "/extensions/$media_extension/credential" | jq -r .password)"
[ -n "$media_password" ] && [ "$media_password" != null ] ||
  fail "no credential was issued for extension $media_extension"
register_phone office.test "$media_extension" "$media_password" 30s 5086 || {
  tail -n 40 "$work/sipp-register-$media_extension-5086.log" >&2
  fail "extension $media_extension did not register from the port it calls out from"
}
for _ in $(seq 40); do
  if [ -n "$(api_call GET /extensions/registrations |
    jq -r --arg number "$media_extension" \
      '[.[] | select(.number == $number) | .contacts[] | .source // empty |
        select(test(":5086;"))] | first // empty')" ]; then
    break
  fi
  sleep 0.5
done
cp "$here/carrier_split_media.py" "$work/scenarios/carrier_split_media.py"
cp "$here/invite_out_nat_uac.xml" "$work/scenarios/invite_out_nat_uac.xml"
media_previous_flow="$outbound_flow"

# <setting> <expected transport on the wire> <number to dial>: one call out over a trunk carrying that
# media setting, asserting what the carrier was offered. The carrier signals from this run's own address
# and sends its media from the stranger address, declaring the second in `c=` — the split-host shape a
# real SBC has — so a plain leg also proves the gate keys on the address in the SDP rather than on where
# the signalling came from.
media_call() {
  local setting="$1" expected="$2" number="$3" trunk flow container log offered
  trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" --arg media "$setting" '{
    name: ("Media carrier " + $media),
    direction: "outbound",
    host: $host,
    port: 5092,
    transport: "udp",
    authentication: "ip",
    media: $media
  }')" | jq -r .id)"
  [ -n "$trunk" ] && [ "$trunk" != null ] || fail "the $setting carrier trunk was not created"
  flow="$(publish_flow "$(jq -cn --arg trunk "$trunk" --arg media "$setting" '{
    name: ("Calls out on " + $media),
    nodes: [
      {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
      {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
        number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
    ],
    edges: [{from: "start", port: "next", to: "carrier"}]
  }')")"
  api_call PUT /organisation/outbound-flow \
    "$(jq -cn --arg flow "$flow" '{flow_id: $flow}')" >/dev/null
  log="$work/carrier-media-$setting.log"
  container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/carrier_split_media.py \
    --signalling-address "$stack_address" --signalling-port 5092 \
    --media-address "$stranger_address" --media-port 6092 \
    --phase1-ms 2500 --skip-reoffer --timeout 60)"
  for _ in $(seq 40); do
    if [ "$(said "$container" "signalling on")" -ge 1 ]; then
      break
    fi
    sleep 0.5
  done
  local call_id="e2e-media-$setting-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_out_nat_uac.xml \
    -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6086 \
    -s "$number" -cid_str "$call_id" -key caller_extension "$media_extension" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" \
    >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 30 "$work/sipp-$call_id.log" >&2
    docker logs "$container" >&2 || true
    docker rm --force "$container" >/dev/null 2>&1 || true
    fail "the call out over the $setting trunk did not complete"
  fi
  docker logs "$container" >"$log" 2>&1 || true
  docker rm --force "$container" >/dev/null 2>&1 || true
  # `|| true` on every grep: under `set -euo pipefail` a grep that matches nothing fails the step on its
  # own exit status, which reads as a product fault and hides the real assertion below.
  offered="$(grep -o 'offered RTP/S\?AVP' "$log" | head -n 1 | awk '{print $2}' || true)"
  [ "$offered" = "$expected" ] || {
    cat "$log" >&2
    fail "a trunk whose media is \"$setting\" had its carrier offered ${offered:-nothing} on the wire, \
not $expected"
  }
  printf '   (media "%s": the carrier was offered %s)\n' "$setting" "$offered"
}

# The inference, with nothing overriding it: a UDP carrier takes plain RTP, which is what every carrier
# leg took before this was a setting. This one also carries real audio, so it proves the gate.
media_lines_before="$(engine_log | wc -l)"
media_call auto RTP/AVP +15550181
# A plain carrier's own leg: it sent every packet from the address its SDP named and a different one from
# where its signalling came from, so none may be refused. This is the gate keying on the SDP rather than
# on the signalling address — the property a carrier with split hosts depends on.
# The engine writes a leg's counters when the call is deleted, which is after the caller's BYE, so this
# polls rather than assuming the line is already there.
media_far=""
for _ in $(seq 30); do
  media_far="$(engine_log | tail -n +"$((media_lines_before + 1))" | grep 'leg="far"' | tail -n 1 || true)"
  if [ -n "$media_far" ]; then
    break
  fi
  sleep 1
done
[ -n "$media_far" ] || fail "siphon-rtp reported no carrier leg for the call out over the plain trunk"
media_dropped="$(printf '%s\n' "$media_far" | grep -o 'packets_dropped=[0-9]\+' | cut -d= -f2 || true)"
media_in="$(printf '%s\n' "$media_far" | grep -o 'packets_in=[0-9]\+' | cut -d= -f2 || true)"
[ -n "$media_in" ] && [ "$media_in" -gt 0 ] ||
  fail "the carrier sent no media over the plain trunk, so its gate proves nothing: in=${media_in:-none}"
[ "$media_dropped" = 0 ] ||
  fail "the relay refused $media_dropped of the carrier's $media_in packets: a plain carrier leg must be \
gated on the address in its own SDP, not on where its signalling arrived from"
printf '   (the plain carrier sent %s packets from an address its signalling never used, none refused)\n' \
  "$media_in"

# The override, in the direction the inference would not have taken: a UDP trunk that wants SRTP gets it.
# No audio is asserted on this one — nothing in this harness encrypts, so an SRTP leg here proves the SDP
# and the ladder rather than the audio.
media_call srtp RTP/SAVP +15550182

# Put back whatever outbound flow the suite had, so this step imposes no ordering on the rest.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$media_previous_flow" '{flow_id: $flow}')" >/dev/null

fi
if step 2 "a trunk with no port is found by DNS SRV: a carrier that publishes only SRV records is dialled, and the same trunk given a port is not found"; then
# **A carrier whose name has no A or AAAA record**, served by the run's own authoritative DNS
# (docker-compose.srv-dns.yml; the zone is srv-dns/carrier.test.zone). `_sip._udp.carrier.test` names
# `sbc1.carrier.test` on port 5095, and `sbc1` is the loopback address inside the stack's namespace, where the
# SIPp carrier below listens. RFC 3263 section 4.2: a URI with no port is looked up as SRV and then A/AAAA, a
# URI with a port as A/AAAA alone. So the trunk with no port reaches the carrier, and the identical trunk with
# its port written down cannot, and it is the same stack, the same flow shape and the same caller in both.
#
# Published-port shape only: the host-namespace shape resolves through the machine, and cannot be pointed at
# a server of the run's own.
if [ "$host_network" = 1 ]; then
  printf '   (SKIPPED in the host-namespace shape: the stack resolves through the machine, so it cannot be pointed at the run'"'"'s own DNS server)\n'
else
  api_call PUT /organisation/dialling-plan \
    '{"plan":{"country_code":"1","national_prefix":"1","international_prefix":"011"}}' >/dev/null
  cp "$here/invite_out_final_uac.xml" "$work/scenarios/invite_out_final_uac.xml"
  cp "$here/invite_out_nat_uac.xml" "$work/scenarios/invite_out_nat_uac.xml"

  # <trunk port as JSON: a number or null> <name>: a trunk to carrier.test and an outbound flow through it,
  # made the suite's outbound flow. Prints the trunk id and the flow id, one to a line.
  srv_trunk_and_flow() {
    local srv_port="$1" srv_name="$2" srv_trunk_made srv_flow_made
    srv_trunk_made="$(api_call POST /trunks "$(jq -cn --argjson port "$srv_port" --arg name "$srv_name" '{
      name: $name,
      direction: "outbound",
      host: "carrier.test",
      transport: "udp",
      authentication: "ip"
    } + (if $port == null then {} else {port: $port} end)')" | jq -r .id)"
    [ -n "$srv_trunk_made" ] && [ "$srv_trunk_made" != null ] || fail "the $srv_name trunk was not created"
    srv_flow_made="$(publish_flow "$(jq -cn --arg trunk "$srv_trunk_made" --arg name "$srv_name" '{
      name: ("Calls out through " + $name),
      nodes: [
        {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
        {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
          number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
      ],
      edges: [{from: "start", port: "next", to: "carrier"}]
    }')")"
    api_call PUT /organisation/outbound-flow \
      "$(jq -cn --arg flow "$srv_flow_made" '{flow_id: $flow}')" >/dev/null
    printf '%s\n%s\n' "$srv_trunk_made" "$srv_flow_made"
  }

  # The trunk with no port. It must be stored without one, or the call below proves nothing about the
  # difference between the two.
  srv_made="$(srv_trunk_and_flow null "SRV carrier")"
  srv_trunk="$(sed -n 1p <<<"$srv_made")"
  srv_flow="$(sed -n 2p <<<"$srv_made")"
  api_call GET "/trunks/$srv_trunk" | jq -e '.host == "carrier.test" and .port == null' >/dev/null ||
    fail "the trunk made without a port was stored with one: $(api_call GET "/trunks/$srv_trunk")"

  mkdir -p "$work/srv-carrier"
  rm -f "$work"/srv-carrier/carrier_uas_*_messages.log
  # The scenario sits in the directory SIPp writes its message log to, which the read-only scenarios
  # mount is not.
  cp "$here/carrier_uas.xml" "$work/srv-carrier/carrier_uas.xml"
  cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
  # `-m 10`, as the other carrier here: siphon-sip may probe a gateway with an OPTIONS on this port and
  # SIPp aborts that call instance rather than answering it, which must not use up the one call it is for.
  srv_carrier="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/srv-carrier:/carrier" --workdir /carrier \
    "$sipp_image" -sf /carrier/carrier_uas.xml \
    -i "$stack_address" -p 5095 -mi "$stack_address" -mp 6095 -m 10 -timeout 120s -trace_msg)"
  srv_dns_queries_before="$(compose logs --no-color srv-dns | grep -c '_sip._udp.carrier.test' || true)"
  call_id="e2e-srv-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_out_nat_uac.xml \
    -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6086 \
    -s +15550193 -cid_str "$call_id" -key caller_extension "$media_extension" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 30 "$work/sipp-$call_id.log" >&2
    docker logs "$srv_carrier" >&2 || true
    compose logs --no-color srv-dns | tail -n 20 >&2 || true
    compose logs --no-color siphon-sip | tail -n 30 >&2 || true
    fail "the call out through a trunk with no port did not complete: the carrier is reachable only through its SRV record"
  fi
  docker logs "$srv_carrier" >"$work/sipp-srv-carrier.log" 2>&1 || true
  docker rm --force "$srv_carrier" >/dev/null 2>&1 || true
  srv_received="$(cat "$work"/srv-carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
  # The carrier received the INVITE, at the port the SRV record names and not one anybody wrote down.
  grep -qE '^INVITE sip:\+15550193@' <<<"$srv_received" ||
    fail "the SIPp carrier at the SRV target never received the call out: $srv_received"
  grep -q '^SIP/2.0 200 OK' <<<"$srv_received" ||
    fail "the SIPp carrier never answered the call out: $srv_received"
  # And the server that answered was the run's own: siphon-sip asked it for the SRV record, which is what
  # makes this the SRV path rather than a lucky A record.
  srv_dns_queries_after="$(compose logs --no-color srv-dns | grep -c '_sip._udp.carrier.test' || true)"
  [ "$srv_dns_queries_after" -gt "$srv_dns_queries_before" ] ||
    fail "the authoritative DNS server was never asked for _sip._udp.carrier.test ($srv_dns_queries_before before, $srv_dns_queries_after after): the stack is not resolving through it"
  record="$(call_record "$call_id")"
  jq -e --arg flow "$srv_flow" '.flow_id == $flow and .dialled_number == "+15550193" and .final_code == 200
    and (.trace | length) > 0 and (.legs | any(.outcome == "answered" and .code == 200))' \
    <<<"$record" >/dev/null || fail "the call out through the trunk with no port was kept as $record"
  printf '   (the carrier at the SRV target took the call, after the stack asked for its SRV record)\n'

  # The positive control, on the same stack: the identical trunk with its port written down. An explicit port
  # turns SRV off, `carrier.test` has no address record, so siphon-sip cannot find the carrier and answers the
  # caller with a 503 of its own. This is what shows the SRV path carried the call above.
  api_call PUT /organisation/outbound-flow \
    "$(jq -cn --arg flow "$media_previous_flow" '{flow_id: $flow}')" >/dev/null
  api_call DELETE "/trunks/$srv_trunk" >/dev/null || fail "the trunk with no port could not be removed"
  srv_made="$(srv_trunk_and_flow 5060 "SRV carrier with a port")"
  srv_ported_trunk="$(sed -n 1p <<<"$srv_made")"
  api_call GET "/trunks/$srv_ported_trunk" | jq -e '.port == 5060' >/dev/null ||
    fail "the trunk made with port 5060 was stored without it"
  srv_unresolved_before="$(logged siphon-sip "cannot resolve a destination for")"
  call_id="e2e-srv-with-port-$run@example.invalid"
  sed "s/EXPECTED_STATUS/503/" "$here/invite_out_final_uac.xml" >"$work/scenarios/invite_out_503_uac.xml"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_out_503_uac.xml \
    -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6086 \
    -s +15550193 -cid_str "$call_id" -key caller_extension "$media_extension" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 30 "$work/sipp-$call_id.log" >&2
    compose logs --no-color siphon-sip | tail -n 30 >&2 || true
    fail "the call out through the same trunk with a port did not end in siphon-sip's own 503"
  fi
  srv_unresolved_after="$(logged siphon-sip "cannot resolve a destination for")"
  [ "$srv_unresolved_after" -gt "$srv_unresolved_before" ] ||
    fail "siphon-sip did not log that it could not resolve the carrier for the trunk with a port ($srv_unresolved_before before, $srv_unresolved_after after)"
  compose logs --no-color siphon-sip | grep -F "cannot resolve a destination for" | grep -qF "carrier.test:5060" ||
    fail "the resolution failure siphon-sip logged does not name carrier.test:5060"
  printf '   (the same trunk with port 5060: siphon-sip could not resolve it and answered 503)\n'

  # Put back what the suite had. Deleting a trunk asks the sweep for a resolution at once, and this host never
  # resolved, so wait for it to finish before the next step relies on the sweep having settled.
  api_call PUT /organisation/outbound-flow \
    "$(jq -cn --arg flow "$media_previous_flow" '{flow_id: $flow}')" >/dev/null
  srv_resolutions="$(logged siphon-pbx "resolved the addresses of the trunks named by DNS")"
  api_call DELETE "/trunks/$srv_ported_trunk" >/dev/null || fail "the trunk with a port could not be removed"
  wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((srv_resolutions + 1))
fi

fi
if step 2 "a transcribed conversation: the copy of the call's audio is re-issued after the bridge, and both parties are in the transcript"; then
# **The thing that has never worked, and the one shape that proves it.** A tee on the caller's anchored leg
# carries the caller alone — the engine has no second party to interleave, so it degrades a request for
# both legs to caller-only and forces mono — and siphon-sip's own bridge plan detaches that tee when a
# second party is joined (`bridge_media_plan` pushes `MediaStep::DetachTee`). So a transcript taken from
# the tee the Transcribe step starts is a transcript of the greeting, and it reads as a complete transcript
# of the call: the verb was accepted, `ws_tee_started` arrived, the socket carried audio, and the row
# landed. Every counter healthy, the content wrong.
#
# What this asserts instead is the shape of each stream and what arrived on it: the first mono and
# caller-only, the second stereo with **both** channels carrying speech. A tee on an anchored leg already
# worked at siphon-rtp 0.9.1, so asserting "a transcript arrived" would pass against the half of this that
# was never the problem.
#
# **It is also the only thing that catches the interaction with the event mapping.** The unit tests in
# `crates/siphon-pbx-control/src/actor.rs` inject `CallInput::Branch` directly, so a mapping that stopped
# turning a dial's answer into one would leave the re-issue silent and those tests green — the same shape
# as the `FakeControl` that was more generous than the wire in #141. Only a real call goes through both.
#
# Goes out through the carrier trunk rather than ringing a phone, deliberately: a rung phone is offered
# `RTP/SAVP` by the `phone` profile and SIPp cannot encrypt, so `phone_answers_bridged_uas.xml` proves the
# ladder and carries no audio at all. The callee's audio is the whole point here, so the far end is the
# plain-RTP fake carrier, which streams.
#
# **A dial out sends the number the caller dialled**, so on an inbound flow it offers the carrier this
# organisation's own DID back. That reads oddly and is deliberate: what this step needs from the far end is
# a second party with real audio, and the fake carrier answers whatever INVITE arrives. Using a divert
# instead — the block that takes a destination — is not available here, because a divert rings a caller
# that is still waiting and this caller has been answered by the greeting, which is what put the first tee
# on an anchored leg in the first place.
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/invite_transcribed_uac.xml" "$work/scenarios/invite_transcribed_uac.xml"
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"

transcriber_secret="a-transcriber-secret-for-this-run"
transcriber_port="$TRANSCRIBER_PORT"
# A transcriber on loopback with a secret: the address is this run's own, so `ws://` is legitimate here for
# the same reason the stub bot's is, and the secret is what every post is proved with.
api_call PUT /transcriber "$(jq -cn --arg host "$stack_address" --arg port "$transcriber_port" \
  --arg secret "$transcriber_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.transcriber.has_secret == true and .transcriber.protected == true' >/dev/null ||
  fail "the transcriber was not configured"
# The disclosure travels with the record and is the server's own words. Asserted on the wire as well as in
# the API tests, because this is the sentence an administrator is shown before agreeing to it.
#
# **Read per kind**, because there are two since hosted transcribers landed and they send a call's audio to
# materially different places: one sentence covering both would be true of neither. This is the kind
# somebody else runs, which is what this step configures.
api_call GET /transcriber |
  jq -e '.kinds | map(select(.kind == "endpoint")) | .[0].sends
    | test("voices as audio") and test("continuously")' >/dev/null ||
  fail "the console is not told that a transcribed call sends both parties' voices continuously"

transcribed_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Transcribed conversation",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550177"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "listen", position: {x: 400, y: 0}, block: {type: "transcribe", summarise: false}},
    {id: "onward", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "listen"},
    {from: "listen", port: "next", to: "onward"},
    {from: "listen", port: "failed", to: "onward"}
  ]
}')")"
# Both of the step's ports reach the dial out, so the call is placed whether or not it is transcribed:
# that is what lets the assertions below tell "transcribed" from "not transcribed" without the two also
# differing in whether the far end was ever called. The dial out's own four ports are left unwired, as the
# call-out step leaves them — a carrier's answer is final, so an unconnected port relays it — and there is
# no block after it for the same reason: anything there would be unreachable.

# Two connections for one call: the anchored leg's, and the one re-issued after the bridge. The sink exits
# once it has read both and posted the transcript.
transcriber_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_transcriber.py --host "$stack_address" --port "$transcriber_port" \
  --pbx "http://$stack_address:8080" --secret "$transcriber_secret" \
  --wrong-secret "a-credential-that-is-not-this-transcribers" \
  --connections 2 --max-secs 25)"
transcriber_listening=""
for _ in $(seq 40); do
  if [ "$(said "$transcriber_container" "is listening on")" -ge 1 ]; then
    transcriber_listening=1
    break
  fi
  sleep 0.25
done
[ -n "$transcriber_listening" ] || {
  docker logs "$transcriber_container" 2>&1 | tail -n 20 >&2
  fail "the stub transcriber did not start listening"
}

# The carrier the dial out reaches, and **not `carrier_uas.xml`**: this dial is a bridging one, so the
# bridge re-INVITEs the carrier's leg to re-point it at the caller, and that scenario has no `recv` for a
# second INVITE. The first live run of this step found exactly that — the carrier's 200 in the log,
# `originate group ended before an answer was kept`, siphon-sip retransmitting to 64*T1, and the call
# ending `Relayed { code: 487 }` without the dial ever being reported as answered.
#
# `-m 10` for the same reason the call-out step gives: siphon-sip health-probes a gateway with an OPTIONS
# on this port and SIPp aborts that call instance rather than answering it, so the probe must not use up
# the one call the carrier is here for.
#
# Started before the caller, and the greeting buys it a second or so: the dial is placed only once the
# prompt has played.
transcribed_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"

call_id="e2e-transcribed-$run@example.invalid"
reissues_before="$(logged siphon-pbx "the copy of the call's audio is running again")"
# The engine's log as it stands, so the frame counts below are read from this call's window. Scoped this
# way rather than by filtering on the call id, and that is not tidiness: **a bridge re-offers the anchored
# session onto a fresh engine call-id**, so the copy that carries the conversation ends under an id that
# is not the SIP Call-ID at all. Filtering on it found only the first copy, and its honest zero.
tee_lines_before="$(engine_log | wc -l)"
# A baseline, so the count below is this call's rather than the whole run's: earlier steps leave tees of
# their own in the log, and an absolute count would be satisfied by one of those.
tees_ended_before="$(logged siphon-pbx "the copy of the call's audio ended")"

if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transcribed_uac.xml \
  -i "$stack_address" -p 5076 -mi "$stack_address" -mp 6076 \
  -s +15550177 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$transcriber_container" 2>&1 | tail -n 30 >&2
  docker logs "$transcribed_carrier" 2>&1 | tail -n 20 >&2
  fail "the transcribed conversation did not complete"
fi

# The sink exits after its second stream and its post. **Bounded**, because a sink the engine dialled only
# once is still in `accept()` and would never exit: unbounded, a run where the re-issue never happened
# would hang here instead of failing, and a hang in CI is a timeout somebody has to go and read.
for _ in $(seq 60); do
  if [ "$(docker inspect --format '{{.State.Running}}' "$transcriber_container" 2>/dev/null)" = false ]; then
    break
  fi
  sleep 1
done
docker logs "$transcriber_container" >"$work/transcriber-$run.log" 2>&1 || true
docker rm --force "$transcriber_container" >/dev/null 2>&1 || true
docker rm --force "$transcribed_carrier" >/dev/null 2>&1 || true
# One line with everything the sink saw, read from its log the way the stub bot's is. `cut` rather than
# `sed` on the whole line: the JSON holds every character a substitution could trip over.
transcriber_saw="$(grep -F 'summary: ' "$work/transcriber-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
[ -n "$transcriber_saw" ] || {
  tail -n 40 "$work/transcriber-$run.log" >&2
  fail "the stub transcriber printed no summary, so no copy of the call's audio reached it"
}

# **Two streams, which is the re-issue on the wire.** A run without it reaches exactly one.
jq -e '.streams | length == 2' <<<"$transcriber_saw" >/dev/null || {
  printf '%s\n' "$transcriber_saw" >&2
  fail "the engine dialled the transcriber $(jq -r '.streams | length' <<<"$transcriber_saw") time(s): a \
conversation needs the copy started again after the bridge takes it down"
}
# The first: the caller alone, in mono, because there was nobody else on the call yet. This is what makes
# the second necessary rather than merely tidy — and asserting it is what stops this step passing against
# a build that simply attached the conversation's tee twice.
#
# **No audio is asserted on it, and that is a measurement rather than a concession.** Live, this window is
# about 50 ms — the greeting ends, the step runs, the dial is placed and the far end answers at once — so
# the first copy carries 0 frames and the engine reports `frames_sent=0` for it. Which means a transcript
# taken from the tee the step starts, without the re-issue, would not merely be short: it would be empty.
jq -e '.streams[0] | .channels == 1 and .tracks == ["inbound"]' <<<"$transcriber_saw" >/dev/null || {
  printf '%s\n' "$transcriber_saw" >&2
  fail "the tee on the anchored leg should carry the caller alone, in mono"
}
# The second: the conversation. Both channels, interleaved, and **both carrying speech** — which is the
# whole feature, and the one assertion that cannot pass without it.
jq -e '.streams[1] | .channels == 2 and .tracks == ["inbound", "outbound"]' \
  <<<"$transcriber_saw" >/dev/null || {
  printf '%s\n' "$transcriber_saw" >&2
  fail "the tee re-issued after the bridge should carry both parties, interleaved"
}
jq -e '.streams[1] | .frames > 0 and .spoke == [true, true]' <<<"$transcriber_saw" >/dev/null || {
  printf '%s\n' "$transcriber_saw" >&2
  fail "the copy of the conversation carried no audio on both channels, so nothing was transcribable: a \
socket that opens and carries nothing is this feature's likeliest failure"
}
# The session token in the address works and the secret authenticates — proven from inside a served call,
# on a token nothing outside it knows. Its own refusal beside it: a credential that is not this
# transcriber's opens nothing, answered as an unknown token is.
jq -e '.streams[0].brief_status == 200 and .streams[0].brief.call_id != ""' \
  <<<"$transcriber_saw" >/dev/null ||
  fail "the transcriber could not read its brief: $(jq -c '.streams[0] | {brief_status, brief}' \
<<<"$transcriber_saw")"
jq -e '.streams[0].wrong_secret_status == 404' <<<"$transcriber_saw" >/dev/null ||
  fail "a credential that is not the transcriber's opened its live session: \
$(jq -r '.streams[0].wrong_secret_status' <<<"$transcriber_saw")"
# Both attaches name the same session: one transcript per call, not one per stretch of audio.
jq -e '.streams[0].session == .streams[1].session and (.streams[0].session | length) > 0' \
  <<<"$transcriber_saw" >/dev/null || fail "the two streams named different sessions"
# The post landed. A `409` on the way is the documented race and is not a failure — the engine closes the
# tee as siphon-pbx writes the call's record — so what is asserted is that the last attempt was accepted.
jq -e '.post_statuses | length > 0 and (last == 204)' <<<"$transcriber_saw" >/dev/null || {
  printf '%s\n' "$transcriber_saw" >&2
  fail "the transcript was not accepted: $(jq -c '.post_statuses' <<<"$transcriber_saw")"
}

# siphon-pbx's own account of it, which is the half the sink cannot see: the re-issue being an act this
# process took rather than something that happened to it, and the shapes the engine reported back.
[ "$(logged siphon-pbx "the copy of the call's audio is running again")" -gt "$reissues_before" ] ||
  fail "siphon-pbx did not report re-starting the copy after the two parties were joined"
# The shapes the engine reported back, from siphon-pbx's own log rather than only from the sink: the
# engine told both of them the same thing, and reading it on this side is what says the adapter carried it
# into the log an operator has rather than only into the socket.
[ "$(logged_field siphon-pbx "channels=1")" -ge 1 ] ||
  fail "siphon-pbx never logged a copy carrying one channel, so the mono phase is unaccounted for"
[ "$(logged_field siphon-pbx "channels=2")" -ge 1 ] ||
  fail "siphon-pbx never logged a copy carrying two channels"
# **The engine's own count of what it handed over**, which is an independent number from the other
# implementation for the audio this step claims flowed. Counted rather than matched, because `grep -q` in
# a pipeline under `pipefail` fails exactly when it finds something.
#
# **Read from siphon-rtp's own log rather than relayed through siphon-pbx's, and the reason is a limit
# worth knowing.** siphon-pbx hears the first copy's end — the bridge detaches it mid-call — but *not* the
# last one's: that tee ends when the call is deleted, and by then siphon-sip's channel for the call is
# being torn down with it, so the event has nothing left to travel on. Measured rather than assumed: a
# 30-second wait for a second `ws_tee_ended` on this side never saw one. So the frame count for the copy
# that matters most comes from the engine directly, which is the other implementation either way.
tee_ends() { engine_log | tail -n +"$((tee_lines_before + 1))" | grep -F "ws tee ended" || true; }
for _ in $(seq 30); do
  if [ "$(tee_ends | grep -c "" || true)" -ge 2 ]; then
    break
  fi
  sleep 1
done
# Every `frames_sent` the engine reported for this call's copies, largest last. `tail` rather than `head`
# after the sort: `head` closes the pipe on its first line, which SIGPIPEs `sort` and — under `pipefail` —
# would fail the step exactly when there was something to read.
tee_frames="$(tee_ends | grep -o 'frames_sent=[0-9]\+' | cut -d= -f2 | sort -n | tail -n 1 || true)"
[ -n "$tee_frames" ] && [ "$tee_frames" -gt 0 ] ||
  fail "the engine reported handing no frames at all to the transcriber for this call (largest \
frames_sent: ${tee_frames:-none}): a socket that opens and carries nothing is this feature's likeliest \
failure, and the engine's own counter is the only independent word on it"
# And siphon-pbx carried at least one of those ends into the log an operator reads, which is the half the
# engine's own log cannot show.
[ "$(($(logged siphon-pbx "the copy of the call's audio ended") - tees_ended_before))" -ge 1 ] ||
  fail "no ws_tee_ended reached siphon-pbx at all, so nothing on this side would ever report a copy that \
stopped early"

# And the row, with both parties in it. The transcript is the product of the feature; the streams above
# are how it came to be right.
transcribed_record="$(call_record "$call_id")"
transcribed_id="$(jq -r .id <<<"$transcribed_record")"
[ -n "$transcribed_id" ] && [ "$transcribed_id" != null ] ||
  fail "the transcribed call was not recorded: $transcribed_record"
stored_transcript="$(api_call GET "/calls/$transcribed_id/transcript")"
printf '%s\n' "$stored_transcript" >"$work/transcript-$run.json"
# **One definition of "this is a transcript of the conversation"**, shared with the hosted step below and
# asserted on its own against the shapes a real run produces (`test_transcript_check.py`). It reports every
# fault it finds and prints the transcript, because the predicate this replaced reported one cause and it
# was the wrong one.
#
# `--one-segment-per-speaker` is **this** transcriber's own shape and not the feature's: the stub measures
# each channel over the whole call and emits one segment per party, so exactly one each is an exact claim
# here. It is deliberately not claimed of the runtime below, which recognises per stretch. No `--summary`:
# this flow's step did not ask for one, so one being stored is a fault.
python3 "$here/transcript_check.py" "$work/transcript-$run.json" --one-segment-per-speaker ||
  fail "the stored transcript is not a transcript of this conversation (the faults are above)"
printf '   (streams %s; conversation %s frames, peaks %s)\n' \
  "$(jq -r '.streams | length' <<<"$transcriber_saw")" \
  "$(jq -r '.streams[1].frames' <<<"$transcriber_saw")" \
  "$(jq -c '.streams[1].peaks' <<<"$transcriber_saw")"

fi
if step 2 "the same transcriber, a flow with no transcribe step: nothing is copied at all"; then
# **The consent rule, with the control the obvious version of this step would lack.** A call to a number
# nobody claims would also copy nothing — because no flow runs at all — so it would pass with the whole
# feature removed and with the step wired to everything. This call reaches a published flow, is answered
# and anchored, and is therefore a call that *could* be teed: a tee on an anchored leg works and is exactly
# what the step above started with. The only difference from the flow above is the step itself.
no_transcript_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Not transcribed",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550178"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "bye"}
  ]
}')")"
[ -n "$no_transcript_flow" ] || fail "the flow with no transcribe step was not published"
attaches_before="$(logged siphon-pbx "a copy of the call's audio is on its way")"
call_id="e2e-not-transcribed-$run@example.invalid"
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml \
  -i "$stack_address" -p 5077 -mi "$stack_address" -mp 6077 \
  -s +15550178 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call to the flow with no transcribe step did not complete"
fi
# It really did run the flow: the call is recorded against it, so "nothing was copied" is about the step
# and not about a call that never got anywhere.
jq -e --arg flow "$no_transcript_flow" '.flow_id == $flow' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the call did not reach the flow with no transcribe step, so this step proves nothing"
[ "$(logged siphon-pbx "a copy of the call's audio is on its way")" -eq "$attaches_before" ] ||
  fail "a call through a flow with no transcribe step started a copy of its audio"

fi
if step 2 "a transcriber this PBX runs itself: the same conversation, recognised through the organisation's own provider"; then
# **The other kind of transcriber, held to the bar the first one set.** Everything about the call is the
# step above's — the same greeting-then-bridge shape, the same fake carrier, the same re-issued copy of the
# audio — and the only difference is who is on the other end of the engine's socket: the deployment's own
# voice runtime instead of a service somebody else runs. So a transcript with both parties in it means the
# same thing here that it means there, and the assertions that are about the *call* are deliberately the
# same ones.
#
# **What is new is the leg past the runtime**, which is the whole of what makes a hosted transcriber a
# disclosure question: the audio reaches the runtime over loopback, and the runtime then sends it on to
# whichever recogniser the organisation named. That leg is asserted on the provider's own record — the
# audio arrived, as a WAV, under the model the organisation configured, with the organisation's own key —
# because a transcript coming back proves only that something answered.
#
# **And `summarise: true` this time**, which the step above deliberately leaves off: a summary is a second
# provider and a second decision, so the two are tested apart. Here it proves the summariser leg reaches
# the language model the organisation named and that the summary lands on the call.
transcribed_hosted_result="provider-transcription-$run.json"
start_fake_provider "$transcribed_hosted_result" --transcript "Is this the sales desk?" \
  --say "The caller asked whether they had reached the sales desk."

# The deployment runs transcription because the voice overlay is in every run of this script, and the
# console is told so: without it the hosted kind is offered greyed rather than letting a save be refused.
api_call GET /transcriber | jq -e '.runs_transcription == true
  and (.kinds | map(select(.kind == "hosted")) | .[0].available == true)' >/dev/null ||
  fail "the deployment does not say it runs transcription: $(api_call GET /transcriber)"
# **The disclosure, which is the part of this feature most worth asserting on the wire.** A hosted
# transcriber's audio does not leave the machine on its first hop and may well leave it on its second, and
# the sentence an administrator is shown has to say both — one that said only the first would read as a
# promise nobody can keep.
hosted_sends="$(api_call GET /transcriber |
  jq -r '.kinds | map(select(.kind == "hosted")) | .[0].sends')"
# Matched with `case` rather than `grep -q`, deliberately: `grep -q` exits on its first match, which
# SIGPIPEs the producer, which `pipefail` reports as failure — so that shape fails exactly when the thing
# it looks for is present. This file has been bitten by it before.
for wanted in "own runtime" "nothing leaves this machine for it" "over the internet"; do
  case "$hosted_sends" in
  *"$wanted"*) ;;
  *) fail "the hosted disclosure does not say \"$wanted\": $hosted_sends" ;;
  esac
done
theirs_sends="$(api_call GET /transcriber |
  jq -r '.kinds | map(select(.kind == "endpoint")) | .[0].sends')"
[ "$hosted_sends" != "$theirs_sends" ] ||
  fail "the two kinds of transcriber are described with the same sentence, which is true of neither"

# The organisation's own recogniser and language model, made for the hosted voice bot earlier in this run
# and still here: one provider account, reused, which is the point of a hosted transcriber holding no
# credential of its own.
[ -n "${ai_recogniser:-}" ] && [ -n "${ai_model:-}" ] ||
  fail "the organisation's recogniser and language model are not set up, so this step cannot run"
api_call PUT /transcriber "$(jq -cn --arg recogniser "$ai_recogniser" --arg model "$ai_model" \
  '{kind: "hosted", speech_to_text: $recogniser, language_model: $model}')" |
  jq -e '.transcriber.kind == "hosted"
    and .transcriber.has_secret == false
    and .transcriber.protected == true
    and (.transcriber | has("endpoint") | not)
    and (.transcriber.roles | length == 2)
    and (.transcriber.roles | map(select(.role == "speech_to_text")) | .[0].is_local == false)' \
    >/dev/null ||
  fail "the hosted transcriber was not configured: $(api_call GET /transcriber)"

hosted_transcribed_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Transcribed by this PBX",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550179"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "listen", position: {x: 400, y: 0}, block: {type: "transcribe", summarise: true}},
    {id: "onward", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "listen"},
    {from: "listen", port: "next", to: "onward"},
    {from: "listen", port: "failed", to: "onward"}
  ]
}')")"
[ -n "$hosted_transcribed_flow" ] || fail "the hosted-transcription flow was not published"

# The same far end as the step above, for the same reason: a bridging dial re-INVITEs the carrier's leg.
hosted_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6092 \
  -m 10 -timeout 120s)"

call_id="e2e-hosted-transcribed-$run@example.invalid"
hosted_reissues_before="$(logged siphon-pbx "the copy of the call's audio is running again")"
hosted_tee_lines_before="$(engine_log | wc -l)"
hosted_stored_before="$(logged siphon-pbx "a call's transcript was stored")"

if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transcribed_uac.xml \
  -i "$stack_address" -p 5078 -mi "$stack_address" -mp 6078 \
  -s +15550179 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$hosted_carrier" 2>&1 | tail -n 30 >&2
  compose logs --no-color voice-runtime 2>&1 | tail -n 60 >&2
  docker rm --force "$hosted_carrier" >/dev/null 2>&1 || true
  stop_fake_provider transcription || true
  fail "the call transcribed by this PBX did not complete"
fi

# The transcript arrives *after* the call, so this waits on the line that says one landed rather than on
# the call ending. Up to 90 s: the runtime recognises a whole call's audio after the socket closes, and the
# first post is refused until the call's own record exists.
#
# **A transcript landing is not the LAST transcript landing**, for this transcriber: see the settle below,
# just before the row is read. This wait is what the runtime-log and engine-log assertions that follow
# need, and its failure carries the diagnostic.
hosted_transcript_stored=""
hosted_stored_now="$hosted_stored_before"
for _ in $(seq 90); do
  hosted_stored_now="$(logged siphon-pbx "a call's transcript was stored")"
  if [ "$hosted_stored_now" -gt "$hosted_stored_before" ]; then
    hosted_transcript_stored=1
    break
  fi
  sleep 1
done
docker rm --force "$hosted_carrier" >/dev/null 2>&1 || true
[ -n "$hosted_transcript_stored" ] || {
  compose logs --no-color voice-runtime 2>&1 | tail -n 80 >&2
  stop_fake_provider transcription || true
  fail "no transcript was stored for a call this PBX transcribed itself"
}

# **The runtime's own account of the call**, which is the half the provider's record cannot show: it was
# dialled for a transcription rather than for a bot, it read both stretches, and it posted.
hosted_runtime_log="$work/voice-runtime-transcription-$run.log"
compose logs --no-color voice-runtime >"$hosted_runtime_log" 2>&1 || true
grep -q "transcribing a stretch of a call" "$hosted_runtime_log" ||
  fail "the voice runtime was never dialled for a transcription: an address with no job in it is read as a \
bot's, which is what every address it was dialled at before this was"
grep -q "posted the transcript of call" "$hosted_runtime_log" ||
  fail "the voice runtime never posted a transcript"
# Both stretches reached it, which is the re-issue on the wire. One is what a run without it produces.
hosted_stretches="$(grep -c "the engine is copying a call's audio here" "$hosted_runtime_log" || true)"
[ "${hosted_stretches:-0}" -ge 2 ] ||
  fail "the runtime read $hosted_stretches stretch(es) of this call's audio: a conversation needs the copy \
started again after the bridge takes it down"
# And it saw a mono stretch and a stereo one, which is what makes a speaker structural rather than a guess.
grep -q "channels=1" "$hosted_runtime_log" ||
  fail "the runtime never read a mono stretch, so the greeting phase is unaccounted for"
grep -q "channels=2" "$hosted_runtime_log" ||
  fail "the runtime never read a stereo stretch, so nothing could tell the two parties apart"
[ "$(logged siphon-pbx "the copy of the call's audio is running again")" -gt "$hosted_reissues_before" ] ||
  fail "siphon-pbx did not report re-starting the copy after the two parties were joined"

# **The engine's own count**, from the other implementation, for the audio this step claims flowed.
hosted_tee_ends() {
  engine_log | tail -n +"$((hosted_tee_lines_before + 1))" | grep -F "ws tee ended" || true
}
hosted_tee_frames="$(hosted_tee_ends | grep -o 'frames_sent=[0-9]\+' | cut -d= -f2 | sort -n |
  tail -n 1 || true)"
[ -n "$hosted_tee_frames" ] && [ "$hosted_tee_frames" -gt 0 ] ||
  fail "the engine reported handing no frames to the runtime for this call (largest frames_sent: \
${hosted_tee_frames:-none})"

# **The leg past the runtime, on the provider's own record.** This is what a hosted transcriber adds over
# the other kind, and it is asserted as bytes rather than as "a transcript came back": a recogniser answers
# a fixed transcript for an empty body just the same, so `audio_bytes` is the number that says a call's
# audio actually got there.
stop_fake_provider transcription
hosted_provider_seen="$work/$transcribed_hosted_result"
[ -f "$hosted_provider_seen" ] || fail "the fake provider wrote no record of what it was asked for"
# **How many requests is two or three, and it is a RACE rather than a property of anything.** One per party
# per stretch that carried any audio. The conversation is always two — the caller and the callee of the
# stereo stretch. The mono stretch before it is the greeting, where the caller usually says nothing, so its
# buffer is empty and skipped; whether one packet got in before the bridge took the tee down is a timing
# accident.
#
# **Measured on four runs, which is the only reason that is stated as a race and not as a shape
# difference.** The bridge shape sent 2 (111724 x2). The host-namespace job sent **3** once — the extra one
# carrying 364 bytes, a single 20 ms frame — and **2** on its very next run. So an `all(.audio_bytes >
# 1000)` was not failing in one compose shape and passing in the other; it was flaky everywhere and the
# host job merely lost the coin toss first. It asserted that no stretch may be short, which is not
# something this feature promises, and the fix is to assert the conversation rather than the count.
hosted_recogniser_requests() {
  jq -c '[.[] | select(.path == "/v1/audio/transcriptions")
    | {answered, key_presented, audio_head, audio_bytes, model, language}]' "$hosted_provider_seen"
}
jq -e '[.[] | select(.path == "/v1/audio/transcriptions")] | length >= 2' \
  "$hosted_provider_seen" >/dev/null || {
  hosted_recogniser_requests >&2
  fail "the recogniser was asked to transcribe fewer than two of this call's channels"
}
# **Every request well formed**, which is the invariant that holds however short a stretch was: a WAV, under
# the model the organisation configured, with the organisation's own key, and answered rather than refused.
jq -e --arg key "$provider_key" '[.[] | select(.path == "/v1/audio/transcriptions")]
  | all(.answered == 200 and .key_presented == $key and .audio_head == "RIFF"
        and .model == "whisper-1")' \
  "$hosted_provider_seen" >/dev/null || {
  hosted_recogniser_requests >&2
  fail "a request to the recogniser was not a WAV under this organisation's own key and model"
}
# **And two of them carried the conversation**, which is the claim that matters and the one a short stretch
# must not be able to satisfy on its own: a floor of 1000 bytes is ~60 ms, far above the single frame above
# and far below the ~7 s each party of this call speaks. Without this, the step would pass on two 20 ms
# frames and call that a transcribed conversation.
jq -e '[.[] | select(.path == "/v1/audio/transcriptions") | select(.audio_bytes > 1000)] | length >= 2' \
  "$hosted_provider_seen" >/dev/null || {
  hosted_recogniser_requests >&2
  fail "fewer than two of this call's channels reached the recogniser with a conversation's worth of \
audio in them"
}
# The summary's own leg, which `summarise: false` above deliberately never exercises.
jq -e '[.[] | select(.path == "/v1/chat/completions")]
  | length >= 1 and all(.answered == 200 and .model == "a-small-model")' \
  "$hosted_provider_seen" >/dev/null || {
  jq -c '[.[] | {path, answered, model}]' "$hosted_provider_seen" >&2
  fail "the transcript was never sent to the language model the organisation named for summaries"
}

# **This transcriber posts a call's transcript TWICE, so the row is read once the posting has settled.**
# The greeting's stretch ends when the bridge detaches the copy — mid-call — and its post is refused `409`
# while the call is up, retrying ten times a second apart. This call's conversation is 7 s, so that window
# straddles the end of the call: the greeting's own post lands, carrying everything recognised so far,
# which at that point is **the caller alone**. Only then does the lock free and the conversation's stretch
# recognise, summarise and post the whole thing. Both are "a call's transcript was stored", and reading the
# row on the strength of the first is a race — one that fails reporting a missing callee, which reads
# exactly like the product fault this step exists to catch.
#
# **Bounded rather than hoped at, and this is the right place for it:** everything the last post needs has
# already been asserted above, on the provider's own record — both channels answered and the summary
# written — and the two posts are serialised on one lock, so the only thing that can still be in flight is
# the post itself. Three seconds with no further store is therefore a round trip's worth of room. The
# number of posts is 1 or 2 (the greeting's stretch posts only if it caught audio before the bridge, which
# is the same timing accident as the request count above) so it is settling that is waited for, never a
# count. Nothing here reads *what* was stored: a wait that did would be waiting for its own conclusion.
#
# **Inferred, and labelled as such: the two-post case has not been seen on this side.** Four bridge-shape
# runs all took the one-post side — the greeting carried nothing, and the progress line below said "stored
# 1 time(s)" each time. That the other side posts twice is read off the retry arithmetic (ten attempts a
# second apart against a 7 s conversation, so the eighth lands after the call's record exists) and it
# co-occurs exactly with the three-segment shape, which is the shape that failed in CI. The gap between
# the two posts is one recognise-and-summarise, so a 1 s poll will usually see both as one increment:
# this settle is the neighbouring hazard closed while here, not the fault that was observed.
hosted_settled=0
for _ in $(seq 30); do
  hosted_stored_seen="$(logged siphon-pbx "a call's transcript was stored")"
  if [ "$hosted_stored_seen" -gt "$hosted_stored_now" ]; then
    hosted_stored_now="$hosted_stored_seen"
    hosted_settled=0
  else
    hosted_settled=$((hosted_settled + 1))
    if [ "$hosted_settled" -ge 3 ]; then
      break
    fi
  fi
  sleep 1
done
printf '   (the transcript was stored %s time(s); the last is the one read below)\n' \
  "$((hosted_stored_now - hosted_stored_before))"

# And the row: both parties, and the summary the flow's step asked for.
hosted_record="$(call_record "$call_id")"
hosted_id="$(jq -r .id <<<"$hosted_record")"
[ -n "$hosted_id" ] && [ "$hosted_id" != null ] ||
  fail "the call this PBX transcribed was not recorded: $hosted_record"
hosted_transcript="$(api_call GET "/calls/$hosted_id/transcript")"
printf '%s\n' "$hosted_transcript" >"$work/hosted-transcript-$run.json"
# **The same checker as the step above, and deliberately NOT asking for one segment per party.** This
# transcriber recognises each stretch of audio as it ends, so it emits one segment per party per stretch
# that carried any — which is the same 2-or-3 race measured on the recogniser's requests fifty lines above,
# arriving in the transcript. A legitimate run of this call produced three segments (the caller at offset 0
# from the greeting, then both parties from the stereo stretch) and the predicate this replaced,
# `[.segments[].speaker] | sort == ["callee", "caller"]`, failed it reporting "a caller and no callee" about
# a transcript that held the callee. **The count is not something this feature promises; both parties being
# in it is**, so that is what is asserted, along with the faults the count used to catch by accident: a
# speaker who is not a party, and a segment repeated exactly.
#
# `--summary` because this flow's step asked for one, and `--callee-after-the-start` because this call was
# answered and anchored for a greeting first — which is what the per-stretch offset exists for, and without
# it the callee's first words would read as having been said during the greeting it was not on yet.
python3 "$here/transcript_check.py" "$work/hosted-transcript-$run.json" \
  --summary --callee-after-the-start ||
  fail "the stored transcript is not a transcript of this conversation (the faults are above)"
# The per-request sizes and not only the total, so the 2-or-3 difference above reads off the progress line
# rather than having to be dug out of a failure.
printf '   (stretches %s; engine handed %s frames; recogniser took %s bytes of audio in %s)\n' \
  "$hosted_stretches" \
  "$hosted_tee_frames" \
  "$(jq '[.[] | select(.path == "/v1/audio/transcriptions") | .audio_bytes] | add' "$hosted_provider_seen")" \
  "$(jq -c '[.[] | select(.path == "/v1/audio/transcriptions") | .audio_bytes]' "$hosted_provider_seen")"

fi
if step 2 "a transcribe step at the top of a flow, before anything answers: the copy starts at the answer and the step is not failed"; then
# **Where an author puts the step to have the whole call transcribed, and the shape that failed on a real
# call.** Every flow above transcribes *after* a greeting has answered. Here the step runs first, on a call
# nothing has answered, so the engine has no audio to copy. That used to be read as a refusal: the flow took
# the step's failed port — and the intent it left behind was asked for again at the bridge, so the call was
# transcribed after the flow had been told it was not.
#
# The failed port hangs up, so which port the step took is on the wire rather than only in a trace: the
# caller's scenario below completes only if the call went on to its greeting and its carrier.
start_fake_provider "provider-transcribe-first-$run.json" --transcript "Is this the sales desk?"
early_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Transcribed from the top",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550183"]}},
    {id: "listen", position: {x: 200, y: 0}, block: {type: "transcribe", summarise: false}},
    {id: "greeting", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "onward", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}},
    {id: "bye", position: {x: 400, y: 200}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "listen"},
    {from: "listen", port: "next", to: "greeting"},
    {from: "listen", port: "failed", to: "bye"},
    {from: "greeting", port: "next", to: "onward"}
  ]
}')")"
[ -n "$early_flow" ] || fail "the transcribe-first flow was not published"

early_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6092 \
  -m 10 -timeout 120s)"

call_id="e2e-transcribed-from-the-top-$run@example.invalid"
early_waiting_before="$(logged siphon-pbx "the copy for the transcriber starts when it is answered")"
early_started_before="$(logged siphon-pbx "the copy of its audio the flow asked for earlier is on its way")"
early_reissues_before="$(logged siphon-pbx "the copy of the call's audio is running again")"
early_refusals_before="$(logged siphon-pbx "the call's audio could not be copied to the transcriber")"
early_stored_before="$(logged siphon-pbx "a call's transcript was stored")"

if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transcribed_uac.xml \
  -i "$stack_address" -p 5078 -mi "$stack_address" -mp 6078 \
  -s +15550183 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$early_carrier" 2>&1 | tail -n 30 >&2
  docker rm --force "$early_carrier" >/dev/null 2>&1 || true
  stop_fake_provider transcribe-first || true
  fail "the call whose flow transcribes from the top did not complete: on the step's failed port it is \
hung up before its greeting"
fi

early_transcript_stored=""
for _ in $(seq 90); do
  if [ "$(logged siphon-pbx "a call's transcript was stored")" -gt "$early_stored_before" ]; then
    early_transcript_stored=1
    break
  fi
  sleep 1
done
docker rm --force "$early_carrier" >/dev/null 2>&1 || true
stop_fake_provider transcribe-first
[ -n "$early_transcript_stored" ] || {
  compose logs --no-color voice-runtime 2>&1 | tail -n 60 >&2
  fail "no transcript was stored for a call whose flow asked for one before it was answered"
}

# The step waited rather than failed, the copy started at the answer, and the bridge put it back.
[ "$(logged siphon-pbx "the copy for the transcriber starts when it is answered")" -gt "$early_waiting_before" ] ||
  fail "siphon-pbx did not report holding the copy until the call had audio"
[ "$(logged siphon-pbx "the copy of its audio the flow asked for earlier is on its way")" -gt "$early_started_before" ] ||
  fail "siphon-pbx did not report starting the held copy once the call was answered"
[ "$(logged siphon-pbx "the copy of the call's audio is running again")" -gt "$early_reissues_before" ] ||
  fail "siphon-pbx did not report re-starting the copy after the two parties were joined"
# The negative, with the three positives above beside it: this line is what the fault logged.
[ "$(logged siphon-pbx "the call's audio could not be copied to the transcriber")" -eq "$early_refusals_before" ] ||
  fail "the engine was asked to copy the audio of a call that had none, and refused"

early_record="$(call_record "$call_id")"
jq -e '.trace | any(.node == "listen" and .step == "left" and .port == "next")' \
  <<<"$early_record" >/dev/null ||
  fail "the transcribe step did not take its next port: \
$(jq -c '[.trace[] | select(.node == "listen")]' <<<"$early_record")"
# And the order the flow ran in, so "next" is not a step that simply came after the greeting anyway.
jq -e '[.trace[] | select(.step == "entered") | .node] | index("listen") < index("greeting")' \
  <<<"$early_record" >/dev/null ||
  fail "the transcribe step did not run before the greeting, so this step proves nothing"
early_id="$(jq -r .id <<<"$early_record")"
api_call GET "/calls/$early_id/transcript" >"$work/early-transcript-$run.json"
python3 "$here/transcript_check.py" "$work/early-transcript-$run.json" --callee-after-the-start ||
  fail "the stored transcript is not a transcript of this conversation (the faults are above)"

fi
if step 2 "a translated call: both parties are split to the translator, its brief says whose channel is whose, and the call keeps how long it was translated"; then
cp "$here/stub_translator.py" "$work/scenarios/stub_translator.py"
# The stub reuses the transcriber stub's RFC 6455 framing rather than carrying a third copy of it.
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/invite_transcribed_uac.xml" "$work/scenarios/invite_transcribed_uac.xml"
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"

translator_secret="a-translator-secret-for-this-run"
translator_port=9201
# On loopback with a secret, for the reason the transcriber's is: `ws://` is legitimate to this run's own
# address, and the secret is what the brief is read with.
api_call PUT /translator "$(jq -cn --arg host "$stack_address" --arg port "$translator_port" \
  --arg secret "$translator_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.translator.has_secret == true and .translator.protected == true' >/dev/null ||
  fail "the translator was not configured"

translated_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Translated conversation",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550190"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "translate", position: {x: 400, y: 0}, block: {type: "translate", caller_language: "en",
      callee_language: {kind: "fixed", language: "nl"}}},
    {id: "onward", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "translate"},
    {from: "translate", port: "next", to: "onward"},
    {from: "translate", port: "failed", to: "onward"}
  ]
}')")"
# Both of the step's ports reach the dial out, so the call is placed whether or not it is translated: that is
# what lets the assertions tell "translated" from "not translated" without the two also differing in whether
# the far end was called.

translator_container="$(start_translator_stub --connections 1 --max-secs 25)"
# `-m 10` for the reason the transcription step gives: siphon-sip health-probes a gateway with an OPTIONS.
translated_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"

call_id="e2e-translated-$run@example.invalid"
splits_before="$(logged siphon-pbx "the media engine split the call")"
handed_before="$(logged siphon-pbx "its two parties are handed to the translator")"
engine_lines_before="$(engine_log | wc -l)"
if ! translate_call +15550190 "$call_id"; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$translator_container" 2>&1 | tail -n 30 >&2
  docker logs "$translated_carrier" 2>&1 | tail -n 20 >&2
  fail "the translated conversation did not complete"
fi
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-$run.log" 2>&1 || true
docker rm --force "$translator_container" >/dev/null 2>&1 || true
docker rm --force "$translated_carrier" >/dev/null 2>&1 || true
translator_saw="$(grep -F 'summary: ' "$work/translator-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
[ -n "$translator_saw" ] || {
  tail -n 40 "$work/translator-$run.log" >&2
  fail "the stub translator printed no summary, so the call was never split to it"
}
jq -e '.streams | length == 1' <<<"$translator_saw" >/dev/null || {
  printf '%s\n' "$translator_saw" >&2
  fail "the engine dialled the translator $(jq -r '.streams | length' <<<"$translator_saw") time(s), not once"
}
# The stream is stereo, which is what makes the two parties tellable apart at all.
jq -e '.streams[0] | .channels == 2 and .start != null' <<<"$translator_saw" >/dev/null || {
  printf '%s\n' "$translator_saw" >&2
  fail "the split was not a two-channel stream"
}
# **Speech on both channels**, which is the feature: a split that opens and carries one party, or neither,
# is its likeliest failure.
jq -e '.streams[0] | .frames > 0 and .spoke == [true, true]' <<<"$translator_saw" >/dev/null || {
  printf '%s\n' "$translator_saw" >&2
  fail "the translator did not hear both parties: $(jq -c '.streams[0] | {frames, peaks}' <<<"$translator_saw")"
}
# And it sent a tone back on each channel, which is the half that makes each party hear the translator.
jq -e '.streams[0].sent_frames > 0' <<<"$translator_saw" >/dev/null ||
  fail "the stub translator sent nothing back to the parties"
# The brief, read with the secret, and refused for a credential that is not the translator's.
jq -e '.streams[0].brief_status == 200 and .streams[0].wrong_secret_status == 404' \
  <<<"$translator_saw" >/dev/null || {
  printf '%s\n' "$translator_saw" >&2
  fail "the brief was not served to the translator alone: $(jq -c '.streams[0] | {brief_status, wrong_secret_status}' <<<"$translator_saw")"
}
# **Whose channel is whose**, which the engine's own `start` frame cannot say: channel 0 is the caller, whose
# Call-ID is the call's own, and channel 1 the carrier's leg, which is a Call-ID siphon-sip made.
jq -e --arg call "$call_id" '.streams[0].brief
  | .call_id == $call
    and .caller.role == "caller" and .caller.language == "en" and .caller.sip_call_id == $call
    and .callee.role == "callee" and .callee.language == "nl"
    and (.channels | length) == 2
    and .channels[0].channel == 0 and .channels[0].role == "caller" and .channels[0].sip_call_id == $call
    and .channels[1].channel == 1 and .channels[1].role == "callee"
    and (.channels[1].sip_call_id | type == "string" and length > 0 and . != $call)' \
  <<<"$translator_saw" >/dev/null || {
  printf '%s\n' "$translator_saw" >&2
  fail "the translator's brief does not name the caller and the carrier on their channels: \
$(jq -c '.streams[0].brief' <<<"$translator_saw")"
}
# siphon-pbx's own account, the half the stub cannot see.
[ "$(logged siphon-pbx "the media engine split the call")" -gt "$splits_before" ] ||
  fail "siphon-pbx never reported the engine splitting the call"
[ "$(logged siphon-pbx "its two parties are handed to the translator")" -gt "$handed_before" ] ||
  fail "siphon-pbx did not report handing the two parties to the translator once they were joined"
# The engine's own counters for each leg: both were sent audio (the stub's tones) and both sent some.
translated_legs="$(translated_legs "$engine_lines_before")"
printf '%s\n' "$translated_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the translated call: $translated_legs"
for leg in near far; do
  [ "$(translated_leg_field "$translated_legs" "$leg" packets_in)" -gt 0 ] &&
    [ "$(translated_leg_field "$translated_legs" "$leg" packets_out)" -gt 0 ] ||
    fail "the $leg leg of the translated call carried no media both ways: $translated_legs"
done
# The call's record: how long it was translated, and the end the engine reported.
translated_record="$(call_record "$call_id")"
jq -e '.translated_secs > 0 and (.translation_end_reason | type == "string")' \
  <<<"$translated_record" >/dev/null ||
  fail "the translated call was kept as $translated_record"
printf '   (translator heard peaks %s over %s frames, sent %s; kept %s s, ended %s)\n' \
  "$(jq -c '.streams[0].peaks' <<<"$translator_saw")" \
  "$(jq -r '.streams[0].frames' <<<"$translator_saw")" \
  "$(jq -r '.streams[0].sent_frames' <<<"$translator_saw")" \
  "$(jq -r '.translated_secs' <<<"$translated_record")" \
  "$(jq -r '.translation_end_reason' <<<"$translated_record")"

fi
if step 2 "a translator that hangs up mid-call: the split is stopped at once, the call stays up and the parties hear each other again"; then
# **Never left silent.** After a split ends for any reason but a detach, the engine leaves both parties
# isolated and the call silent until the controller stops the split. The stub closes its socket three
# seconds in; the caller stays another four. The scenario completing proves the call was not hung up, and the
# per-leg counters prove audio crossed after the split was lifted.
translator_container="$(start_translator_stub --connections 1 --max-secs 25 --close-after 3)"
translated_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"
call_id="e2e-translator-hangs-up-$run@example.invalid"
isolated_before="$(logged siphon-pbx "the translation ended and left the parties isolated from each other")"
lifted_before="$(logged siphon-pbx "the split was stopped and the call carries on untranslated")"
engine_lines_before="$(engine_log | wc -l)"
if ! translate_call +15550190 "$call_id"; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$translator_container" 2>&1 | tail -n 30 >&2
  docker logs "$translated_carrier" 2>&1 | tail -n 20 >&2
  docker rm --force "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
  fail "the call whose translator hung up did not complete: it was ended instead of being made audible again"
fi
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-closes-$run.log" 2>&1 || true
docker rm --force "$translator_container" >/dev/null 2>&1 || true
docker rm --force "$translated_carrier" >/dev/null 2>&1 || true
closing_saw="$(grep -F 'summary: ' "$work/translator-closes-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
jq -e '.streams | length == 1 and (.[0].closed_by == "the translator") and (.[0].frames > 0)' \
  <<<"${closing_saw:-null}" >/dev/null || {
  printf '%s\n' "$closing_saw" >&2
  fail "the stub translator did not serve the split and then hang up on it"
}
[ "$(logged siphon-pbx "the translation ended and left the parties isolated from each other")" -gt "$isolated_before" ] ||
  fail "siphon-pbx did not report the split ending with the parties isolated"
[ "$(logged siphon-pbx "the split was stopped and the call carries on untranslated")" -gt "$lifted_before" ] ||
  fail "siphon-pbx did not stop the split, so the parties would have stayed silent"
closed_legs="$(translated_legs "$engine_lines_before")"
printf '%s\n' "$closed_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call: $closed_legs"
# **Audio flowed after the split was lifted.** The stub sent a tone for three seconds, and the caller streams
# for about four more: both legs have to have sent well past what three seconds alone is (150 packets at
# 20 ms), which only the relay carrying the parties' own audio to each other can account for.
for leg in near far; do
  [ "$(translated_leg_field "$closed_legs" "$leg" packets_out)" -gt 150 ] ||
    fail "the $leg leg sent too little after the translator hung up, so the parties were not heard again: $closed_legs"
done
closed_record="$(call_record "$call_id")"
jq -e '.translation_end_reason == "ws_closed" and .translated_secs > 0' <<<"$closed_record" >/dev/null ||
  fail "the call whose translator hung up was kept as $closed_record"

fi
if step 2 "an organisation with no translator, the same flow: the step takes failed and the call connects direct"; then
# **The positive and negative control for the two steps above.** The flow is the same one and the call the
# same call; the only difference is that the organisation has no translator, so the step takes `failed` (which
# the flow also wires to the dial out, so the far end is called either way) and nothing is split. Without the
# translated call beside it this would pass for a flow that never had a Translate step.
api_call DELETE /translator >/dev/null || fail "the translator was not removed"
api_call GET /translator | jq -e '(.translator // null) == null' >/dev/null ||
  fail "the organisation still has a translator after removing it"
translator_container="$(start_translator_stub --connections 1 --max-secs 10 --accept-secs 14)"
translated_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"
call_id="e2e-untranslated-$run@example.invalid"
splits_before="$(logged siphon-pbx "the media engine split the call")"
if ! translate_call +15550190 "$call_id"; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$translated_carrier" 2>&1 | tail -n 20 >&2
  docker rm --force "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
  fail "the call of an organisation with no translator did not connect"
fi
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-none-$run.log" 2>&1 || true
docker rm --force "$translator_container" >/dev/null 2>&1 || true
docker rm --force "$translated_carrier" >/dev/null 2>&1 || true
none_saw="$(grep -F 'summary: ' "$work/translator-none-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
jq -e '.streams | length == 0' <<<"${none_saw:-null}" >/dev/null || {
  printf '%s\n' "$none_saw" >&2
  fail "the engine dialled a translator an organisation does not have"
}
[ "$(logged siphon-pbx "the media engine split the call")" -eq "$splits_before" ] ||
  fail "a call of an organisation with no translator was split"
untranslated_record="$(call_record "$call_id")"
jq -e '(.translated_secs // null) == null
  and (.trace | any(.node == "translate" and .step == "left" and .port == "failed"))
  and (.trace | any(.node == "onward" and .step == "entered"))' <<<"$untranslated_record" >/dev/null ||
  fail "the untranslated call did not take the step's failed port and connect: $untranslated_record"

fi
if step 2 "a direct call is switched to the translator through the API, split, switched off again, and the parties hear each other"; then
cp "$here/stub_translator.py" "$work/scenarios/stub_translator.py"
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/invite_translated_midcall_uac.xml" "$work/scenarios/invite_translated_midcall_uac.xml"
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
translator_secret="a-translator-secret-for-this-run"
translator_port=9201
api_call PUT /translator "$(jq -cn --arg host "$stack_address" --arg port "$translator_port" \
  --arg secret "$translator_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.translator.has_secret == true' >/dev/null || fail "the translator was not configured"
# **No Translate step anywhere in this flow**: the call is a plain greeting and a dial out, so a split on it is
# the API's doing and nothing else's.
direct_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Direct conversation, translated on request",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550191"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "onward", position: {x: 400, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "onward"}
  ]
}')")"
languages='{"caller_language": "en", "callee_language": "nl"}'
translator_container="$(start_translator_stub --connections 1 --max-secs 40 --accept-secs 60)"
translated_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"
call_id="e2e-midcall-translated-$run@example.invalid"
splits_before="$(logged siphon-pbx "the media engine split the call")"
switched_on_before="$(logged siphon-pbx "translation was switched on mid-call and the engine split the call")"
switched_off_before="$(logged siphon-pbx "translation was switched off and the parties hear each other directly")"
engine_lines_before="$(engine_log | wc -l)"
caller_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_translated_midcall_uac.xml \
  -i "$stack_address" -p 5076 -mi "$stack_address" -mp 6076 \
  -s +15550191 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060")"
# Listed, and untranslated: the state a call is in until somebody asks.
for _ in $(seq 120); do
  [ "$(translation_listed "$call_id")" = off ] && break
  sleep 0.25
done
[ "$(translation_listed "$call_id")" = off ] || {
  api_call GET /calls/live >&2 || true
  docker logs "$caller_container" 2>&1 | tail -n 30 >&2 || true
  fail "the direct call is not in the organisation's live calls as untranslated"
}
# A switch-off before there is anything to switch off is refused, beside the switch-off that works below.
off_early="$(switch_translation DELETE "$call_id")"
[ "$(head -n 1 <<<"$off_early")" = 409 ] &&
  tail -n +2 <<<"$off_early" | jq -e '.error.code == "not_translating"' >/dev/null ||
  fail "switching off the translation of a call that has none was answered $off_early"
# On, once the dial has been answered. A language neither extension's user holds is named in the request, as a
# program does for a carrier's call.
on_answer="$(switch_translation_on_when_connected "$call_id" "$languages")"
[ "$(head -n 1 <<<"$on_answer")" = 204 ] || {
  printf '%s\n' "$on_answer" >&2
  docker logs "$caller_container" 2>&1 | tail -n 30 >&2 || true
  docker logs "$translator_container" 2>&1 | tail -n 20 >&2 || true
  fail "the direct call was not switched to the translator: $on_answer"
}
wait_for_translation_listed "$call_id" on
[ "$(logged siphon-pbx "the media engine split the call")" -gt "$splits_before" ] || {
  for _ in $(seq 40); do
    [ "$(logged siphon-pbx "the media engine split the call")" -gt "$splits_before" ] && break
    sleep 0.25
  done
  [ "$(logged siphon-pbx "the media engine split the call")" -gt "$splits_before" ] ||
    fail "siphon-pbx never reported the engine splitting the call it switched on"
}
# Already on: refused, beside the 204 that switched it.
again="$(switch_translation POST "$call_id" "$languages")"
[ "$(head -n 1 <<<"$again")" = 409 ] &&
  tail -n +2 <<<"$again" | jq -e '.error.code == "already_translating"' >/dev/null ||
  fail "switching on a call that is translated was answered $again"
# Long enough for the stub to hear both parties and for the engine to count what it sent each of them.
sleep 3
off_answer="$(switch_translation DELETE "$call_id")"
[ "$(head -n 1 <<<"$off_answer")" = 204 ] || {
  printf '%s\n' "$off_answer" >&2
  fail "the translated call was not switched off: $off_answer"
}
wait_for_translation_listed "$call_id" off
# The caller's half ran to its end, which is the call staying up through both switches.
if ! timeout 90 docker wait "$caller_container" | grep -q '^0$'; then
  docker logs "$caller_container" 2>&1 | tail -n 40 >&2 || true
  docker rm --force "$translator_container" "$translated_carrier" "$caller_container" >/dev/null 2>&1 || true
  fail "the call that was switched to the translator and back did not run to its end"
fi
docker rm --force "$caller_container" >/dev/null 2>&1 || true
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-midcall-$run.log" 2>&1 || true
docker rm --force "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
midcall_saw="$(grep -F 'summary: ' "$work/translator-midcall-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
[ -n "$midcall_saw" ] || {
  tail -n 40 "$work/translator-midcall-$run.log" >&2
  fail "the stub translator printed no summary, so the call was never split to it"
}
# Split once, and both parties heard by it: the feature, and not merely a verb that was accepted.
jq -e '.streams | length == 1' <<<"$midcall_saw" >/dev/null ||
  fail "the engine dialled the translator $(jq -r '.streams | length' <<<"$midcall_saw") time(s), not once"
jq -e '.streams[0] | .channels == 2 and .frames > 0 and .spoke == [true, true] and .sent_frames > 0' \
  <<<"$midcall_saw" >/dev/null || {
  printf '%s\n' "$midcall_saw" >&2
  fail "the translator did not hear both parties of the call switched to it: $(jq -c '.streams[0] | {channels, frames, peaks}' <<<"$midcall_saw")"
}
# The brief is the one the request named: the languages it gave, and whose channel is whose.
jq -e --arg call "$call_id" '.streams[0].brief_status == 200 and (.streams[0].brief
  | .call_id == $call and .caller.language == "en" and .callee.language == "nl"
    and .channels[0].role == "caller" and .channels[1].role == "callee"
    and (.channels[1].sip_call_id | type == "string" and length > 0 and . != $call))' \
  <<<"$midcall_saw" >/dev/null || {
  printf '%s\n' "$midcall_saw" >&2
  fail "the translator's brief is not the switched call's: $(jq -c '.streams[0].brief' <<<"$midcall_saw")"
}
# siphon-pbx's own account of both switches.
[ "$(logged siphon-pbx "translation was switched on mid-call and the engine split the call")" -gt "$switched_on_before" ] ||
  fail "siphon-pbx did not report switching the call's translation on"
[ "$(logged siphon-pbx "translation was switched off and the parties hear each other directly")" -gt "$switched_off_before" ] ||
  fail "siphon-pbx did not report switching the call's translation off"
# **The parties hear each other again.** While the split was on, each leg was sent the translator's tone (one
# packet per frame the stub sent) and none of the other party's audio, so what a leg sent beyond those is the
# relay carrying the parties to each other. The capture is twelve seconds, the split about three and a half of
# them: the floor is five seconds' worth, of which at most the second before the split is not after it.
midcall_legs="$(translated_legs "$engine_lines_before")"
printf '%s\n' "$midcall_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the switched call: $midcall_legs"
tone_packets="$(jq -r '.streams[0].sent_frames' <<<"$midcall_saw")"
for leg in near far; do
  [ "$(translated_leg_field "$midcall_legs" "$leg" packets_in)" -gt 0 ] &&
    [ "$(($(translated_leg_field "$midcall_legs" "$leg" packets_out) - tone_packets))" -gt 250 ] ||
    fail "the $leg leg carried too little direct audio ($(translated_leg_field "$midcall_legs" "$leg" packets_out) packets out, $tone_packets of them the translator's), so the parties did not hear each other after the switch-off: $midcall_legs"
done
# The call's record and the audit log.
midcall_record="$(call_record "$call_id")"
jq -e '.translated_secs > 0 and .translation_end_reason == "switched_off"' <<<"$midcall_record" >/dev/null ||
  fail "the switched call was kept as $midcall_record"
api_call GET /audit | jq -e --arg call "$call_id" \
  'any(.[]; .action == "call.translation_on" and .subject == $call)
   and any(.[]; .action == "call.translation_off" and .subject == $call)' >/dev/null ||
  fail "switching the call's translation was not written to the audit log"
printf '   (translator heard peaks %s over %s frames; kept %s s, ended %s)\n' \
  "$(jq -c '.streams[0].peaks' <<<"$midcall_saw")" "$(jq -r '.streams[0].frames' <<<"$midcall_saw")" \
  "$(jq -r '.translated_secs' <<<"$midcall_record")" "$(jq -r '.translation_end_reason' <<<"$midcall_record")"

fi
if step 2 "switching a direct call to the translator for an organisation with no translator is refused 422 and splits nothing"; then
# **The negative to the step above's positive**: the same flow, the same call and the same request, and the only
# difference is that the organisation has no translator. The 204 above is what makes this 422 a statement about
# the translator and not about the request or the call.
api_call DELETE /translator >/dev/null || fail "the translator was not removed"
api_call GET /translator | jq -e '(.translator // null) == null' >/dev/null ||
  fail "the organisation still has a translator after removing it"
translator_container="$(start_translator_stub --connections 1 --max-secs 10 --accept-secs 14)"
translated_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6091 \
  -m 10 -timeout 120s)"
call_id="e2e-midcall-untranslated-$run@example.invalid"
splits_before="$(logged siphon-pbx "the media engine split the call")"
caller_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_translated_midcall_uac.xml \
  -i "$stack_address" -p 5076 -mi "$stack_address" -mp 6076 \
  -s +15550191 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060")"
for _ in $(seq 120); do
  [ "$(translation_listed "$call_id")" = off ] && break
  sleep 0.25
done
refused="$(switch_translation_on_when_connected "$call_id" "$languages")"
[ "$(head -n 1 <<<"$refused")" = 422 ] &&
  tail -n +2 <<<"$refused" | jq -e '.error.code == "no_translator"' >/dev/null || {
  printf '%s\n' "$refused" >&2
  docker rm --force "$caller_container" "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
  fail "switching a call of an organisation with no translator was answered $refused"
}
# The call carries on direct to its own end.
if ! timeout 90 docker wait "$caller_container" | grep -q '^0$'; then
  docker logs "$caller_container" 2>&1 | tail -n 40 >&2 || true
  docker rm --force "$translator_container" "$translated_carrier" "$caller_container" >/dev/null 2>&1 || true
  fail "the call whose translation was refused did not run to its end"
fi
docker rm --force "$caller_container" >/dev/null 2>&1 || true
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-midcall-none-$run.log" 2>&1 || true
docker rm --force "$translator_container" "$translated_carrier" >/dev/null 2>&1 || true
none_saw="$(grep -F 'summary: ' "$work/translator-midcall-none-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
jq -e '.streams | length == 0' <<<"${none_saw:-null}" >/dev/null ||
  fail "the engine dialled a translator an organisation does not have"
[ "$(logged siphon-pbx "the media engine split the call")" -eq "$splits_before" ] ||
  fail "a call of an organisation with no translator was split"
[ "$(translation_listed "$call_id")" != on ] || fail "the refused call is listed as translated"
jq -e '(.translated_secs // null) == null' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the refused call was kept as translated"

fi
if step 2 "a cap on translated calls: past it the Translate step takes failed and the call connects direct, a switch-on mid-call is refused 409, and below it the same calls are translated"; then
cp "$here/stub_translator.py" "$work/scenarios/stub_translator.py"
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/invite_transcribed_uac.xml" "$work/scenarios/invite_transcribed_uac.xml"
cp "$here/invite_translated_midcall_uac.xml" "$work/scenarios/invite_translated_midcall_uac.xml"
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
translator_secret="a-translator-secret-for-this-run"
translator_port=9201
api_call PUT /translator "$(jq -cn --arg host "$stack_address" --arg port "$translator_port" \
  --arg secret "$translator_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.translator.has_secret == true' >/dev/null || fail "the translator was not configured"
# Two flows. Both ports of the Translate step reach the dial out in the first, so the call connects whether or not
# it is translated; the second has no Translate step at all, so a split on it is the API's doing.
capped_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Translated conversation under a cap",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550136"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "translate", position: {x: 400, y: 0}, block: {type: "translate", caller_language: "en",
      callee_language: {kind: "fixed", language: "nl"}}},
    {id: "onward", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "translate"},
    {from: "translate", port: "next", to: "onward"},
    {from: "translate", port: "failed", to: "onward"}
  ]
}')")"
lead_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" --arg trunk "$carrier_trunk" '{
  name: "Direct conversation that holds a translation slot",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550135"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "onward", position: {x: 400, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "onward"}
  ]
}')")"
seconds_before="$(metric "siphon_pbx_translation_seconds_total{organisation=\"$organisation\"}")"
seconds_before="${seconds_before:-0}"

# **At a cap of one**: the lead call holds the slot, so the second call's Translate step takes failed (and the
# flow dials out regardless, so it connects direct), and a switch-on of it mid-call is refused 409.
refused_before="$(logged siphon-pbx "so the call is not translated: the step takes its failed port")"
operator_call PUT "/operator/organisations/$organisation/translation-limit" '{"concurrent": 1}' |
  jq -e --arg id "$organisation" 'any(.organisations[]; .id == $id and .limit == 1)' >/dev/null ||
  fail "the organisation's cap was not set to one"
translation_cap_pair capped 1
# One stream only (asserted by the helper): the second call was never translated, and connected direct.
jq -e '(.translated_secs // null) == null
  and (.trace | any(.node == "translate" and .step == "left" and .port == "failed"))
  and (.trace | any(.node == "onward" and .step == "entered"))
  and (.trace | tostring | contains("the organisation'"'"'s limit of 1 translated call at once is reached"))' \
  <<<"$cap_second_record" >/dev/null ||
  fail "the second call did not take the step's failed port naming the limit and connect direct: $cap_second_record"
jq -e '.final_code == 200' <<<"$cap_second_record" >/dev/null ||
  fail "the second call, refused its translation, was not connected: $cap_second_record"
[ "$(logged siphon-pbx "so the call is not translated: the step takes its failed port")" -gt "$refused_before" ] ||
  fail "siphon-pbx did not log the limit that sent the step to its failed port"
# The slot is given back when the lead call ends: nothing is in use now.
operator_call GET /operator/translation-limits |
  jq -e --arg id "$organisation" 'any(.organisations[]; .id == $id and .in_use == 0) and .deployment.in_use == 0' >/dev/null ||
  fail "the translation slots were not given back when the calls ended: $(operator_call GET /operator/translation-limits)"

# **The positive control, one above**: the same two calls, the same flows and the same translator, with the cap
# raised to two. The second call is now translated, and the translator saw both.
operator_call PUT "/operator/organisations/$organisation/translation-limit" '{"concurrent": 2}' |
  jq -e --arg id "$organisation" 'any(.organisations[]; .id == $id and .limit == 2)' >/dev/null ||
  fail "the organisation's cap was not raised to two"
translation_cap_pair raised 2
jq -e '.translated_secs > 0 and (.trace | any(.node == "translate" and .step == "left" and .port == "next"))' \
  <<<"$cap_second_record" >/dev/null ||
  fail "the second call, below the cap, was not translated: $cap_second_record"

# The deployment's cap counts every organisation together, and is named as such. The organisation has none of its
# own now, so it is the deployment's that refuses.
operator_call PUT "/operator/organisations/$organisation/translation-limit" '{"concurrent": null}' >/dev/null ||
  fail "the organisation's cap was not cleared"
operator_call PUT /operator/translation-limits '{"concurrent": 1}' |
  jq -e '.deployment.limit == 1' >/dev/null || fail "the deployment's cap was not set to one"
translation_cap_pair deployment 1
jq -e '(.translated_secs // null) == null
  and (.trace | tostring | contains("the deployment'"'"'s limit of 1 translated call at once is reached"))' \
  <<<"$cap_second_record" >/dev/null ||
  fail "the deployment's cap did not send the second call's step to failed, named: $cap_second_record"
operator_call PUT /operator/translation-limits '{"concurrent": null}' >/dev/null ||
  fail "the deployment's cap was not cleared"

# Metering: what was translated is counted per organisation on the metrics, and is on the Storage page's usage
# for the month, which is what a reseller bills by.
seconds_after="$(metric "siphon_pbx_translation_seconds_total{organisation=\"$organisation\"}")"
[ -n "$seconds_after" ] && [ "$seconds_after" -gt "$seconds_before" ] ||
  fail "siphon_pbx_translation_seconds_total did not rise for the organisation (was $seconds_before, is ${seconds_after:-absent})"
usage="$(operator_call GET "/operator/storage?month=$(date -u +%Y-%m)")"
jq -e --arg id "$organisation" '.translation.translated_secs > 0
  and any(.translation.organisations[]; .id == $id and .translated_secs > 0 and .translated_calls > 0)' \
  <<<"$usage" >/dev/null || fail "the Storage page's translated time is empty after translated calls: $(jq -c .translation <<<"$usage")"
# The metric and the page count the same seconds, up to calls still to be written: the calls of this step are over.
printf '   (the cap held a second call off the translator at one and let it through at two; counted %s s, the page says %s s)\n' \
  "$seconds_after" "$(jq -r --arg id "$organisation" '.translation.organisations[] | select(.id == $id) | .translated_secs' <<<"$usage")"
# The audit log names who changed each cap.
api_call GET /audit | jq -e 'any(.[]; .action == "translation_limit.set")' >/dev/null ||
  fail "changing the cap was not written to the audit log"
api_call DELETE /translator >/dev/null || fail "the translator was not removed"

fi
if step 2 "a block of numbers, claimed without a row per number: a number inside it reaches the flow, one outside it does not"; then
# What an organisation acquiring a block of numbers needs. The flow names no number at all: it claims the
# ten consecutive numbers +15550140 to +15550149, and every call below is the same shape as a real inbound
# one — from the configured carrier, to a number no row names.
block_flow="$(publish_flow '{
  "name": "Sales block",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": [],
      "ranges": [{"from": "+15550140", "to": "+15550149"}], "catch_all": false}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}')"
# A number inside the block, delivered without the + as this carrier delivers a DID, and again with it: one
# number either way.
for dialled in 15550143 +15550147; do
  call_id="e2e-block-$dialled-$run@example.invalid"
  place_call "$dialled" 480 "$call_id"
  record="$(call_record "$call_id")"
  jq -e --arg flow "$block_flow" --arg number "$dialled" \
    '.final_code == 480 and .flow_id == $flow and .dialled_number == $number' \
    <<<"$record" >/dev/null || fail "the number $dialled inside the claimed block was kept as $record"
done
# And the numbers either side of the block are still nobody's, which is what stops a block from reading as a
# claim on everything: without this pair, "it reached the flow" would pass for a block that matched any
# number at all.
for outside in 15550139 15550150; do
  call_id="e2e-outside-block-$outside-$run@example.invalid"
  place_call "$outside" 404 "$call_id"
done

fi
if step 2 "a number named outright beats the block that holds it, live"; then
# The reason exact and block are ordered rather than left to whichever row is found first: "the block goes
# to sales except this one desk" is the ordinary thing to want, and getting it wrong connects the call to
# the wrong department without anybody noticing.
direct_flow="$(publish_flow '{
  "name": "Direct line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550145"]}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}')"
call_id="e2e-direct-in-block-$run@example.invalid"
place_call 15550145 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$direct_flow" '.flow_id == $flow' <<<"$record" >/dev/null ||
  fail "the number named outright did not win over the block holding it: $record"
# Its neighbour in the same block still reaches the block, so the direct line took one number rather than
# the whole block with it.
call_id="e2e-block-neighbour-$run@example.invalid"
place_call 15550146 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$block_flow" '.flow_id == $flow' <<<"$record" >/dev/null ||
  fail "the neighbour of the direct line stopped reaching the block: $record"

fi
if step 2 "every other number of the organisation: the 404 above becomes the catch-all, and a stranger is still dropped"; then
# +15550199 was refused 404 from this very source a few steps ago, and is refused again at the end of this
# step once the catch-all is taken away. That pair is the assertion: on its own, "it reached the flow" would
# read the same with the whole lookup taken out.
catch_all_flow="$(publish_flow '{
  "name": "Everything else",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": [],
      "ranges": [], "catch_all": true}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}')"
call_id="e2e-catch-all-$run@example.invalid"
place_call +15550199 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$catch_all_flow" '.final_code == 480 and .flow_id == $flow' <<<"$record" >/dev/null ||
  fail "a number of the organisation that no flow claims did not reach its catch-all: $record"
# It is the least specific claim there is: everything claimed above still reaches its own flow, so the
# catch-all has not swallowed the flows it sits behind.
for claimed in "+15550100:$hang_up_flow" "15550146:$block_flow" "15550145:$direct_flow"; do
  number="${claimed%%:*}"
  claimant="${claimed##*:}"
  call_id="e2e-still-claimed-$number-$run@example.invalid"
  place_call "$number" 480 "$call_id"
  record="$(call_record "$call_id")"
  jq -e --arg flow "$claimant" '.flow_id == $flow' <<<"$record" >/dev/null ||
    fail "$number stopped reaching the flow that claims it once a catch-all existed: $record"
done
# AND THE ONE THAT MATTERS: a catch-all must not make this stack answer an enumeration sweep again. The
# loopback carrier declares this run's own address only, so the second address in this run's /24 is a
# source no trunk names — a stranger, which is
# owed nothing whatever the organisation's catch-all says. A stranger has no organisation here for a
# catch-all to belong to, and that is why.
dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
call_id="e2e-stranger-vs-catch-all-$run@example.invalid"
place_dropped_call +15550199 "$call_id" "$stranger_address"
for _ in $(seq 20); do
  dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  [ "$dropped_after" != "$dropped_before" ] && break
  sleep 0.5
done
[ "$dropped_after" = "$((dropped_before + 1))" ] ||
  fail "a stranger's call was not dropped while a catch-all was published: the drop counter went from \
$dropped_before to $dropped_after"

# A trunk host of ANOTHER organisation that does not resolve must not take this organisation's catch-all
# away. The second organisation's only trunk is named by DNS and cannot resolve, so the sweep leaves a host
# unresolved and every address is "unsettled": another organisation's name could be at it. This
# organisation's carrier is known by address, so the call is still its own, and while names are unsettled the
# catch-all takes only the organisation's own numbers.
unsettled_cookies="$work/unsettled-cookies"
unsettled_call() { request unsettled.test "$unsettled_cookies" "$@"; }
unsettled_org="$(operator_call POST /operator/organisations \
  '{"name": "Unsettled Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
[ -n "$unsettled_org" ] && [ "$unsettled_org" != null ] || fail "the organisation with the unresolvable trunk was not created"
operator_call POST "/operator/organisations/$unsettled_org/hostnames" '{"hostname": "unsettled.test"}' >/dev/null
link="$(operator_call POST "/operator/organisations/$unsettled_org/invite" '{"email": "unsettled@example.com"}' |
  jq -r .link)"
unsettled_call POST /setup "$(jq -cn --arg invite "${link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Unsettled Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Kim Unsettled", password: "correct horse battery staple"}, extensions: null}}')" \
  >/dev/null || fail "the administrator of the organisation with the unresolvable trunk could not be set up"
unsettled_trunk="$(unsettled_call POST /trunks '{
  "name": "Unresolvable carrier",
  "direction": "inbound",
  "host": "sip.unresolvable.invalid",
  "port": 5090,
  "transport": "udp",
  "authentication": "ip",
  "source_networks": []
}' | jq -r .id)"
[ -n "$unsettled_trunk" ] && [ "$unsettled_trunk" != null ] || fail "the unresolvable trunk was not created"
# The sweep that cannot resolve it names the organisation and the trunk, not only the host.
warned=""
for _ in $(seq 60); do
  if compose logs --no-color siphon-pbx 2>&1 | grep -qF "Unsettled Office/Unresolvable carrier (sip.unresolvable.invalid)"; then
    warned=1
    break
  fi
  sleep 1
done
[ -n "$warned" ] || fail "the sweep's warning never named the organisation and trunk of the unresolved host"
# A number of this organisation's own that no flow claims, from its own carrier: the catch-all takes it.
own_unclaimed="$(api_call POST /trunks/numbers '{"from": "+15550231"}' | jq -r .id)"
[ -n "$own_unclaimed" ] && [ "$own_unclaimed" != null ] || fail "+15550231 was not added to the organisation's numbers"
call_id="e2e-catch-all-unsettled-own-$run@example.invalid"
place_call +15550231 480 "$call_id"
record="$(call_record "$call_id")"
jq -e --arg flow "$catch_all_flow" '.final_code == 480 and .flow_id == $flow' <<<"$record" >/dev/null ||
  fail "an own number did not reach the catch-all while a trunk host elsewhere was unresolved: $record"
# And its negative, with the call above as the positive control: +15550199 is nobody's, so it is refused
# 404 rather than given to this organisation's catch-all (it reached the catch-all above, settled).
call_id="e2e-catch-all-unsettled-foreign-$run@example.invalid"
place_call +15550199 404 "$call_id"
# Put the stack back as it was: the unresolvable trunk goes, and the sweep that follows settles every name,
# which is when a stranger is dropped again. Wait for that, so nothing later sees a stack that still
# cannot rule a source out.
api_call DELETE "/trunks/numbers/$own_unclaimed" >/dev/null || fail "+15550231 could not be removed"
unsettled_call DELETE "/trunks/$unsettled_trunk" >/dev/null || fail "the unresolvable trunk could not be removed"
settled=""
for attempt in $(seq 30); do
  if docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/invite_dropped_uac.xml" -i "$stranger_address" -p 5080 -s +15550199 \
    -cid_str "e2e-settled-again-$attempt-$run@example.invalid" \
    -m 1 -timeout 30s "$stack_address:5060" >/dev/null 2>&1; then
    settled=1
    break
  fi
  sleep 1
done
[ -n "$settled" ] || fail "a stranger was still answered after the unresolvable trunk was removed"

# A carrier behind a proxy, shared by both organisations. The second organisation's new trunk registers to
# `carrier.invalid`, a domain nothing resolves (RFC 6761), and sends every request through a proxy whose name
# resolves to the address these calls come from — the address this organisation's loopback carrier is at.
# The trunk is known by its proxy, so the sweep leaves nothing unresolved, and the address now names two
# organisations: a call to a number goes to the catch-all of the one that owns it.
resolutions="$(logged siphon-pbx 'resolved the addresses of the trunks named by DNS')"
unresolved_warnings="$(logged siphon-pbx 'a trunk host named by DNS could not be resolved')"
shared_trunk="$(unsettled_call POST /trunks "$(jq -cn --arg proxy "sip:$carrier_name:5090;transport=udp" '{
  name: "Shared carrier behind a proxy",
  direction: "inbound",
  host: "carrier.invalid",
  transport: "udp",
  authentication: "ip",
  proxy: $proxy,
  source_networks: []
}')" | jq -r .id)"
[ -n "$shared_trunk" ] && [ "$shared_trunk" != null ] || fail "the second organisation's proxied trunk was not created"
wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 1))
[ "$(logged siphon-pbx 'a trunk host named by DNS could not be resolved')" = "$unresolved_warnings" ] ||
  fail "the sweep looked up the proxied trunk's registrar domain instead of its proxy"
! compose logs --no-color siphon-pbx 2>&1 | grep -qF "(carrier.invalid)" ||
  fail "the sweep named the proxied trunk's registrar domain as unresolved"
# The positive control for that: with every name resolved a stranger is dropped, which nothing unresolved
# would allow.
dropped_before="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
place_dropped_call +15550199 "e2e-stranger-beside-proxy-$run@example.invalid" "$stranger_address"
for _ in $(seq 20); do
  dropped_after="$(metric 'siphon_pbx_calls_ended_total{outcome="dropped"}')"
  [ "$dropped_after" != "$dropped_before" ] && break
  sleep 0.5
done
[ "$dropped_after" = "$((dropped_before + 1))" ] ||
  fail "a stranger was not dropped beside the proxied trunk: the drop counter went from $dropped_before to $dropped_after"
# Each organisation owns a number and has a catch-all.
own_shared="$(api_call POST /trunks/numbers '{"from": "+15550232"}' | jq -r .id)"
[ -n "$own_shared" ] && [ "$own_shared" != null ] || fail "+15550232 was not added to the organisation's numbers"
their_shared="$(unsettled_call POST /trunks/numbers '{"from": "+15560233"}' | jq -r .id)"
[ -n "$their_shared" ] && [ "$their_shared" != null ] || fail "+15560233 was not added to the second organisation's numbers"
their_catch_all="$(unsettled_call POST /flows '{"name": "Their everything else"}' | jq -r .id)"
unsettled_call PUT "/flows/$their_catch_all/draft" '{"revision": 1, "flow": {
  "name": "Their everything else",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": [],
      "ranges": [], "catch_all": true}},
    {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]
}}' | jq -e '.validation.issues == []' >/dev/null || fail "the second organisation's catch-all does not validate"
unsettled_call POST "/flows/$their_catch_all/publish" '{"revision": 2}' |
  jq -e '.result == "published"' >/dev/null || fail "the second organisation's catch-all was not published"
# Each call is read back from its owner's own call log: a call one organisation took is in no other's.
for owned in "+15550232:$catch_all_flow:api_call" "+15560233:$their_catch_all:unsettled_call"; do
  IFS=: read -r number owner_flow owner_call <<<"$owned"
  call_id="e2e-shared-carrier-$number-$run@example.invalid"
  place_call "$number" 480 "$call_id"
  record=""
  for _ in $(seq 20); do
    record="$("$owner_call" GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
    [ -n "$record" ] && break
    sleep 0.5
  done
  jq -e --arg flow "$owner_flow" '.final_code == 480 and .flow_id == $flow' <<<"${record:-null}" >/dev/null ||
    fail "$number from the shared carrier did not reach its owner's catch-all: ${record:-no record in the owning organisation call log}"
done
# The refusal, with the two above as its control: a number neither organisation owns reaches neither
# catch-all, though both have one.
place_call +15550199 404 "e2e-shared-carrier-nobodys-$run@example.invalid"
api_call DELETE "/trunks/numbers/$own_shared" >/dev/null || fail "+15550232 could not be removed"
unsettled_call DELETE "/trunks/numbers/$their_shared" >/dev/null || fail "+15560233 could not be removed"
unsettled_call DELETE "/flows/$their_catch_all" >/dev/null || fail "the second organisation's catch-all could not be removed"
unsettled_call DELETE "/trunks/$shared_trunk" >/dev/null || fail "the second organisation's proxied trunk could not be removed"
wait_for_logged siphon-pbx "resolved the addresses of the trunks named by DNS" $((resolutions + 2))

# The other half of both claims: with the catch-all gone the identical INVITE is refused 404 again, and with
# the block gone so is a number inside it. So what changed the answers really was the claims.
api_call DELETE "/flows/$catch_all_flow" >/dev/null
call_id="e2e-404-without-catch-all-$run@example.invalid"
place_call +15550199 404 "$call_id"
api_call DELETE "/flows/$block_flow" >/dev/null
api_call DELETE "/flows/$direct_flow" >/dev/null
call_id="e2e-404-without-block-$run@example.invalid"
place_call 15550143 404 "$call_id"

fi
if step 2 "a phone behind NAT reaches a mailbox: the message it leaves has audio in it"; then
# The same property as the call out above, on the anchored path instead of the bridged one: the caller's
# media arrives from a source address its own SDP does not name. A leg the engine answers itself — a
# voicemail greeting, an announcement, an IVR menu — is gated on one address, and if that is the LAN
# address the phone signalled then the greeting is played toward nobody, every packet the caller sends is
# refused and the stored message is a WAV header with no samples in it. The call answers, the SDP is right
# and the ladder is right, which is why this survived every scenario in this harness: they all send from
# the address they signal.
grep -q 'c=IN IP4 192\.0\.2\.50' "$here/invite_anchor_nat_uac.xml" ||
  fail "invite_anchor_nat_uac.xml no longer signals an address it does not send from, so this step proves \
nothing"
# The caller is recognised as one of our phones only by the source its binding was registered from, and
# that recognition is what chooses the anchor's profile — so the phone registers from the very port it is
# about to call from, and the binding has to reach siphon-pbx before the INVITE does.
#
# This is 201's THIRD live binding in this run (5071, 5075, then here), and the rendered registrar allows
# exactly three per extension — a fourth is answered 503, not evicted. A step that registers 201 from
# another port before this one has to retire one of them, or this REGISTER is refused and the caller
# reaching the mailbox is a stranger rather than a phone of ours.
register_phone office.test 201 "$password_201" 30s 5078 || {
  tail -n 40 "$work/sipp-register-201-5078.log" >&2
  fail "extension 201 did not register from the port it calls the mailbox from"
}
registered_source=""
for _ in $(seq 40); do
  registered_source="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "201") | .contacts[] | .source // empty |
      select(test(":5078;"))] | first // empty')"
  if [ -n "$registered_source" ]; then
    break
  fi
  sleep 0.5
done
[ -n "$registered_source" ] ||
  fail "extension 201's binding from port 5078 never reached siphon-pbx with a source, so the anchored \
leg cannot be told from a carrier's"
anchor_mailbox="$(api_call GET /extensions | jq -r '.[] | select(.number == "202") | .mailbox')"
[ -n "$anchor_mailbox" ] && [ "$anchor_mailbox" != null ] ||
  fail "extension 202 has no mailbox of its own to take the message"
call_id="e2e-anchor-nat-$run@example.invalid"
cp "$here/invite_anchor_nat_uac.xml" "$work/scenarios/invite_anchor_nat_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
engine_lines_before="$(engine_log | wc -l)"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_anchor_nat_uac.xml \
  -i "$stack_address" -p 5078 -mi "$stack_address" -mp 6078 \
  -s 202 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the call from a phone behind NAT to an offline extension did not reach its mailbox"
fi
# What the engine wrote is the assertion this step exists for, and it is the engine's own count rather than
# ours: a leg whose caller is refused at the gate records `duration_ms=0` with the writer loop never having
# run, which is the live signature exactly.
recorded_ms=""
for _ in $(seq 30); do
  recorded_ms="$(engine_log | tail -n +"$((engine_lines_before + 1))" |
    grep -o 'recording closed.*' | grep -o 'duration_ms=[0-9]\+' | cut -d= -f2 | tail -n 1)"
  [ -n "$recorded_ms" ] && break
  sleep 1
done
[ -n "$recorded_ms" ] || fail "siphon-rtp reported no recording at all for the anchored call"
[ "$recorded_ms" -gt 0 ] ||
  fail "siphon-rtp recorded ${recorded_ms}ms of audio: an anchored leg gates its one party on a single \
address, and a phone behind NAT sends from an address its SDP does not name"
# The caller's media reaching the engine at all, so the figure above is about admission and not about a
# caller that never spoke. Read off the LAST near leg in the window: a dial that found no contact releases
# its own allocation before the mailbox answers, so the anchor's summary is the later one.
#
# `packets_dropped` is deliberately NOT the discriminator here, and cannot be: an anchored leg is delivered
# to the media pipeline through a redirected endpoint, and the pipeline logs its own gate refusals at debug
# without counting them, so the CDR reads zero whether the audio was admitted or refused. On the bridged
# leg above the same refusal does count, which is why that step can assert it and this one cannot.
call_legs="$(engine_log | tail -n +"$((engine_lines_before + 1))" | grep 'leg="near"' || true)"
anchor_in="$(printf '%s\n' "$call_legs" | grep -o 'packets_in=[0-9]\+' | cut -d= -f2 | tail -n 1)"
[ -n "$anchor_in" ] || fail "siphon-rtp reported no near leg for the anchored call: $call_legs"
[ "$anchor_in" -gt 0 ] ||
  fail "no media from the caller reached the relay at all, so this step proves nothing: $call_legs"
printf '   (caller sent %s packets, the engine wrote %s ms of them)\n' "$anchor_in" "$recorded_ms"
record="$(call_record "$call_id")"
jq -e --arg mailbox "$anchor_mailbox" '.final_code == 200 and .flow_id == null and .flow_version == 0
  and .dialled_number == "202" and .outcome.outcome == "voicemail_left"
  and .outcome.mailbox == $mailbox and .outcome.duration_ms > 1000' \
  <<<"$record" >/dev/null ||
  fail "the call from a phone behind NAT left no playable message: $record"
# The call is 201's: its phone placed it, recognised by the source its binding registered from, so the
# member holding 201 finds it in their own call log. Beside the directly-dialled call above, which SIPp
# placed from a source nothing registered and which names no calling extension.
jq -e '.caller_extension == "201"' <<<"$record" >/dev/null ||
  fail "the call 201's phone placed does not name 201 as its caller: $record"
# **An extension calling a colleague's mailbox never left the organisation, so it is internal**, where the
# same call from a carrier above is inbound: the pair is what shows the direction is read from who placed the
# call and not defaulted.
jq -e '.direction == "internal"' <<<"$record" >/dev/null ||
  fail "an extension's call to a colleague's mailbox is not recorded as internal: $record"
anchor_messages="$(api_call GET "/mailboxes/$anchor_mailbox/messages")"
[ "$(jq length <<<"$anchor_messages")" = 1 ] ||
  fail "202's mailbox holds $anchor_messages"
jq -e '.[0].duration_ms > 1000' <<<"$anchor_messages" >/dev/null ||
  fail "the message stored for the NAT'd caller holds no audio: $anchor_messages"
api_call DELETE "/mailboxes/$anchor_mailbox/messages/$(jq -r '.[0].id' <<<"$anchor_messages")" >/dev/null

fi
if step 2+13 "a call forwarded out through a trunk: the carrier is told the call was diverted, by whom and why"; then
# The headers are the whole point of a divert, and only the far end can say whether they arrived: the
# assertions below read the INVITE the SIPp carrier itself received, written by `-trace_msg`, not anything
# this PBX logged about what it meant to send. It is the same carrier scenario the call out uses, not a
# second one — SIPp writes that log beside the scenario file rather than in its working directory, and
# `/scenarios` is mounted read-only, so the carrier runs from a copy of it in a directory it may write to.
mkdir -p "$work/carrier"
chmod 777 "$work/carrier"
cp "$here/carrier_uas.xml" "$work/carrier/carrier_uas.xml"
cp "$here/invite_divert_uac.xml" "$work/scenarios/invite_divert_uac.xml"
# diverted_invite <expected number of calls>: the INVITE the carrier received, once its log holds one.
diverted_invite() {
  local received=""
  for _ in $(seq 40); do
    # SIPp writes what it received with the wire's own CRLFs; stripping them is what lets an anchored
    # pattern match the end of a header line rather than a carriage return.
    received="$(cat "$work"/carrier/carrier_uas_*_messages.log 2>/dev/null | tr -d '\r' |
      awk '/^INVITE sip:/ { keep = 1 } keep { print } keep && /^$/ { exit }')"
    if [ -n "$received" ]; then
      printf '%s' "$received"
      return 0
    fi
    sleep 0.5
  done
  fail "the carrier never received an INVITE for the forwarded call"
}
# forward_through <trunk id> <divert reason>: publishes a flow on +15550166 that forwards every call to
# +15550199 through the trunk, presenting whoever is calling.
forward_through() {
  publish_flow "$(jq -cn --arg trunk "$1" --arg reason "$2" '{
    name: ("Forward the main line " + $reason),
    nodes: [
      {id: "in", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550166"]}},
      {id: "fwd", position: {x: 200, y: 0}, block: {type: "divert",
        target: {to: "number", number: "+15550199", trunks: [$trunk],
                 send_as: {form: "e164"}, caller_id: {from: "caller"}},
        reason: $reason, ring_secs: 20}},
      {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
    ],
    edges: [
      {from: "in", port: "next", to: "fwd"},
      {from: "fwd", port: "no_answer", to: "bye"},
      {from: "fwd", port: "busy", to: "bye"},
      {from: "fwd", port: "unavailable", to: "bye"}
    ]
  }')"
}
divert_flow="$(forward_through "$carrier_trunk" no_answer)"
rm -f "$work"/carrier/carrier_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-divert-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_divert_uac.xml \
  -i "$stack_address" -p 5076 -mi "$stack_address" -mp 6076 \
  -s +15550166 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$carrier_container" >"$work/sipp-carrier-divert.log" 2>&1 || true
  tail -n 40 "$work/sipp-carrier-divert.log" >&2
  fail "the forwarded call did not complete"
fi
invite="$(diverted_invite)"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
# The chain, in the order RFC 7044 orders it: the number the call came in on, carrying the cause it moved
# on for, then the number it was forwarded to. The cause is the one the reason names — 408 for no answer.
# The second hop names the carrier trunk's own host, which is this run's address, so its dots are escaped
# rather than left to match any character.
grep -qE "^History-Info: <sip:\+15550166@office\.test\?Reason=SIP%3Bcause%3D408>;index=1, <sip:\+15550199@${stack_address//./\\.}(:5090)?>;index=2\$" \
  <<<"$invite" || fail "the carrier's INVITE carries no History-Info chain: $invite"
# And the deprecated header most carriers actually parse, in its own spelling of the reason.
grep -qE '^Diversion: <sip:\+15550166@office\.test>;reason=no-answer;counter=1$' <<<"$invite" ||
  fail "the carrier's INVITE carries no Diversion: $invite"
# The To names the number the call was forwarded to, as the Request-URI does. Left to siphon-sip it keeps
# the caller's To user, the number the call came in on, so a carrier routing on To would send the forward
# straight back. The Request-URI check beside it is the control: the two must agree.
grep -qE '^INVITE sip:\+15550199@' <<<"$invite" ||
  fail "the carrier's INVITE is not addressed to the forwarded-to number: $invite"
grep -qiE '^To: (<)?sip:\+15550199@' <<<"$invite" ||
  fail "the carrier's INVITE names a different called party in To than in its Request-URI: $invite"
# The identity trap: this trunk authenticates by address and so has no account, which leaves the From
# carrying the number the flow presents — the original caller — with the same number asserted beside it.
# What must never happen is the diversion taking the From the carrier keys on.
grep -qE '^From: .*<sip:\+15550142@' <<<"$invite" ||
  fail "the forwarded call did not present the original caller in its From: $invite"
grep -qE '^P-Asserted-Identity: <sip:\+15550142@' <<<"$invite" ||
  fail "the forwarded call asserted no identity: $invite"
record="$(call_record "$call_id")"
# The caller's own 200 is what proves the far end answered and the pair was bridged, and the scenario
# above aborts the call without one, so this step cannot pass on a forwarding that did not connect.
#
# This assertion used to read `.outcome.node == "fwd"`, because the control plane did not surface a dial's
# answer and a flow waiting on one stayed where it was until the caller hung up. It does surface it — the
# branch that answered is named — so the forwarding now *completes*: the flow leaves the divert block, the
# outcome names where the call went, and the trace says the far end answered. What is asserted is the same
# thing it always was, at the point the flow actually reaches: the flow it ran, the number it came in on,
# who forwarded it, where to and why — plus the leg the forwarding placed, under the Call-ID siphon-sip
# generated for it, which is the only way back to that leg's own traffic.
jq -e --arg flow "$divert_flow" '.flow_id == $flow and .dialled_number == "+15550166"
  and .outcome.outcome == "dialled_out" and .outcome.number == "+15550199"
  and ([.trace[] | select(.step == "note") | .text]
       | any(contains("+15550166") and contains("+15550199") and contains("no_answer")))
  and ([.trace[] | select(.step == "note") | .text] | any(contains("+15550199") and contains("answered")))
  and (.legs | length) == 1
  and .legs[0].outcome == "answered" and .legs[0].code == 200
  and (.legs[0].target | contains("+15550199"))
  and (.legs[0].sip_call_id | length) > 0 and .legs[0].sip_call_id != .sip_call_id' \
  <<<"$record" >/dev/null || fail "the forwarded call was kept as $record"

fi
if step 2 "a carrier that takes only one of the two diversion headers is sent only that one"; then
# The knob, on the wire. A carrier that chokes on one of them is a real failure mode, and the way round it
# has to be a setting rather than a release. Narrowing the trunk and placing the same call again must drop
# Diversion and keep History-Info; the step above is the positive control that both were there before.
api_call PUT "/trunks/$carrier_trunk" "$(jq -cn --arg host "$stack_address" '{
  name: "Loopback carrier",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  diversion_headers: "history_info",
  source_networks: [$host]
}')" | jq -e '.diversion_headers == "history_info"' >/dev/null ||
  fail "the trunk would not take the narrowed set of diversion headers"
rm -f "$work"/carrier/carrier_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
call_id="e2e-divert-narrowed-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_divert_uac.xml \
  -i "$stack_address" -p 5077 -mi "$stack_address" -mp 6077 \
  -s +15550166 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the forwarded call did not complete with the narrowed trunk"
fi
invite="$(diverted_invite)"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
grep -q '^History-Info: ' <<<"$invite" ||
  fail "the narrowed trunk dropped History-Info as well: $invite"
if grep -q '^Diversion: ' <<<"$invite"; then
  fail "the narrowed trunk still sent Diversion: $invite"
fi
printf '   (the carrier was sent History-Info alone)\n'

fi
if step 2+13 "an extension's outbound caller ID is the number its call out presents, and never the bare extension"; then
# What the carrier receives is what this asserts, read from the INVITE the SIPp carrier itself logged. A flow
# whose dial out says "whoever is calling" used to send the INVITE's From user, which for a desk phone is its
# extension (201): a number no carrier can place. Now an extension that was given one of the organisation's own
# numbers presents it, in the From and asserted beside it, and an extension with none presents the trunk's own.
#
# The same call twice, so the second is not passing for a reason the first does not share: once with 201 given
# no caller ID, which must carry no number of ours at all, then with it set to a number the divert flow above
# claims, which must carry that number in both places and not the extension.
showing_caller_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out showing the caller",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "caller"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$showing_caller_flow" '{flow_id: $flow}')" >/dev/null
cp "$here/invite_out_nat_uac.xml" "$work/scenarios/invite_out_nat_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
# call_out_from <extension> <password> <port> <name> <number>: the extension's phone dials an external number through
# the carrier, which logs the INVITE it receives; that INVITE is left in `invite`. The phone registers from the
# port it calls out from, so the call is tied to it. Not a command substitution: a `fail` inside one would end only
# the subshell, and the caller would then be asserting the absence of a number from an empty INVITE, which is
# always true.
call_out_from() {
  local extension="$1" password="$2" port_phone="$3" name="$4" number="$5"
  register_phone office.test "$extension" "$password" 30s "$port_phone" || {
    tail -n 40 "$work/sipp-register-$extension-$port_phone.log" >&2
    fail "extension $extension did not register from the port it calls out from"
  }
  wait_for_binding_from "$extension" "$port_phone"
  rm -f "$work"/carrier/carrier_uas_*_messages.log
  carrier_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
    "$sipp_image" -sf /carrier/carrier_uas.xml \
    -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
  call_id="e2e-caller-id-$extension-$name-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_out_nat_uac.xml \
    -i "$stack_address" -p "$port_phone" -mi "$stack_address" -mp "6${port_phone:1}" \
    -s "$number" -cid_str "$call_id" -key caller_extension "$extension" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call out from $extension ($name) did not complete"
  fi
  invite="$(diverted_invite)"
  docker rm --force "$carrier_container" >/dev/null 2>&1 || true
  grep -qF "INVITE sip:$number@" <<<"$invite" && grep -qE '^From: ' <<<"$invite" ||
    fail "the carrier's log holds no INVITE for $number from $extension ($name): ${invite:-nothing}"
}
call_out_from_201() { call_out_from 201 "$password_201" 5079 "$1" +15550188; }
# Neither the extension's own number nor a number of the organisation's may be taken for granted on the first
# call: 201 has no outbound caller ID yet, and the number the second call will show is not on this INVITE.
call_out_from_201 without
if grep -qE '^P-Asserted-Identity: .*sip:\+15550166@' <<<"$invite"; then
  fail "an extension with no outbound caller ID presented a number of the organisation's: $invite"
fi
# What the trunk's own number is depends on the trunk, so the bare extension is checked against one that has
# an account. The carrier above authenticates by address and so has none: nothing is named on the leg and the
# framework fills in the caller's own From, which is the extension (see the transfer out step, which says the
# same). A trunk with an account is shown as that account, and that is what the carrier looks the call up by.
account_gateways="$(logged siphon-sip "admin: gateway source refreshed")"
account_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" '{
  name: "Loopback carrier with an account",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "digest",
  username: "office-account",
  password: "an account secret only the database holds",
  realm: "carrier.example",
  registers: false,
  source_networks: []
}')" | jq -r .id)"
[ -n "$account_trunk" ] && [ "$account_trunk" != null ] || fail "the carrier trunk with an account was not created"
wait_for_logged siphon-sip "admin: gateway source refreshed" $((account_gateways + 1))
showing_caller_through_account_flow="$(publish_flow "$(jq -cn --arg trunk "$account_trunk" '{
  name: "Calls going out showing the caller, through an account",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "caller"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$showing_caller_through_account_flow" '{flow_id: $flow}')" >/dev/null
call_out_from_201 without-through-account
grep -qE '^From: .*<sip:office-account@' <<<"$invite" ||
  fail "an extension with no outbound caller ID was not shown as the trunk's account: $invite"
if grep -qE '^(From|P-Asserted-Identity): .*sip:(201|\+15550166)@' <<<"$invite"; then
  fail "an extension with no outbound caller ID presented its own extension or a number of the organisation's through a trunk with an account: $invite"
fi
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$showing_caller_flow" '{flow_id: $flow}')" >/dev/null
# The organisation's own number is the one this extension may choose, and no other: a number another
# organisation could hold, or nobody does, is refused with the setting left as it was.
[ "$(api_call PUT /extensions/201/outbound-caller-id '{"outbound_caller_id":"+15550197"}' 2>/dev/null |
  jq -r '.outbound_caller_id // "refused"')" = refused ] ||
  fail "a number the organisation does not own was accepted as an outbound caller ID"
api_call PUT /extensions/201/outbound-caller-id '{"outbound_caller_id":"+15550166"}' |
  jq -e '.outbound_caller_id == "+15550166"' >/dev/null ||
  fail "the organisation's own number was refused as extension 201's outbound caller ID"
call_out_from_201 with
grep -qE '^From: .*<sip:\+15550166@' <<<"$invite" ||
  fail "the call out from 201 did not carry its outbound caller ID in the From: $invite"
grep -qE '^P-Asserted-Identity: <sip:\+15550166@' <<<"$invite" ||
  fail "the call out from 201 did not assert its outbound caller ID: $invite"
if grep -qE '^(From|P-Asserted-Identity): .*sip:201@' <<<"$invite"; then
  fail "the call out from 201 still presents the bare extension: $invite"
fi
printf '   (the carrier was shown +15550166, and nothing of the extension)\n'
api_call PUT /extensions/201/outbound-caller-id '{"outbound_caller_id":null}' |
  jq -e '.outbound_caller_id == null' >/dev/null || fail "201's outbound caller ID would not clear"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null

fi
if step 2 "a trunk's own number is what a call out through it presents when the flow shows the trunk's own number, and nothing when the trunk has none"; then
# The same call out from 201 three times, through a trunk that authenticates by address and so has no account of
# its own to be shown as: with no number set on the trunk, which must carry no number of ours in the
# P-Asserted-Identity (what every trunk did before it could have one), then with one of the trunk's own numbers
# set, which must carry it in the From and asserted beside it, then cleared again. The carrier's own INVITE is
# what is read, so a header the PBX built and the stack lost would not pass.
#
# A number is refused as a trunk's number unless the organisation owns it and has given it to this trunk: the
# refusals sit beside the acceptance of the same number, so a refusal is the rule and not a request that could
# not have been accepted anyway.
trunk_number_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out showing the trunk number",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$trunk_number_flow" '{flow_id: $flow}')" >/dev/null
# No number set: nothing of the organisation's is asserted, which is today's behaviour and the control for
# the call after it.
call_out_from 201 "$password_201" 5079 trunk-number-none +15550188
if grep -qE '^P-Asserted-Identity: .*sip:\+15550195@' <<<"$invite"; then
  fail "a trunk with no number of its own presented one: $invite"
fi
trunk_number="$(api_call POST /trunks/numbers "$(jq -cn --arg trunk "$carrier_trunk" \
  '{from: "+15550195", label: "Reception", trunk: $trunk}')" | jq -r .id)"
[ -n "$trunk_number" ] && [ "$trunk_number" != null ] || fail "the trunk's number was not added to the organisation's numbers"
loose_number="$(api_call POST /trunks/numbers '{"from": "+15550196"}' | jq -r .id)"
[ -n "$loose_number" ] && [ "$loose_number" != null ] || fail "a number with no trunk was not added to the organisation's numbers"
# Held once on the whole system: the same number added again is a conflict, not a second entry.
[ "$(api_call POST /trunks/numbers '{"from": "+15550195"}' 2>/dev/null | jq -r '.id // "refused"')" = refused ] ||
  fail "a number the organisation already owns was added a second time"
# Owned and not given to the trunk, a number nobody owns, and a number that is not one: all refused.
for refused in +15550196 +15550194 201; do
  [ "$(api_call PUT "/trunks/$carrier_trunk/presented-number" \
    "$(jq -cn --arg number "$refused" '{presented_number: $number}')" 2>/dev/null |
    jq -r '.presented_number // "refused"')" = refused ] ||
    fail "$refused was accepted as the number to present on a trunk it is not one of the numbers of"
done
api_call PUT "/trunks/$carrier_trunk/presented-number" '{"presented_number": "+15550195"}' |
  jq -e '.presented_number == "+15550195"' >/dev/null ||
  fail "the trunk's own number was refused as its number to present"
call_out_from 201 "$password_201" 5079 trunk-number-set +15550188
grep -qE '^From: .*<sip:\+15550195@' <<<"$invite" ||
  fail "the call out did not carry the trunk's number in the From: $invite"
grep -qE '^P-Asserted-Identity: <sip:\+15550195@' <<<"$invite" ||
  fail "the call out did not assert the trunk's number: $invite"
if grep -qE '^(From|P-Asserted-Identity): .*sip:201@' <<<"$invite"; then
  fail "the call out still presents the bare extension: $invite"
fi
printf '   (the carrier was shown +15550195, the number given to the trunk)\n'
# Taking the number away from the trunk clears what it presents rather than leaving it presenting a number it
# no longer holds, and the same call is then back to presenting nothing.
api_call PUT "/trunks/numbers/$trunk_number" '{"trunk": null}' | jq -e '.trunk == null' >/dev/null ||
  fail "the number was not taken away from the trunk"
api_call GET "/trunks/$carrier_trunk" | jq -e '.presented_number == null' >/dev/null ||
  fail "the trunk still presents a number it no longer holds"
call_out_from 201 "$password_201" 5079 trunk-number-cleared +15550188
if grep -qE '^P-Asserted-Identity: .*sip:\+15550195@' <<<"$invite"; then
  fail "the trunk presented the number it had been taken from: $invite"
fi
api_call DELETE "/trunks/numbers/$trunk_number" >/dev/null || fail "the trunk's number was not removed"
api_call DELETE "/trunks/numbers/$loose_number" >/dev/null || fail "the loose number was not removed"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null

fi
if step 2 "an extension's own outbound flow keeps that extension from calling abroad, and no other"; then
# The same international call from two extensions of one organisation, and the same extension before and after
# it names a flow. A refusal on its own proves nothing (a carrier that was never listening, or a number nothing
# can route, is refused too), so the carrier is up for every call, each refused call is paired with an
# identical call that reaches it, and the refused one is shown to leave the carrier's log without an INVITE.
international=+442079460123
free_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$free_extension" ] || fail "no numeric extension to derive a free one from"
api_call POST /extensions "$(jq -cn --arg number "$free_extension" \
  '{number: $number, name: "Unrestricted desk", voicemail: false}')" >/dev/null
free_password="$(api_call POST "/extensions/$free_extension/credential" | jq -r .password)"
[ -n "$free_password" ] && [ "$free_password" != null ] ||
  fail "no credential was issued for extension $free_extension"
# A flow whose Destination block refuses international numbers and sends every other number through the carrier.
no_abroad_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out, none abroad",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "where", position: {x: 200, y: 0}, block: {type: "destination"}},
    {id: "carrier", position: {x: 400, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}},
    {id: "no", position: {x: 400, y: 200}, block: {type: "reject", cause: "not_allowed"}}
  ],
  edges: [
    {from: "start", port: "next", to: "where"},
    {from: "where", port: "emergency", to: "carrier"},
    {from: "where", port: "internal", to: "carrier"},
    {from: "where", port: "national", to: "carrier"},
    {from: "where", port: "premium", to: "carrier"},
    {from: "where", port: "other", to: "carrier"},
    {from: "where", port: "international", to: "no"}
  ]
}')")"
# Positive control, same caller and number as the refusal below: with no flow of its own, 201 calls abroad.
call_out_from_201 abroad-before
# The refused call: the carrier is up and 201 is registered, as for the call above.
refused_call_out_from_201() {
  register_phone office.test 201 "$password_201" 30s 5079 || fail "extension 201 did not register"
  wait_for_binding_from 201 5079
  rm -f "$work"/carrier/carrier_uas_*_messages.log
  carrier_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
    "$sipp_image" -sf /carrier/carrier_uas.xml \
    -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
  sed "s/EXPECTED_STATUS/403/" "$here/invite_out_final_uac.xml" >"$work/scenarios/invite_out_403_uac.xml"
  call_id="e2e-own-flow-refused-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_out_403_uac.xml \
    -i "$stack_address" -p 5079 -mi "$stack_address" -mp 6079 \
    -s "$international" -cid_str "$call_id" -key caller_extension 201 \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker rm --force "$carrier_container" >/dev/null 2>&1 || true
    fail "201's international call was not refused 403 by its own outbound flow"
  fi
  # Give a call that was wrongly placed the time it would have taken to arrive before reading the log.
  sleep 2
  if cat "$work"/carrier/carrier_uas_*_messages.log 2>/dev/null | grep -q '^INVITE sip:'; then
    docker rm --force "$carrier_container" >/dev/null 2>&1 || true
    fail "the carrier received an INVITE for a call 201's own outbound flow refused"
  fi
  docker rm --force "$carrier_container" >/dev/null 2>&1 || true
}
cp "$here/invite_out_final_uac.xml" "$work/scenarios/invite_out_final_uac.xml"
[ "$(api_call PUT /extensions/201/outbound-flow "$(jq -cn --arg flow "$no_abroad_flow" '{outbound_flow_id: $flow}')" |
  jq -r .outbound_flow_id)" = "$no_abroad_flow" ] || fail "extension 201 was not given its own outbound flow"
refused_call_out_from_201
printf '   (201 was refused 403 and the carrier saw nothing)\n'
# The restriction is the flow's, so it is narrow: 201's national call still goes out, and another extension's
# international call, through the organisation's flow, still reaches the carrier.
call_out_from_201 national-after
grep -qE '^INVITE sip:\+15550188@' <<<"$invite" || fail "201's national call did not reach the carrier: $invite"
call_out_from "$free_extension" "$free_password" 5108 abroad-other "$international"
printf '   (201 still calls nationally; extension %s still calls abroad)\n' "$free_extension"
# Cleared: 201 is back on the organisation's flow, and the same international call reaches the carrier again.
api_call PUT /extensions/201/outbound-flow '{"outbound_flow_id":null}' |
  jq -e '.outbound_flow_id == null' >/dev/null || fail "201's outbound flow would not clear"
call_out_from 201 "$password_201" 5079 abroad-after "$international"

fi
if step 2 "an extension with registration off: its phone is dropped, refused and not rung, and registers again with the same password once it is on"; then
# The phone of an extension an administrator switches registration off for must stop receiving calls at once
# (not when its binding would have lapsed) and must not be able to register again, and switching it back on
# must restore it with the password it already has. Each refusal has the same thing succeeding beside it, so a
# phone that was never registered, a port that was never listening or a password that was never right cannot
# pass for the switch:
#   - before: it registers, and a call to it is rung and answered by that phone;
#   - off: siphon-pbx drops the binding it holds on siphon-sip (read back from the log, the drop being the
#     admin API's DELETE of the registrar's own key), the REGISTER with the very password that worked is refused
#     (siphon-sip's credential cache is on, so this is also siphon-pbx's flush: a digest that matches a cached
#     hash is never re-read), and a call to it ends 480 with no leg while the phone listening on the port it
#     registered from sees no INVITE;
#   - on again: the same password registers, and the call is rung and answered again.
registration_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$registration_extension" ] || fail "no numeric extension to derive a free one from"
api_call POST /extensions "$(jq -cn --arg number "$registration_extension" \
  '{number: $number, name: "Registration switch", voicemail: false}')" >/dev/null
registration_password="$(api_call POST "/extensions/$registration_extension/credential" | jq -r .password)"
[ -n "$registration_password" ] && [ "$registration_password" != null ] ||
  fail "no credential was issued for extension $registration_extension"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
# The answered call, dialled to the organisation's SIP domain as an internal call to the extension is, which the
# scenario written for a number a flow claims addresses to the stack's own address.
sed -e 's/@\[remote_ip\]:\[remote_port\]/@office.test/' -e 's/@\[remote_ip\]/@office.test/' \
  "$here/invite_ring_answered_uac.xml" >"$work/scenarios/invite_ring_answered_office_uac.xml"
grep -q 'sip:\[service\]@office.test SIP/2.0' "$work/scenarios/invite_ring_answered_office_uac.xml" ||
  fail "the answered-call scenario was not addressed to the organisation's SIP domain"
cp "$here/invite_auto_ring_uac.xml" "$work/scenarios/invite_auto_ring_uac.xml"
registration_registers() {
  register_phone office.test "$registration_extension" "$registration_password" 10s 5190 || {
    tail -n 40 "$work/sipp-register-$registration_extension-5190.log" >&2
    fail "extension $registration_extension did not register ($1)"
  }
  wait_for_binding_from "$registration_extension" 5190
}
# A call to the extension that its phone answers. Ports 6290-6293 are the phone's media and 6295-6298 the
# caller's, four apart as the ring-group step explains.
registration_rings() {
  local name="$1"
  phone_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/phone_answers_uas.xml \
    -i "$stack_address" -p 5190 -mi "$stack_address" -mp 6290 \
    -m 1 -timeout 120s)"
  call_id="e2e-registration-$name-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/invite_ring_answered_office_uac.xml \
    -i "$stack_address" -p 5191 -mi "$stack_address" -mp 6295 \
    -s "$registration_extension" -cid_str "$call_id" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker logs "$phone_container" 2>&1 | tail -n 40 >&2
    docker rm --force "$phone_container" >/dev/null 2>&1 || true
    fail "the call to extension $registration_extension was not answered by its phone ($name)"
  fi
  phone_passed "$phone_container" "extension $registration_extension rung while its registration is $name"
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  [ "$(jq -r '.legs | length' <<<"$(call_record "$call_id")")" = 1 ] ||
    fail "the call to extension $registration_extension ($name) did not ring its one phone"
}
registration_registers "before it is switched off"
registration_rings on
printf '   (it registers, and its phone is rung and answers)\n'

drops_before="$(logged siphon-pbx "dropped the binding of an extension whose registration was switched off")"
[ "$(api_call PUT "/extensions/$registration_extension/registration" '{"allowed":false}' |
  jq -r .registration_allowed)" = false ] || fail "registration was not switched off for $registration_extension"
[ "$(api_call GET /extensions |
  jq -r --arg number "$registration_extension" '.[] | select(.number == $number) | .registration_allowed')" = false ] ||
  fail "the extension list does not say registration is off for $registration_extension"
for _ in $(seq 40); do
  [ "$(logged siphon-pbx "dropped the binding of an extension whose registration was switched off")" -gt "$drops_before" ] &&
    break
  sleep 0.5
done
[ "$(logged siphon-pbx "dropped the binding of an extension whose registration was switched off")" -gt "$drops_before" ] ||
  fail "siphon-pbx never dropped the binding siphon-sip held for extension $registration_extension"
if register_phone office.test "$registration_extension" "$registration_password" 5s 5190; then
  fail "extension $registration_extension registered with registration switched off"
fi
# Nothing is rung. The phone listens on the port it registered from and logs what reaches it, so an INVITE that
# was placed to it anyway is on record rather than inferred from a timeout.
rm -rf "$work/registration-phone"
mkdir -p "$work/registration-phone"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/registration-phone:/phone" --workdir /phone \
  "$sipp_image" -sf /scenarios/phone_answers_uas.xml \
  -i "$stack_address" -p 5190 -mi "$stack_address" -mp 6290 \
  -m 1 -timeout 120s -trace_msg -message_file /phone/phone_messages.log)"
call_id="e2e-registration-off-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_auto_ring_uac.xml -i "$stack_address" -p 5191 -s "$registration_extension" \
  -cid_str "$call_id" -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "the call to extension $registration_extension, registration off, did not end in 480"
fi
# Give an INVITE that was wrongly sent the time it would have taken to arrive before reading the log.
sleep 2
if cat "$work"/registration-phone/*_messages.log 2>/dev/null | grep -q '^INVITE sip:'; then
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "the phone of extension $registration_extension was rung with its registration switched off"
fi
docker rm --force "$phone_container" >/dev/null 2>&1 || true
jq -e '.final_code == 480 and (.legs | length) == 0' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the call to extension $registration_extension, registration off, was kept as $(call_record "$call_id")"
printf '   (dropped, refused, and not rung: 480 with no leg)\n'

[ "$(api_call PUT "/extensions/$registration_extension/registration" '{"allowed":true}' |
  jq -r .registration_allowed)" = true ] || fail "registration was not switched back on for $registration_extension"
registration_registers "switched back on, with the password it had"
registration_rings "on again"
printf '   (switched back on: the same password registers and the phone is rung again)\n'

fi
if step 2+13 "an extension on do not disturb is not rung: the caller reaches its own mailbox, and its phone sees no INVITE"; then
# Two extensions of their own for this and the steps after it, so nothing here leans on state another step left:
# A has a mailbox and is the one whose calls are handled, B is where they are forwarded to. Each phone registers
# from a port of its own and is run as a SIPp UAS on that port, which is also where it logs what reaches it, so
# "it was not rung" is read from the phone's own log and not inferred from a timeout. Ports 5192-5194 are the
# two phones and the caller, with media on 6300, 6310 and 6320.
handling_base="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max end')"
[ -n "$handling_base" ] || fail "no numeric extension to derive free ones from"
handling_a=$((handling_base + 1))
handling_b=$((handling_base + 2))
api_call POST /extensions "$(jq -cn --arg number "$handling_a" '{number: $number, name: "Call handling A"}')" >/dev/null
api_call POST /extensions "$(jq -cn --arg number "$handling_b" '{number: $number, name: "Call handling B", voicemail: false}')" >/dev/null
handling_a_password="$(api_call POST "/extensions/$handling_a/credential" | jq -r .password)"
handling_b_password="$(api_call POST "/extensions/$handling_b/credential" | jq -r .password)"
[ -n "$handling_a_password" ] && [ "$handling_a_password" != null ] && [ -n "$handling_b_password" ] &&
  [ "$handling_b_password" != null ] || fail "no credential was issued for the call handling extensions"
handling_a_mailbox="$(api_call GET /extensions | jq -r --arg number "$handling_a" '.[] | select(.number == $number) | .mailbox')"
[ -n "$handling_a_mailbox" ] && [ "$handling_a_mailbox" != null ] || fail "extension $handling_a has no mailbox of its own"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
cp "$here/phone_rings_out_uas.xml" "$work/scenarios/phone_rings_out_uas.xml"
cp "$here/carrier_busy_uas.xml" "$work/scenarios/carrier_busy_uas.xml"
cp "$here/invite_auto_ring_voicemail_uac.xml" "$work/scenarios/invite_auto_ring_voicemail_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
sed -e 's/@\[remote_ip\]:\[remote_port\]/@office.test/' -e 's/@\[remote_ip\]/@office.test/' \
  "$here/invite_ring_answered_uac.xml" >"$work/scenarios/invite_ring_answered_office_uac.xml"
grep -q 'sip:\[service\]@office.test SIP/2.0' "$work/scenarios/invite_ring_answered_office_uac.xml" ||
  fail "the answered-call scenario was not addressed to the organisation's SIP domain"
# handling_register <extension> <password> <port>: the extension's phone registers from that port, and the binding
# has reached siphon-pbx with a source before this returns.
handling_register() {
  register_phone office.test "$1" "$2" 10s "$3" || {
    tail -n 40 "$work/sipp-register-$1-$3.log" >&2
    fail "extension $1 did not register from port $3"
  }
  wait_for_binding_from "$1" "$3"
}
# handling_phone <scenario> <port> <media port> <name>: a phone listening where an extension registered from,
# logging every message it receives under <name>. The container id is left in `phone_container`.
handling_phone() {
  rm -rf "$work/handling-$4"
  mkdir -p "$work/handling-$4"
  chmod 777 "$work/handling-$4"
  phone_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/handling-$4:/phone" --workdir /phone \
    "$sipp_image" -sf "/scenarios/$1" \
    -i "$stack_address" -p "$2" -mi "$stack_address" -mp "$3" \
    -m 1 -timeout 120s -trace_msg -message_file /phone/phone_messages.log)"
}
# handling_rung <name>: whether the phone logging under that name has been sent an INVITE. Waits first, so an
# INVITE that was wrongly sent has had the time it would have taken to arrive.
handling_rung() {
  sleep 2
  cat "$work"/handling-"$1"/*_messages.log 2>/dev/null | grep -q '^INVITE sip:'
}
# handling_call <name> <dialled number> <caller scenario> [caller port] [caller media port]: a caller dials the
# extension at the organisation's SIP domain. The Call-ID is left in `call_id`.
handling_call() {
  call_id="e2e-handling-$1-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$3" -i "$stack_address" -p "${4:-5194}" -mi "$stack_address" -mp "${5:-6320}" \
    -s "$2" -cid_str "$call_id" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call to extension $2 did not complete ($1)"
  fi
}
handling_stop() { docker rm --force "$1" >/dev/null 2>&1 || true; }
# handling_delete_messages: A's mailbox emptied, so a later step counts what it left itself.
handling_delete_messages() {
  local messages
  messages="$(api_call GET "/mailboxes/$handling_a_mailbox/messages")"
  for message in $(jq -r '.[].id' <<<"$messages"); do
    api_call DELETE "/mailboxes/$handling_a_mailbox/messages/$message" >/dev/null
  done
}
handling_register "$handling_a" "$handling_a_password" 5192

# The control, before anything is set: the phone is rung and answers.
handling_phone phone_answers_uas.xml 5192 6300 a-before
handling_call dnd-before "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$phone_container" "extension $handling_a rung with nothing set"
handling_stop "$phone_container"
printf '   (with nothing set its phone is rung and answers)\n'

api_call PUT "/extensions/$handling_a/do-not-disturb" '{"on":true}' | jq -e '.do_not_disturb == true' >/dev/null ||
  fail "do not disturb was not set on extension $handling_a"
[ "$(api_call GET /extensions | jq -r --arg number "$handling_a" '.[] | select(.number == $number) | .do_not_disturb')" = true ] ||
  fail "the extension list does not say extension $handling_a is on do not disturb"
handling_phone phone_answers_uas.xml 5192 6300 a-dnd
handling_call dnd "$handling_a" invite_auto_ring_voicemail_uac.xml
if handling_rung a-dnd; then
  handling_stop "$phone_container"
  fail "the phone of extension $handling_a was rung while it was on do not disturb"
fi
handling_stop "$phone_container"
record="$(call_record "$call_id")"
jq -e --arg mailbox "$handling_a_mailbox" --arg extension "$handling_a" '.final_code == 200 and .flow_id == null
  and .dialled_number == $extension and (.legs | length) == 0
  and .outcome.outcome == "voicemail_left" and .outcome.mailbox == $mailbox
  and (.trace | any(.step == "left" and .port == "unavailable" and (.reason | contains("do not disturb"))))' \
  <<<"$record" >/dev/null || fail "the call to extension $handling_a on do not disturb was kept as $record"
[ "$(api_call GET "/mailboxes/$handling_a_mailbox/messages" | jq length)" = 1 ] ||
  fail "extension $handling_a's mailbox does not hold the message a caller left it on do not disturb"
handling_delete_messages
printf '   (on do not disturb: its phone was not rung, and the caller left a message in its mailbox)\n'

api_call PUT "/extensions/$handling_a/do-not-disturb" '{"on":false}' | jq -e '.do_not_disturb == false' >/dev/null ||
  fail "do not disturb was not cleared on extension $handling_a"
handling_phone phone_answers_uas.xml 5192 6300 a-after
handling_call dnd-after "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$phone_container" "extension $handling_a rung once do not disturb is off"
handling_stop "$phone_container"
printf '   (off again: the phone is rung and answers)\n'

fi
if step 2+1 "an extension that forwards every call: another extension of the organisation is rung instead, and the phone that was dialled is not"; then
handling_register "$handling_b" "$handling_b_password" 5193
# The control was the call above, before anything was set: A rang its own phone. Now every call goes to B, so
# the absence of an INVITE at A's phone is the setting's doing and B's phone answering is where the call went.
api_call PUT "/extensions/$handling_a/forwarding" "$(jq -cn --arg target "$handling_b" '{always: $target}')" |
  jq -e --arg target "$handling_b" '.forwarding.always == $target and .forwarding.no_answer_seconds == 20' >/dev/null ||
  fail "extension $handling_a would not forward every call to extension $handling_b"
handling_phone phone_answers_uas.xml 5192 6300 a-always
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-always
b_phone="$phone_container"
handling_call always "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$b_phone" "extension $handling_b rung for a call forwarded to it"
handling_stop "$b_phone"
if handling_rung a-always; then
  handling_stop "$a_phone"
  fail "the phone of extension $handling_a was rung although it forwards every call"
fi
handling_stop "$a_phone"
record="$(call_record "$call_id")"
jq -e --arg a "$handling_a" --arg b "$handling_b" '.final_code == 200 and .dialled_number == $a
  and .outcome.outcome == "answered" and .outcome.by == $b
  and (.trace | any(.step == "note" and (.text | contains("extension " + $a + " forwards (unconditional)")
                                          and contains("extension " + $b))))' \
  <<<"$record" >/dev/null || fail "the call forwarded from extension $handling_a to $handling_b was kept as $record"
printf '   (the call to extension %s was answered by extension %s, and the first phone was not rung)\n' "$handling_a" "$handling_b"

fi
if step 2+3 "an extension that forwards every call to a number outside: the carrier is told whose call it was, and why"; then
# The carrier is told what only its own log can say, as in the divert step above: the INVITE it received, not
# anything this PBX logged about what it meant to send. That step narrowed the trunk to History-Info alone, so
# it is put back to both headers first, and the Diversion header asserted below is then the trunk's to send.
api_call PUT "/trunks/$carrier_trunk" "$(jq -cn --arg host "$stack_address" '{
  name: "Loopback carrier",
  direction: "outbound",
  host: $host,
  port: 5090,
  transport: "udp",
  authentication: "ip",
  diversion_headers: "both",
  source_networks: [$host]
}')" | jq -e '.diversion_headers == "both"' >/dev/null || fail "the trunk would not take both diversion headers back"
api_call PUT "/extensions/$handling_a/forwarding" '{"always":"+15550199"}' |
  jq -e '.forwarding.always == "+15550199"' >/dev/null || fail "extension $handling_a would not forward to a number outside"
rm -f "$work"/carrier/carrier_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 120s -trace_msg)"
handling_phone phone_answers_uas.xml 5192 6300 a-number
a_phone="$phone_container"
handling_call number "$handling_a" invite_ring_answered_office_uac.xml
invite="$(diverted_invite)"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
if handling_rung a-number; then
  handling_stop "$a_phone"
  fail "the phone of extension $handling_a was rung although it forwards every call"
fi
handling_stop "$a_phone"
grep -qE '^INVITE sip:\+15550199@' <<<"$invite" || fail "the carrier's INVITE is not for the number forwarded to: $invite"
# The call was placed to extension A, which forwarded it: that is who the far end is told diverted it, as the
# organisation's own party, and why. The number a caller dialled is the extension, so it heads the chain.
grep -qE "^Diversion: <sip:$handling_a@office\.test>;reason=unconditional;counter=1\$" <<<"$invite" ||
  fail "the carrier's INVITE carries no Diversion naming extension $handling_a and unconditional: $invite"
grep -qE "^History-Info: <sip:$handling_a@office\.test\?Reason=SIP%3Bcause%3D302>;index=1, <sip:\+15550199@${stack_address//./\\.}(:5090)?>;index=2\$" <<<"$invite" ||
  fail "the carrier's INVITE carries no History-Info chain from extension $handling_a: $invite"
# The caller is passed on as themselves, never as the extension, which no carrier can place.
grep -qE '^From: .*<sip:\+15550142@' <<<"$invite" ||
  fail "the forwarded call did not present the original caller in its From: $invite"
if grep -qE "^(From|P-Asserted-Identity): .*sip:$handling_a@" <<<"$invite"; then
  fail "the forwarded call presented extension $handling_a to the carrier: $invite"
fi
record="$(call_record "$call_id")"
jq -e --arg a "$handling_a" '.final_code == 200 and .dialled_number == $a
  and .outcome.outcome == "dialled_out" and .outcome.number == "+15550199"
  and (.trace | any(.step == "note" and (.text | contains("extension " + $a + " forwards (unconditional)")
                                          and contains("+15550199"))))
  and (.legs | length) == 1 and .legs[0].outcome == "answered" and (.legs[0].target | contains("+15550199"))' \
  <<<"$record" >/dev/null || fail "the call forwarded out through the trunk was kept as $record"
printf '   (the carrier received the call with Diversion naming extension %s, unconditional)\n' "$handling_a"

fi
if step 2+1 "an extension that forwards a busy call, and one it rang for its own time without an answer"; then
# Busy: A's phone answers 486, which is the phone's own word for "on another call", and the call goes on to B.
api_call PUT "/extensions/$handling_a/forwarding" "$(jq -cn --arg target "$handling_b" '{busy: $target}')" |
  jq -e --arg target "$handling_b" '.forwarding.always == null and .forwarding.busy == $target' >/dev/null ||
  fail "extension $handling_a would not forward a busy call to extension $handling_b"
handling_phone carrier_busy_uas.xml 5192 6300 a-busy
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-busy
b_phone="$phone_container"
handling_call busy "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$a_phone" "extension $handling_a rung and answering busy"
phone_passed "$b_phone" "extension $handling_b rung for a busy call forwarded to it"
handling_stop "$a_phone"
handling_stop "$b_phone"
record="$(call_record "$call_id")"
jq -e --arg a "$handling_a" --arg b "$handling_b" '.final_code == 200 and .outcome.outcome == "answered"
  and .outcome.by == $b
  and (.trace | any(.step == "note" and (.text | contains("extension " + $a + " forwards (user_busy)"))))' \
  <<<"$record" >/dev/null || fail "the busy call forwarded from extension $handling_a was kept as $record"
printf '   (a busy phone: the call went on to extension %s)\n' "$handling_b"
# The control, which is what makes the forward above the setting's doing and not what a busy phone does anyway:
# the same busy phone with no busy forward sends the caller to its own mailbox, and the other phone is not rung.
api_call PUT "/extensions/$handling_a/forwarding" '{}' |
  jq -e '.forwarding.busy == null' >/dev/null || fail "extension $handling_a's forwards would not clear"
handling_phone carrier_busy_uas.xml 5192 6300 a-busy-alone
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-busy-alone
b_phone="$phone_container"
handling_call busy-alone "$handling_a" invite_auto_ring_voicemail_uac.xml
phone_passed "$a_phone" "extension $handling_a rung and answering busy, forwarding nothing"
handling_stop "$a_phone"
if handling_rung b-busy-alone; then
  handling_stop "$b_phone"
  fail "extension $handling_b was rung for a busy call that extension $handling_a does not forward"
fi
handling_stop "$b_phone"
jq -e --arg mailbox "$handling_a_mailbox" '.outcome.outcome == "voicemail_left" and .outcome.mailbox == $mailbox' \
  <<<"$(call_record "$call_id")" >/dev/null || fail "a busy call with no forward did not reach the mailbox"
handling_delete_messages
printf '   (without the forward the same busy phone sent the caller to its mailbox)\n'

# No answer: A rings for its own 5 seconds, which is not the 30 a call to an extension is otherwise rung for, and
# the call goes on to B. The time is measured on the record: answered well before the standard ring would have
# run out, and not before A's own time had.
api_call PUT "/extensions/$handling_a/forwarding" \
  "$(jq -cn --arg target "$handling_b" '{no_answer: $target, no_answer_seconds: 5}')" |
  jq -e --arg target "$handling_b" '.forwarding.no_answer == $target and .forwarding.no_answer_seconds == 5' >/dev/null ||
  fail "extension $handling_a would not forward an unanswered call to extension $handling_b"
handling_phone phone_rings_out_uas.xml 5192 6300 a-no-answer
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-no-answer
b_phone="$phone_container"
handling_call no-answer "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$a_phone" "extension $handling_a rung until its own time ran out"
phone_passed "$b_phone" "extension $handling_b rung for a call forwarded to it on no answer"
handling_stop "$a_phone"
handling_stop "$b_phone"
record="$(call_record "$call_id")"
jq -e --arg a "$handling_a" --arg b "$handling_b" "$JQ_SECONDS"' .final_code == 200 and .outcome.outcome == "answered"
  and .outcome.by == $b
  and (.trace | any(.step == "note" and (.text | contains("extension " + $a + " forwards (no_answer)"))))
  and ((.answered_at | seconds) - (.started_at | seconds)) >= 4
  and ((.answered_at | seconds) - (.started_at | seconds)) < 20' \
  <<<"$record" >/dev/null || fail "the unanswered call forwarded from extension $handling_a was kept as $record"
printf '   (it rang its own 5 seconds, then went on to extension %s)\n' "$handling_b"

# Left as found: nothing set on either extension, and the phones' bindings are theirs to lapse.
api_call PUT "/extensions/$handling_a/forwarding" '{}' >/dev/null
[ "$(api_call GET /extensions | jq -r --arg number "$handling_a" \
  '.[] | select(.number == $number) | (.do_not_disturb or (.forwarding.always != null)
    or (.forwarding.busy != null) or (.forwarding.no_answer != null))')" = false ] ||
  fail "extension $handling_a was left with call handling set"

fi
if step 2+1 "a desk phone switches its own do not disturb and forwarding with feature codes, and nothing else's"; then
# The same two extensions and phones as the steps above, now driven from the keypad rather than the API. Phone A
# dials the codes from the port it registered from (5192): a feature code is only ever found for a registered
# phone, and the binding that says so is the one `handling_register` already waited for. The effect is read back
# through the API and from the wire (the phone rung or not, the mailbox reached or not), never from the call that
# dialled the code, because a code that answered and changed nothing would pass every assertion about the ladder.
#
# Codes of their own (`*78`, `*79`, `*82`, `*83`), because `*72` and `*73` belong to the override step further on
# and are claimed there. They are given up again at the end.
wav_file "$work/handling-done.wav" 700 8000 1
handling_prompt="$(upload_prompt "Call handling changed" "$work/handling-done.wav")"
[ -n "$handling_prompt" ] && [ "$handling_prompt" != null ] || fail "no confirmation prompt was uploaded"
api_call POST /feature-codes "$(jq -cn --arg prompt "$handling_prompt" '{
  code: "*78", name: "Do not disturb on", confirmation: $prompt,
  action: { kind: "set_do_not_disturb", state: "on" }
}')" >/dev/null || fail "*78 was not claimed"
api_call POST /feature-codes '{"code": "*79", "name": "Do not disturb off",
  "action": {"kind": "set_do_not_disturb", "state": "off"}}' >/dev/null || fail "*79 was not claimed"
api_call POST /feature-codes '{"code": "*82", "name": "Forward every call",
  "action": {"kind": "forward", "when": "always"}}' >/dev/null || fail "*82 was not claimed"
api_call POST /feature-codes '{"code": "*83", "name": "Cancel the forward of every call",
  "action": {"kind": "cancel_forward", "when": "always"}}' >/dev/null || fail "*83 was not claimed"
sed 's/EXPECTED_STATUS/480/' "$here/invite_final_uac.xml" >"$work/scenarios/invite_code_hung_up.xml"
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
# handling_code <name> <dialled> <scenario>: phone A dials a code from its own registered port. The scenario is
# the answered one for a code that has a confirmation to play, and the 480 a hang-up before an answer sends for
# one that does not; a code that could not do what it says is the second kind too, which is why every refusal
# below is read from the extension and not from this status.
handling_code() {
  local call="e2e-handling-code-$1-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$3" -i "$stack_address" -p 5192 -s "$2" -cid_str "$call" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call.log" 2>&1; then
    tail -n 40 "$work/sipp-$call.log" >&2
    fail "dialling $2 from extension $handling_a's own phone did not complete"
  fi
  code_call_id="$call"
}
# handling_extension <number> <jq expression>: what the extension list says about it, polled for a few seconds
# because the call that changed it has ended before its write is read back.
handling_extension_is() {
  for _ in $(seq 20); do
    if api_call GET /extensions | jq -e --arg number "$1" ".[] | select(.number == \$number) | $2" >/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  return 1
}

# ── Do not disturb on, from the phone. Answered, the confirmation played, then hung up on.
handling_code dnd-on '*78' invite_answered_uac.xml
handling_extension_is "$handling_a" '.do_not_disturb == true' ||
  fail "dialling *78 answered the call but left extension $handling_a off do not disturb"
record="$(call_record "$code_call_id")"
jq -e --arg a "$handling_a" '.caller_extension == $a and .dialled_number == "*78" and .final_code == 200
  and .direction == "internal"
  and any(.trace[]; .step == "note" and (.text | test("call handling changed: do not disturb on")))' \
  <<<"$record" >/dev/null || fail "the call that put extension $handling_a on do not disturb was kept as $record"
# The control: nobody else's moved. The code acts on the phone that dialled and on no other.
handling_extension_is "$handling_b" '.do_not_disturb == false' ||
  fail "extension $handling_a dialling *78 put extension $handling_b on do not disturb"
# **The wire proves it, not the flag**: a caller to A reaches A's mailbox and A's phone sees no INVITE.
handling_phone phone_answers_uas.xml 5192 6300 a-code-dnd
handling_call code-dnd "$handling_a" invite_auto_ring_voicemail_uac.xml
if handling_rung a-code-dnd; then
  handling_stop "$phone_container"
  fail "the phone of extension $handling_a was rung after it dialled *78"
fi
handling_stop "$phone_container"
jq -e --arg mailbox "$handling_a_mailbox" '.outcome.outcome == "voicemail_left" and .outcome.mailbox == $mailbox' \
  <<<"$(call_record "$call_id")" >/dev/null || fail "a call to extension $handling_a after *78 did not reach its mailbox"
handling_delete_messages
printf '   (*78: the phone dialled it, its extension is on do not disturb, a caller reached the mailbox and nobody was rung)\n'

# ── A stranger dialling the off code changes nothing. Beside it, while the extension is still on do not disturb,
# so a change would show as it going off; the positive control is the phone's own *79 below.
place_call '*79' 404 "e2e-handling-code-stranger-$run@example.invalid"
handling_extension_is "$handling_a" '.do_not_disturb == true' ||
  fail "an unregistered source switched do not disturb off by dialling the code"

# ── Do not disturb off, from the phone: it is rung again (the positive control for the steps above).
handling_code dnd-off '*79' invite_code_hung_up.xml
handling_extension_is "$handling_a" '.do_not_disturb == false' ||
  fail "dialling *79 did not take extension $handling_a off do not disturb"
handling_phone phone_answers_uas.xml 5192 6300 a-code-dnd-off
handling_call code-dnd-lifted "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$phone_container" "extension $handling_a rung once *79 took it off do not disturb"
handling_stop "$phone_container"
printf '   (*79: off again, and the phone is rung)\n'

# ── A forward dialled with no number forwards nowhere, and says so by not forwarding at all. Beside it, the
# same code with an extension after it, which does.
handling_code forward-bare '*82' invite_code_hung_up.xml
handling_extension_is "$handling_a" '.forwarding.always == null' ||
  fail "dialling *82 with no number forwarded extension $handling_a's calls somewhere"
handling_code forward-nobody "*82${handling_b}9" invite_code_hung_up.xml
handling_extension_is "$handling_a" '.forwarding.always == null' ||
  fail "a forward to an extension that does not exist was stored for extension $handling_a"
handling_code forward "*82${handling_b}" invite_code_hung_up.xml
handling_extension_is "$handling_a" ".forwarding.always == \"$handling_b\"" ||
  fail "dialling *82 and extension $handling_b did not forward extension $handling_a's calls to it"
jq -e --arg a "$handling_a" --arg b "$handling_b" '.caller_extension == $a
  and any(.trace[]; .step == "note" and (.text | test("call handling changed: forward always to " + $b)))' \
  <<<"$(call_record "$code_call_id")" >/dev/null || fail "the call that set the forward was not kept as the phone's own"
handling_extension_is "$handling_b" '.forwarding.always == null' ||
  fail "extension $handling_a's code set a forward on extension $handling_b"
# On the wire: a caller to A rings B, and A's phone is not rung.
handling_phone phone_answers_uas.xml 5192 6300 a-code-always
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-code-always
b_phone="$phone_container"
handling_call code-always "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$b_phone" "extension $handling_b rung for a call forwarded to it from the keypad"
handling_stop "$b_phone"
if handling_rung a-code-always; then
  handling_stop "$a_phone"
  fail "the phone of extension $handling_a was rung although it forwarded every call with *82"
fi
handling_stop "$a_phone"
jq -e --arg b "$handling_b" '.outcome.outcome == "answered" and .outcome.by == $b' <<<"$(call_record "$call_id")" >/dev/null ||
  fail "the call forwarded from the keypad was not answered by extension $handling_b"
printf '   (*82 and an extension: a caller to extension %s rang extension %s, and not the phone that dialled)\n' \
  "$handling_a" "$handling_b"

# ── Cancelled, from the phone: the phone that dialled is rung again.
handling_code forward-cancel '*83' invite_code_hung_up.xml
handling_extension_is "$handling_a" '.forwarding.always == null' ||
  fail "dialling *83 did not cancel extension $handling_a's forward"
handling_phone phone_answers_uas.xml 5192 6300 a-code-cancelled
a_phone="$phone_container"
handling_phone phone_answers_uas.xml 5193 6310 b-code-cancelled
b_phone="$phone_container"
handling_call code-cancelled "$handling_a" invite_ring_answered_office_uac.xml
phone_passed "$a_phone" "extension $handling_a rung once *83 cancelled its forward"
handling_stop "$a_phone"
if handling_rung b-code-cancelled; then
  handling_stop "$b_phone"
  fail "extension $handling_b was rung for a call extension $handling_a no longer forwards"
fi
handling_stop "$b_phone"
printf '   (*83: the forward is gone, and the phone is rung)\n'

# Retire what the step added: the codes and the prompt that one of them used.
for code in '*78' '*79' '*82' '*83'; do
  [ "$(office_status_for DELETE "/feature-codes/$(uri_encoded "$code")")" = 204 ] || fail "$code was not given up"
done
office_status_for DELETE "/prompts/$handling_prompt" >/dev/null
[ "$(api_call GET /extensions | jq -r --arg number "$handling_a" \
  '.[] | select(.number == $number) | (.do_not_disturb or (.forwarding.always != null)
    or (.forwarding.busy != null) or (.forwarding.no_answer != null))')" = false ] ||
  fail "extension $handling_a was left with call handling set"

fi
if step 1 "the extension's own SIP trace holds its REGISTER, called a registration and not a call"; then
# The capture is attributed from the message itself: the REGISTER names the organisation's SIP domain
# and, in its To, extension 201. Nothing claimed it — a REGISTER reaches no flow — so this is the whole
# path, from HEP through the attribution to the extension's page. The refused REGISTER above named 201
# too, so a registration this PBX turned down is here as well.
trace=""
for _ in $(seq 40); do
  trace="$(api_call GET '/captures/extension?number=201&kind=registration')"
  if jq -e 'any(.[]; .kind == "registration" and .attributed.extension.id == "201"
    and .attributed.by_flow == false and (.method == "REGISTER"))' >/dev/null <<<"$trace"; then
    break
  fi
  trace=""
  sleep 0.5
done
[ -n "$trace" ] || fail "extension 201's SIP trace does not hold its REGISTER"

fi
if step 1 "a registering phone is challenged with the algorithms its credential can be checked against, and no other"; then
# Read from the 401s siphon-sip really sent, not from the rendered file. The credential view holds an MD5
# and a SHA-256 hash, so a third challenge is one a phone can answer correctly and still be refused for,
# and a client that cannot take it may abandon the whole 401. 201 registered above with the right
# password, which is the control: these are challenges a phone answered, not ones nobody could.
challenges="$(jq -r '.[] | select(.method == "REGISTER") | .call_id' <<<"$trace" |
  while read -r registration; do
    api_call GET "/captures/exchange?id=$(uri_encoded "$registration")" |
      jq -c '.packets[] | (.text // empty) | select(startswith("SIP/2.0 401"))
        | [scan("algorithm=([A-Za-z0-9-]+)")[0]]'
  done | sort -u)"
[ "$challenges" = '["MD5","SHA-256"]' ] ||
  fail "a 401 should offer MD5 then SHA-256 and nothing else, and these were offered: ${challenges:-no 401 was captured}"
# An extension of this organisation that nothing registered has an empty trace rather than someone
# else's, and a number it does not have is not found at all.
api_call GET '/captures/extension?number=203&kind=registration' | jq -e 'length == 0' >/dev/null ||
  fail "extension 203 never registered, so its trace should be empty"
[ "$(office_status '/captures/extension?number=987')" = 404 ] ||
  fail "a number the organisation does not have should not be traceable"

fi
if step 1 "a SUBSCRIBE is refused properly: an event package that is not served, a body type that cannot be taken, another extension's mailbox, an extension with no mailbox, another organisation's domain"; then
# All four before any subscription is accepted, so none of them can pass because something else worked.
# 489 and 406 are answered before the digest (the phone is told what is wrong, not asked for a password
# again); 403 is the policy; and a domain this phone has no credential in never authenticates at all.
# `presence` is a real package this deployment does not serve. It was `dialog` until this release began
# serving that one, so the case moved rather than the rule changing — and the refusal still names every
# package that IS served, which is now two.
subscribe_refused 489 unsupported-package office.test 201 "" "" subscribe_unsupported_uac.xml \
  's/EVENT_HEADER/presence/' 's|ACCEPT_HEADER|application/pidf+xml|'
subscribe_refused 406 unacceptable-body office.test 201 "" "" subscribe_unsupported_uac.xml \
  's/EVENT_HEADER/message-summary/' 's|ACCEPT_HEADER|application/pidf+xml|'
subscribe_refused 403 another-extension office.test 202 201 "$password_201" subscribe_refused_uac.xml
subscribe_refused 401 another-domain other.invalid 201 201 "$password_201" subscribe_refused_uac.xml
# 204 is the extension created with no mailbox of its own, so it has no summary to be told and is not
# given a subscription that could only ever report nothing.
password_204="$(api_call POST /extensions/204/credential | jq -r .password)"
subscribe_refused 404 no-mailbox office.test 204 204 "$password_204" subscribe_refused_uac.xml

fi
if step 1+3 "a phone subscribes to its own mailbox: the counts now, and a fresh NOTIFY whenever they change"; then
# 202's own mailbox, the one it was created with: a phone is told about the mailbox its extension owns,
# so there is nothing to link and nothing to configure. It is empty here (the earlier internal call left
# a message in it and that message was deleted), so the light starts out. Each later NOTIFY is one
# siphon-pbx pushed to siphon-sip's own route the moment the mailbox changed: nothing polls, and nothing
# asks the phone to.
own_202="$(api_call GET /extensions | jq -r '.[] | select(.number == "202") | .mailbox')"
[ -n "$own_202" ] && [ "$own_202" != null ] || fail "extension 202 has no mailbox of its own"
[ "$(api_call GET "/mailboxes/$own_202/messages" | jq length)" = 0 ] ||
  fail "202's own mailbox is not empty at the start of this step"
password_202="$(api_call POST /extensions/202/credential | jq -r .password)"
[ -n "$password_202" ] && [ "$password_202" != null ] || fail "no credential was issued for extension 202"

# The subscriber runs in the background: it holds the subscription open while this script changes what
# the mailbox holds, which is the only way to prove a change reaches the phone unasked.
sed -e 's|MESSAGE_ACCOUNT|sip:202@office.test|' \
  -e 's|FIRST_WAITING|no|' -e 's|FIRST_COUNTS|0/0|' \
  -e 's|SECOND_WAITING|yes|' -e 's|SECOND_COUNTS|1/0|' \
  -e 's|THIRD_WAITING|no|' -e 's|THIRD_COUNTS|0/1|' \
  "$here/subscribe_mwi_uac.xml" >"$work/scenarios/subscribe_mwi_uac.xml"
printf 'SEQUENTIAL\noffice.test;202;r%s\n' "$(date +%s%N)" >"$work/scenarios/subscribe_mwi.csv"
# -trace_err, and $work mounted writable for it: a body or a header that does not match is a failed call
# and nothing more on the screen, so the error file is the only thing that says which assertion it was.
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" \
  "$sipp_image" \
  -sf /scenarios/subscribe_mwi_uac.xml -inf /scenarios/subscribe_mwi.csv \
  -au 202 -ap "$password_202" -m 1 -timeout 180s -i "$stack_address" -p 5076 \
  -trace_err -error_file /out/sipp-subscribe-mwi-errors.log "$stack_address:5060" \
  >"$work/sipp-subscribe-mwi.log" 2>&1 &
subscriber=$!
wait_for_logged siphon-sip "message-summary subscription 202@office.test" 1

# A message left by a real call, then that message played back: each is one change, and each has to
# arrive as its own NOTIFY (the scenario fails the call on any other count). 202 is not registered, so
# the call to it falls through to the mailbox it owns, which answers and records.
cp "$here/invite_auto_ring_voicemail_uac.xml" "$work/scenarios/invite_auto_ring_voicemail_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_auto_ring_voicemail_uac.xml -i "$stack_address" -p 5077 -mi "$stack_address" -mp 6077 \
  -s 202 -cid_str "e2e-voicemail-mwi-$run@example.invalid" -m 1 -timeout 30s \
  -timeout_error "$stack_address:5060" >"$work/sipp-voicemail-mwi.log" 2>&1 ||
  fail "the call that leaves a message in 202's own mailbox failed"
for _ in $(seq 30); do
  [ "$(api_call GET "/mailboxes/$own_202/messages" | jq length)" = 1 ] && break
  sleep 0.5
done
[ "$(api_call GET "/mailboxes/$own_202/messages" | jq length)" = 1 ] ||
  fail "the message was not saved in 202's own mailbox"
api_call GET "/mailboxes/$own_202/messages/$(api_call GET "/mailboxes/$own_202/messages" |
  jq -r '.[0].id')/audio" >/dev/null
api_call GET "/mailboxes/$own_202/messages" | jq -e '[.[] | select(.heard)] | length == 1' >/dev/null ||
  fail "playing the message back did not mark it heard"
wait "$subscriber" || {
  tail -n 40 "$work/sipp-subscribe-mwi-errors.log" >&2 2>/dev/null || true
  tail -n 40 "$work/sipp-subscribe-mwi.log" >&2
  fail "the message-waiting subscription did not get every summary it should"
}
# The subscription is gone with it: the script drops what it holds when the phone unsubscribes.
wait_for_logged siphon-sip "message-summary subscription 202@office.test from" 2

fi
if step 1 "a provisioning link hands a phone the very credential this stack just accepted, and only once"; then
# The digest in the document has to be the one siphon-sip authenticated the REGISTER above against:
# that is the whole claim of the feature, and nothing short of the real stack proves it.
# The link is minted with the public URL the stack is configured with, exactly as an invite link is,
# so the path is what this harness follows on the port compose published.
provisioning_url="$(api_call POST /extensions/201/provisioning | jq -r .url)"
case "$provisioning_url" in
"http://office.test:8080/provision/"*) ;;
*) fail "the provisioning link is not on the organisation's hostname: $provisioning_url" ;;
esac
provisioning_path="/provision/${provisioning_url##*/provision/}"
provisioning_document="$(curl --silent --show-error --fail-with-body \
  --resolve "office.test:$port:$stack_address" "http://office.test:$port$provisioning_path")" ||
  fail "the provisioning link did not answer"
expected_ha1="$(printf '201:office.test:%s' "$password_201" | md5sum | cut -d' ' -f1)"
grep -qF "<entry name=\"ha1\" overwrite=\"true\">$expected_ha1</entry>" <<<"$provisioning_document" ||
  fail "the provisioning document does not carry the digest siphon-sip just accepted"
grep -qF "sip:201@office.test" <<<"$provisioning_document" ||
  fail "the provisioning document does not identify the phone as extension 201"
grep -qF "sip:office.test:5061;transport=tls" <<<"$provisioning_document" ||
  fail "the provisioning document does not send the phone to the registrar over TLS"
if grep -qF "$password_201" <<<"$provisioning_document"; then
  fail "the provisioning document carries the password itself, not only its digest"
fi
# Spent on the way out: the same link a second time is nothing.
if curl --silent --fail --resolve "office.test:$port:$stack_address" \
  "http://office.test:$port$provisioning_path" >/dev/null 2>&1; then
  fail "the provisioning link worked a second time"
fi
# And a browser page cannot quietly spend one.
fresh_url="$(api_call POST /extensions/201/provisioning | jq -r .url)"
fresh_path="/provision/${fresh_url##*/provision/}"
if curl --silent --fail --resolve "office.test:$port:$stack_address" \
  --header "origin: http://elsewhere.test" "http://office.test:$port$fresh_path" >/dev/null 2>&1; then
  fail "a request carrying an Origin spent a provisioning link"
fi
curl --silent --show-error --fail-with-body --resolve "office.test:$port:$stack_address" \
  "http://office.test:$port$fresh_path" >/dev/null ||
  fail "the link a page could not spend stopped working"

fi
if step 1+3 "a ring group keeps one leg per branch, each under its own Call-ID, with what that phone did"; then
# The gap this closes: a call detail could show only the leg the call arrived on. Every phone a ring reaches
# is its own SIP dialog under a Call-ID siphon-sip generated, and nothing on the wire ties it to the call
# that placed it — so the console held every one of those legs in its capture and could not say which call
# any of them belonged to. The rail's per-branch dial events are the join, and this is where they are proven
# against the real stack rather than against a fake.
#
# The group is ordered 204, 203, 202 deliberately: 202 is the phone that answers and it is dialled LAST. A
# call recorded against the first extension of the group — which is all the record could do before the rail
# named the branch that answered — would say 204 here.
#   202: registered, with a SIPp phone on its port that answers.
#   203: registered at a port nothing listens on any more, so its branch is cancelled when 202 answers.
#   204: never registered, so it yields no branch at all and must leave no leg behind.
# 202 keeps the credential the step above already authenticated. 203 is issued one here.
password_203="$(api_call POST /extensions/203/credential | jq -r .password)"
[ -n "$password_203" ] && [ "$password_203" != null ] || fail "no credential was issued for extension 203"
register_phone office.test 202 "$password_202" 30s 5081 || {
  tail -n 40 "$work/sipp-register-202-5081.log" >&2
  fail "extension 202 did not register for the ring group"
}
register_phone office.test 203 "$password_203" 30s 5082 || {
  tail -n 40 "$work/sipp-register-203-5082.log" >&2
  fail "extension 203 did not register for the ring group"
}
# Both bindings have to reach siphon-pbx before the call does: the ring dials the address-of-record the
# phone registered under, and a binding that has not arrived is dialled as the built one instead.
registered=""
for _ in $(seq 40); do
  registered="$(api_call GET /extensions/registrations |
    jq -r '[.[] | select(.number == "202" or .number == "203") |
      select((.contacts | length) >= 1) | .number] | sort | join(",")')"
  if [ "$registered" = "202,203" ]; then
    break
  fi
  sleep 0.5
done
[ "$registered" = "202,203" ] ||
  fail "the ring group's phones did not both reach siphon-pbx as registered (got: $registered)"
group_flow="$(publish_flow '{
  "name": "Ring group line",
  "nodes": [
    {"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550111"]}},
    {"id": "group", "position": {"x": 200, "y": 0}, "block": {"type": "ring_group",
      "extensions": ["204", "203", "202"], "strategy": "all", "timeout_secs": 20}},
    {"id": "bye", "position": {"x": 400, "y": 0}, "block": {"type": "hang_up"}}
  ],
  "edges": [
    {"from": "inbound", "port": "next", "to": "group"},
    {"from": "group", "port": "no_answer", "to": "bye"},
    {"from": "group", "port": "busy", "to": "bye"},
    {"from": "group", "port": "unavailable", "to": "bye"}
  ]
}')"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
cp "$here/invite_ring_answered_uac.xml" "$work/scenarios/invite_ring_answered_uac.xml"
# The phone binds the port its own registration names, which the register run above has just freed. Not
# --rm: its log is read if the call fails, and a container removing itself races that. Its exit code is
# read too (`phone_passed`): the caller's 200 and the legs on the record say the call happened, and only
# the phone can say what it was shown.
#
# This is the first step here with two SIPp runs up at once, so their media ports have to be kept apart by
# FOUR and not by one: SIPp reserves audio RTP, audio RTCP, video RTP and video RTCP per call from the
# number given to -mp, so the phone's 6081 takes 6081-6084 and a caller on 6083 cannot bind.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6081 \
  -m 1 -timeout 120s)"
call_id="e2e-legs-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_ring_answered_uac.xml \
  -i "$stack_address" -p 5085 -mi "$stack_address" -mp 6085 \
  -s +15550111 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "the call to the ring group was not answered by the phone that was listening"
fi
phone_passed "$phone_container" "rung directly, it is shown the caller at the organisation's own domain"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
# The answer names the phone that took it, not the first of the group.
jq -e --arg flow "$group_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "answered" and .outcome.by == "202"' <<<"$record" >/dev/null ||
  fail "the answered ring group was kept as $record"
# One leg per branch: the two registered phones, and nothing for the one that was never registered.
jq -e '(.legs | length) == 2' <<<"$record" >/dev/null ||
  fail "a ring group of two registered phones and one unregistered kept $(jq -c .legs <<<"$record")"
jq -e 'any(.legs[]; .extension_number == "204") | not' <<<"$record" >/dev/null ||
  fail "an extension nobody registered yielded no branch, so it must leave no leg: $(jq -c .legs <<<"$record")"
jq -e '.legs | map(select(.extension_number == "202"))[0]
  | .outcome == "answered" and .code == 200 and .aor == "sip:202@office.test"' <<<"$record" >/dev/null ||
  fail "the phone that answered is not recorded as having answered: $(jq -c .legs <<<"$record")"
# The one that mattered and could not be seen at all: siphon-sip stopping a phone because another answered
# reads as cancelled, which is nothing like the phone itself declining.
jq -e '.legs | map(select(.extension_number == "203"))[0] | .outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the branch cancelled because another answered is not recorded as cancelled: $(jq -c .legs <<<"$record")"
# Each leg carries its own Call-ID, which is the whole point: it is not the caller's.
jq -e --arg call "$call_id" 'all(.legs[]; .sip_call_id != $call and (.sip_call_id | length) > 0)' \
  <<<"$record" >/dev/null || fail "a leg did not carry a Call-ID of its own: $(jq -c .legs <<<"$record")"
# And the leg's own traffic can be read from the call, for this organisation, under that Call-ID. This is
# what the claim on each branch is for: without it the console gets a 404 for a leg it can name.
answered_leg="$(jq -r '.legs | map(select(.extension_number == "202"))[0].sip_call_id' <<<"$record")"
captured api_call /captures "$answered_leg" \
  'any(startswith("INVITE ")) and any(startswith("SIP/2.0 200"))'
# The pcap of that leg is served too, so an operator can open it in Wireshark. More than the 24-byte file
# header, or it is a pcap with no packet in it.
api_call GET "/captures/exchange.pcap?id=$(uri_encoded "$answered_leg")" >"$work/answered-leg.pcap" ||
  fail "the answering leg's pcap could not be downloaded"
[ "$(wc -c <"$work/answered-leg.pcap")" -gt 24 ] ||
  fail "the answering leg's pcap holds no packets"

fi
if step 1 "a flow that plays a prompt and then rings: the caller is answered, and the phone it rings is bridged onto it"; then
# The gap that let the fault ship. This script had an announcement flow (answers, plays, hangs up) and a
# ring flow (rings a caller that is still waiting) and never combined them — and prompt-then-ring is the
# commonest shape a PBX flow has. Live, every such call reached voicemail instantly with the phone idle:
# the announcement answers the caller, and a dial was refused on an answered call, so the ring took its
# unreachable port without a single INVITE going out.
#
# Both SIPp halves here assert a message that did not exist before the fix, so neither can pass vacuously:
# the phone waits for an INVITE it never used to receive, and the caller waits for the bridge's re-INVITE
# where it used to see a 200 and then nothing.
#
# It reuses the bindings the ring-group step above has already made — 202 on 5081 and 203 on 5082, both
# free again now that those runs have ended. No phone registers again: 201 already sits on the registrar's
# `max_contacts: 3`, and a registration is the expensive part of a step like this.
cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
cp "$here/phone_rings_on_uas.xml" "$work/scenarios/phone_rings_on_uas.xml"
cp "$here/invite_prompt_then_ring_uac.xml" "$work/scenarios/invite_prompt_then_ring_uac.xml"
prompt_ring_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Greeting then reception",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550112"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "reception", position: {x: 400, y: 0}, block: {type: "ring_extension", extension: "202", timeout_secs: 20}},
    {id: "bye", position: {x: 600, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "reception"},
    {from: "reception", port: "no_answer", to: "bye"},
    {from: "reception", port: "busy", to: "bye"},
    {from: "reception", port: "unavailable", to: "bye"}
  ]
}')")"
# Media ports four apart, not one: SIPp reserves audio RTP, audio RTCP, video RTP and video RTCP per call
# from the number given to -mp. They sit clear of every other step's rather than merely clear of the ones
# running at the same moment, so reordering a step cannot make two of them collide.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6110 \
  -m 1 -timeout 120s)"
call_id="e2e-prompt-ring-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml \
  -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6114 \
  -s +15550112 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a prompt followed by a ring did not reach the phone and bridge it to the caller"
fi
# The phone's own verdict, which the caller's cannot stand in for: SIPp carries on with a call whose
# check failed and only says so in its exit status, so a phone that answered while being shown the
# caller's From host leaves the caller's half green. Run against siphon-sip 1.13.0 this is the line that
# fails; without it that release passed this step with the check in place.
phone_passed "$phone_container" "rung after a prompt, it is shown the caller at the organisation's domain and never at the caller's own From host"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
# The greeting was reached and so was the ring, and the ring is what answered the call. A flow that
# answered and then failed to ring would show the greeting and an outcome of hung_up at "bye" instead.
jq -e --arg flow "$prompt_ring_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "answered" and .outcome.by == "202"
  and (.trace | any(.node == "greeting"))
  and (.trace | any(.node == "reception"))' <<<"$record" >/dev/null ||
  fail "the prompt-then-ring call was kept as $record"
# One leg, for the phone that was bridged, under a Call-ID of its own.
jq -e --arg call "$call_id" '(.legs | length) == 1
  and .legs[0].extension_number == "202" and .legs[0].outcome == "answered"
  and .legs[0].code == 200 and .legs[0].aor == "sip:202@office.test"
  and .legs[0].sip_call_id != $call' <<<"$record" >/dev/null ||
  fail "the bridged phone's leg was kept as $(jq -c .legs <<<"$record")"

fi
if step 1 "a caller who hangs up while the phone rings after a prompt ends the call at the ring, not down its unavailable port"; then
# When the caller leaves, siphon-sip cancels the phones and reports the dial's end as `DialFailed` with
# `cause: caller_hangup`, just before the call's own `StasisEnd`. Read as an ordinary failure, that took the
# ring's unavailable port, so the trace (and the CDR built from it) showed the call going on to whatever
# was drawn there — on a live office flow, a voicemail the caller never reached.
#
# The flow from the step above routes `unavailable` to "bye", so the wrong path is visible as a trace entry
# leaving "reception" and an outcome at "bye". The phone's scenario is the positive control: it fails
# unless it was rung and then CANCELled, so a call that never reached the ring cannot pass.
cp "$here/invite_prompt_then_hangs_up_ringing_uac.xml" "$work/scenarios/invite_prompt_then_hangs_up_ringing_uac.xml"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6340 \
  -m 1 -timeout 120s)"
call_id="e2e-prompt-ring-gave-up-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_hangs_up_ringing_uac.xml \
  -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6344 \
  -s +15550112 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a caller who hung up while the phone rang after a prompt did not get the BYE answered"
fi
phone_passed "$phone_container" "rung after a prompt and CANCELled when the caller hung up"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
jq -e --arg flow "$prompt_ring_flow" '.flow_id == $flow
  and .outcome.outcome == "caller_hung_up" and .outcome.node == "reception"
  and .ended_by == "caller"
  and (.trace | any(.node == "reception" and .step == "left") | not)
  and (.trace | any(.node == "bye") | not)' <<<"$record" >/dev/null ||
  fail "a caller who hung up during the ring was kept as having left the ring: $(jq -c '{outcome, ended_by, trace}' <<<"$record")"
jq -e '(.legs | length) == 1 and .legs[0].extension_number == "202"
  and .legs[0].outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the phone's leg was not kept as cancelled when the caller hung up: $(jq -c .legs <<<"$record")"

fi
if step 1 "a busy lamp: one phone watches another, and is told it ringing, talking and idle again"; then
# The feature's whole claim, against the real stack: a phone subscribes to the `dialog` event package for
# an extension that is not its own, and the states siphon-sip observes on that extension's own leg reach
# it as RFC 4235 documents without it asking for any of them.
#
# 201 watches 202. Both are extensions of this organisation, which is the only thing that makes it
# allowed — the cross-organisation refusal is tested against a database in crates/siphon-pbx-api, because
# a second organisation's extension is not something this harness has.
#
# It reuses 202's binding on 5081 and the greeting-then-reception flow from the step above, so no phone
# registers again: 201 already sits on the registrar's `max_contacts: 3`, and a registration is the
# expensive part of a step like this. A SUBSCRIBE creates no binding, so the watcher costs none of it.
printf 'SEQUENTIAL\noffice.test;202;201;r%s\n' "$(date +%s%N)" >"$work/scenarios/subscribe_dialog.csv"
sed -e 's|WATCHED_ENTITY|sip:202@office.test|' -e 's|EXPECTED_DIRECTION|recipient|' \
  "$here/subscribe_dialog_uac.xml" >"$work/scenarios/subscribe_dialog_uac.xml"
# The watcher runs in the background: it holds the subscription open while this script makes a real call
# to the extension it watches, which is the only way to prove a change reaches the phone unasked.
# -trace_err, and $work mounted writable for it: a body that does not match is a failed call and nothing
# more on the screen, so the error file is the only thing that says which assertion it was.
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" \
  "$sipp_image" \
  -sf /scenarios/subscribe_dialog_uac.xml -inf /scenarios/subscribe_dialog.csv \
  -au 201 -ap "$password_201" -m 1 -timeout 240s -i "$stack_address" -p 5079 \
  -trace_err -error_file /out/sipp-subscribe-dialog-errors.log "$stack_address:5060" \
  >"$work/sipp-subscribe-dialog.log" 2>&1 &
lamp=$!
# Accepted before the call is placed, or the first state could be reported to nobody and the scenario
# would wait for a ring it already missed.
wait_for_logged siphon-sip "dialog subscription 202@office.test" 1

phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6118 \
  -m 1 -timeout 120s)"
call_id="e2e-busy-lamp-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml \
  -i "$stack_address" -p 5087 -mi "$stack_address" -mp 6122 \
  -s +15550112 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  kill "$lamp" 2>/dev/null || true
  fail "the call the busy lamp was meant to watch did not complete"
fi
phone_passed "$phone_container" "the watched extension's phone, rung after a prompt"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
# The watcher asserts the whole sequence itself: an idle document first, then early with
# direction="recipient", then confirmed, then terminated, then the subscription's own end.
wait "$lamp" || {
  tail -n 40 "$work/sipp-subscribe-dialog-errors.log" >&2 2>/dev/null || true
  tail -n 40 "$work/sipp-subscribe-dialog.log" >&2
  fail "the busy lamp was not told the extension ringing, talking and idle again"
}
# And the subscription is gone with it, so nothing is left pushing to a dialog that has ended.
logged siphon-sip "dialog subscription 202@office.test from" ||
  fail "siphon-sip logged nothing about the dialog subscription ending"

fi
if step 1 "a call the extension places itself reaches no lamp, which is measured here rather than assumed"; then
# **The measurement this feature's honesty depends on, and it is not symmetrical with the step above.**
#
# A call *to* an extension is attributed to it by the `{aor}` target the dial resolved from, which is
# siphon-pbx's own and cannot be wrong. A call the extension *places* is attributed by siphon-sip
# matching the INVITE against a live binding of the address in its From — and on a deployment with no
# `@b2bua.on_invite` to challenge an INVITE, as this one has none, the only arm of that match left is a
# comparison of the INVITE's source against the address the REGISTER came from. That comparison is on a
# `SocketAddr`, so it is the port as well as the address.
#
# So this is the case that could silently never fire: a lamp that reliably shows "somebody is calling
# 202" and never "202 is on a call it placed". It is measured here rather than asserted, and the
# condition is made true the only way it can be — the phone registers from the very port it then calls
# from, which is what the call-out step above already does for the same reason.
# **An extension of its own, and the reason is a lesson rather than tidiness.** This step has to register
# the extension it watches, because only a registered phone can place a call that is attributed to it.
# Done on 202 — the obvious choice, since the step above watches 202 — it gave 202 a second binding, and
# the ring group two steps later then forked to both of them: one phone answered, the binding nobody was
# listening on was cancelled, and that step failed on a leg it never expected. A registration is shared
# state for the whole rest of the run.
# The number is derived, not written down, with the same `max + 1` idiom the trunk-media step uses.
# Hard-coding one took 205, which that step had already derived and registered, and the run died on a
# 409 that read like a product fault.
lamp_caller="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$lamp_caller" ] || fail "no numeric extension to derive a free one from for the busy lamp"
api_call POST /extensions "$(jq -cn --arg number "$lamp_caller" \
  '{number: $number, name: "Lamp caller", voicemail: false}')" >/dev/null
lamp_password="$(api_call POST "/extensions/$lamp_caller/credential" | jq -r .password)"
[ -n "$lamp_password" ] && [ "$lamp_password" != null ] ||
  fail "no credential was issued for extension $lamp_caller"
register_phone office.test "$lamp_caller" "$lamp_password" 30s 5083 || {
  tail -n 40 "$work/sipp-register-$lamp_caller-5083.log" >&2
  fail "extension $lamp_caller did not register from the port it places a call from"
}
lamp_source=""
for _ in $(seq 40); do
  lamp_source="$(api_call GET /extensions/registrations |
    jq -r --arg number "$lamp_caller" '[.[] | select(.number == $number) | .contacts[] |
      .source // empty | select(test(":5083;"))] | first // empty')"
  if [ -n "$lamp_source" ]; then
    break
  fi
  sleep 0.5
done
[ -n "$lamp_source" ] ||
  fail "extension $lamp_caller's binding from port 5083 never reached siphon-pbx, so a call it places \
cannot be tied to it and this step would be measuring the wrong thing"

printf 'SEQUENTIAL\noffice.test;%s;201;r%s\n' "$lamp_caller" "$(date +%s%N)" \
  >"$work/scenarios/subscribe_dialog_out.csv"
sed -e "s|WATCHED_ENTITY|sip:$lamp_caller@office.test|" -e 's|EXPECTED_DIRECTION|initiator|' \
  "$here/subscribe_dialog_uac.xml" >"$work/scenarios/subscribe_dialog_out_uac.xml"
docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" \
  "$sipp_image" \
  -sf /scenarios/subscribe_dialog_out_uac.xml -inf /scenarios/subscribe_dialog_out.csv \
  -au 201 -ap "$password_201" -m 1 -timeout 240s -i "$stack_address" -p 5085 \
  -trace_err -error_file /out/sipp-subscribe-dialog-out-errors.log "$stack_address:5060" \
  >"$work/sipp-subscribe-dialog-out.log" 2>&1 &
lamp_out=$!
# "accepted for", not "dialog subscription 202@office.test": the step above logs that phrase twice on its
# own (once accepting, once ending), so a count of two was already satisfied before this subscription
# existed. This has to be up before the call is placed or the measurement below is about nothing.
wait_for_logged siphon-sip "dialog subscription $lamp_caller@office.test" 1

# The carrier the call leaves through, on the port the trunk created earlier names.
cp "$here/invite_out_nat_uac.xml" "$work/scenarios/invite_out_nat_uac.xml"
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6126 \
  -m 10 -timeout 120s)"
call_id="e2e-lamp-out-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_nat_uac.xml \
  -i "$stack_address" -p 5083 -mi "$stack_address" -mp 6130 \
  -s +15550188 -cid_str "$call_id" -key caller_extension "$lamp_caller" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$carrier_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$carrier_container" >/dev/null 2>&1 || true
  kill "$lamp_out" 2>/dev/null || true
  fail "the call out that the busy lamp was meant to watch did not complete"
fi
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
# **MEASURED, and it is the limitation this release ships with: nothing is reported.** The watcher waits
# for any state on 202 and times out. Asserted the other way round, so the day it starts working this
# step fails and says so, rather than the gap quietly outliving its fix.
#
# This is not a vacuous assertion, and the control is the step above: the identical scenario, the
# identical subscription mechanism and the identical phone, differing only in who placed the call,
# passes. So "the watcher sees nothing" here is about the direction and not about the watcher.
#
# Everything needed for it to work is in place and asserted above: the subscription is accepted (the
# wait_for_logged), the call completes (the failure branch above), and this side pushes either direction
# identically (unit tests in crates/siphon-pbx-control/src/presence.rs). What is missing is the report.
# siphon-sip attributes a phone's own INVITE to its registration by comparing a `SocketAddr` — the source
# port as well as the address — and with no script challenging an INVITE that comparison is the only arm
# left. Written up for upstream; see docs/upstream/.
if wait "$lamp_out"; then
  fail "a call an extension placed itself now reaches a busy lamp. That is the upstream fix landing: \
drop this inverted step, set EXPECTED_DIRECTION=initiator as a real assertion, and remove the limitation \
from the CHANGELOG and from docs/architecture.md"
fi
# And it timed out waiting for a state rather than failing to subscribe at all, which is the difference
# between "nothing was reported" and "this step is broken".
grep -q 'receive timeout on message' "$work/sipp-subscribe-dialog-out-errors.log" 2>/dev/null ||
  fail "the outgoing-direction watcher failed for some reason other than being told nothing; its error \
file should show a receive timeout and does not"

fi
if step 1 "a ring group after a prompt: both phones ring, the one that answers is bridged and the other is stopped"; then
# The user's own flow shape, and the only shape in which the ordering a bridging dial introduces can be
# seen at all: an answer is kept only once its phone is bridged, so the phones still ringing ring on
# through the bridge and are CANCELled when it forms. With one phone in the group there is nothing to
# cancel.
#
# 203 is listed first and never picks up, so the answer cannot have been guessed from the group's order.
group_prompt_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Greeting then the group",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550113"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "group", position: {x: 400, y: 0}, block: {type: "ring_group",
      "extensions": ["203", "202"], strategy: "all", timeout_secs: 20}},
    {id: "bye", position: {x: 600, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "group"},
    {from: "group", port: "no_answer", to: "bye"},
    {from: "group", port: "busy", to: "bye"},
    {from: "group", port: "unavailable", to: "bye"}
  ]
}')")"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6110 \
  -m 1 -timeout 120s)"
other_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5082 -mi "$stack_address" -mp 6118 \
  -m 1 -timeout 120s)"
call_id="e2e-prompt-group-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml \
  -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6122 \
  -s +15550113 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$other_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$phone_container" "$other_container" >/dev/null 2>&1 || true
  fail "a prompt followed by a ring group did not bridge the phone that answered"
fi
phone_passed "$phone_container" "the member of a ring group that answered after a prompt"
docker rm --force "$phone_container" "$other_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
jq -e --arg flow "$group_prompt_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "answered" and .outcome.by == "202"
  and (.trace | any(.node == "greeting"))' <<<"$record" >/dev/null ||
  fail "the prompt-then-group call was kept as $record"
# Both phones were really rung: two branches, each its own dialog, and only one of them answered.
jq -e '(.legs | length) == 2
  and ([.legs[] | select(.outcome == "answered") | .extension_number] == ["202"])
  and ([.legs[] | select(.extension_number == "203")] | length) == 1' <<<"$record" >/dev/null ||
  fail "the group did not ring both phones with one answer: $(jq -c .legs <<<"$record")"
# The phone that was still ringing when the bridge formed was stopped because of it, which reads nothing
# like the phone itself declining.
jq -e '.legs | map(select(.extension_number == "203"))[0] | .outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the phone stopped because another was bridged is not recorded as cancelled: $(jq -c .legs <<<"$record")"

fi
if step 3 "a transfer that is refused: the one with no registration behind it and the one nothing can carry out are answered differently"; then
# The pair is the step, and what makes it a pair has changed now that a transfer is carried out. "A
# transfer is refused" used to be true of every input, so the two halves had to be told apart by their
# status; they still are, and there is now a third fact beside them — the steps below carry an identical
# blind Refer-To out. So this proves the two refusals, and those prove this is not a release that refuses
# everything.
#
#   * the STRANGER sends a blind REFER from a port with no registration behind it and is refused 403,
#     before anything about the target is looked at;
#   * the ATTENDED one sends the same Refer-To with a `Replaces` from a port that DOES hold a
#     registration, gets past the entitlement gate, and is refused 603 for the one shape of transfer
#     this release cannot carry out. See docs/upstream: the party that has to stay on the consultation
#     call cannot be addressed by any verb.
#
# The entitlement half differs from the served steps below in ONE thing: whether the port the INVITE
# comes from holds a registration. Same address, same flow, same dialled number. That is also exactly
# how a transfer is authorised — by the connection the signalling arrived on, which is how an outbound
# call is authorised, because a transfer target may be a chargeable destination and this must not become
# a second gate.
#
# It reuses 202's binding from the ring-group steps above (port 5081, free again now those runs have
# ended) rather than registering anybody. 201 already sits on the registrar's max_contacts: 3 in this
# run, so a fourth binding for it would be answered 503 and read as a product fault.
#
# The menu flow is the one dialled deliberately: it answers and then waits, so the REFER lands on a call
# that is up, and the flow then runs the menu out of attempts and hangs up by itself — which is how the
# scenario asserts that declining a transfer left the call alone.
# The loop's variables are named apart from the script's own on purpose. `port` here used to be plain
# `port`, which is the published API port this script sets once at start-up and reads in every
# `api_call` — so the loop silently repointed the API at a SIPp signalling port and every step after this
# one would have failed to reach it. `status` and `name` are the script's too. Only `call_id` and
# `record` are shared deliberately, the way every step above reuses them.
transfer_declines_before="$(logged siphon-pbx "a phone asked to transfer this call and it was declined")"
for transfer_shape in attended:5081:603:"Transfer Not Available" stranger:5087:403:"Transfer Forbidden"; do
  IFS=: read -r transfer_case caller_port expected_status expected_reason <<<"$transfer_shape"
  # The `Replaces` is what makes one of the two an attended transfer, and it names a dialog nothing
  # hosts: the refusal is on the header being there at all, so what it points at decides nothing.
  transfer_replaces=""
  if [ "$transfer_case" = attended ]; then
    transfer_replaces="?Replaces=consult-$run%40example.invalid%3Bto-tag%3Done%3Bfrom-tag%3Dtwo"
  fi
  sed -e "s/EXPECTED_STATUS/$expected_status/g" -e "s/EXPECTED_REASON/$expected_reason/g" \
    -e "s#REFER_REPLACES#$transfer_replaces#" \
    -e "s#REFER_TARGET#sip:203@office.test#" \
    "$here/invite_transfer_uac.xml" >"$work/scenarios/invite_transfer_$transfer_case.xml"
  call_id="e2e-transfer-$transfer_case-$run@example.invalid"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/invite_transfer_$transfer_case.xml" \
    -i "$stack_address" -p "$caller_port" -mi "$stack_address" \
    -mp "$((6130 + caller_port - 5081))" \
    -s +15550104 -cid_str "$call_id" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the $transfer_case caller's REFER was not answered $expected_status \
\"$expected_reason\" inside the decision deadline"
  fi
  # The call outlived the refusal: it reached the menu's no-input port and the flow hung it up, which is
  # the same ending this flow has with no transfer in it at all. A release that tore the call down on the
  # REFER would never have sent the BYE the scenario waits for, but assert the ending too — the scenario
  # proves the call survived, this proves the flow was untouched.
  record="$(call_record "$call_id")"
  jq -e --arg flow "$menu_flow" '.flow_id == $flow and .final_code == 200
    and .outcome.outcome == "hung_up" and .outcome.node == "nobody-chose"' <<<"$record" >/dev/null ||
    fail "the $transfer_case caller's call was changed by its declined transfer: $record"
done
# Both were decided by siphon-pbx rather than left to siphon-sip's deadline. The reason phrases the
# scenario matched are the wire proof of that — siphon-sip's own default is a bare "Decline" — and this
# is the same fact from our own side of it.
transfer_declines_after="$(logged siphon-pbx "a phone asked to transfer this call and it was declined")"
[ "$transfer_declines_after" -ge "$((transfer_declines_before + 2))" ] ||
  fail "siphon-pbx logged $transfer_declines_before then $transfer_declines_after declined transfers, so \
it did not decide both of them"

fi
if step 3 "a phone transfers the call it answered to another extension: the other party is moved onto it and the transferor is released"; then
# **THE TRANSFER AN OFFICE ACTUALLY MAKES, and the only step here that exercises it.** A phone handing on
# a call it ANSWERED is a B-leg of a dial, whose REFER travels on a dialog with a Call-ID siphon-sip
# generated; before siphon-sip 1.13.0 the interception was keyed on that Call-ID, no channel stood on it,
# and the request fell to the Python rail for an immediate 603 with no event. It now arrives on the
# caller's channel saying which leg asked, and that is what authorises it: the leg was dialled at an
# extension of this organisation, which is a fact about what we dialled rather than a claim of the
# asking party's. The refusal step above is the control for the authorisation; this is the control for
# the refusal.
#
# Three parties, so the transfer has a survivor and a destination:
#   * a carrier caller on +15550116, which is the party that STAYS and which has to take the re-INVITE
#     that moves it (invite_transferred_uac.xml says why that recv is not optional);
#   * the transferor, which the flow rings, answers, and then REFERs;
#   * the target, rung by the transfer itself at the address-of-record the registrar keyed it under —
#     which is the whole reason the `{aor}` target form matters, and the reason no transfer to an
#     extension shipped before 1.13.0 took one: a plain URI reaches no phone registered over a stream
#     transport, so an internal transfer built on one would pass in a harness and fail in the office.
#
# Two extensions are derived rather than named: the suite's numbering moves, 201 is already at the
# registrar's max_contacts in this run, and 202 and 203 hold bindings the step above reuses.
transfer_from="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$transfer_from" ] || fail "no numeric extension to derive the transferor's from"
transfer_to=$((transfer_from + 1))
for transfer_extension in "$transfer_from" "$transfer_to"; do
  api_call POST /extensions "$(jq -cn --arg number "$transfer_extension" \
    '{number: $number, name: ("Transfer " + $number), voicemail: false}')" >/dev/null
done
transfer_from_password="$(api_call POST "/extensions/$transfer_from/credential" | jq -r .password)"
transfer_to_password="$(api_call POST "/extensions/$transfer_to/credential" | jq -r .password)"
register_phone office.test "$transfer_from" "$transfer_from_password" 30s 5100 || {
  tail -n 40 "$work/sipp-register-$transfer_from-5100.log" >&2
  fail "the transferring phone did not register"
}
register_phone office.test "$transfer_to" "$transfer_to_password" 30s 5101 || {
  tail -n 40 "$work/sipp-register-$transfer_to-5101.log" >&2
  fail "the transfer target's phone did not register"
}
transfer_flow="$(publish_flow "$(jq -cn --arg extension "$transfer_from" '{
  name: "Transfer line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550116"]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension",
      extension: $extension, timeout_secs: 30}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]
}')")"
cp "$here/invite_transferred_uac.xml" "$work/scenarios/invite_transferred_uac.xml"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
# The sipfrag the terminating NOTIFY has to carry. A 2xx in it is the only message in the whole ladder
# that says the transfer SUCCEEDED — RFC 3515 section 2.4.4 makes the 202 mean "accepted for processing"
# and nothing more — so a scenario that stopped at the 202 would pass against a controller that accepted
# the REFER and then did nothing at all.
sed -e "s#REFER_TARGET#sip:$transfer_to@office.test#" \
  -e 's#EXPECTED_SIPFRAG#SIP/2\\.0 200#' \
  "$here/phone_transfers_uas.xml" >"$work/scenarios/phone_transfers_to_an_extension_uas.xml"
transferor_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_transfers_to_an_extension_uas.xml \
  -i "$stack_address" -p 5100 -mi "$stack_address" -mp 6170 \
  -m 1 -timeout 180s)"
target_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_uas.xml \
  -i "$stack_address" -p 5101 -mi "$stack_address" -mp 6174 \
  -m 1 -timeout 180s)"
call_id="e2e-transfer-internal-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml \
  -i "$stack_address" -p 5102 -mi "$stack_address" -mp 6178 \
  -s +15550116 -cid_str "$call_id" \
  -m 1 -timeout 180s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$transferor_container" 2>&1 | tail -n 40 >&2
  docker logs "$target_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$transferor_container" "$target_container" >/dev/null 2>&1 || true
  fail "the party that stays on a transferred call was not moved onto the target"
fi
# Both phones' own verdicts, read from their exit statuses and nowhere else: SIPp carries on with a call
# whose check failed, so a detached phone nobody waits on asserts nothing however many checks it holds.
# The transferor's scenario is where the 202, the terminating sipfrag and its own release are asserted;
# the target's is where being rung at all is.
phone_passed "$transferor_container" "the phone that transferred the call it answered"
phone_passed "$target_container" "the extension a transfer was handed to"
docker rm --force "$transferor_container" "$target_container" >/dev/null 2>&1 || true
# siphon-pbx decided it, rather than siphon-sip's deadline having answered: the accept and the decline are
# two different lines, and only one of them may be here.
[ "$(logged siphon-pbx "a phone asked to transfer this call and the transfer was placed")" -ge 1 ] ||
  fail "siphon-pbx did not record placing the transfer to an extension"
[ "$(logged siphon-pbx "a phone asked to transfer this call and it was declined")" \
  -eq "$transfer_declines_after" ] ||
  fail "a transfer that was carried out was also logged as declined"
record="$(call_record "$call_id")"
# The leg the transfer rang is placed by siphon-sip on the REFER rather than by a `dial`, so no
# `DialBranch` names it; siphon-sip reports it on the surviving channel when the target has answered
# (`PeerReplaced`, carrying the new leg's Call-ID), and that is what the record's `transfer` leg is made
# from: opened when the REFER was accepted, answered then, at the target.
#
# Asserted as an exact outcome rather than as "a leg exists": `.outcome.by` being the phone that
# answered is what distinguishes a transfer from a call that merely rang and was never handed on, and the
# transferor's own leg stays a plain `branch` beside the `transfer` one (the control for the kind).
jq -e --arg flow "$transfer_flow" --arg from "$transfer_from" --arg to "$transfer_to" \
  '.flow_id == $flow and .final_code == 200 and .direction == "inbound"
   and .outcome.outcome == "answered" and .outcome.by == $from
   and ([.legs[] | select(.extension_number == $from) | [.kind, .outcome]] == [["branch", "answered"]])
   and ([.legs[] | select(.kind == "transfer")
         | [.extension_number, .outcome, (.sip_call_id | length > 0)]] == [[$to, "answered", true]])' \
  <<<"$record" >/dev/null ||
  fail "the transferred call was kept as $record"

fi
if step 3 "a translated call is transferred: the split ends detached and is started again on the target, and the second brief names the target's leg"; then
# **Case 4 of the translation steps, in this part because it is the transfer pattern's.** Part 2's steps place
# a call and leave the translator configured; this part runs on a stack of its own, so the translator is set up
# here, with the stub and its framing copied beside it.
#
# The shape is the step above with a Translate step in front of the ring: a carrier caller that stays, a
# transferor the flow rings and which REFERs, and a target. The call is split when the transferor answers;
# the transfer replaces the leg and so deletes the engine call the split was on (the split ends `CallDeleted`,
# which leaves nobody isolated, so nothing of ours stops it), and the split has to be asked for again on the new
# pairing. The assertions that matter are the second connection and what its brief says: the channel that was
# the transferor's leg is now another Call-ID, and it is the target's.
cp "$here/stub_translator.py" "$work/scenarios/stub_translator.py"
cp "$here/stub_transcriber.py" "$work/scenarios/stub_transcriber.py"
cp "$here/invite_transferred_uac.xml" "$work/scenarios/invite_transferred_uac.xml"
cp "$here/phone_answers_uas.xml" "$work/scenarios/phone_answers_uas.xml"
translator_secret="a-translator-secret-for-this-run"
translator_port=9201
api_call PUT /translator "$(jq -cn --arg host "$stack_address" --arg port "$translator_port" \
  --arg secret "$translator_secret" \
  '{endpoint: ("ws://" + $host + ":" + $port + "/calls"), secret: $secret}')" |
  jq -e '.translator.has_secret == true and .translator.protected == true' >/dev/null ||
  fail "the translator was not configured"
# Fresh extensions, derived as the transfer step above derives its own: the existing ones are at the
# registrar's max_contacts.
translated_from="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$translated_from" ] || fail "no numeric extension to derive the translated transferor's from"
translated_to=$((translated_from + 1))
for translated_extension in "$translated_from" "$translated_to"; do
  api_call POST /extensions "$(jq -cn --arg number "$translated_extension" \
    '{number: $number, name: ("Translated " + $number), voicemail: false}')" >/dev/null
done
translated_from_password="$(api_call POST "/extensions/$translated_from/credential" | jq -r .password)"
translated_to_password="$(api_call POST "/extensions/$translated_to/credential" | jq -r .password)"
register_phone office.test "$translated_from" "$translated_from_password" 30s 5100 || {
  tail -n 40 "$work/sipp-register-$translated_from-5100.log" >&2
  fail "the transferring phone did not register"
}
register_phone office.test "$translated_to" "$translated_to_password" 30s 5101 || {
  tail -n 40 "$work/sipp-register-$translated_to-5101.log" >&2
  fail "the transfer target's phone did not register"
}
translated_transfer_flow="$(publish_flow "$(jq -cn --arg extension "$translated_from" '{
  name: "Translated transfer line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550198"]}},
    {id: "translate", position: {x: 200, y: 0}, block: {type: "translate", caller_language: "en",
      callee_language: {kind: "answering_user", fallback: "nl"}}},
    {id: "desk", position: {x: 400, y: 0}, block: {type: "ring_extension",
      extension: $extension, timeout_secs: 30}},
    {id: "bye", position: {x: 600, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "translate"},
    {from: "translate", port: "next", to: "desk"},
    {from: "translate", port: "failed", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]
}')")"
sed -e "s#REFER_TARGET#sip:$translated_to@office.test#" \
  -e 's#EXPECTED_SIPFRAG#SIP/2\\.0 200#' \
  "$here/phone_transfers_uas.xml" >"$work/scenarios/phone_transfers_a_translated_call_uas.xml"
translator_container="$(start_translator_stub --connections 2 --max-secs 25)"
transferor_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_transfers_a_translated_call_uas.xml \
  -i "$stack_address" -p 5100 -mi "$stack_address" -mp 6170 \
  -m 1 -timeout 180s)"
target_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_uas.xml \
  -i "$stack_address" -p 5101 -mi "$stack_address" -mp 6174 \
  -m 1 -timeout 180s)"
call_id="e2e-translated-transfer-$run@example.invalid"
splits_before="$(logged siphon-pbx "the media engine split the call")"
handed_before="$(logged siphon-pbx "its two parties are handed to the translator")"
translated_transfer_engine_lines="$(engine_log | wc -l)"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml \
  -i "$stack_address" -p 5102 -mi "$stack_address" -mp 6178 \
  -s +15550198 -cid_str "$call_id" \
  -m 1 -timeout 180s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$transferor_container" 2>&1 | tail -n 40 >&2
  docker logs "$target_container" 2>&1 | tail -n 40 >&2
  docker logs "$translator_container" 2>&1 | tail -n 30 >&2
  docker rm --force "$transferor_container" "$target_container" "$translator_container" >/dev/null 2>&1 || true
  fail "the translated call was not moved onto the transfer's target"
fi
phone_passed "$transferor_container" "the phone that transferred a translated call"
phone_passed "$target_container" "the extension a translated call was transferred to"
docker rm --force "$transferor_container" "$target_container" >/dev/null 2>&1 || true
wait_for_stub "$translator_container"
docker logs "$translator_container" >"$work/translator-transfer-$run.log" 2>&1 || true
docker rm --force "$translator_container" >/dev/null 2>&1 || true
transfer_saw="$(grep -F 'summary: ' "$work/translator-transfer-$run.log" | tail -n 1 | cut -d' ' -f2- || true)"
# **Dialled twice**: once for the split on the transferor's pairing, once for the one asked for again.
jq -e '.streams | length == 2' <<<"${transfer_saw:-null}" >/dev/null || {
  printf '%s\n' "$transfer_saw" >&2
  fail "the translator was dialled $(jq -r '.streams | length' <<<"${transfer_saw:-null}") time(s): the split was not started again after the transfer"
}
jq -e '.streams | all(.brief_status == 200)' <<<"$transfer_saw" >/dev/null ||
  fail "a brief was not served: $(jq -c '[.streams[].brief_status]' <<<"$transfer_saw")"
# The caller is on channel 0 of both, and channel 1 is somebody else's leg in each, **a different one the
# second time**: the transferor's leg is gone and the target's has taken its place. The second brief is the
# one that proves the mapping was cleared and written again rather than read stale.
jq -e --arg call "$call_id" '
  (.streams[0].brief.channels[0].sip_call_id == $call)
  and (.streams[1].brief.channels[0].sip_call_id == $call)
  and (.streams[0].brief.channels[1].sip_call_id | type == "string" and length > 0 and . != $call)
  and (.streams[1].brief.channels[1].sip_call_id | type == "string" and length > 0 and . != $call)
  and (.streams[1].brief.channels[1].sip_call_id != .streams[0].brief.channels[1].sip_call_id)' \
  <<<"$transfer_saw" >/dev/null || {
  printf '%s\n' "$transfer_saw" >&2
  fail "the second brief does not name the target's leg in place of the transferor's: \
$(jq -c '[.streams[].brief.channels]' <<<"$transfer_saw")"
}
# And who the caller is talking to: the transferor in the first brief, the target in the second.
jq -e --arg from "$translated_from" --arg to "$translated_to" \
  '.streams[0].brief.callee.number == $from and .streams[1].brief.callee.number == $to' \
  <<<"$transfer_saw" >/dev/null ||
  fail "the briefs do not name the transferor and then the target as the callee: \
$(jq -c '[.streams[].brief.callee]' <<<"$transfer_saw")"
# siphon-pbx's own account: split twice, the engine ended the first as detached (which leaves nobody
# isolated, so it is recorded and nothing is stopped), and the parties were handed over again.
[ "$(($(logged siphon-pbx "the media engine split the call") - splits_before))" -ge 2 ] ||
  fail "siphon-pbx did not report the engine splitting the call twice"
[ "$(($(logged siphon-pbx "its two parties are handed to the translator") - handed_before))" -ge 2 ] ||
  fail "siphon-pbx did not report handing the parties to the translator again after the transfer"
# **The engine's own word that nobody was left isolated.** A REFER transfer replaces the leg, which deletes the
# engine call the first split was on, so that split ends `CallDeleted` (not `detached`, which this step first
# assumed), and the second split is attached on a different engine call. Read from siphon-rtp's log and not
# from siphon-pbx's, whose delivery of that first end is not guaranteed: siphon-sip routes it by the engine
# call id, which can already be released when the end is published.
transfer_split_lines="$(engine_log | tail -n +"$((translated_transfer_engine_lines + 1))" | grep -F "ws split" || true)"
printf '%s\n' "$transfer_split_lines" | grep -F "ws split ended" | grep -qF "reason=CallDeleted" ||
  fail "the engine did not end the first split because its call was deleted: $transfer_split_lines"
[ "$(printf '%s\n' "$transfer_split_lines" | grep -o 'call_id="[^"]*"' | sort -u | grep -c "")" -ge 2 ] ||
  fail "the second split was not attached on a different engine call: $transfer_split_lines"
translated_transfer_record="$(call_record "$call_id")"
jq -e --arg flow "$translated_transfer_flow" --arg from "$translated_from" \
  '.flow_id == $flow and .final_code == 200
   and .outcome.outcome == "answered" and .outcome.by == $from
   and .translated_secs > 0' <<<"$translated_transfer_record" >/dev/null ||
  fail "the translated, transferred call was kept as $translated_transfer_record"

fi
if step 3 "a phone transfers a call to an outside number: the organisation's own outbound flow chooses the trunk and the number shown"; then
# **THE ARCHITECTURAL CLAIM OF THE FEATURE, on the wire.** A transfer out is a call this PBX pays for, so
# it may not be a second dial plan: which trunk it leaves by, what number it shows and whether the
# destination is called at all are read out of the flow an administrator published for the calls their own
# phones place. The assertions below read the INVITE the SIPp carrier itself received — not anything
# siphon-pbx logged about what it meant to send — and both of the things they check are the flow's own
# choices rather than anything derivable from the Refer-To.
#
# A dedicated outbound flow, presenting a FIXED number: the one this suite published earlier shows the
# trunk's own number, which an address-authenticated trunk has no account for, so the From would fall back
# to whatever the framework puts there and the assertion would be about nothing. It is set as the
# organisation's outbound flow for this step and the original is put back afterwards.
transfer_out_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" '{
  name: "Calls going out for a transfer",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "fixed", number: "+15550119"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$transfer_out_flow" '{flow_id: $flow}')" >/dev/null
transfer_out_line="$(publish_flow "$(jq -cn --arg extension "$transfer_from" '{
  name: "Transfer out line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550117"]}},
    {id: "desk", position: {x: 200, y: 0}, block: {type: "ring_extension",
      extension: $extension, timeout_secs: 30}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "desk"},
    {from: "desk", port: "no_answer", to: "bye"},
    {from: "desk", port: "busy", to: "bye"},
    {from: "desk", port: "unavailable", to: "bye"}
  ]
}')")"
sed -e "s#REFER_TARGET#sip:+15550118@office.test#" \
  -e 's#EXPECTED_SIPFRAG#SIP/2\\.0 200#' \
  "$here/phone_transfers_uas.xml" >"$work/scenarios/phone_transfers_out_uas.xml"
# The carrier writes what it received into its own directory, which is how the INVITE is read back. Its
# earlier logs are cleared first, or `transferred_invite` would hand back the divert step's INVITE.
rm -f "$work"/carrier/carrier_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6090 -m 10 -timeout 180s -trace_msg)"
register_phone office.test "$transfer_from" "$transfer_from_password" 30s 5100 || {
  tail -n 40 "$work/sipp-register-$transfer_from-5100.log" >&2
  docker rm --force "$carrier_container" >/dev/null 2>&1 || true
  fail "the transferring phone did not register again for the transfer out"
}
transferor_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_transfers_out_uas.xml \
  -i "$stack_address" -p 5100 -mi "$stack_address" -mp 6170 \
  -m 1 -timeout 180s)"
call_id="e2e-transfer-out-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml \
  -i "$stack_address" -p 5103 -mi "$stack_address" -mp 6182 \
  -s +15550117 -cid_str "$call_id" \
  -m 1 -timeout 180s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$transferor_container" 2>&1 | tail -n 40 >&2
  docker logs "$carrier_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$transferor_container" "$carrier_container" >/dev/null 2>&1 || true
  fail "the party that stays on a call transferred outside was not moved onto the carrier"
fi
transferred_invite="$(diverted_invite)"
phone_passed "$transferor_container" "the phone that transferred a call to an outside number"
docker rm --force "$transferor_container" >/dev/null 2>&1 || true
# **The trunk.** The carrier only ever listens on the port this trunk names, so an INVITE reaching it at
# all is the transfer having left by the trunk the flow chose rather than by wherever the Refer-To's host
# resolves — which is `office.test`, this PBX's own domain, and would have gone nowhere near a carrier.
grep -qE "^INVITE sip:\+15550118@${stack_address//./\\.}(:5090)? SIP/2\.0\$" <<<"$transferred_invite" ||
  fail "the transfer out did not reach the carrier as a call to the dialled number: $transferred_invite"
# **The number shown**, which is the flow's own choice and nothing the transfer could have derived: the
# Refer-To named +15550118 and the caller is +15550142, so +15550119 can only have come from the outbound
# flow's caller-ID setting. Asserted in both headers the identity work put it in.
grep -qE '^From: .*<sip:\+15550119@' <<<"$transferred_invite" ||
  fail "the transfer out did not present the number its outbound flow chose: $transferred_invite"
grep -qE '^P-Asserted-Identity: <sip:\+15550119@' <<<"$transferred_invite" ||
  fail "the transfer out asserted no identity: $transferred_invite"
# And the audio crossed the pair the transfer made. Both remaining parties are plain RTP — the caller and
# the SIPp carrier — so the relay neither decodes nor re-keys, and its own per-leg counters are what say
# whether a transferred call carries sound rather than merely connecting. A transfer to one of our own
# phones cannot be proven this far: the `phone` profile offers RTP/SAVP and SIPp cannot encrypt.
transfer_legs=""
for _ in $(seq 40); do
  transfer_legs="$(engine_log | tail -n +"$((engine_lines_before + 1))" |
    grep -E 'leg="(near|far)"' || true)"
  if printf '%s\n' "$transfer_legs" | grep -q 'leg="far"'; then
    break
  fi
  sleep 1
done
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
printf '%s\n' "$transfer_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the transferred call: $transfer_legs"
transfer_leg_field() {
  printf '%s\n' "$transfer_legs" | grep "leg=\"$1\"" | grep -o "$2=[0-9]\+" | cut -d= -f2 | tail -n 1
}
transfer_far_in="$(transfer_leg_field far packets_in)"
transfer_far_out="$(transfer_leg_field far packets_out)"
[ -n "$transfer_far_in" ] && [ -n "$transfer_far_out" ] ||
  fail "siphon-rtp's per-leg summary is missing the counters this step reads: $transfer_legs"
[ "$transfer_far_in" -gt 0 ] ||
  fail "the carrier a transfer reached sent no media, so the reverse direction proves nothing: \
$transfer_legs"
[ "$transfer_far_out" -gt 0 ] ||
  fail "the relay forwarded none of the surviving party's media to the carrier a transfer reached: \
$transfer_legs"
printf '   (the transferred pair: carrier received %s, sent %s)\n' \
  "$transfer_far_out" "$transfer_far_in"
record="$(call_record "$call_id")"
# The call up to the transfer, for the reason the step above gives: the leg a terminated transfer
# places is siphon-sip's own and is not one of this call's branches. Where this one went is proven by
# the INVITE the carrier received, which is what the trunk assertions above read.
jq -e --arg flow "$transfer_out_line" --arg from "$transfer_from" \
  '.flow_id == $flow and .final_code == 200
   and .outcome.outcome == "answered" and .outcome.by == $from
   and ([.legs[] | select(.extension_number == $from) | .outcome] == ["answered"])' <<<"$record" >/dev/null ||
  fail "the call transferred outside was kept as $record"
# The organisation's own outbound flow goes back to the one the rest of this run published, so nothing
# after this step is placing calls out through a flow it did not set.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
fi
if step 3 "a voice bot transfers the caller: cold to an extension, refused where it is not allowed, to a number through the outbound flow, and by REFER"; then
# **The bot names; the organisation decides.** The stub bot asks over its own session route
# (`POST /voice/sessions/{token}/transfer`) and is held until the call settles the transfer. Everything it is
# answered with is read from the stub's own summary of what came back, and everything the call did is read
# from the wire and the call's record, never from what siphon-pbx logged it meant to do.
#
# One extension is derived for the destination, as the transfer steps above derive theirs: the suite's
# numbering moves and the earlier phones hold bindings other steps reuse.
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/invite_transferred_uac.xml" "$work/scenarios/invite_transferred_uac.xml"
cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
cp "$here/phone_rings_on_uas.xml" "$work/scenarios/phone_rings_on_uas.xml"
# The ordinary voice-bot caller, given long enough for a ring that rings out: 30 s of ringing beside the bot
# before the bot carries on and the flow hangs up.
sed 's/timeout="40000"/timeout="90000"/' "$here/invite_voice_bot_uac.xml" \
  >"$work/scenarios/invite_voice_bot_long_uac.xml"
configure_stub_bots
bot_desk="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$bot_desk" ] || fail "no numeric extension to derive the bot's transfer destination from"
api_call POST /extensions "$(jq -cn --arg number "$bot_desk" \
  '{number: $number, name: "Support desk", voicemail: false}')" >/dev/null
bot_desk_password="$(api_call POST "/extensions/$bot_desk/credential" | jq -r .password)"
register_phone office.test "$bot_desk" "$bot_desk_password" 30s 5140 || {
  tail -n 40 "$work/sipp-register-$bot_desk-5140.log" >&2
  fail "the bot's transfer destination did not register"
}
registered=""
for _ in $(seq 40); do
  registered="$(api_call GET /extensions/registrations |
    jq -r --arg desk "$bot_desk" '[.[] | select(.number == $desk and (.contacts | length) >= 1)] | length')"
  [ "$registered" = 1 ] && break
  sleep 0.5
done
[ "$registered" = 1 ] || fail "the bot's transfer destination did not reach siphon-pbx as registered"
# `support` lists every mode; the warm transfer to it has a step of its own below.
transfer_settings() { # <allow any number>
  api_call PUT /settings/transfer-destinations "$(jq -cn --arg desk "$bot_desk" --argjson any "$1" '{
    destinations: [{name: "support", description: "Problems with something already bought",
      target: {extension: $desk}, modes: ["cold", "warm", "refer"]}],
    allow_any_number: $any}')"
}
transfer_settings false | jq -e '.allow_any_number == false and (.destinations | length) == 1' >/dev/null ||
  fail "the organisation's transfer destinations were not set"
bot_transfer_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Bot that transfers",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550140"]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to support if they ask.", max_secs: 60}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"

# start_transfer_bot <transfers json>: the stub, asking for each transfer in turn and finishing if none
# completed.
start_transfer_bot() {
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" \
    --finish --listen-secs 2 --linger-secs 1 --calls 1 --transfer "$1")"
  local listening=""
  for _ in $(seq 40); do
    if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the stub bot did not start listening"
}
# transfer_bot_saw <call id>: the stub's own summary of the call it served. Bounded, for the reason
# `serve_one_bot_call` gives.
transfer_bot_saw() {
  timeout 60 docker wait "$bot_container" >/dev/null 2>&1 || true
  docker logs "$bot_container" >"$work/bot-$1.log" 2>&1 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  sed -n 's/^served: //p' "$work/bot-$1.log" | tail -n 1
}
# transfer_bot_call <scenario> <caller port> <media port> <call id>
transfer_bot_call() {
  docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$1" -i "$stack_address" -p "$2" -mi "$stack_address" -mp "$3" \
    -s +15550140 -cid_str "$4" \
    -m 1 -timeout 120s -timeout_error "$stack_address:5060" >"$work/sipp-$4.log" 2>&1
}
# engine_leg_field <log lines> <media port> <counter>: that party's own leg, last reported, read by its own
# media socket as the pickup step reads it (several engine sessions exist for one of these calls: the bot's,
# and the pair the bridge makes).
engine_leg_field() {
  printf '%s\n' "$1" | grep "remote=${stack_address//./\\.}:$2\\b" |
    grep -o "$3=[0-9]\+" | cut -d= -f2 | tail -n 1
}
# engine_legs_since <line>: the engine's per-leg summaries written after that line, once a two-leg call has
# reported.
engine_legs_since() {
  local legs=""
  for _ in $(seq 30); do
    legs="$(engine_log | tail -n +"$(($1 + 1))" | grep -E 'leg="(near|far)"' || true)"
    if printf '%s\n' "$legs" | grep -q 'leg="far"'; then
      break
    fi
    sleep 1
  done
  printf '%s' "$legs"
}

# engine_call_report <call id> <line>: every engine log line about that call written after <line>, once the engine
# has said the call finished and written its leg counters. For a call with ONE leg, which is what a
# caller held with no consult answered is: engine_legs_since waits for a `far` leg that never comes, and
# engine_leg_field matches the remote address against the stack's, which a caller whose SDP names another
# address (this one's does) never has. Matched on the call id alone, polled for up to 40 s, and an empty answer
# is a failure with what the engine did say, never an empty string for the caller to trip over.
engine_call_report() {
  local report=""
  for _ in $(seq 40); do
    report="$(engine_log | tail -n +"$(($2 + 1))" | grep -F "$1" || true)"
    if printf '%s\n' "$report" | grep -q 'call finished' && printf '%s\n' "$report" | grep -q 'leg="near"'; then
      printf '%s\n' "$report"
      return 0
    fi
    sleep 1
  done
  printf 'the engine never said call %s finished; what it did say: %s\n' "$1" "$report" >&2
  return 1
}
# engine_count <report> <text>: how many lines of the report contain the text; 0 when none.
engine_count() {
  printf '%s\n' "$1" | grep -c -F "$2" || true
}

# ── 1. Cold, to the extension, which answers. The bot keeps the caller while the phone rings, the phone is
# bridged onto the caller when it answers, and the bot's stream is closed by the engine.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 120s)"
start_transfer_bot '[{"destination": "support", "mode": "cold", "summary": "wants to change an order"}]'
call_id="e2e-bot-cold-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
transfer_bot_call invite_transferred_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's cold transfer to an extension did not move the caller onto the phone"
}
phone_passed "$phone_container" "the extension a voice bot transferred a caller to"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(transfer_bot_saw "$call_id")"
jq -e '(.transfers | length) == 1 and .transfers[0].status == 200
  and .transfers[0].body == {outcome: "completed"}' <<<"$seen" >/dev/null ||
  fail "the bot was not told its cold transfer completed: $seen"
# The bot stream closed: the engine took the socket down as the bridge formed, and the bot heard the caller
# before that.
jq -e '.closed_by_engine == true and .audio_frames_in > 25 and .report == null' <<<"$seen" >/dev/null ||
  fail "the bot's stream did not close when the caller was put through: $seen"
record="$(call_record "$call_id")"
jq -e --arg flow "$bot_transfer_flow" --arg desk "$bot_desk" '.flow_id == $flow and .final_code == 200
  and .outcome == {outcome: "transferred", to: "support", mode: "cold"}
  and (.trace | any(.step == "transfer" and .node == "talk" and .to == "support" and .mode == "cold"
    and .verdict == "completed"))
  and (.trace | any(.step == "left" and .node == "talk" and .port == "transferred"))
  and (.legs | map(select(.extension_number == $desk)) | length == 1 and .[0].outcome == "answered")' \
  <<<"$record" >/dev/null || fail "the call a bot transferred cold was kept as $record"
# Ended by the transfer, with the bot's report being that transfer. The call below, whose transfer nobody
# answered, is the control: there the bot reports `finished` and ended the call itself.
jq -e '.ended_by == "transfer" and .answered_at != null and .direction == "inbound"
  and (.voice_bots | length == 1) and .voice_bots[0].name == "Assistant"
  and .voice_bots[0].report == {kind: "transferred", to: "support", mode: "cold"}' \
  <<<"$record" >/dev/null || fail "the call a bot transferred did not keep the transfer as its end: $record"
bot_transfers_audited "$call_id" '[["transfer.completed", "support (cold)"]]'
# The audio, from the engine's own per-leg counters, by each party's own media socket. The caller sent, and
# the relay carried the caller's audio on to the phone. The reverse direction cannot be proven here — the
# `phone` profile offers RTP/SAVP and SIPp cannot encrypt, which is why the phone sends nothing — so the
# number transfer below, between two plain-RTP parties, is where all four directions are asserted.
bot_cold_legs="$(engine_legs_since "$engine_lines_before")"
bot_cold_caller_in="$(engine_leg_field "$bot_cold_legs" 6244 packets_in)"
bot_cold_phone_out="$(engine_leg_field "$bot_cold_legs" 6240 packets_out)"
[ -n "$bot_cold_caller_in" ] && [ "$bot_cold_caller_in" -gt 0 ] ||
  fail "no audio from the caller reached the relay after the bot's transfer: $bot_cold_legs"
[ -n "$bot_cold_phone_out" ] && [ "$bot_cold_phone_out" -gt 0 ] ||
  fail "the relay carried none of the caller's audio to the phone the bot transferred it to: $bot_cold_legs"
printf '   (cold to %s: the caller sent %s, the phone was sent %s)\n' \
  "$bot_desk" "$bot_cold_caller_in" "$bot_cold_phone_out"

# ── 2. Cold, to the same extension, which rings and nobody answers. The bot is told `no_answer`, and the
# caller was with it all along: the bot's own report after the verdict reaches the call and takes the
# block's completed port, which a call no longer at the bot could not do.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 120s)"
start_transfer_bot '[{"destination": "support", "mode": "cold"}]'
call_id="e2e-bot-no-answer-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's transfer nobody answered did not leave the caller with the bot"
}
phone_passed "$phone_container" "the extension that rang for a voice bot's transfer and was not answered"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(transfer_bot_saw "$call_id")"
jq -e '.transfers[0].status == 200 and .transfers[0].body.outcome == "no_answer"
  and .report_status == 204 and .report == {outcome: "finished"}' <<<"$seen" >/dev/null ||
  fail "the bot was not told no_answer, or could not carry on with the caller: $seen"
record="$(call_record "$call_id")"
jq -e '.final_code == 200 and .outcome.outcome == "hung_up" and .outcome.node == "done"
  and (.trace | any(.step == "transfer" and .verdict == "no_answer"))
  and (.trace | any(.step == "left" and .node == "talk" and .port == "completed"))' <<<"$record" >/dev/null ||
  fail "the call whose transfer was not answered was kept as $record"
jq -e '.ended_by == "bot" and (.voice_bots | length == 1) and .voice_bots[0].report == {kind: "finished"}' \
  <<<"$record" >/dev/null || fail "the call whose bot finished after a transfer nobody answered did not keep that: $record"
bot_transfers_audited "$call_id" '[["transfer.no_answer", "support (cold)"]]'

# ── 3. Refusals, both on one call: a name the organisation does not list, and a number while "any number" is
# off. Each is answered 403 with its own reason, nothing rings, and the bot keeps the caller.
start_transfer_bot '[{"destination": "billing", "mode": "cold"},
  {"number": "+15550118", "mode": "cold"}]'
call_id="e2e-bot-refused-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  fail "a call whose bot's transfers were refused did not stay with the bot"
}
seen="$(transfer_bot_saw "$call_id")"
jq -e '[.transfers[] | [.status, .body.reason]]
  == [[403, "unknown_destination"], [403, "any_number_not_allowed"]]
  and .report_status == 204' <<<"$seen" >/dev/null ||
  fail "the bot's refused transfers were not each answered 403 with their reason: $seen"
record="$(call_record "$call_id")"
# Both refusals the call checked are on its record.
jq -e '(.legs | length) == 0 and .outcome.node == "done"
  and ([.trace[] | select(.step == "transfer") | [.to, .verdict]]
    == [["billing", "refused"], ["+15550118", "refused"]])' <<<"$record" >/dev/null ||
  fail "a call whose bot's transfers were refused was kept as $record"
# The audit log, which is where an organisation asks what its bot tried: a refused attempt is in it too.
bot_transfers_audited "$call_id" '[["transfer.refused", "billing (cold)"], ["transfer.refused", "+15550118 (cold)"]]'

# ── 4. A number, with "any number" on: through the organisation's own outbound flow, which picks the trunk
# and the number shown, to a plain-RTP carrier, so the audio of the pair is provable in all four directions.
transfer_settings true | jq -e '.allow_any_number == true' >/dev/null ||
  fail "the organisation could not allow any number"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$transfer_out_flow" '{flow_id: $flow}')" >/dev/null
cp "$here/carrier_answers_bridged_uas.xml" "$work/carrier/carrier_answers_bridged_uas.xml"
rm -f "$work"/carrier/carrier_answers_bridged_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6248 -m 10 -timeout 120s -trace_msg)"
start_transfer_bot '[{"number": "+15550118", "mode": "cold"}]'
call_id="e2e-bot-number-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
transfer_bot_call invite_transferred_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$carrier_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  fail "a voice bot's transfer to a number did not move the caller onto the carrier"
}
seen="$(transfer_bot_saw "$call_id")"
jq -e '.transfers[0].status == 200 and .transfers[0].body.outcome == "completed"
  and .closed_by_engine == true' <<<"$seen" >/dev/null ||
  fail "the bot's transfer to a number did not complete: $seen"
bot_number_invite=""
for _ in $(seq 20); do
  bot_number_invite="$(cat "$work"/carrier/carrier_answers_bridged_uas_*_messages.log 2>/dev/null | tr -d '\r' |
    awk '/^INVITE sip:/ { keep = 1 } keep { print } keep && /^$/ { exit }')"
  [ -n "$bot_number_invite" ] && break
  sleep 0.5
done
grep -qE "^INVITE sip:\+15550118@${stack_address//./\\.}(:5090)? SIP/2\.0\$" <<<"$bot_number_invite" ||
  fail "the bot's transfer to a number did not reach the carrier as a call to it: $bot_number_invite"
# The number shown is the outbound flow's own choice (+15550119); neither the bot nor the caller named it.
grep -qE '^From: .*<sip:\+15550119@' <<<"$bot_number_invite" ||
  fail "the bot's transfer to a number did not present the number its outbound flow chose: $bot_number_invite"
bot_number_legs="$(engine_legs_since "$engine_lines_before")"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
bot_number_caller_in="$(engine_leg_field "$bot_number_legs" 6244 packets_in)"
bot_number_caller_out="$(engine_leg_field "$bot_number_legs" 6244 packets_out)"
bot_number_carrier_in="$(engine_leg_field "$bot_number_legs" 6248 packets_in)"
bot_number_carrier_out="$(engine_leg_field "$bot_number_legs" 6248 packets_out)"
for counter in "$bot_number_caller_in" "$bot_number_caller_out" "$bot_number_carrier_in" \
  "$bot_number_carrier_out"; do
  [ -n "$counter" ] && [ "$counter" -gt 0 ] ||
    fail "the pair a bot's transfer to a number made did not carry audio both ways: $bot_number_legs"
done
printf '   (to a number: the caller sent %s and was sent %s; the carrier sent %s and was sent %s)\n' \
  "$bot_number_caller_in" "$bot_number_caller_out" "$bot_number_carrier_in" "$bot_number_carrier_out"
record="$(call_record "$call_id")"
jq -e '.outcome == {outcome: "transferred", to: "+15550118", mode: "cold"}
  and (.trace | any(.step == "transfer" and .to == "+15550118" and .verdict == "completed"))' \
  <<<"$record" >/dev/null || fail "the call a bot transferred to a number was kept as $record"
bot_transfers_audited "$call_id" '[["transfer.completed", "+15550118 (cold)"]]'

# ── 4b. A number that is one of the organisation's own extensions, with "any number" still on and the
# outbound flow still in place (so a call out WOULD be possible): the extension's phone rings and answers,
# as it does for a desk phone's dial, and nothing is placed out. The number above is the positive control:
# the same setting sends an outside number through the outbound flow.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 120s)"
start_transfer_bot "$(jq -cn --arg desk "$bot_desk" '[{number: $desk, mode: "cold"}]')"
call_id="e2e-bot-own-extension-$run@example.invalid"
transfer_bot_call invite_transferred_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's transfer to a number that is an extension did not move the caller onto its phone"
}
phone_passed "$phone_container" "the extension a voice bot transferred a caller to by its number"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(transfer_bot_saw "$call_id")"
jq -e '.transfers[0].status == 200 and .transfers[0].body.outcome == "completed"
  and .closed_by_engine == true' <<<"$seen" >/dev/null ||
  fail "the bot's transfer to an extension's number did not complete: $seen"
record="$(call_record "$call_id")"
jq -e --arg desk "$bot_desk" '.outcome == {outcome: "transferred", to: $desk, mode: "cold"}
  and (.trace | any(.step == "transfer" and .to == $desk and .verdict == "completed"))
  and (.legs | length == 1 and .[0].extension_number == $desk and .[0].outcome == "answered")' \
  <<<"$record" >/dev/null || fail "the call a bot transferred to an extension's number was kept as $record"
bot_transfers_audited "$call_id" "$(jq -cn --arg desk "$bot_desk" '[["transfer.completed", "\($desk) (cold)"]]')"

# ── 4c. The caller ID a destination chooses, on the wire. The destination is a number reached through the
# outbound flow of step 4 (which presents +15550119), and a carrier that answers 486 captures the INVITE the
# transfer sends: the transfer fails, the caller stays with the bot, and what the far side was shown is read
# from what it received, never from what siphon-pbx logged it meant to send. The destination with no setting
# is the control: it shows the outbound flow's number, so every other kind is a change and not a default.
# `caller_id_own_number` is one of the organisation's own numbers (a number is held by being added to its list).
caller_id_own_number="+15550144"
api_call POST /trunks/numbers "$(jq -cn --arg number "$caller_id_own_number" '{from: $number}')" >/dev/null 2>&1 || true
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$transfer_out_flow" '{flow_id: $flow}')" >/dev/null
cp "$here/carrier_busy_uas.xml" "$work/carrier/carrier_busy_uas.xml"
cp "$here/invite_voice_bot_withheld_uac.xml" "$work/scenarios/invite_voice_bot_withheld_uac.xml"
# caller_id_settings <caller_id json, or null for none>: one destination, a number reached cold or warm.
caller_id_settings() {
  api_call PUT /settings/transfer-destinations "$(jq -cn --argjson caller_id "$1" '{
    destinations: [({name: "carrier-line", description: "A line outside the office",
      target: {number: "+15550118"}, modes: ["cold", "warm"]}
      + (if $caller_id == null then {} else {caller_id: $caller_id} end))],
    allow_any_number: false}')"
}
# caller_id_invite <label> <cold|warm> <caller's scenario> <caller_id json, or null>: sets the destination,
# asks for the transfer and leaves the INVITE the carrier received in `caller_id_received`.
caller_id_invite() {
  local label="$1" mode="$2" caller="$3" call_id="e2e-bot-caller-id-$1-$run@example.invalid" calls=1
  local stub=(--transfer "[{\"destination\": \"carrier-line\", \"mode\": \"$mode\", \"summary\": \"wants to change an order\"}]")
  if [ "$mode" = warm ]; then
    # The caller's bot, and the caller given back to it when the consult is not answered.
    calls=2
    stub+=(--consult silent)
  fi
  caller_id_settings "$4" | jq -e --argjson caller_id "$4" '.destinations[0].caller_id == (if $caller_id == null then null else $caller_id end)' >/dev/null ||
    fail "the $label destination was not set with its caller ID"
  rm -f "$work"/carrier/carrier_busy_uas_*_messages.log
  carrier_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
    "$sipp_image" -sf /carrier/carrier_busy_uas.xml \
    -i "$stack_address" -p 5090 -m 1 -timeout 150s -trace_msg -aa)"
  # siphon-sip probes a gateway with OPTIONS and marks it down once three in a row go unanswered, then sends it
  # nothing until one is answered: with no carrier listening between the cases the destination is down by the
  # fourth. `-aa` answers the probe, and the INVITE is held back until one was seen, so it goes to a destination
  # that is up. Bounded by the probe interval, so a stack that never probes only costs the wait.
  for _ in $(seq 140); do
    grep -qs '^OPTIONS sip:' "$work"/carrier/carrier_busy_uas_*_messages.log 2>/dev/null && break
    sleep 0.25
  done
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" \
    --finish --listen-secs 2 --linger-secs 1 --calls "$calls" "${stub[@]}")"
  local listening=""
  for _ in $(seq 40); do
    if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the stub bot did not start listening"
  transfer_bot_call "$caller" 5141 6244 "$call_id" || {
    tail -n 40 "$work/sipp-$call_id.log" >&2
    docker logs "$carrier_container" 2>&1 | tail -n 40 >&2
    docker logs "$bot_container" 2>&1 | tail -n 20 >&2
    fail "a $mode transfer presenting the $label caller ID did not leave the caller with the bot"
  }
  timeout 120 docker wait "$bot_container" >/dev/null 2>&1 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  caller_id_received=""
  # The carrier writes its message log as it exits, once the one call it takes is over: wait for that, bounded,
  # rather than reading a log that is still being written.
  timeout 60 docker wait "$carrier_container" >/dev/null 2>&1 || true
  for _ in $(seq 30); do
    caller_id_received="$(cat "$work"/carrier/carrier_busy_uas_*_messages.log 2>/dev/null | tr -d '\r' |
      awk '/^INVITE sip:/ { keep = 1 } keep { print } keep && /^$/ { exit }')"
    [ -n "$caller_id_received" ] && break
    sleep 0.5
  done
  docker rm --force "$carrier_container" >/dev/null 2>&1 || true
  carrier_container=""
  grep -qE "^INVITE sip:\+15550118@" <<<"$caller_id_received" ||
    fail "the $mode transfer presenting the $label caller ID never reached the carrier as a call to the number: $caller_id_received"
}
# caller_id_shows <label> <mode> <caller's scenario> <caller_id json> <kind>: what the carrier received, by kind.
caller_id_shows() {
  caller_id_invite "$1" "$2" "$3" "$4"
  local received="$caller_id_received"
  case "$5" in
    flow) # No setting: the outbound flow's own number, asserted beside the From.
      grep -qE '^From: .*<sip:\+15550119@' <<<"$received" && grep -qE '^P-Asserted-Identity: .*\+15550119@' <<<"$received" ||
        fail "$2 transfer with no caller ID did not present the outbound flow's number: $received" ;;
    number)
      grep -qE "^From: .*<sip:\\$caller_id_own_number@" <<<"$received" &&
        grep -qE "^P-Asserted-Identity: .*\\$caller_id_own_number@" <<<"$received" &&
        ! grep -qiE '^Privacy:' <<<"$received" && ! grep -q '+15550119' <<<"$received" ||
        fail "$2 transfer did not present the organisation's own number it chose: $received" ;;
    caller)
      grep -qE '^From: .*<sip:\+15550142@' <<<"$received" && grep -qE '^P-Asserted-Identity: .*\+15550142@' <<<"$received" &&
        ! grep -qiE '^Privacy:' <<<"$received" && ! grep -q '+15550119' <<<"$received" ||
        fail "$2 transfer did not present the original caller: $received" ;;
    withheld) # Privacy: id (RFC 3323) and no asserted identity; the From is whatever identifies the trunk.
      grep -qE '^Privacy: id' <<<"$received" && ! grep -q '^P-Asserted-Identity' <<<"$received" &&
        ! grep -qE '\+15550119|\+15550144' <<<"$received" ||
        fail "$2 transfer did not present anonymously: $received" ;;
  esac
}
caller_id_shows no-setting cold invite_voice_bot_long_uac.xml null flow
caller_id_shows own-number cold invite_voice_bot_long_uac.xml \
  "$(jq -cn --arg number "$caller_id_own_number" '{kind: "number", number: $number}')" number
caller_id_shows the-caller cold invite_voice_bot_long_uac.xml '{"kind": "caller"}' caller
caller_id_shows withheld cold invite_voice_bot_long_uac.xml '{"kind": "withheld"}' withheld
# A caller who withheld their number stays withheld under `caller`: their real number is on nothing the carrier
# received. The control is the line above, where the same destination shows that number to the carrier.
caller_id_invite caller-withheld cold invite_voice_bot_withheld_uac.xml '{"kind": "caller"}'
grep -qE '^Privacy: id' <<<"$caller_id_received" && ! grep -q '^P-Asserted-Identity' <<<"$caller_id_received" &&
  ! grep -q '+15550142' <<<"$caller_id_received" ||
  fail "a withheld caller was presented to the carrier under the original-caller setting: $caller_id_received"
printf '   (cold to a number: no setting, an own number, the caller, withheld and a withheld caller, each as the carrier received it)\n'

api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
transfer_settings false >/dev/null

# ── 5. By REFER, to a caller's side that refuses it. The REFER goes out on the caller's own dialog naming
# the extension at the organisation's domain, the caller's side answers 603, the bot is told `refused`, and
# the caller stays with it.
sed -e "s#REFER_TARGET#sip:$bot_desk@office\\\\.test#" "$here/invite_bot_refused_refer_uac.xml" \
  >"$work/scenarios/invite_bot_refused_refer_uac.xml"
start_transfer_bot '[{"destination": "support", "mode": "refer"}]'
call_id="e2e-bot-refer-$run@example.invalid"
transfer_bot_call invite_bot_refused_refer_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  fail "a voice bot's REFER that the caller's side refused did not leave the caller with the bot"
}
seen="$(transfer_bot_saw "$call_id")"
jq -e '.transfers[0].status == 200 and .transfers[0].body.outcome == "refused"
  and .report_status == 204' <<<"$seen" >/dev/null ||
  fail "the bot was not told its REFER was refused, or could not carry on: $seen"
record="$(call_record "$call_id")"
jq -e '.outcome.node == "done"
  and (.trace | any(.step == "transfer" and .mode == "refer" and .verdict == "refused"))' \
  <<<"$record" >/dev/null || fail "the call whose REFER was refused was kept as $record"
bot_transfers_audited "$call_id" '[["transfer.refused", "support (refer)"]]'

fi
if step 3 "a voice bot's warm transfer: the caller on hold music while the bot consults the destination, joined on accept, given back on decline and on no answer"; then
# **Consult, then connect.** The bot asks for `support` warm. The caller is taken off the bot and hears the
# organisation's hold prompt looping on its own anchor (never siphon-sip's `hold`), while the same bot is dialled
# again for a consult the PBX places to the destination's extension, on a session of its own whose brief says
# `kind: consult`. The stub plays both roles: the caller's bot holds its transfer request open, and the consult's
# bot reports `accept` or `decline`. Everything is read from the stub's own summaries, the wire and the record.
#
# The destination is the cold step's extension, registered on 5140; the caller is 5141. The phone scenarios
# answer in plain RTP, so after the join the engine's own counters say whether the pair carries audio.
cp "$here/phone_takes_consult_uas.xml" "$work/scenarios/phone_takes_consult_uas.xml"
cp "$here/phone_declines_consult_uas.xml" "$work/scenarios/phone_declines_consult_uas.xml"
cp "$here/phone_ignores_consult_uas.xml" "$work/scenarios/phone_ignores_consult_uas.xml"
warm_settings() { # <hold prompt id, or empty for none>
  api_call PUT /settings/transfer-destinations "$(jq -cn --arg desk "$bot_desk" --arg hold "$1" '{
    destinations: [{name: "support", description: "Problems with something already bought",
      target: {extension: $desk}, modes: ["cold", "warm", "refer"]}],
    allow_any_number: false,
    hold_prompt: (if $hold == "" then null else $hold end)}')"
}
warm_settings "$prompt_id" | jq -e --arg hold "$prompt_id" '.hold_prompt == $hold' >/dev/null ||
  fail "the organisation's hold prompt was not set"
# start_warm_bot <consult verdict> <connections>: the stub, asking for one warm transfer to `support`, serving
# every connection that transfer brings (the caller's, the consult's, and the caller's again if given back).
start_warm_bot() {
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" \
    --finish --listen-secs 2 --linger-secs 1 --calls "$2" --consult "$1" \
    --transfer '[{"destination": "support", "mode": "warm", "summary": "wants to change an order"}]')"
  local listening=""
  for _ in $(seq 40); do
    if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the stub bot did not start listening"
}
# warm_bot_saw <call id>: every connection the stub served, as one JSON array. Bounded: a stub still waiting
# for a connection that never came is a failure the assertions then name.
warm_bot_saw() {
  timeout 120 docker wait "$bot_container" >/dev/null 2>&1 || true
  docker logs "$bot_container" >"$work/bot-$1.log" 2>&1 || true
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  sed -n 's/^served: //p' "$work/bot-$1.log" | jq -s -c .
}

# ── 1. Accepted. The caller hears the hold prompt, the destination is consulted by the bot and takes the call,
# and the caller and the destination are joined with both bot streams closed.
hold_lines_before="$(logged siphon-pbx "the hold prompt is playing to the caller while the bot consults")"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_takes_consult_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 150s)"
start_warm_bot accept 2
call_id="e2e-bot-warm-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
transfer_bot_call invite_transferred_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer that the destination accepted did not join the caller to it"
}
phone_passed "$phone_container" "the destination a voice bot consulted and that took the call"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(warm_bot_saw "$call_id")"
# The caller's own bot: told `completed`, and its socket closed by the engine (taken off for the hold).
jq -e '[.[] | select(.consult != true and .reattached != true)] | length == 1 and (.[0]
  | .transfers[0].status == 200 and .transfers[0].body == {outcome: "completed"}
  and .closed_by_engine == true and .report == null)' <<<"$seen" >/dev/null ||
  fail "the caller's bot was not told its warm transfer completed: $seen"
# The consult's bot: a session of its own that says so, the summary to tell, no destinations, its verdict
# taken, the destination's audio heard, and its socket closed by the engine as the two were joined.
jq -e '[.[] | select(.consult == true)] | length == 1 and (.[0] | .brief_status == 200
  and .brief.kind == "consult" and .brief.summary == "wants to change an order"
  and ((.brief.context.destinations // []) | length) == 0
  and .report == {outcome: "accept"} and .report_status == 204
  and .closed_by_engine == true and .audio_frames_in > 25)' <<<"$seen" >/dev/null ||
  fail "the consult's bot did not consult and accept on a session of its own: $seen"
# In the shape the server's own test pins for a consult's brief. This bot is set to be told nothing about whose
# call it is, so the context is left out of both sides: the fixture's carries one, and the API test that writes
# it is where its shape (no destinations) is pinned.
[ "$(jq -c '[.[] | select(.consult == true)][0].brief | del(.context)' <<<"$seen" | jq -cS "$brief_shape")" = \
  "$(jq -c 'del(.context)' <"$here/voice-consult-brief.fixture.json" | jq -cS "$brief_shape")" ] ||
  fail "the brief a real consult handed the bot is not the published shape: $seen"
# Never given back: a warm transfer that went through has no third connection.
jq -e '[.[] | select(.reattached == true)] | length == 0' <<<"$seen" >/dev/null ||
  fail "a warm transfer that completed gave the caller back to the bot as well: $seen"
# The hold music: the looping play went out on the caller's leg, as siphon-sip accepted it.
[ "$(logged siphon-pbx "the hold prompt is playing to the caller while the bot consults")" -gt \
  "$hold_lines_before" ] || fail "the caller was not played the hold prompt while the bot consulted"
record="$(call_record "$call_id")"
jq -e --arg desk "$bot_desk" '.final_code == 200
  and .outcome == {outcome: "transferred", to: "support", mode: "warm"}
  and (.trace | any(.step == "transfer" and .node == "talk" and .mode == "warm" and .verdict == "completed"
    and .consult == {answered: true, accepted: true}))
  and (.trace | any(.step == "left" and .node == "talk" and .port == "transferred"))
  and (.legs | any(.extension_number == $desk and .outcome == "answered"))' <<<"$record" >/dev/null ||
  fail "the call a bot transferred warm was kept as $record"
bot_transfers_audited "$call_id" '[["transfer.completed", "support (warm)"]]'
# Audio across the pair, from the engine's own per-leg counters: plain RTP on both sides, so all four ways.
bot_warm_legs="$(engine_legs_since "$engine_lines_before")"
for counter in "$(engine_leg_field "$bot_warm_legs" 6244 packets_in)" \
  "$(engine_leg_field "$bot_warm_legs" 6240 packets_out)"; do
  [ -n "$counter" ] && [ "$counter" -gt 0 ] ||
    fail "the pair a bot's warm transfer joined did not carry the caller's audio to the destination: $bot_warm_legs"
done
printf '   (warm to %s: consulted and accepted, the caller sent %s and the destination was sent %s)\n' \
  "$bot_desk" "$(engine_leg_field "$bot_warm_legs" 6244 packets_in)" \
  "$(engine_leg_field "$bot_warm_legs" 6240 packets_out)"

# ── 2. Declined. The consult's bot reports `decline`: the consult is hung up, the music stopped, the caller
# given back to the bot on the same session within about a second, which is told `declined` and carries on.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_declines_consult_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 150s)"
start_warm_bot decline 3
call_id="e2e-bot-warm-declined-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer the destination declined did not give the caller back to the bot"
}
phone_passed "$phone_container" "the destination a voice bot consulted and that declined"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(warm_bot_saw "$call_id")"
jq -e '[.[] | select(.consult != true and .reattached != true)][0]
  | .transfers[0].status == 200 and .transfers[0].body.outcome == "declined" and .given_back == true' \
  <<<"$seen" >/dev/null || fail "the caller's bot was not told declined: $seen"
# Declined, the consult is hung up from our side, which is the engine taking the consult's socket down: the
# stub waits for that rather than closing it itself.
jq -e '[.[] | select(.consult == true)][0] | .report.outcome == "decline" and .report_status == 204
  and .closed_by_engine == true' \
  <<<"$seen" >/dev/null || fail "the consult's bot did not decline, or its socket was not closed for it: $seen"
# Back with the bot: the same session's token, reattached, hearing the caller and reporting on the call.
jq -e '[.[] | select(.reattached == true)] | length == 1 and (.[0] | .audio_frames_in > 25
  and .report == {outcome: "finished"} and .report_status == 204)' <<<"$seen" >/dev/null ||
  fail "the caller was not given back to the bot after the decline: $seen"
# Within about a second of the verdict (the two clocks are this one container's).
jq -e '([.[] | select(.verdict_at != null)][0].verdict_at) as $verdict
  | ([.[] | select(.reattached == true)][0].reattached_at) as $back
  | ($back - $verdict) | fabs < 2' <<<"$seen" >/dev/null ||
  fail "the caller was not back with the bot within a second or so of the decline: $seen"
record="$(call_record "$call_id")"
jq -e '.final_code == 200 and .outcome.outcome == "hung_up" and .outcome.node == "done"
  and (.trace | any(.step == "transfer" and .mode == "warm" and .verdict == "declined"
    and .consult == {answered: true, accepted: false}))
  and (.trace | any(.step == "left" and .node == "talk" and .port == "completed"))' <<<"$record" >/dev/null ||
  fail "the call whose warm transfer was declined was kept as $record"
bot_transfers_audited "$call_id" '[["transfer.declined", "support (warm)"]]'

# ── 3. Nobody answers. The consult rings out (siphon-sip CANCELs it), the bot is told `no_answer`, and the
# caller is given back to it and the call goes on.
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_ignores_consult_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 150s)"
start_warm_bot silent 2
call_id="e2e-bot-warm-no-answer-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer nobody answered did not give the caller back to the bot"
}
phone_passed "$phone_container" "the destination a voice bot's consult rang and nobody answered"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(warm_bot_saw "$call_id")"
jq -e '([.[] | select(.reattached != true)][0] | .transfers[0].body.outcome == "no_answer")
  and ([.[] | select(.consult == true)] | length == 0)
  and ([.[] | select(.reattached == true)][0] | .report_status == 204)' <<<"$seen" >/dev/null ||
  fail "a warm transfer nobody answered did not come back no_answer with the caller at the bot: $seen"
record="$(call_record "$call_id")"
jq -e '.outcome.node == "done"
  and (.trace | any(.step == "transfer" and .mode == "warm" and .verdict == "no_answer"
    and .consult == {answered: false, accepted: false}))' <<<"$record" >/dev/null ||
  fail "the call whose warm transfer nobody answered was kept as $record"
bot_transfers_audited "$call_id" '[["transfer.no_answer", "support (warm)"]]'
# The hold prompt is unset again, so nothing after this step holds the prompt and cannot delete it.
warm_settings "" | jq -e '.hold_prompt == null and .silent_hold == false' >/dev/null ||
  fail "the hold prompt could not be unset"

# ── 4. No hold prompt. The organisation has none and has not asked for silence, so the caller is played the
# regional ringback tone instead of the line going quiet: the
# looping `play {tone, repeat: "inf"}` goes out on the caller's own leg and siphon-sip accepts it, and the
# tone is stopped where a prompt is, which this unanswered consult proves by the caller going back to the bot.
# The control beside it: `silent_hold: true` puts the same call back to silence, and nothing is played.
ringback_lines_before="$(logged siphon-pbx "the ringback tone is playing to the caller while the bot consults")"
ringback_failures_before="$(logged siphon-pbx "the ringback tone could not be started")"
engine_lines_before="$(engine_log | wc -l)"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_ignores_consult_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 150s)"
start_warm_bot silent 2
call_id="e2e-bot-warm-ringback-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer for an organisation with no hold prompt did not give the caller back to the bot"
}
phone_passed "$phone_container" "the destination a voice bot's consult rang while the caller heard the ringback"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
seen="$(warm_bot_saw "$call_id")"
jq -e '[.[] | select(.reattached == true)][0] | .report_status == 204' <<<"$seen" >/dev/null ||
  fail "the caller was not given back to the bot after the ringback: $seen"
# The media, from the media engine's own log for this call and not from siphon-pbx's: the bot is detached from the
# caller, who is then on the engine's own pipeline, and the engine is told to play and later to stop. The leg's
# `packets_out` is read too, but it is NOT a discriminator: the engine sends the caller packets for the whole call
# (about 50 a second, 1729 over 35 s in a measured run, with the bot, the tone and the silent gaps of the cadence
# all counted), so a held caller who hears nothing is sent as many, and the count cannot tell a tone from silence.
ringback_report="$(engine_call_report "$call_id" "$engine_lines_before")" ||
  fail "the engine's log has nothing for the ringback call: $ringback_report"
[ "$(engine_count "$ringback_report" 'verb="detach_ws_bridge"')" -ge 1 ] ||
  fail "the engine did not take the bot off the held caller: $ringback_report"
[ "$(engine_count "$ringback_report" 'verb="play_media"')" -ge 1 ] ||
  fail "the engine was never told to play the ringback to the held caller: $ringback_report"
[ "$(engine_count "$ringback_report" 'verb="stop_media"')" -ge 1 ] ||
  fail "the engine was never told to stop the ringback: $ringback_report"
ringback_out="$(printf '%s\n' "$ringback_report" | grep -F 'leg="near"' | grep -o 'packets_out=[0-9]*' | cut -d= -f2 | tail -n 1 || true)"
# Not asserted against a floor: this caller's SDP names a fixed documentation address, so on the host
# namespace the engine has nowhere to send the held audio and counts about 150 packets (the bot's, before the
# detach), for a hold prompt exactly as for the tone. It is printed beside the silent run below.
[ -n "$ringback_out" ] ||
  fail "the engine reported no packets_out for the caller of the ringback call: $ringback_report"
[ "$(logged siphon-pbx "the ringback tone is playing to the caller while the bot consults")" -gt \
  "$ringback_lines_before" ] || fail "the caller was not played the ringback tone while the bot consulted"
[ "$(logged siphon-pbx "the ringback tone could not be started")" = "$ringback_failures_before" ] ||
  fail "siphon-sip refused the ringback tone the caller was to be played"
silent_lines_before="$(logged siphon-pbx "the ringback tone is playing to the caller while the bot consults")"
engine_lines_before="$(engine_log | wc -l)"
warm_settings "" | jq -e '.silent_hold == false' >/dev/null || fail "the settings were not read back"
api_call PUT /settings/transfer-destinations "$(jq -cn --arg desk "$bot_desk" '{
  destinations: [{name: "support", description: "Problems with something already bought",
    target: {extension: $desk}, modes: ["cold", "warm", "refer"]}],
  allow_any_number: false, silent_hold: true}')" | jq -e '.silent_hold == true and .hold_prompt == null' >/dev/null ||
  fail "silent_hold was not set"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_ignores_consult_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 150s)"
start_warm_bot silent 2
call_id="e2e-bot-warm-silent-$run@example.invalid"
transfer_bot_call invite_voice_bot_long_uac.xml 5141 6244 "$call_id" || {
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" >/dev/null 2>&1 || true
  fail "a voice bot's warm transfer for an organisation that chose silence did not give the caller back to the bot"
}
phone_passed "$phone_container" "the destination a voice bot's consult rang while the caller waited in silence"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
warm_bot_saw "$call_id" >/dev/null
# The control: the same call, the same bot and the same ring, with silence chosen. The engine took the bot off
# the caller just the same (so the detach is not what the ringback run's play_media was), and was never told to
# play anything. Its packet count is printed beside the ringback's, to show it is no different (see above).
silent_report="$(engine_call_report "$call_id" "$engine_lines_before")" ||
  fail "the engine's log has nothing for the silent call: $silent_report"
[ "$(engine_count "$silent_report" 'verb="detach_ws_bridge"')" -ge 1 ] ||
  fail "the engine did not take the bot off the caller whose organisation chose silence: $silent_report"
[ "$(engine_count "$silent_report" 'verb="play_media"')" = 0 ] ||
  fail "the engine was told to play something to a caller whose organisation chose silence: $silent_report"
silent_out="$(printf '%s\n' "$silent_report" | grep -F 'leg="near"' | grep -o 'packets_out=[0-9]*' | cut -d= -f2 | tail -n 1 || true)"
printf '   (ringback: the engine was told to play and to stop; the caller was sent %s packets, %s under silent_hold)\n' \
  "$ringback_out" "${silent_out:-no count}"
[ "$(logged siphon-pbx "the ringback tone is playing to the caller while the bot consults")" = \
  "$silent_lines_before" ] || fail "an organisation that chose silence was played the ringback tone"
warm_settings "" | jq -e '.silent_hold == false' >/dev/null || fail "silent_hold could not be turned off"

# ── 5. The consult of a warm transfer to a number presents the destination's caller ID as a cold transfer does:
# the same destination, the same carrier answering 486 (so the consult INVITE is what is captured), through the
# outbound flow that presents +15550119 where the destination chooses nothing.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$transfer_out_flow" '{flow_id: $flow}')" >/dev/null
caller_id_shows consult-no-setting warm invite_voice_bot_long_uac.xml null flow
caller_id_shows consult-own-number warm invite_voice_bot_long_uac.xml \
  "$(jq -cn --arg number "$caller_id_own_number" '{kind: "number", number: $number}')" number
caller_id_shows consult-the-caller warm invite_voice_bot_long_uac.xml '{"kind": "caller"}' caller
caller_id_shows consult-withheld warm invite_voice_bot_long_uac.xml '{"kind": "withheld"}' withheld
printf '   (the consult of a warm transfer to a number: no setting, an own number, the caller and withheld, each as the carrier received it)\n'
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
warm_settings "" >/dev/null

fi
if step 3 "a recorded call a voice bot takes over: one stereo Ogg Opus part holding both sides, and a transfer to a phone adds a second"; then
# **A Record step may now come before a voice block.** siphon-rtp 0.15.4 records a call a bot has taken over
# (the caller decoded on the left, the bot as rendered on the right) and carries ONE recording across the
# takeover, a re-point and the hand-back, so `Inbound, Record, Voice bot, Hang up` publishes and records the
# whole conversation. Before it the validator refused the flow, and the engine would have refused the
# takeover while a recording ran.
#
# What is proven, from the stored bytes and not from what siphon-pbx logged: ONE part (not one for the
# caller's greeting and another for the bot), stored as Ogg Opus with two channels, whose length ffmpeg
# counts as the PBX stored it, and with sound on BOTH channels. The caller streams a pcap and the stub bot a
# tone for the whole call, so a channel that is silent is a side the engine failed to record. That is the
# assertion that distinguishes this from a recording of the caller alone, which is what a recording was
# before.
cp "$here/invite_greeting_then_bot_uac.xml" "$work/scenarios/invite_greeting_then_bot_uac.xml"
cp "$here/invite_transferred_uac.xml" "$work/scenarios/invite_transferred_uac.xml"
cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
configure_stub_bots
# ── The receiver the recorded calls below are sent to. The organisation names it (its own receiver, with the
# operator's left unset), and the signing secret is shown ONCE in the answer to that write: the receiver below
# is started with it, so a body signed with any other key fails at the receiver, which is what proves the
# signature and not only that a header was present. It is set BEFORE the calls: a call is queued for upload
# when its record is written, and only if there is a receiver then.
receiver_dir="$work/receiver"
receiver_token="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
cp "$here/recording_receiver.py" "$work/scenarios/recording_receiver.py"
receiver_set="$(api_call PUT /recording-delivery "$(jq -cn --arg url "http://$stack_address:$RECEIVER_PORT/in" \
  --arg token "$receiver_token" '{url: $url, token: $token}')")"
jq -e '.in_use == "organisation" and .own.has_token == true and .own.has_signing_secret == true
  and (.signing_secret | type == "string" and length == 64)' <<<"$receiver_set" >/dev/null ||
  fail "the organisation's receiver was not set up with a signing secret shown once: $receiver_set"
receiver_secret="$(jq -r .signing_secret <<<"$receiver_set")"
# Shown once: no later read carries it, and neither carries the token.
receiver_read="$(api_call GET /recording-delivery)"
jq -e 'has("signing_secret") | not' <<<"$receiver_read" >/dev/null ||
  fail "a read of the receiver carries the signing secret: $receiver_read"
if grep -q -F -e "$receiver_secret" -e "$receiver_token" <<<"$receiver_read"; then
  fail "a read of the receiver carries a secret: $receiver_read"
fi
start_receiver "$receiver_secret"
recorded_bot_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Recorded assistant",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550150"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to support if they ask.", max_secs: 60}},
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
  ]
}')")"
# The bot's own caller, the same flow on a second number, for the variant that transfers.
recorded_bot_transfer_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Recorded assistant that transfers",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550151"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to support if they ask.", max_secs: 60}},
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
  ]
}')")"

# The same conversation with no Record step, on a third number: the control for "only a recorded call is sent".
unrecorded_bot_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Unrecorded assistant",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550152"]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller.", max_secs: 60}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"

# ── 1. The bot talks to the caller and finishes. One part, both sides.
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
call_id="e2e-recorded-bot-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_greeting_then_bot_uac.xml \
  -i "$stack_address" -p 5150 -mi "$stack_address" -mp 6260 \
  -s +15550150 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  fail "the recorded call to a voice bot was not set up"
fi
timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$call_id.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
seen="$(sed -n 's/^served: //p' "$work/bot-$call_id.log" | tail -n 1)"
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25' <<<"$seen" >/dev/null ||
  fail "the bot behind the Record step did not serve the call: $seen"
record="$(call_record "$call_id")"
jq -e --arg flow "$recorded_bot_flow" '.flow_id == $flow and .final_code == 200
  and (.trace | any(.node == "tape" and .step == "left" and .port == "next"))
  and (.trace | any(.node == "talk" and .step == "left" and .port == "completed"))' <<<"$record" >/dev/null ||
  fail "the recorded call to a voice bot was kept as $record"
recorded_call="$(jq -r .id <<<"$record")"
parts="$(api_call GET "/calls/$recorded_call/recording")"
# ONE part: the takeover did not close the recording and open another.
[ "$(jq length <<<"$parts")" = 1 ] ||
  fail "a call a voice bot took over must be kept as one part, not $(jq length <<<"$parts"): $parts"
jq -e '.[0].position == 1 and .[0].format == "ogg_opus" and .[0].channels == 2 and .[0].duration_ms > 1000' \
  <<<"$parts" >/dev/null || fail "the part is not stereo Ogg Opus of some length: $parts"
api_call GET "/calls/$recorded_call/recording/1" >"$work/recorded-bot-part-1.opus"
assert_recorded_part "$work/recorded-bot-part-1.opus" "$(jq -r '.[0].duration_ms' <<<"$parts")" 2 every
# **The upload.** ONE signed multipart POST after the call ended and its audio was imported, to the receiver
# above, which checked the bearer, the timestamp and the signature itself (recording_receiver.py). What is
# asserted is what the receiver saw, not what siphon-pbx logged: the verdicts, the layout (metadata first, then
# audio_1), the call's facts, and the audio it was sent byte for byte against the part the API serves.
wait_for_upload "$recorded_call" '.status == 200'
upload="$(jq -s -c --arg call "$recorded_call" '[.[] | select(.call_id == $call and .status == 200)] | .[0]' \
  "$receiver_dir/received.jsonl")"
jq -e '.bearer_ok and .timestamp_ok and .signature_ok and .first_part == "metadata"
  and ([.parts[].name] == ["metadata", "audio_1"])
  and (.parts[0].content_type == "application/json")
  and (.parts[1] | .content_type == "audio/ogg" and (.filename | endswith(".opus")) and .bytes > 1000)' \
  <<<"$upload" >/dev/null || fail "the upload of the recorded call did not pass the receiver's checks or has the wrong layout: $upload"
jq -e --arg call "$recorded_call" --arg sip "$call_id" --arg flow "$recorded_bot_flow" '.metadata
  | .version == 1 and .call_id == $call and .sip_call_id == $sip
  and (.organisation.id | type == "string") and .direction == "inbound"
  and .caller.withheld == false and .caller.number == "+15550142" and .called.number == "+15550150"
  and (.answered_at | type == "string") and (.started_at < .ended_at) and .duration_ms > 1000
  and (.ended_by | IN("caller", "bridged_party", "bot", "flow", "transfer"))
  and .outcome.kind == "completed" and .flow.id == $flow and .flow.version >= 1
  and .bot.report.kind == "finished" and (.bot.name | type == "string")
  and (.recordings | length == 1) and .recordings[0].position == 1
  and .recordings[0].format == "ogg_opus" and .recordings[0].channels == 2
  and .recordings[0].field == "audio_1" and .complete == true and .missing_recordings == 0' \
  <<<"$upload" >/dev/null || fail "the upload's metadata is not the call's facts: $upload"
cmp -s "$work/recorded-bot-part-1.opus" "$receiver_dir/$recorded_call-audio_1.opus" ||
  fail "the audio the receiver was sent is not the part the PBX stores"
assert_recorded_part "$receiver_dir/$recorded_call-audio_1.opus" \
  "$(jq -r '.metadata.recordings[0].duration_ms' <<<"$upload")" 2 every
# Once, and the console's list says delivered at the first attempt. Slept past the (short) first retry so a
# second send would have shown.
sleep 4
[ "$(received "$recorded_call" '.status == 200')" = 1 ] ||
  fail "the recorded call was sent more than once: $(cat "$receiver_dir/received.jsonl")"
wait_for_delivery "$recorded_call" '.state == "delivered" and .attempts == 1 and .last_status == 200'
# Served as what it is.
recorded_type="$(curl --silent --show-error --output /dev/null --write-out '%{content_type}' \
  --cookie "$office_cookies" --resolve "office.test:$port:$stack_address" \
  "http://office.test:$port/api/v1/calls/$recorded_call/recording/1" || true)"
case "$recorded_type" in
  audio/ogg*) ;;
  *) fail "a stereo Ogg Opus part was served as '$recorded_type', not audio/ogg" ;;
esac
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "the recorded call to a voice bot left engine files on the volume"
api_call DELETE "/calls/$recorded_call/recording" >/dev/null

# ── 1b. The same conversation with no Record step sends NOTHING. The positive control is the call above, which
# the same receiver took: so the silence here is the call being unrecorded, not the receiver being unreachable.
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
unrecorded_call_id="e2e-unrecorded-bot-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_greeting_then_bot_uac.xml \
  -i "$stack_address" -p 5152 -mi "$stack_address" -mp 6264 \
  -s +15550152 -cid_str "$unrecorded_call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$unrecorded_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$unrecorded_call_id.log" >&2
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  fail "the unrecorded call to a voice bot was not set up"
fi
timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
record="$(call_record "$unrecorded_call_id")"
jq -e --arg flow "$unrecorded_bot_flow" '.flow_id == $flow and .final_code == 200' <<<"$record" >/dev/null ||
  fail "the unrecorded call to a voice bot was kept as $record"
unrecorded_call="$(jq -r .id <<<"$record")"
# Long enough for the call to have been queued and sent had it been going to be: the recorded call above was
# delivered within a couple of seconds, and the first retry here is two.
sleep 8
[ "$(received "$unrecorded_call" 'true')" = 0 ] ||
  fail "an unrecorded call was sent to the receiver: $(cat "$receiver_dir/received.jsonl")"
[ -z "$(delivery_of "$unrecorded_call")" ] || fail "an unrecorded call was queued for upload: $(delivery_of "$unrecorded_call")"

# ── 1c. The bot stops the recording mid-call. The flow is the recorded assistant's (number +15550157), and the
# call above is the positive control: the same shape with no stop yields a whole-call recording and an upload, so
# the shorter recording and the answers here are the stop and not a flow that never recorded. The stub asks twice,
# then goes on listening, so the call outlasts the recording by seconds.
stopped_bot_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Recorded assistant that stops the recording",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550157"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller.", max_secs: 60}},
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
  ]
}')")"
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 4 --stop-recording 2 --stop-recording-hold-secs 5 --linger-secs 1 --calls 1)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
stopped_call_id="e2e-recorded-bot-stopped-$run@example.invalid"
# SIPp's exit status is the zero-failed-calls assertion: the call was answered, stayed up and was ended normally.
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_greeting_then_bot_uac.xml \
  -i "$stack_address" -p 5153 -mi "$stack_address" -mp 6266 \
  -s +15550157 -cid_str "$stopped_call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$stopped_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$stopped_call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$bot_container" >/dev/null 2>&1 || true
  fail "the call whose bot stops the recording did not complete"
fi
timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$stopped_call_id.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
seen="$(sed -n 's/^served: //p' "$work/bot-$stopped_call_id.log" | tail -n 1)"
# The first stop stopped a running recording; the second finds it stopped. Both are 200, neither an error.
jq -e '(.recording_stops | length) == 2
  and .recording_stops[0].status == 200 and .recording_stops[0].body == {"stopped": true}
  and .recording_stops[1].status == 200
  and .recording_stops[1].body == {"stopped": false, "reason": "already_stopped"}' <<<"$seen" >/dev/null ||
  fail "the bot's requests to stop the recording were not answered as stopped, then already stopped: $seen"
# The call carried on to its normal end: the bot kept being served after the stop and reported finished.
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25 and .report_status == 204' <<<"$seen" >/dev/null ||
  fail "the call did not carry on after the stop: $seen"
record="$(call_record "$stopped_call_id")"
jq -e --arg flow "$stopped_bot_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "hung_up" and .outcome.node == "done"
  and (.trace | any(.node == "talk" and .step == "left" and .port == "completed"))
  and (.trace | any(.step == "note" and (.text // "") == "recording stopped at the bot'"'"'s request"))' \
  <<<"$record" >/dev/null || fail "the call whose bot stopped the recording was kept as $record"
stopped_call="$(jq -r .id <<<"$record")"
# What was recorded before the stop is still stored, as one part of some length.
parts="$(api_call GET "/calls/$stopped_call/recording")"
[ "$(jq length <<<"$parts")" = 1 ] ||
  fail "a recording stopped by its bot must be kept as one part, not $(jq length <<<"$parts"): $parts"
jq -e '.[0].position == 1 and .[0].format == "ogg_opus" and .[0].channels == 2 and .[0].duration_ms > 1000' \
  <<<"$parts" >/dev/null || fail "the part kept before the stop is not stereo Ogg Opus of some length: $parts"
api_call GET "/calls/$stopped_call/recording/1" >"$work/recorded-bot-stopped-part-1.opus"
assert_recorded_part "$work/recorded-bot-stopped-part-1.opus" "$(jq -r '.[0].duration_ms' <<<"$parts")" 2 every
# And delivered, and shorter than the call by more than the five seconds the bot went on listening, less slack.
wait_for_upload "$stopped_call" '.status == 200'
upload="$(jq -s -c --arg call "$stopped_call" '[.[] | select(.call_id == $call and .status == 200)] | .[0]' \
  "$receiver_dir/received.jsonl")"
jq -e '.bearer_ok and .signature_ok and ([.parts[].name] == ["metadata", "audio_1"])
  and (.metadata | .complete == true and (.recordings | length == 1)
    and (.recordings[0].duration_ms + 2500 < .duration_ms))' <<<"$upload" >/dev/null ||
  fail "the recording stopped by its bot was not delivered, or is not shorter than the call: $upload"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "the call whose bot stopped the recording left engine files on the volume"
api_call DELETE "/calls/$stopped_call/recording" >/dev/null
api_call DELETE "/flows/$stopped_bot_flow" >/dev/null || fail "the stop-recording flow could not be removed"

# ── 2. The bot puts the caller through to a phone. Bridging a party onto the call replaces the engine's
# media session, which is what ends a part, so the transfer adds a second one: the conversation with the bot,
# then the one with the phone. The first part is the same stereo bot conversation as above.
# The destination and its registration are the cold-transfer step's, still in place; the settings are put
# back as the warm step left them, with no hold prompt.
[ -n "${bot_desk:-}" ] || fail "the bot's transfer destination from the steps above is gone"
warm_settings "" | jq -e '(.destinations | length) == 1 and .hold_prompt == null' >/dev/null ||
  fail "the organisation's transfer destination was not set"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 120s)"
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 1 \
  --transfer '[{"destination": "support", "mode": "cold", "summary": "wants to change an order"}]')"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
call_id="e2e-recorded-bot-transfer-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml \
  -i "$stack_address" -p 5151 -mi "$stack_address" -mp 6262 \
  -s +15550151 -cid_str "$call_id" \
  -m 1 -timeout 120s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  fail "a recorded call's voice bot did not put the caller through to the phone"
fi
phone_passed "$phone_container" "the extension a voice bot put a recorded call through to"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
timeout 60 docker wait "$bot_container" >/dev/null 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
record="$(call_record "$call_id")"
jq -e --arg flow "$recorded_bot_transfer_flow" '.flow_id == $flow and .final_code == 200
  and .outcome == {outcome: "transferred", to: "support", mode: "cold"}
  and (.trace | any(.node == "tape" and .step == "left" and .port == "next"))' <<<"$record" >/dev/null ||
  fail "the recorded call a voice bot transferred was kept as $record"
recorded_call="$(jq -r .id <<<"$record")"
parts="$(api_call GET "/calls/$recorded_call/recording")"
[ "$(jq length <<<"$parts")" = 2 ] ||
  fail "a recorded call a bot put through to a phone must be kept in two parts, not $(jq length <<<"$parts"): $parts"
jq -e '[.[].position] == [1, 2]
  and all(.[]; .format == "ogg_opus" and .channels == 2 and .duration_ms > 500)' <<<"$parts" >/dev/null ||
  fail "the two parts are not numbered one then two, each stereo Ogg Opus: $parts"
# The first part is the bot's conversation: both sides, as above. The second is the phone's, and the honest
# limit stands as in the SRTP step: SIPp cannot encrypt, so the phone sends no media and only the caller's
# side of that part is proven to carry sound.
for position in 1 2; do
  api_call GET "/calls/$recorded_call/recording/$position" >"$work/recorded-bot-transfer-part-$position.opus"
  which=some
  [ "$position" = 1 ] && which=every
  assert_recorded_part "$work/recorded-bot-transfer-part-$position.opus" \
    "$(jq -r --argjson position "$position" '.[] | select(.position == $position) | .duration_ms' <<<"$parts")" 2 "$which"
done
# What the phone's part lasted with nobody stopping the recording: the control for the step after the delivery.
transferred_second_part_ms="$(jq -r '.[] | select(.position == 2) | .duration_ms' <<<"$parts")"
# **The upload of a transferred call**: sent after the transferred leg ended (the call's record is written when
# the call ends, and its upload is queued then), once, with the outcome the call had and BOTH parts, each
# byte for byte the part the API serves.
wait_for_upload "$recorded_call" '.status == 200'
upload="$(jq -s -c --arg call "$recorded_call" '[.[] | select(.call_id == $call and .status == 200)] | .[0]' \
  "$receiver_dir/received.jsonl")"
jq -e '.bearer_ok and .timestamp_ok and .signature_ok
  and ([.parts[].name] == ["metadata", "audio_1", "audio_2"])' <<<"$upload" >/dev/null ||
  fail "the upload of the transferred call is not signed and laid out as metadata then two parts: $upload"
jq -e '.metadata | .outcome.kind == "transferred" and .outcome.destination == "support" and .outcome.mode == "cold"
  and .ended_by == "transfer" and .called.number == "+15550151"
  and (.recordings | length == 2) and ([.recordings[].position] == [1, 2])
  and ([.recordings[].field] == ["audio_1", "audio_2"])
  and all(.recordings[]; .format == "ogg_opus" and .channels == 2) and .complete == true
  and (.bot.report.kind == "transferred") and .bot.report.to == "support"' <<<"$upload" >/dev/null ||
  fail "the transferred call's upload does not say it was transferred, in two parts: $upload"
for position in 1 2; do
  cmp -s "$work/recorded-bot-transfer-part-$position.opus" "$receiver_dir/$recorded_call-audio_$position.opus" ||
    fail "the audio the receiver was sent for part $position is not the part the PBX stores"
done
sleep 4
[ "$(received "$recorded_call" '.status == 200')" = 1 ] ||
  fail "the transferred call was sent more than once: $(cat "$receiver_dir/received.jsonl")"
transferred_upload_call="$recorded_call"
wait_for_delivery "$recorded_call" '.state == "delivered"'
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "the transferred recorded call left engine files on the volume"

# ── 2d. The bot stops the recording AFTER its cold transfer went through. Same flow as above on another number
# (+15550158), a fresh answering UAS on the extension's registered port (5140, the one `support` rings), but the bot, once the transfer has settled and its socket is closed, waits two seconds
# and posts /recording/stop on the same token, then tries a report on it. The token is narrowed to the stop
# until the call hangs up, so the stop is 200 and the report is the bare 404 a dead session gives. The control
# is the step above: the same call with no stop kept its phone part for the whole call.
stopped_after_transfer_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Recorded assistant that transfers then stops the recording",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550158"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "talk", position: {x: 400, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and hand them on to support if they ask.", max_secs: 60}},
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
  ]
}')")"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5140 -mi "$stack_address" -mp 6240 \
  -m 1 -timeout 120s)"
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 1 --stop-recording-after-transfer \
  --transfer '[{"destination": "support", "mode": "cold", "summary": "wants to change an order"}]')"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
stopped_after_call_id="e2e-recorded-bot-transfer-stop-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_transferred_uac.xml \
  -i "$stack_address" -p 5155 -mi "$stack_address" -mp 6268 \
  -s +15550158 -cid_str "$stopped_after_call_id" \
  -m 1 -timeout 120s -timeout_error "$stack_address:5060" >"$work/sipp-$stopped_after_call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$stopped_after_call_id.log" >&2
  docker logs "$phone_container" 2>&1 | tail -n 40 >&2
  docker logs "$bot_container" 2>&1 | tail -n 20 >&2
  docker rm --force "$phone_container" "$bot_container" >/dev/null 2>&1 || true
  bot_container=""
  fail "the call whose bot stops the recording after its transfer did not complete"
fi
phone_passed "$phone_container" "the extension a voice bot put a call through to before stopping its recording"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
timeout 60 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$stopped_after_call_id.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
seen="$(sed -n 's/^served: //p' "$work/bot-$stopped_after_call_id.log" | tail -n 1)"
jq -e '(.transfers | length) == 1 and .transfers[0].status == 200 and .transfers[0].body.outcome == "completed"
  and .recording_stops_after_transfer == [{"status": 200, "body": {"stopped": true}}]
  and .report_after_transfer.status == 404 and .report_after_transfer.body == null' <<<"$seen" >/dev/null ||
  fail "after its transfer the bot's stop was not 200 stopped, or a report on the token was not the bare 404: $seen"
record="$(call_record "$stopped_after_call_id")"
jq -e --arg flow "$stopped_after_transfer_flow" '.flow_id == $flow and .final_code == 200
  and .outcome == {outcome: "transferred", to: "support", mode: "cold"}
  and (.trace | any(.step == "note" and (.text // "") == "recording stopped at the bot'"'"'s request"))' \
  <<<"$record" >/dev/null || fail "the call whose bot stopped the recording after its transfer was kept as $record"
stopped_after_call="$(jq -r .id <<<"$record")"
parts="$(api_call GET "/calls/$stopped_after_call/recording")"
[ "$(jq length <<<"$parts")" = 2 ] ||
  fail "the bot's conversation and the phone's, stopped, must still be two parts, not $(jq length <<<"$parts"): $parts"
# The phone's part ended at the stop, so it is shorter than the same part of the call nobody stopped.
jq -e --argjson whole "$transferred_second_part_ms" '[.[].position] == [1, 2] and .[0].duration_ms > 500
  and .[1].duration_ms > 0 and (.[1].duration_ms + 800 < $whole)' <<<"$parts" >/dev/null ||
  fail "the phone's part was not cut short by the stop (the unstopped one lasted ${transferred_second_part_ms} ms): $parts"
# The positive control beside it: the unstopped transfer above carries no stop note.
jq -e '(.trace | any(.step == "note" and (.text // "") == "recording stopped at the bot'"'"'s request") | not)' \
  <<<"$(call_record "e2e-recorded-bot-transfer-$run@example.invalid")" >/dev/null ||
  fail "the transfer whose bot never stopped the recording has a stop note in its path"
wait_for_upload "$stopped_after_call" '.status == 200'
wait_for_delivery "$stopped_after_call" '.state == "delivered"'
api_call DELETE "/flows/$stopped_after_transfer_flow" >/dev/null || fail "the stop-after-transfer flow could not be removed"

# ── 3. A body signed with a key the receiver does not hold FAILS at the receiver, and a receiver that is down and
# then up still gets the call. Both through one resend of the transferred call (still delivered, its audio still
# kept), so no further call is needed. The receiver is first stopped and restarted holding another secret: it
# refuses the signature with a 400, which the console's list shows, and is not delivered (the control is the
# delivery above, to the receiver holding the right secret). Then it is stopped altogether: the upload is tried
# again at the (two second) first wait and the ones after it, refused by a connection that is not there. Then it
# is started with the right secret, and the next retry delivers the call with nobody doing anything.
stop_receiver
rm -f "$receiver_dir/received.jsonl"
start_receiver "a signing secret the PBX never made, so no signature of its verifies"
api_call POST "/recording-deliveries/$transferred_upload_call/resend" >/dev/null
wait_for_upload "$transferred_upload_call" '.signature_ok == false'
jq -e -s '[.[] | select(.call_id != null)] | all(.[]; .status == 400 and .bearer_ok and .signature_ok == false)' \
  "$receiver_dir/received.jsonl" >/dev/null ||
  fail "a body signed with another key was not refused at the receiver with a 400: $(cat "$receiver_dir/received.jsonl")"
wait_for_delivery "$transferred_upload_call" '.state == "due" and .last_status == 400 and .attempts >= 1'
stop_receiver
# Down: refused by the connection, so no status, and tried again more than once.
wait_for_delivery "$transferred_upload_call" '.state == "due" and .last_status == null and .attempts >= 3
  and (.last_error | type == "string")'
rm -f "$receiver_dir/received.jsonl"
start_receiver "$receiver_secret"
wait_for_delivery "$transferred_upload_call" '.state == "delivered" and .last_status == 200 and .last_error == null'
[ "$(received "$transferred_upload_call" '.status == 200 and .signature_ok')" = 1 ] ||
  fail "the call was not delivered once, signed, after the receiver came back: $(cat "$receiver_dir/received.jsonl")"
# Nothing waits or is given up, and the gauges say so.
[ "$(metric siphon_pbx_recording_uploads_dead)" = 0 ] ||
  fail "an upload is dead after all of that: $(metric siphon_pbx_recording_uploads_dead)"
[ "$(metric siphon_pbx_recording_uploads_due)" = 0 ] ||
  fail "an upload is still waiting after all of that: $(metric siphon_pbx_recording_uploads_due)"
stop_receiver
# Removing the organisation's receiver stops the calls after this from being queued for a receiver that is
# no longer there, and takes its secrets with it.
api_call DELETE /recording-delivery >/dev/null
api_call GET /recording-delivery | jq -e '.in_use == "none" and .own == null' >/dev/null ||
  fail "the organisation's receiver was not removed"
api_call DELETE "/calls/$recorded_call/recording" >/dev/null

fi
if step 3 "a SIPREC recording session: refused until the organisation switches it on and lists the source, then recorded as a stereo call and delivered like one"; then
cp "$here/siprec_src_uac.xml" "$work/scenarios/siprec_src_uac.xml"
cp "$here/siprec_src_refused_uac.xml" "$work/scenarios/siprec_src_refused_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/recording_receiver.py" "$work/scenarios/recording_receiver.py"
# The organisation's own receiver for this step, its signing secret shown once; the step before removed its own.
receiver_dir="$work/receiver-siprec"
receiver_token="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
siprec_receiver="$(api_call PUT /recording-delivery "$(jq -cn --arg url "http://$stack_address:$RECEIVER_PORT/in" \
  --arg token "$receiver_token" '{url: $url, token: $token}')")"
receiver_secret="$(jq -r .signing_secret <<<"$siprec_receiver")"
[ "${#receiver_secret}" = 64 ] || fail "the receiver for the SIPREC step was not set up: $siprec_receiver"
start_receiver "$receiver_secret"
# refused_siprec <domain> <call id> <code>: a recording session that is refused with <code> before it is answered,
# and leaves no call behind.
refused_siprec() {
  local domain="$1" call_id="$2" refusal="$3"
  if ! docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$sipp_image" \
    -sf /scenarios/siprec_src_refused_uac.xml -key domain "$domain" \
    -i "$stack_address" -p 5160 -mi "$stack_address" -mp 6280 -cid_str "$call_id" \
    -trace_logs -log_file "/out/sipp-$call_id.log" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-run-$call_id.log" 2>&1; then
    tail -n 30 "$work/sipp-run-$call_id.log" >&2
    fail "the SIPREC session $call_id was not refused before it was answered"
  fi
  grep -q "refused with $refusal" "$work/sipp-$call_id.log" ||
    fail "the SIPREC session $call_id was refused, but not with $refusal: $(cat "$work/sipp-$call_id.log")"
  [ -z "$(api_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')" ] ||
    fail "the refused SIPREC session $call_id was kept as a call"
}
refused_before="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_refused"}')"
# ── 1. Off, as every organisation starts: refused 403, though the domain is the organisation's.
operator_call GET "/operator/organisations/$organisation/siprec" | jq -e '.enabled == false and .sources == []' \
  >/dev/null || fail "an organisation does not start with SIPREC off and no networks listed"
refused_siprec office.test "e2e-siprec-off-$run@example.invalid" 403
# ── 2. On, but listing only a network the client is not in: refused 403.
operator_call PUT "/operator/organisations/$organisation/siprec" \
  '{"enabled": true, "sources": [{"network": "192.0.2.0/24", "note": "another recorder"}]}' >/dev/null
refused_siprec office.test "e2e-siprec-unlisted-$run@example.invalid" 403
# ── 3. The client's own address listed, but the session sent to a domain no organisation has: refused 404.
operator_call PUT "/operator/organisations/$organisation/siprec" "$(jq -cn --arg network "$stack_address/32" \
  '{enabled: true, sources: [{network: $network, note: "the e2e recorder"}]}')" | jq -e --arg network "$stack_address/32" \
  '.enabled and (.sources | map(.network) == [$network])' >/dev/null ||
  fail "the organisation's SIPREC networks were not set"
refused_siprec nobody.test "e2e-siprec-nobody-$run@example.invalid" 404
refused_after="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_refused"}')"
[ "$((refused_after - ${refused_before:-0}))" = 3 ] ||
  fail "three refused SIPREC sessions are counted as $((refused_after - ${refused_before:-0}))"
# ── 4. THE CONTROL for every refusal above: the same session, to the organisation's domain, from the listed
# address, is taken, recorded and kept.
recorded_before="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_recorded"}')"
call_id="e2e-siprec-$run@example.invalid"
if ! docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/siprec_src_uac.xml -key domain office.test \
  -i "$stack_address" -p 5161 -mi "$stack_address" -mp 6282 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "the SIPREC session from the listed address was not answered as a recording server answers"
fi
record="$(call_record "$call_id")"
jq -e '.origin == "siprec" and .outcome == {outcome: "siprec_recorded"} and .final_code == 200
  and .flow_id == null and .direction == null
  and .caller_number == "+15550100001" and .caller_name == "Alice" and .dialled_number == "+15550100002"
  and (.siprec.participants | map(.name) == ["Alice", "Bob"])' <<<"$record" >/dev/null ||
  fail "the SIPREC session was kept as $record"
siprec_call="$(jq -r .id <<<"$record")"
parts="$(api_call GET "/calls/$siprec_call/recording")"
jq -e 'length == 1 and .[0].position == 1 and .[0].format == "ogg_opus" and .[0].channels == 2
  and .[0].duration_ms > 1000' <<<"$parts" >/dev/null ||
  fail "the SIPREC session is not one stereo Ogg Opus part of some length: $parts"
api_call GET "/recordings?source=siprec" | jq -e --arg call "$siprec_call" \
  'any(.recordings[]; .call.id == $call and .call.direction == null and .source == "siprec")' >/dev/null ||
  fail "the SIPREC session is not listed among the organisation's recordings from another PBX"
api_call GET "/calls/$siprec_call/recording/1" >"$work/siprec-part-1.opus"
# The client sends audio on the first stream only, so one side of the stereo part carries sound.
assert_recorded_part "$work/siprec-part-1.opus" "$(jq -r '.[0].duration_ms' <<<"$parts")" 2 some
wait_for_upload "$siprec_call" '.status == 200'
upload="$(jq -s -c --arg call "$siprec_call" '[.[] | select(.call_id == $call and .status == 200)] | .[0]' \
  "$receiver_dir/received.jsonl")"
jq -e '.bearer_ok and .timestamp_ok and .signature_ok and ([.parts[].name] == ["metadata", "audio_1"])' \
  <<<"$upload" >/dev/null || fail "the SIPREC session's upload is not signed and laid out as a recorded call's: $upload"
jq -e '.metadata | .source == "siprec" and .direction == null and .outcome.detail == "siprec_recorded"
  and .caller.number == "+15550100001" and .called.number == "+15550100002"
  and .siprec.session_id == "ZTJlLXNpcHJlYy1zZXNzaW9u"
  and (.siprec.participants | map([.name, .side]) == [["Alice", "left"], ["Bob", "right"]])
  and (.recordings | length == 1) and .recordings[0].channels == 2 and .complete == true' <<<"$upload" >/dev/null ||
  fail "the SIPREC session's upload does not say what it is and who took part: $upload"
cmp -s "$work/siprec-part-1.opus" "$receiver_dir/$siprec_call-audio_1.opus" ||
  fail "the audio the receiver was sent for the SIPREC session is not the part the PBX stores"
recorded_after="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_recorded"}')"
[ "$((recorded_after - ${recorded_before:-0}))" = 1 ] ||
  fail "the recorded SIPREC session is counted as $((recorded_after - ${recorded_before:-0}))"
# Nothing of the session is left on the volume: its file is imported and its directory gone, and siphon-sip wrote
# no metadata file of its own there (srs.backend: none).
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -name "siprec-*" -print)" && test -z "$(find /recordings -name metadata.json -print)"' ||
  fail "the SIPREC session left files on the recordings volume"
# Put back: SIPREC off, no networks, no receiver.
operator_call PUT "/operator/organisations/$organisation/siprec" '{"enabled": false, "sources": []}' >/dev/null
stop_receiver
api_call DELETE /recording-delivery >/dev/null
api_call DELETE "/calls/$siprec_call/recording" >/dev/null
fi

if step 3 "SIPREC by participant number: a session to the PBX's address is taken for each organisation that owns a participant's number and lists the source, and refused 404 or 403 when none does"; then
# **What is proven on the wire.** A recording client that sends to the PBX's own address (`sip:<address>;user=phone`,
# no user part, no organisation's domain) is attributed by the numbers its participants carry. The organisation
# that owns one and lists the client's address takes the session, its call names the number that selected it, and
# it has a stored copy of the audio; two organisations that both list the address each get a call and a copy of
# the same recording from one session and one 200. A number nobody owns is 404, and a number whose organisation
# does not list the address is 403, each beside the same session taken. The metadata part of the first session
# carries RFC 7865's own content type, `application/rs-metadata`, which needs siphon-sip 1.22.2.
cp "$here/siprec_src_numbers_uac.xml" "$work/scenarios/siprec_src_numbers_uac.xml"
cp "$here/siprec_src_numbers_refused_uac.xml" "$work/scenarios/siprec_src_numbers_refused_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
numbers_domain_org="siprec-numbers.test"
numbers_org="$(operator_call POST /operator/organisations \
  '{"name": "Numbers Office", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}' | jq -r .id)"
[ -n "$numbers_org" ] && [ "$numbers_org" != null ] || fail "the second organisation of the SIPREC numbers step was not created"
operator_call POST "/operator/organisations/$numbers_org/hostnames" "$(jq -cn --arg host "$numbers_domain_org" '{hostname: $host}')" >/dev/null
numbers_cookies="$work/siprec-numbers-cookies"
numbers_call() { request "$numbers_domain_org" "$numbers_cookies" "$@"; }
numbers_link="$(operator_call POST "/operator/organisations/$numbers_org/invite" '{"email": "numbers@example.com"}' | jq -r .link)"
numbers_call POST /setup "$(jq -cn --arg invite "${numbers_link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Numbers Office", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Jo Numbers", password: "correct horse battery staple"}, extensions: null}}')" \
  >/dev/null || fail "the second organisation's administrator of the SIPREC numbers step could not be set up"
# The first organisation owns one number, the second a block, and the participant of the second is inside it.
office_number="+15550177101"
numbers_block_from="+15550177200"
numbers_block_to="+15550177299"
numbers_inside="+15550177250"
nobody_number="+15550177999"
operator_call POST "/operator/organisations/$organisation/owned-numbers" "$(jq -cn --arg from "$office_number" '{from: $from}')" >/dev/null ||
  fail "the first organisation's number was not added"
operator_call POST "/operator/organisations/$numbers_org/owned-numbers" \
  "$(jq -cn --arg from "$numbers_block_from" --arg to "$numbers_block_to" '{from: $from, to: $to}')" >/dev/null ||
  fail "the second organisation's block was not added"
siprec_listing() { # <organisation> <network>: SIPREC on, listing only <network>
  operator_call PUT "/operator/organisations/$1/siprec" "$(jq -cn --arg network "$2" \
    '{enabled: true, sources: [{network: $network, note: "the e2e recorder"}]}')" >/dev/null ||
    fail "the SIPREC networks of $1 were not set"
}
siprec_listing "$organisation" "$stack_address/32"
siprec_listing "$numbers_org" "$stack_address/32"
# numbers_session <call id> <request uri> <metadata type> <alice> <bob>: a recording session that is taken.
numbers_session() {
  if ! docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf /scenarios/siprec_src_numbers_uac.xml -key ruri "$2" -key metadata_type "$3" -key alice "$4" -key bob "$5" \
    -i "$stack_address" -p 5162 -mi "$stack_address" -mp 6284 -cid_str "$1" \
    -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$1.log" 2>&1; then
    tail -n 40 "$work/sipp-$1.log" >&2
    fail "the SIPREC session $1 was not answered as a recording server answers"
  fi
}
# numbers_refused <call id> <alice> <bob> <code>: a session to the PBX's address that is refused with <code>.
numbers_refused() {
  if ! docker run --rm $(sipp_network) --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$sipp_image" \
    -sf /scenarios/siprec_src_numbers_refused_uac.xml -key ruri "sip:$stack_address;user=phone" -key alice "$2" -key bob "$3" \
    -i "$stack_address" -p 5163 -mi "$stack_address" -mp 6286 -cid_str "$1" \
    -trace_logs -log_file "/out/sipp-$1.log" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-run-$1.log" 2>&1; then
    tail -n 30 "$work/sipp-run-$1.log" >&2
    fail "the SIPREC session $1 was not refused before it was answered"
  fi
  grep -q "refused with $4" "$work/sipp-$1.log" ||
    fail "the SIPREC session $1 was refused, but not with $4: $(cat "$work/sipp-$1.log")"
  [ -z "$(api_call GET "/calls?call_id=$(uri_encoded "$1")" | jq -c '.[0] // empty')" ] &&
    [ -z "$(numbers_call GET "/calls?call_id=$(uri_encoded "$1")" | jq -c '.[0] // empty')" ] ||
    fail "the refused SIPREC session $1 was kept as a call"
}
# stored_copy <label> <who: api_call | numbers_call> <call id>: the call's one stereo part, written to
# $work/siprec-<label>.opus after it is checked to carry sound on one side.
stored_copy() {
  local parts
  parts="$("$2" GET "/calls/$3/recording")"
  jq -e 'length == 1 and .[0].position == 1 and .[0].format == "ogg_opus" and .[0].channels == 2
    and .[0].duration_ms > 1000' <<<"$parts" >/dev/null ||
    fail "the SIPREC session $1 is not one stereo Ogg Opus part of some length: $parts"
  "$2" GET "/calls/$3/recording/1" >"$work/siprec-$1.opus"
  assert_recorded_part "$work/siprec-$1.opus" "$(jq -r '.[0].duration_ms' <<<"$parts")" 2 some
}
# ── (a) To the organisation's domain, with RFC 7865's own content type: taken for that organisation alone, and
# the session's participants are another organisation's numbers, which must not matter.
call_id="e2e-siprec-plain-type-$run@example.invalid"
numbers_session "$call_id" "sip:recorder@office.test" "application/rs-metadata" "$numbers_inside" "$nobody_number"
record="$(call_record "$call_id")"
jq -e '.origin == "siprec" and .outcome == {outcome: "siprec_recorded"} and .siprec_selected_by == null
  and .caller_number == "+15550177250"' <<<"$record" >/dev/null ||
  fail "the session to the domain, sent with application/rs-metadata, was kept as $record"
domain_call="$(jq -r .id <<<"$record")"
stored_copy domain api_call "$domain_call"
[ -z "$(numbers_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')" ] ||
  fail "a session sent to one organisation's domain was kept for the organisation that owns a participant's number"
# ── (b) To the PBX's address, one participant of the first organisation: taken for it, and it says which number.
call_id="e2e-siprec-address-one-$run@example.invalid"
numbers_session "$call_id" "sip:$stack_address;user=phone" "application/rs-metadata+xml" "$office_number" "$nobody_number"
record="$(call_record "$call_id")"
jq -e --arg number "$office_number" '.origin == "siprec" and .outcome == {outcome: "siprec_recorded"}
  and .siprec_selected_by == $number and .caller_number == $number' <<<"$record" >/dev/null ||
  fail "the session to the address was kept as $record"
one_call="$(jq -r .id <<<"$record")"
stored_copy one api_call "$one_call"
[ -z "$(numbers_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')" ] ||
  fail "a session whose only owned number is the first organisation's was kept for the second as well"
# ── (c) To the PBX's address, a participant of each: one session, one 200, a call and a copy for both.
call_id="e2e-siprec-address-two-$run@example.invalid"
numbers_session "$call_id" "sip:$stack_address;user=phone" "application/rs-metadata+xml" "$office_number" "$numbers_inside"
record="$(call_record "$call_id")"
jq -e --arg number "$office_number" '.origin == "siprec" and .siprec_selected_by == $number' <<<"$record" >/dev/null ||
  fail "the first organisation's call of the shared session was kept as $record"
first_call="$(jq -r .id <<<"$record")"
for _ in $(seq 20); do
  second_record="$(numbers_call GET "/calls?call_id=$(uri_encoded "$call_id")" | jq -c '.[0] // empty')"
  [ -n "$second_record" ] && break
  sleep 0.5
done
[ -n "${second_record:-}" ] || fail "the second organisation has no call of the session both own a number of"
jq -e --arg number "$numbers_inside" '.origin == "siprec" and .outcome == {outcome: "siprec_recorded"}
  and .siprec_selected_by == $number' <<<"$second_record" >/dev/null ||
  fail "the second organisation's call of the shared session was kept as $second_record"
second_call="$(jq -r .id <<<"$second_record")"
[ "$first_call" != "$second_call" ] || fail "the two organisations share one call row"
stored_copy shared-first api_call "$first_call"
stored_copy shared-second numbers_call "$second_call"
cmp -s "$work/siprec-shared-first.opus" "$work/siprec-shared-second.opus" ||
  fail "the two organisations were not given the same recording"
# ── (d) Refusals, each beside the same kind of session taken above. No participant's number is any organisation's:
# 404. A number that belongs to an organisation that does not list the address: 403.
refused_before="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_refused"}')"
numbers_refused "e2e-siprec-nobody-number-$run@example.invalid" "$nobody_number" "+15550177998" 404
siprec_listing "$organisation" "192.0.2.0/24"
numbers_refused "e2e-siprec-unlisted-number-$run@example.invalid" "$office_number" "$nobody_number" 403
siprec_listing "$organisation" "$stack_address/32"
refused_after="$(metric 'siphon_pbx_calls_ended_total{outcome="siprec_refused"}')"
[ "$((refused_after - ${refused_before:-0}))" = 2 ] ||
  fail "two refused SIPREC sessions are counted as $((refused_after - ${refused_before:-0}))"
# The same session as the 403 above, now that the organisation lists the address again, is taken.
call_id="e2e-siprec-listed-again-$run@example.invalid"
numbers_session "$call_id" "sip:$stack_address;user=phone" "application/rs-metadata+xml" "$office_number" "$nobody_number"
call_record "$call_id" | jq -e --arg number "$office_number" '.siprec_selected_by == $number' >/dev/null ||
  fail "the session refused for an unlisted address was not taken once the address was listed again"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -name "siprec-*" -print)"' ||
  fail "the SIPREC sessions left files on the recordings volume"
# Put back: SIPREC off for both, and the recordings gone.
operator_call PUT "/operator/organisations/$organisation/siprec" '{"enabled": false, "sources": []}' >/dev/null
operator_call PUT "/operator/organisations/$numbers_org/siprec" '{"enabled": false, "sources": []}' >/dev/null
for kept in "$domain_call" "$one_call" "$first_call"; do
  api_call DELETE "/calls/$kept/recording" >/dev/null
done
numbers_call DELETE "/calls/$second_call/recording" >/dev/null
fi

if step 3 "a call placed through the API: through a digest trunk the outbound flow names, handed to a bot that speaks first, and a busy number recorded busy"; then
# **An organisation's own backend asks the PBX to place a call**, with an API token that may, and the PBX
# places it itself: the bot it is handed to holds no control-plane access of its own. What is proven on the
# wire, rather than in a log: the call left by the trunk the organisation's outbound flow names, it answered
# that trunk's digest challenge with the trunk's own credential, it presented the number the flow chose and
# not one the program could have, the bot heard the called party and spoke to them, and the history keeps the
# call with its token and its trunk. Then the same request to a number that is busy, which is recorded busy
# and called no second time.
# The carriers' scenarios go in the directory they write into, not the read-only /scenarios: SIPp writes a
# scenario's message trace beside the scenario file, and one it cannot create makes it exit before it
# answers anything. The audio it plays is read from /scenarios as for every other carrier.
cp "$here/carrier_busy_uas.xml" "$work/carrier/carrier_busy_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
originate_password="a carrier secret only the database holds"
sed -e "s#CARRIER_PASSWORD#$originate_password#" "$here/carrier_challenges_uas.xml" \
  >"$work/carrier/carrier_challenges_uas.xml"
configure_stub_bots
asked_gateways="$(logged siphon-sip "admin: gateway source refreshed")"
originate_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" \
  --arg password "$originate_password" '{
  name: "Carrier that challenges",
  direction: "outbound",
  host: $host,
  port: 5093,
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  password: $password,
  realm: "carrier.example",
  registers: false,
  source_networks: []
}')" | jq -r .id)"
[ -n "$originate_trunk" ] && [ "$originate_trunk" != null ] || fail "the digest trunk was not created"
# The credential reaches siphon-sip as the gateway's, over the provisioning route: never on the control rail.
wait_for_logged siphon-sip "admin: gateway source refreshed" $((asked_gateways + 1))
originate_flow="$(publish_flow "$(jq -cn --arg trunk "$originate_trunk" '{
  name: "Calls going out for the backend",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "fixed", number: "+15550119"}, ring_secs: 20}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$originate_flow" '{flow_id: $flow}')" >/dev/null
originate_token="$(api_call POST /tokens '{"name": "Backend", "scopes": ["calls:originate"]}' | jq -r .token)"
[ -n "$originate_token" ] && [ "$originate_token" != null ] || fail "no token that may place calls was issued"

# place_through_the_api <number> <destination json>: the request a backend sends, printing the status and the
# body on two lines. No cookie and no X-Requested-With: what vouches for it is the token alone.
place_through_the_api() {
  curl --silent --show-error --resolve "office.test:$port:$stack_address" \
    --header "authorization: Bearer $originate_token" --header "content-type: application/json" \
    --data "$(jq -cn --arg to "$1" --argjson destination "$2" '{to: $to, destination: $destination}')" \
    --write-out '\n%{http_code}' "http://office.test:$port/api/v1/calls"
}

# placed_call_ended <call id>: polls what the token is told about its call until the call is over, and prints
# it. Through the token's own route, which is what the backend that asked reads.
placed_call_ended() {
  local reply
  for _ in $(seq 90); do
    reply="$(curl --silent --show-error --resolve "office.test:$port:$stack_address" \
      --header "authorization: Bearer $originate_token" \
      "http://office.test:$port/api/v1/calls/$1")"
    if jq -e '.state == "ended"' <<<"$reply" >/dev/null 2>&1; then
      printf '%s' "$reply"
      return 0
    fi
    sleep 1
  done
  fail "the call placed through the API never ended: $reply"
}

rm -f "$work"/carrier/carrier_challenges_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_challenges_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 180s -trace_msg)"
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
engine_lines_before="$(engine_log | wc -l)"
placed="$(place_through_the_api +15550130 "$(jq -cn --arg bot "$bot_id" \
  '{voice_bot: $bot, instructions: "Remind them of their appointment tomorrow."}')")"
[ "$(tail -n 1 <<<"$placed")" = 202 ] || fail "the call was not accepted: $placed"
placed_id="$(head -n 1 <<<"$placed" | jq -r .id)"
record="$(placed_call_ended "$placed_id")"
timeout 30 docker wait "$bot_container" >/dev/null 2>&1 || true
seen="$(docker logs "$bot_container" 2>&1 | sed -n 's/^served: //p' | tail -n 1)"
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
received="$(cat "$work"/carrier/carrier_challenges_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"

# **The trunk and its credential.** The carrier listens only on the port this trunk names, and it answered 200
# only after verifying the digest against the password the trunk was given; a missing or wrong one is answered
# 403, which it never sent.
grep -qE "^INVITE sip:\+15550130@${stack_address//./\\.}(:5093)? SIP/2\.0\$" <<<"$received" ||
  fail "the placed call did not reach the trunk's carrier as a call to the number: $received"
grep -qE '^Authorization: Digest .*username="office-pbx"' <<<"$received" ||
  fail "the placed call did not answer the carrier's challenge with the trunk's credential: $received"
grep -q '^SIP/2.0 403' <<<"$received" && fail "the carrier refused the placed call's credential: $received"
grep -q '^SIP/2.0 200 OK' <<<"$received" || fail "the carrier never took the placed call: $received"
# **The number shown is the outbound flow's**, which the request could not have named: a `from` in it is
# refused outright.
grep -qE '^From: .*<sip:\+15550119@' <<<"$received" ||
  fail "the placed call did not present the number its outbound flow chose: $received"

# **The bot.** It read the brief the token's request set, and the media path carried audio both ways: the
# called party's voice reached it, and its own reached the engine from its first frame, which is the bot
# speaking first — the stub sends its tone as soon as the socket opens, before it has heard anything.
[ -n "$seen" ] || fail "the stub bot said nothing about the call it served"
jq -e '.brief_status == 200 and .report_status == 204
  and (.brief.instructions | contains("appointment tomorrow"))
  and .brief.options == []' <<<"$seen" >/dev/null || fail "the bot's view of the placed call was $seen"
jq -e '.audio_frames_in > 25 and .audio_frames_out > 25' <<<"$seen" >/dev/null ||
  fail "the bot's socket carried no audio on the placed call: $seen"

# **The record**, read through the token's own route: placed through the API, by that token, through that
# trunk, routed by that outbound flow, and answered.
jq -e --arg trunk "$originate_trunk" --arg flow "$originate_flow" --arg id "$placed_id" \
  '.id == $id and .origin == "api" and .api_token.name == "Backend" and .trunk_id == $trunk
   and .flow_id == $flow and .final_code == 200 and .dialled_number == "+15550130"
   and .outcome.outcome == "dialled_out" and .answered_at != null' <<<"$record" >/dev/null ||
  fail "the placed call was kept as $record"
# And the audit log names the token as the one that asked, beside the account that issued it, the way an
# operator token's changes are recorded.
api_call GET "/audit?limit=20" | jq -e 'any(.[]; .action == "call.originated" and .token == "Backend"
  and .actor_kind == "user")' >/dev/null || fail "the placed call was not audited against its token"
printf '   (the bot heard %s frames and spoke %s; the call left by the digest trunk and ended %s)\n' \
  "$(jq -r '.audio_frames_in' <<<"$seen")" "$(jq -r '.audio_frames_out' <<<"$seen")" \
  "$(jq -r '.outcome.outcome' <<<"$record")"

# **Busy.** The same request to a number whose called party is busy: recorded busy with its code, and the
# number is called once, not again through another trunk.
rm -f "$work"/carrier/carrier_busy_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_busy_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 120s -trace_msg)"
placed="$(place_through_the_api +15550131 "$(jq -cn --arg bot "$bot_id" '{voice_bot: $bot}')")"
[ "$(tail -n 1 <<<"$placed")" = 202 ] || fail "the call to a busy number was not accepted: $placed"
busy_record="$(placed_call_ended "$(head -n 1 <<<"$placed" | jq -r .id)")"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
jq -e '.origin == "api" and .final_code == 486 and .outcome.outcome == "relayed"
  and .outcome.code == 486' <<<"$busy_record" >/dev/null ||
  fail "the call to a busy number was kept as $busy_record"
# What siphon-sip said on the end of the call is kept too: the busy refusal's own status, and no answer time
# for a number that never picked up.
jq -e '.hangup_sip_code == 486 and (.hangup_reason | type == "string") and .answered_at == null' \
  <<<"$busy_record" >/dev/null || fail "the busy call did not keep the status it ended with: $busy_record"
invites="$(cat "$work"/carrier/carrier_busy_uas_*_messages.log 2>/dev/null | tr -d '\r' |
  grep -c '^INVITE sip:+15550131' || true)"
[ "$invites" = 1 ] || fail "the busy number was called $invites times, not once"

# The organisation's own outbound flow goes back to the one the rest of this run published.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
fi
if step 3 "a voice bot places a call back while it holds a call: it rings the destination, the same bot serves it, the first call is untouched, and a destination or number not allowed is refused"; then
# **A bot asks for a new call; the organisation decides, and the PBX places it.** The stub bot, serving a caller's
# call, posts `POST /voice/sessions/{token}/originate` (its own session route, authenticated by its secret like a
# report) for a destination the organisation lists with the mode `cold`, for one that lists only `warm` and
# `refer`, and for a number while "any number" is off. What is proven on the wire and in the stub's own summary
# of what it was answered, never in a log: the callback left by the trunk the outbound flow names (the digest
# carrier of the step above, which answers it), the same bot was dialled for it on a session of its own and
# spoke to the called party, the caller's own call stayed up beside it and ended only when its bot finished, and
# the history keeps both, the new one naming the call that asked.
[ -n "${originate_trunk:-}" ] && [ -n "${originate_flow:-}" ] ||
  fail "the call placed through the API step above did not leave the digest trunk and its outbound flow"
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/invite_voice_bot_uac.xml" "$work/scenarios/invite_voice_bot_uac.xml"
sed -e "s#CARRIER_PASSWORD#$originate_password#" "$here/carrier_challenges_uas.xml" \
  >"$work/carrier/carrier_challenges_uas.xml"
configure_stub_bots
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$originate_flow" '{flow_id: $flow}')" >/dev/null
# `callback` lists cold, which is what lets a bot ring it; `lobby` lists only the ways a caller is handed on, so a
# bot may not ring it back; "any number" is off, so a bot may not name one.
api_call PUT /settings/transfer-destinations '{
  "destinations": [
    {"name": "callback", "description": "The person who asked to be called back",
     "target": {"number": "+15550130"}, "modes": ["cold"]},
    {"name": "lobby", "description": "The front desk line",
     "target": {"number": "+15550131"}, "modes": ["warm", "refer"]}
  ],
  "allow_any_number": false}' |
  jq -e '.allow_any_number == false and (.destinations | length) == 2' >/dev/null ||
  fail "the organisation's destinations for a call back were not set"
callback_flow="$(publish_flow "$(jq -cn --arg bot "$bot_id" '{
  name: "Bot that calls back",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550156"]}},
    {id: "talk", position: {x: 200, y: 0}, block: {type: "voice_bot", bot: $bot,
      instructions: "Help the caller, and call someone back if they ask.", max_secs: 60}},
    {id: "done", position: {x: 400, y: 0}, block: {type: "hang_up"}},
    {id: "no-bot", position: {x: 400, y: 100}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "talk"},
    {from: "talk", port: "completed", to: "done"},
    {from: "talk", port: "unavailable", to: "no-bot"}
  ]
}')")"

rm -f "$work"/carrier/carrier_challenges_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_challenges_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 180s -trace_msg)"
# Two connections to this one bot: the caller's, which asks, and the call it asked for.
bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$bot_secret" \
  --finish --listen-secs 2 --linger-secs 1 --calls 2 --originate-hold-secs 10 \
  --originate '[{"destination": "callback", "instructions": "Call them back about the order."},
    {"destination": "lobby", "instructions": "Not allowed."},
    {"number": "+15550133", "instructions": "Not allowed either."}]')"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || fail "the stub bot did not start listening"
call_id="e2e-bot-callback-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5310 -mi "$stack_address" -mp 6310 \
  -s +15550156 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$bot_container" 2>&1 | tail -n 30 >&2
  docker rm --force "$bot_container" "$carrier_container" >/dev/null 2>&1 || true
  fail "the call a voice bot asked for a call back on was not carried to its end by the bot"
fi
timeout 60 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$call_id.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
received="$(cat "$work"/carrier/carrier_challenges_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
served="$(sed -n 's/^served: //p' "$work/bot-$call_id.log")"
[ "$(wc -l <<<"$served")" = 2 ] || {
  cat "$work/bot-$call_id.log" >&2
  fail "the stub bot served $(wc -l <<<"$served") calls, not the caller's and the call back"
}
asking="$(jq -c 'select(.originates != null)' <<<"$served")"
called_back="$(jq -c 'select(.originates == null)' <<<"$served")"
[ -n "$asking" ] && [ -n "$called_back" ] || fail "one of the two calls asked and the other did not: $served"

# **What the bot was answered.** The listed destination placed (`202` and the new call's id); the one that does
# not list `cold` and the number while any number is off, each `403` with its reason. The refusals are the
# positive control's partners: the same route and the same bot, one request to the next.
placed_id="$(jq -r '.originates[0].body.placed' <<<"$asking")"
jq -e '.originates | (map(.status) == [202, 403, 403])
  and (.[0].body.placed | test("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"))
  and .[1].body.refused == "mode_not_allowed" and .[2].body.refused == "any_number_not_allowed"' \
  <<<"$asking" >/dev/null || fail "the bot was not answered as a call back is: $asking"

# **The first call was untouched**: its caller's scenario ended only on the BYE the PBX sends once the bot
# reported (the step passed above), the bot heard the caller before and after asking, and the record says the
# bot's own report ended it.
jq -e '.brief_status == 200 and .report_status == 204 and .audio_frames_in > 25
  and .audio_frames_in_after_originate > 5 and .audio_frames_out > 25' <<<"$asking" >/dev/null ||
  fail "the call the bot asked from was disturbed by asking: $asking"
record="$(call_record "$call_id")"
jq -e --arg flow "$callback_flow" '.flow_id == $flow and .final_code == 200
  and (.trace | any(.node == "talk" and .step == "left" and .port == "completed"))
  and (.voice_bots | length == 1)' <<<"$record" >/dev/null ||
  fail "the call the bot asked from was kept as $record"

# **The call it asked for**: the carrier was rung at the destination's own number, which the bot never saw, by
# the trunk's credential, presenting the outbound flow's number; and no carrier was rung for the two refusals.
grep -qE "^INVITE sip:\+15550130@${stack_address//./\\.}(:5093)? SIP/2\.0\$" <<<"$received" ||
  fail "the call back did not reach the trunk's carrier as a call to the destination's number: $received"
grep -qE '^Authorization: Digest .*username="office-pbx"' <<<"$received" ||
  fail "the call back did not answer the carrier's challenge with the trunk's credential: $received"
grep -qE '^From: .*<sip:\+15550119@' <<<"$received" ||
  fail "the call back did not present the number its outbound flow chose: $received"
grep -q '^SIP/2.0 200 OK' <<<"$received" || fail "the carrier never took the call back: $received"
[ "$(grep -cE '^INVITE sip:\+1555013[13]@' <<<"$received" || true)" = 0 ] ||
  fail "a call was placed for a request the organisation does not allow: $received"
# Served by the same bot, on a session of its own, with the words the asking bot gave, and spoken to.
jq -e '.brief_status == 200 and .report_status == 204 and .brief.kind == "call"
  and (.brief.instructions | contains("Call them back about the order"))
  and .audio_frames_in > 25 and .audio_frames_out > 25' <<<"$called_back" >/dev/null ||
  fail "the bot's view of the call back was $called_back"
[ "$(jq -r '.target' <<<"$called_back" | grep -o 'session=[0-9a-f.]*')" != \
  "$(jq -r '.target' <<<"$asking" | grep -o 'session=[0-9a-f.]*')" ] ||
  fail "the call back was served on the session of the call that asked"

# **The history shows both**, the new one filed under the id the bot was answered with, as placed by a voice
# bot, and naming the call that asked; it ended answered, and the bot's finish hung it up.
asking_sip_call_id="$(jq -r .sip_call_id <<<"$record")"
callback_record=""
for _ in $(seq 40); do
  callback_record="$(api_call GET "/calls?limit=100" |
    jq -c --arg id "$placed_id" '[.[] | select(.id == $id)] | .[0] // empty')"
  [ -n "$callback_record" ] && break
  sleep 1
done
[ -n "$callback_record" ] || fail "the call back is not in the call history under the id the bot was given"
jq -e --arg sip "$asking_sip_call_id" --arg trunk "$originate_trunk" '.origin == "api"
  and .api_token.name == "voice bot on call \($sip)" and .api_token.id == null
  and .trunk_id == $trunk and .final_code == 200 and .dialled_number == "+15550130"
  and .outcome.outcome == "dialled_out"
  and (.trace | any(.step == "note" and (.text | contains("the voice bot on call \($sip) asked"))))' \
  <<<"$callback_record" >/dev/null || fail "the call back was kept as $callback_record"
# And the organisation's audit log: the bot as the actor, once placed and twice refused, naming the call.
api_call GET "/audit?limit=30" | jq -e --arg sip "$asking_sip_call_id" '
  [.[] | select(.actor_kind == "voice_bot")] as $bot
  | ($bot | map(select(.action == "call.originated" and (.subject | contains($sip)))) | length) == 1
  and ($bot | map(select(.action == "call.originate_refused" and (.subject | contains($sip)))) | length) == 2
  and ($bot | all(.[]; (.subject | contains("15550130") | not)))' >/dev/null ||
  fail "the bot's requests for a call were not audited as the bot's"
printf '   (the bot placed %s through the trunk and was refused twice; the first call ran on to its own end)\n' \
  "$placed_id"

# Put back: the outbound flow the rest of this run published, and no destinations.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
api_call PUT /settings/transfer-destinations '{"destinations": [], "allow_any_number": false}' >/dev/null
fi
if step 3 "a bot on a call placed through the API transfers it: cold to an extension by name with the phone answering, left with the bot when nobody answers, and a call back asked for from it"; then
# **A call the PBX placed gets the bot's actions a call that rang in does**, because it is driven by the same
# machinery once the called party answers. The organisation decides what the bot may do and the bot only
# names it: the same destinations, modes and limits, the same rows in the call history and the audit log. What
# is proven on the wire and in the stub's own summary of what it was answered: the extension's phone was rung
# and answered, the called party was re-anchored onto it (the carrier is re-INVITEd, which a transfer that did
# not happen to its media would not do) and the audio crossed the relay; and when nobody answers the phone the
# call stays with the bot and its own finish hangs it up.
[ -n "${originate_trunk:-}" ] && [ -n "${originate_flow:-}" ] && declare -F place_through_the_api >/dev/null &&
  declare -F transfer_bot_saw >/dev/null && declare -F engine_legs_since >/dev/null ||
  fail "the steps above did not leave the digest trunk, its outbound flow and the transfer helpers"
cp "$here/stub_bot.py" "$work/scenarios/stub_bot.py"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
cp "$here/phone_rings_on_uas.xml" "$work/scenarios/phone_rings_on_uas.xml"
sed -e "s#CARRIER_PASSWORD#$originate_password#" "$here/carrier_challenges_uas.xml" \
  >"$work/carrier/carrier_challenges_uas.xml"
sed -e "s#CARRIER_PASSWORD#$originate_password#" "$here/carrier_challenges_transferred_uas.xml" \
  >"$work/carrier/carrier_challenges_transferred_uas.xml"
configure_stub_bots
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$originate_flow" '{flow_id: $flow}')" >/dev/null
# One extension, derived as the transfer steps derive theirs: the suite's numbering moves and the earlier
# phones hold bindings other steps reuse.
placed_desk="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$placed_desk" ] || fail "no numeric extension to derive the transfer destination of a placed call from"
api_call POST /extensions "$(jq -cn --arg number "$placed_desk" \
  '{number: $number, name: "Support desk", voicemail: false}')" >/dev/null
placed_desk_password="$(api_call POST "/extensions/$placed_desk/credential" | jq -r .password)"
register_phone office.test "$placed_desk" "$placed_desk_password" 30s 5142 || {
  tail -n 40 "$work/sipp-register-$placed_desk-5142.log" >&2
  fail "the destination of a placed call's transfer did not register"
}
registered=""
for _ in $(seq 40); do
  registered="$(api_call GET /extensions/registrations |
    jq -r --arg desk "$placed_desk" '[.[] | select(.number == $desk and (.contacts | length) >= 1)] | length')"
  [ "$registered" = 1 ] && break
  sleep 0.5
done
[ "$registered" = 1 ] || fail "the destination of a placed call's transfer did not reach siphon-pbx as registered"
# `support` lists cold, which is what lets a bot ring it; `lobby` lists only the ways a caller is handed on, so a
# bot may not ring it back; `callback` is the number a bot may ring back. "Any number" is off.
api_call PUT /settings/transfer-destinations "$(jq -cn --arg desk "$placed_desk" '{
  destinations: [
    {name: "support", description: "Problems with something already bought",
     target: {extension: $desk}, modes: ["cold"]},
    {name: "lobby", description: "The front desk line",
     target: {number: "+15550131"}, modes: ["warm", "refer"]},
    {name: "callback", description: "The person who asked to be called back",
     target: {number: "+15550130"}, modes: ["cold"]}
  ],
  allow_any_number: false}')" |
  jq -e '.allow_any_number == false and (.destinations | length) == 3' >/dev/null ||
  fail "the organisation's destinations for a placed call's bot were not set"

# placed_bot_call <stub bot arguments...>: the stub, then the call the API token places to it, its id left in
# `placed_id`. Not printed and read through `$(...)`: that runs in a subshell, which would lose `bot_container`
# and leave `transfer_bot_saw` waiting on no container at all. The stub is told what to ask for; it serves one
# call, or two where it asks for a call back.
placed_bot_call() {
  bot_container="$(docker run --detach $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$python_image" \
    python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
    --pbx "http://$stack_address:8080" --secret "$bot_secret" "$@")"
  local listening=""
  for _ in $(seq 40); do
    if [ "$(said "$bot_container" "is listening on")" -ge 1 ]; then
      listening=1
      break
    fi
    sleep 0.25
  done
  [ -n "$listening" ] || fail "the stub bot did not start listening"
  local reply
  reply="$(place_through_the_api +15550130 "$(jq -cn --arg bot "$bot_id" \
    '{voice_bot: $bot, instructions: "Help them, and hand them to support if they ask."}')")"
  [ "$(tail -n 1 <<<"$reply")" = 202 ] || fail "the call was not accepted: $reply"
  placed_id="$(head -n 1 <<<"$reply" | jq -r .id)"
}
# the_placed_call <placed id>: its record in the call history, filed under the id the API answered with.
the_placed_call() {
  local found=""
  for _ in $(seq 40); do
    found="$(api_call GET "/calls?limit=100" | jq -c --arg id "$1" '[.[] | select(.id == $id)] | .[0] // empty')"
    [ -n "$found" ] && break
    sleep 1
  done
  [ -n "$found" ] || fail "the placed call $1 is not in the call history"
  printf '%s' "$found"
}

# ── 1. Cold, by name, to the extension, which answers. The bot keeps the called party while the phone rings,
# the phone is bridged onto the call when it answers, the carrier is re-anchored onto the pair and the bot's
# stream is closed by the engine. A name the organisation does not list is asked for first, on the same call:
# the refusal beside the transfer that goes through.
rm -f "$work"/carrier/carrier_challenges_transferred_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_challenges_transferred_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 180s -trace_msg)"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5142 -mi "$stack_address" -mp 6242 \
  -m 1 -timeout 120s)"
engine_lines_before="$(engine_log | wc -l)"
placed_bot_call --finish --listen-secs 2 --linger-secs 1 --calls 1 \
  --transfer '[{"destination": "billing", "mode": "cold"},
    {"destination": "support", "mode": "cold", "summary": "wants to change an order"}]'
# The bot is told how its transfer came out, and its stream is closed by the engine once the pair is bridged.
seen="$(transfer_bot_saw "$placed_id")"
# Up, and listed as the call this PBX placed: ended from the console, which is the BYE both parties wait for.
placed_live=""
for _ in $(seq 60); do
  placed_live="$(api_call GET /calls/live |
    jq -c 'first(.calls[] | select(.direction == "outbound" and .dialled_number == "+15550130")) // empty')"
  [ -n "$placed_live" ] && break
  sleep 0.5
done
if [ -z "$placed_live" ]; then
  api_call GET /calls/live >&2 || true
  docker logs "$phone_container" 2>&1 | tail -n 30 >&2 || true
  docker logs "$carrier_container" 2>&1 | tail -n 30 >&2 || true
  fail "the call placed through the API is not among the organisation's live calls after its bot transferred it"
fi
# The audio crossed while the pair is up, so it is read after the call is ended, from the engine's own per-leg
# summaries: the called party's audio reached the relay and the relay carried it to the phone.
[ "$(office_status_for POST "/calls/live/$(uri_encoded "$(jq -r .id <<<"$placed_live")")/hang-up")" = 204 ] ||
  fail "the transferred call was not ended through the API"
if [ "$(timeout 60 docker wait "$phone_container" 2>/dev/null || echo "did not finish")" != 0 ]; then
  printf 'the bot was answered: %s\n' "$seen" >&2
  tail -n 40 "$work/bot-$placed_id.log" >&2 || true
  compose logs --no-color siphon-pbx 2>&1 | sed "s/$(printf '\033')\[[0-9;]*m//g" |
    grep -v -E 'GET /(calls|extensions)|health' | tail -n 80 >&2 || true
  compose logs --no-color siphon-sip 2>&1 | tail -n 60 >&2 || true
fi
phone_passed "$phone_container" "the extension a bot on a placed call transferred the call to"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
phone_container=""
placed_legs="$(engine_legs_since "$engine_lines_before")"
placed_carrier_in="$(engine_leg_field "$placed_legs" 6193 packets_in)"
placed_phone_out="$(engine_leg_field "$placed_legs" 6242 packets_out)"
[ -n "$placed_carrier_in" ] && [ "$placed_carrier_in" -gt 0 ] ||
  fail "no audio from the called party reached the relay: $placed_legs"
[ -n "$placed_phone_out" ] && [ "$placed_phone_out" -gt 0 ] ||
  fail "the relay carried none of the called party's audio to the phone the bot transferred it to: $placed_legs"
placed_call_ended "$placed_id" >/dev/null
sleep 1
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
received="$(cat "$work"/carrier/carrier_challenges_transferred_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
# The carrier was asked three times: its first INVITE (challenged), the one with the credential, and the
# re-INVITE that moved it onto the pair; and it was sent the BYE the console's hang-up made.
[ "$(grep -cE '^INVITE sip:' <<<"$received" || true)" -ge 3 ] ||
  fail "the carrier was not re-anchored onto the pair the transfer made: $received"
grep -qE '^BYE sip:' <<<"$received" || fail "the carrier was never sent the BYE that ended the transferred call: $received"
jq -e '(.transfers | map(.status)) == [403, 200]
  and .transfers[0].body.reason == "unknown_destination"
  and .transfers[1].body == {outcome: "completed"}' <<<"$seen" >/dev/null ||
  fail "the bot was not told its transfers as they went: $seen"
jq -e '.closed_by_engine == true and .audio_frames_in > 25 and .report == null' <<<"$seen" >/dev/null ||
  fail "the bot's stream did not close when the called party was put through: $seen"
record="$(the_placed_call "$placed_id")"
jq -e --arg trunk "$originate_trunk" --arg desk "$placed_desk" '.origin == "api" and .api_token.name == "Backend"
  and .trunk_id == $trunk and .final_code == 200 and .dialled_number == "+15550130"
  and .outcome == {outcome: "transferred", to: "support", mode: "cold"}
  and ([.trace[] | select(.step == "transfer") | [.to, .verdict]] == [["billing", "refused"], ["support", "completed"]])
  and (.legs | map(select(.extension_number == $desk)) | length == 1 and .[0].outcome == "answered")' \
  <<<"$record" >/dev/null || fail "the call a bot transferred was kept as $record"
placed_sip_call_id="$(jq -r .sip_call_id <<<"$record")"
bot_transfers_audited "$placed_sip_call_id" '[["transfer.refused", "billing (cold)"], ["transfer.completed", "support (cold)"]]'
printf '   (cold to %s on call %s: the called party sent %s and the phone was sent %s)\n' \
  "$placed_desk" "$placed_id" "$placed_carrier_in" "$placed_phone_out"

# ── 2. Cold, to the same extension, which rings and nobody answers. The bot is told `no_answer` and the call
# stays with it: its own finish afterwards hangs the called party up, and the call is recorded as an answered
# one the bot ended, with the unanswered transfer on its path and in the audit log.
rm -f "$work"/carrier/carrier_challenges_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_challenges_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 180s -trace_msg)"
phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5142 -mi "$stack_address" -mp 6242 \
  -m 1 -timeout 120s)"
placed_bot_call --finish --listen-secs 2 --linger-secs 1 --calls 1 \
  --transfer '[{"destination": "support", "mode": "cold"}]'
placed_call_ended "$placed_id" >/dev/null
seen="$(transfer_bot_saw "$placed_id")"
phone_passed "$phone_container" "the extension that rang for a placed call's transfer and was not answered"
docker rm --force "$phone_container" >/dev/null 2>&1 || true
phone_container=""
sleep 1
received="$(cat "$work"/carrier/carrier_challenges_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
jq -e '.transfers[0].status == 200 and .transfers[0].body.outcome == "no_answer"
  and .report_status == 204 and .report == {outcome: "finished"}' <<<"$seen" >/dev/null ||
  fail "the bot was not told no_answer, or could not carry on with the called party: $seen"
grep -qE '^BYE sip:' <<<"$received" ||
  fail "the called party was never hung up on after the bot finished: $received"
record="$(the_placed_call "$placed_id")"
jq -e '.origin == "api" and .final_code == 200 and .outcome.outcome == "dialled_out"
  and ([.trace[] | select(.step == "transfer") | [.to, .verdict]] == [["support", "no_answer"]])' \
  <<<"$record" >/dev/null || fail "the call whose transfer was not answered was kept as $record"
bot_transfers_audited "$(jq -r .sip_call_id <<<"$record")" '[["transfer.no_answer", "support (cold)"]]'

# ── 3. A call back asked for from the placed call: the listed number is rung through the same trunk by the same
# bot, on a session of its own, and a destination that does not list `cold` is refused. The call it was asked
# from is untouched and ends when its bot finishes; the new call is filed under the id the bot was answered
# with, naming the call that asked, and the audit log has both of the bot's requests.
rm -f "$work"/carrier/carrier_challenges_uas_*_messages.log
carrier_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/carrier:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/carrier_challenges_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6193 -m 10 -timeout 180s -trace_msg)"
placed_bot_call --finish --listen-secs 2 --linger-secs 1 --calls 2 --originate-hold-secs 10 \
  --originate '[{"destination": "callback", "instructions": "Call them back about the order."},
    {"destination": "lobby", "instructions": "Not allowed."}]'
placed_call_ended "$placed_id" >/dev/null
timeout 60 docker wait "$bot_container" >/dev/null 2>&1 || true
docker logs "$bot_container" >"$work/bot-$placed_id.log" 2>&1 || true
docker rm --force "$bot_container" >/dev/null 2>&1 || true
bot_container=""
docker rm --force "$carrier_container" >/dev/null 2>&1 || true
carrier_container=""
served="$(sed -n 's/^served: //p' "$work/bot-$placed_id.log")"
[ "$(wc -l <<<"$served")" = 2 ] || {
  cat "$work/bot-$placed_id.log" >&2
  fail "the stub bot served $(wc -l <<<"$served") calls, not the placed call and the call back"
}
asking="$(jq -c 'select(.originates != null)' <<<"$served")"
called_back="$(jq -c 'select(.originates == null)' <<<"$served")"
[ -n "$asking" ] && [ -n "$called_back" ] || fail "one of the two calls asked and the other did not: $served"
called_back_id="$(jq -r '.originates[0].body.placed' <<<"$asking")"
jq -e '.originates | (map(.status) == [202, 403]) and .[1].body.refused == "mode_not_allowed"' \
  <<<"$asking" >/dev/null || fail "the bot was not answered as a call back is: $asking"
jq -e '.brief_status == 200 and .report_status == 204 and .audio_frames_in > 25
  and .audio_frames_in_after_originate > 5 and .audio_frames_out > 25' <<<"$asking" >/dev/null ||
  fail "the placed call the bot asked from was disturbed by asking: $asking"
jq -e '.brief_status == 200 and .brief.kind == "call"
  and (.brief.instructions | contains("Call them back about the order"))
  and .audio_frames_in > 25 and .audio_frames_out > 25' <<<"$called_back" >/dev/null ||
  fail "the bot's view of the call back was $called_back"
asking_sip_call_id="$(jq -r .sip_call_id <<<"$(the_placed_call "$placed_id")")"
callback_record="$(the_placed_call "$called_back_id")"
jq -e --arg sip "$asking_sip_call_id" --arg trunk "$originate_trunk" '.origin == "api"
  and .api_token.name == "voice bot on call \($sip)" and .trunk_id == $trunk and .final_code == 200
  and .dialled_number == "+15550130" and .outcome.outcome == "dialled_out"' \
  <<<"$callback_record" >/dev/null || fail "the call back was kept as $callback_record"
api_call GET "/audit?limit=60" | jq -e --arg sip "$asking_sip_call_id" '
  [.[] | select(.actor_kind == "voice_bot")] as $bot
  | ($bot | map(select(.action == "call.originated" and (.subject | contains($sip)))) | length) == 1
  and ($bot | map(select(.action == "call.originate_refused" and (.subject | contains($sip)))) | length) == 1' \
  >/dev/null || fail "the bot's requests for a call from a placed call were not audited as the bot's"
printf '   (the bot on a placed call asked for %s and was refused once; the call it asked from ran on to its end)\n' \
  "$called_back_id"

# Put back: the outbound flow the rest of this run published, and no destinations.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$outbound_flow" '{flow_id: $flow}')" >/dev/null
api_call PUT /settings/transfer-destinations '{"destinations": [], "allow_any_number": false}' >/dev/null
fi
if step 3 "a recorded call joined to a plain-RTP carrier: the recording carries on across the bridge as a second part, and both parts hold audio"; then
# **THE STEP THIS FEATURE EXISTS FOR.** A recording is attached to the media engine's session for a call,
# and bridging a second party onto an answered caller REPLACES that session: siphon-sip mints a fresh
# engine call-id, re-offers the pair onto it, and deletes the one the caller had, which closes whatever was
# recording it. Nothing is detached and nothing is moved — the thing the recording was attached to is
# thrown away. siphon-sip does not say so either: the only signal is the engine's own RecordingFinished
# carrying `reason: "call_ended"`, delivered on a channel that is alive and bridged.
#
# So siphon-pbx asks for the recording again when the bridge forms, and the proof is TWO parts with audio
# in each. One part would be the fault this exists to prevent: a recording that covers the greeting and
# stops the moment the two parties can actually hear each other, with the call record reading perfectly
# healthy.
#
# The caller and the carrier are both plain RTP on the same codec, so the engine decodes this pair on its
# ordinary media pipeline. The step after this one is the encrypted pair, which the engine reaches a
# different way — by tapping the plaintext at each side of the bridge — and which it used to refuse.
cp "$here/invite_recorded_uac.xml" "$work/scenarios/invite_recorded_uac.xml"
# NOT `carrier_uas.xml`: that one answers the INVITE and then waits for a BYE, which is enough for a
# connecting dial and not for this. The caller here has already been answered by the Record step, so the
# carrier is BRIDGED onto that answer and siphon-sip re-INVITEs both legs. A carrier that does not answer
# its re-INVITE leaves the bridge half-formed — the caller never gets its own re-offer and the engine
# reaps the call on a media timeout thirty seconds later, with nothing saying the carrier was at fault.
cp "$here/carrier_answers_bridged_uas.xml" "$work/scenarios/carrier_answers_bridged_uas.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
# The loopback carrier the call-out steps above created, reused rather than a second trunk of this
# step's own. A trunk declaring a source network another trunk already declares is refused **409, a
# network clash** — which the API is right to do, and which this step learnt the hard way. That trunk is
# outbound, still at this address on 5090, and nothing deletes it, so the carrier below listens on 5090:
# the port its own trunk names.
[ -n "$carrier_trunk" ] && [ "$carrier_trunk" != null ] ||
  fail "the loopback carrier trunk is gone, so this step has nothing to dial out through"
# Record, then call out: the Record step answers the caller, so the dial that follows bridges the carrier
# onto that answer rather than connecting it. That is the ordinary shape of every recorded call.
#
# **The announcement between recording and dialling is load-bearing, and not decoration.** A recording
# records the INGRESS direction — what the caller sends — and the first part lasts only until the second
# party is bridged on. This carrier answers the instant it is asked, so without something holding the
# caller first the first part is a few milliseconds long and holds nothing at all, and the step would fail
# on its own timing rather than on the behaviour it exists to test. It is also what a real recorded flow
# looks like: tell them, hold them, connect them.
#
# The step below is identical except for the party that is bridged on. Both now store two parts; what the
# one variable decides is which engine path writes the second one, and that step asserts the engine said
# which. Keep this one as the control: it is the only one of the two where the callee streams real audio.
recorded_flow="$(publish_flow "$(jq -cn --arg trunk "$carrier_trunk" --arg prompt "$prompt_id" '{
  name: "Recorded line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550114"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "hold", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "carrier", position: {x: 600, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 20}},
    {id: "bye", position: {x: 800, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "tape"},
    {from: "tape", port: "next", to: "hold"},
    {from: "tape", port: "failed", to: "bye"},
    {from: "hold", port: "next", to: "carrier"}
  ]
}')")"
# `-m 10` for the same reason the carrier step above gives: siphon-sip health-probes a gateway with an
# OPTIONS on the same port, and SIPp aborts its one call instance rather than answering it.
recording_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/carrier_answers_bridged_uas.xml \
  -i "$stack_address" -p 5090 -mi "$stack_address" -mp 6140 \
  -m 10 -timeout 120s)"
call_id="e2e-recorded-out-$run@example.invalid"
engine_lines_before="$(engine_log | wc -l)"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_recorded_uac.xml \
  -i "$stack_address" -p 5096 -mi "$stack_address" -mp 6144 \
  -s +15550114 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$recording_carrier" 2>&1 | tail -n 40 >&2
  docker rm --force "$recording_carrier" >/dev/null 2>&1 || true
  fail "the recorded call out was not set up and bridged"
fi
docker rm --force "$recording_carrier" >/dev/null 2>&1 || true

record="$(call_record "$call_id")"
jq -e --arg flow "$recorded_flow" '.flow_id == $flow and .final_code == 200
  and (.trace | any(.node == "tape"))
  and (.trace | any(.node == "carrier"))' <<<"$record" >/dev/null ||
  fail "the recorded call out was kept as $record"
# The Record step left by `next`, asserted POSITIVELY: a run where the engine refused the recording
# outright would otherwise reach the hang-up and this step would assert nothing about a recording.
#
# `.step` is a tag flattened onto the entry, so the port sits beside it and not under it. Written the
# other way round first — "the port is not failed" — which read fine and asserted nothing at all:
# `.step.port` is always null on this shape, so the list was always empty and `index("failed")` always
# null. A negative assertion over a path that cannot match is the cheapest placebo there is.
[ "$(jq -r '[.trace[] | select(.node == "tape" and .step == "left")][0].port' <<<"$record")" = next ] ||
  fail "the Record step did not leave by next: $(jq -c '[.trace[] | select(.node == "tape")]' <<<"$record")"

recorded_call="$(jq -r .id <<<"$record")"
# **The assertion the whole step is for.** Two parts, numbered from one, each with audio in it.
parts="$(api_call GET "/calls/$recorded_call/recording")"
[ "$(jq length <<<"$parts")" = 2 ] ||
  fail "a bridged recorded call must be kept in two parts, not $(jq length <<<"$parts"): $parts"
jq -e '[.[].position] == [1, 2]' <<<"$parts" >/dev/null ||
  fail "the parts are not numbered one then two: $parts"
jq -e 'all(.[]; .duration_ms > 500 and .bytes > 44 and .format == "ogg_opus" and .channels == 2)' <<<"$parts" >/dev/null ||
  fail "a part holds no audio worth the name, or is not stereo Ogg Opus: $parts"

# And the bytes decode, independently of the Rust writer and parser, to real stereo audio, for BOTH parts:
# the caller on the left, the carrier on the right, both streaming a real pcap. A part that is only a header
# passes every check above and none of these.
for position in 1 2; do
  api_call GET "/calls/$recorded_call/recording/$position" >"$work/recorded-part-$position.opus"
  assert_recorded_part "$work/recorded-part-$position.opus" \
    "$(jq -r --argjson position "$position" '.[] | select(.position == $position) | .duration_ms' <<<"$parts")" 2 every
done

# The media engine's own account of it, which is the only place a recording that was accepted and wrote
# nothing shows up: two closures, each of some length. A leg whose audio is refused at the gate reports
# `duration_ms=0` with the writer loop never having run, and that is the live signature exactly.
engine_durations="$(engine_log | tail -n +"$((engine_lines_before + 1))" |
  grep -o 'recording closed.*' | grep -o 'duration_ms=[0-9]\+' | cut -d= -f2 || true)"
closed=0
# A here-string, NOT a pipe: `fail` in a pipeline runs in a subshell and cannot end the run, so a loop
# written that way asserts nothing at all.
while read -r reported; do
  [ -n "$reported" ] || continue
  closed=$((closed + 1))
  [ "$reported" -gt 0 ] ||
    fail "siphon-rtp recorded ${reported}ms: the engine was asked and wrote nothing, which is what a \
media gate refusing every packet looks like"
done <<<"$engine_durations"
[ "$closed" -ge 2 ] ||
  fail "siphon-rtp reported $closed closed recordings for a bridged recorded call, not two: $engine_durations"

# The same two parts across calls, as a program that takes recordings off the PBX reads them: listed by a
# token with recordings:read, each part's audio byte for byte what the call's own route served above. The
# token that may only place calls is refused on the same route, so the listing is the scope's doing.
recordings_token="$(api_call POST /tokens '{"name": "Recording receiver", "scopes": ["recordings:read"]}' | jq -r .token)"
[ -n "$recordings_token" ] && [ "$recordings_token" != null ] || fail "no token that may read recordings was issued"
# as_a_receiver <token> <path> [output]: a GET as a program holding the token, printing the status.
as_a_receiver() {
  curl --silent --show-error --resolve "office.test:$port:$stack_address" \
    --header "authorization: Bearer $1" --output "${3:-/dev/null}" --write-out '%{http_code}' \
    "http://office.test:$port/api/v1$2"
}
[ "$(as_a_receiver "$recordings_token" "/recordings?limit=200" "$work/recordings.json")" = 200 ] ||
  fail "a token with recordings:read could not list recordings: $(cat "$work/recordings.json")"
listed="$(jq -c --arg call "$recorded_call" '[.recordings[] | select(.call.id == $call)] | sort_by(.position)' \
  "$work/recordings.json")"
[ "$(jq length <<<"$listed")" = 2 ] ||
  fail "the recorded call's two parts are not both in GET /recordings: $listed"
jq -e 'all(.[]; .source == "own" and .format == "ogg_opus" and .channels == 2)' <<<"$listed" >/dev/null ||
  fail "a listed part does not say what it is: $listed"
for position in 1 2; do
  recording_id="$(jq -r --argjson position "$position" '.[] | select(.position == $position) | .id' <<<"$listed")"
  [ "$(as_a_receiver "$recordings_token" "/recordings/$recording_id/audio" "$work/listed-part-$position.opus")" = 200 ] ||
    fail "the receiver could not download part $position"
  cmp -s "$work/listed-part-$position.opus" "$work/recorded-part-$position.opus" ||
    fail "part $position from /recordings/{id}/audio is not the bytes the call's own route served"
done
[ "$(as_a_receiver "$originate_token" "/recordings")" = 403 ] ||
  fail "a token without recordings:read was let into the recordings"
api_call DELETE "/tokens/$(api_call GET /tokens | jq -r '.[] | select(.name == "Recording receiver") | .id')" >/dev/null

# Nothing is left on the volume: every part was imported and its engine file removed.
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "a recorded call left engine files on the volume"

# Deleting takes every part together, and then there is nothing to play.
api_call DELETE "/calls/$recorded_call/recording" >/dev/null
[ "$(jq length <<<"$(api_call GET "/calls/$recorded_call/recording")")" = 0 ] ||
  fail "the recording was not deleted"
[ "$(office_status "/calls/$recorded_call/recording/1")" = 404 ] ||
  fail "a deleted recording still plays"

fi
if step 3 "a recorded call joined to an SRTP phone: the recording carries on across the crypto bridge as a second part, and the engine says it tapped the plaintext to do it"; then
# **The case a real deployment meets most, and it records now.** Every phone here answers SRTP, which is the
# point of offering it TLS, so a phone-to-anything call joins two encrypted parties. The engine used to
# refuse to record that pair outright: it relayed their packets without ever decoding them, so there was
# nothing to record, and the recording stopped at the bridge with one part kept. It now taps the plaintext
# it already holds at each side of the bridge, so the re-issued recording covers the rest of the call.
#
# **What makes this prove the capability rather than merely count files.** A second part would appear just
# the same if the phone had quietly negotiated plain RTP, which would make this step pass while testing
# nothing about a crypto bridge. So it asserts the engine's own `decoded recording started on a crypto
# bridge`, which is logged on the plaintext-tap path and on no other, and it asserts the refusal it used to
# log is absent. The step above stays the control for the ordinary plain-RTP path.
#
# The recording is NOT carried across the bridge by the engine: the bridged call is a new call and the
# anchored one is torn down with its recording, so the second part is the controller re-issuing it. That is
# the same mechanism the step above exercises, and what changed upstream is only that re-issuing is no
# longer refused when both parties are encrypted.
#
# It reuses 202's binding on 5081, as the prompt-then-ring steps above do and for the same reason: 201
# already sits on the registrar's `max_contacts: 3` and a registration is the expensive part of a step.
cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
# The same flow as the step above, block for block, except that a phone is rung instead of a carrier
# dialled. One variable, so the difference in what is stored is the second party's media and nothing else.
recorded_ring_flow="$(publish_flow "$(jq -cn --arg prompt "$prompt_id" '{
  name: "Recorded reception",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550115"]}},
    {id: "tape", position: {x: 200, y: 0}, block: {type: "record_call", announcement: null, max_secs: 600}},
    {id: "hold", position: {x: 400, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "reception", position: {x: 600, y: 0}, block: {type: "ring_extension", extension: "202", timeout_secs: 20}},
    {id: "bye", position: {x: 800, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "tape"},
    {from: "tape", port: "next", to: "hold"},
    {from: "tape", port: "failed", to: "bye"},
    {from: "hold", port: "next", to: "reception"},
    {from: "reception", port: "no_answer", to: "bye"},
    {from: "reception", port: "busy", to: "bye"},
    {from: "reception", port: "unavailable", to: "bye"}
  ]
}')")"
recorded_phone="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5081 -mi "$stack_address" -mp 6110 \
  -m 1 -timeout 120s)"
call_id="e2e-recorded-ring-$run@example.invalid"
refusals_before="$(logged siphon-pbx "the call was bridged and this could not be attached to it again")"
carried_before="$(logged siphon-pbx "the call was bridged and its recording carries on as a new part")"
bridge_taps_before="$(logged_field siphon-rtp "decoded recording started on a crypto bridge")"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_recorded_uac.xml \
  -i "$stack_address" -p 5098 -mi "$stack_address" -mp 6134 \
  -s +15550115 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$recorded_phone" 2>&1 | tail -n 40 >&2
  docker rm --force "$recorded_phone" >/dev/null 2>&1 || true
  fail "the recorded call to a phone was not set up and bridged"
fi
phone_passed "$recorded_phone" "rung on a recorded call"
docker rm --force "$recorded_phone" >/dev/null 2>&1 || true

record="$(call_record "$call_id")"
# The call is a perfectly ordinary answered call, exactly as it was when the pair could not be recorded.
jq -e --arg flow "$recorded_ring_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "answered" and .outcome.by == "202"' <<<"$record" >/dev/null ||
  fail "a recorded call bridged to an SRTP phone was kept as $record"

recorded_call="$(jq -r .id <<<"$record")"
parts="$(api_call GET "/calls/$recorded_call/recording")"
# Two parts, numbered from one, each with audio worth the name — the same shape as the plain-RTP step,
# which is the point: the encrypted pair is no longer the case that stores less than it looks like it does.
[ "$(jq length <<<"$parts")" = 2 ] ||
  fail "a recording across a crypto bridge is kept in two parts, not $(jq length <<<"$parts"): $parts"
jq -e '[.[].position] == [1, 2]' <<<"$parts" >/dev/null ||
  fail "the parts are not numbered one then two: $parts"
jq -e 'all(.[]; .duration_ms > 500 and .bytes > 44 and .format == "ogg_opus" and .channels == 2)' <<<"$parts" >/dev/null ||
  fail "a part holds no audio worth the name, or is not stereo Ogg Opus: $parts"

# And the bytes decode, independently of the Rust writer and parser, to real non-silent PCM for BOTH parts.
# A part that is only a header passes every check above and none of these.
#
# **The honest limit of this step, which the assertions deliberately do not overstate:** SIPp cannot
# encrypt, so this phone sends no media at all, and the second part is the caller's audio mixed against the
# phone's silence. What is proven here is that the engine decodes and writes a bridged encrypted call at
# all. That a recording carries the *callee's* direction is proven by the plain-RTP step above, where the
# fake carrier streams a real pcap; it is not proven here and could not be with this UAS.
for position in 1 2; do
  api_call GET "/calls/$recorded_call/recording/$position" >"$work/recorded-ring-part-$position.opus"
  assert_recorded_part "$work/recorded-ring-part-$position.opus" \
    "$(jq -r --argjson position "$position" '.[] | select(.position == $position) | .duration_ms' <<<"$parts")" 2 some
done

# **The assertion that makes this step about a crypto bridge rather than about two files.** The engine logs
# this on the plaintext-tap path and on no other, so it cannot be satisfied by a call that quietly became a
# plain relay — which would record two parts and pass every assertion above while proving nothing.
wait_for_logged_field siphon-rtp "decoded recording started on a crypto bridge" \
  $((bridge_taps_before + 1))

# The controller said the recording carried on, AND the refusal it used to log is absent. The pair is
# deliberate: the success line on its own would still pass if something had also been refused, and an
# absent refusal on its own would pass if nothing had been attempted at all. Counted rather than matched
# with `grep -q`: that exits on its first hit and SIGPIPEs the producer, which under `pipefail` reports a
# failure exactly when the text IS there.
wait_for_logged siphon-pbx "the call was bridged and its recording carries on as a new part" \
  $((carried_before + 1))
refusals_after="$(logged siphon-pbx "the call was bridged and this could not be attached to it again")"
[ "$refusals_after" = "$refusals_before" ] ||
  fail "the recording carried on and something was still refused: $refusals_after refusals against \
$refusals_before before the call"
compose run --rm --no-deps --entrypoint /bin/sh init-recordings -ec \
  'test -z "$(find /recordings -type f \( -name "*.wav" -o -name "*.opus" \) -print)"' ||
  fail "the recorded call left engine files on the volume"

fi
if step 1 "a trunk that registers, created through the API: it registers at once, with no restart and no re-render, and stops when it is deleted"; then
cp "$here/fake_registrar.py" "$work/scenarios/fake_registrar.py"
# The whole claim of this step is "no restart", so what siphon-sip was doing before the trunk existed is
# recorded first: the same process has to still be running at the end for any of this to mean anything.
sip_before="$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")"
registrations="$(logged siphon-sip "registered successfully")"
# siphon-sip logs these two only when something calls its refresh endpoints. Its own poll reconciles
# without writing either, so they are what says the change was pushed rather than found — a causal
# assertion, where "it happened quickly" would only ever be a likely one: a poll's phase is arbitrary, so
# even a long interval can happen to fire a second after a trunk is saved.
asked_registrants="$(logged siphon-sip "admin: registrant source refreshed")"
asked_gateways="$(logged siphon-sip "admin: gateway source refreshed")"
saved_at="$(date +%s)"
registrar_password="a shared secret only the database holds"
registrar_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/fake_registrar.py --host "$stack_address" --port "$REGISTRAR_PORT" \
  --realm carrier.example --username office-pbx --password "$registrar_password" --seconds 240)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$registrar_container" "the registrar is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 20 >&2
  fail "the fake registrar did not start listening"
}

# Nothing is re-rendered and nothing restarted: the trunk is created in the running stack and siphon-sip
# has to find it by reading siphon-pbx. The password goes nowhere but the database, sealed, so the
# registrar accepting a digest over it is proof that it came back out over the provisioning route.
registering_trunk="$(api_call POST /trunks "$(jq -cn \
  --arg password "$registrar_password" --argjson port "$REGISTRAR_PORT" \
  --arg host "$stack_address" '{
  name: "Carrier we register to",
  direction: "inbound",
  host: $host,
  port: $port,
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  password: $password,
  realm: "carrier.example",
  registers: true,
  registration_interval_secs: 600,
  source_networks: []
}')" | jq -r .id)"
[ -n "$registering_trunk" ] && [ "$registering_trunk" != null ] ||
  fail "the registering trunk was not created"

# Saving the trunk asked siphon-sip to re-read both answers, and it did. Both, because one trunk write
# changes both: the trunks to register to and the carriers a call goes out through.
wait_for_logged siphon-sip "admin: registrant source refreshed" $((asked_registrants + 1))
wait_for_logged siphon-sip "admin: gateway source refreshed" $((asked_gateways + 1))
# The token really was accepted. siphon-sip answers 401 and scores the source toward a ban when it is
# not, and siphon-pbx then latches and stops asking, so this says the admin credential travelled the
# whole way rather than that the request was merely attempted.
[ "$(logged siphon-pbx "refused siphon-pbx's admin token")" -eq 0 ] ||
  fail "siphon-sip refused siphon-pbx's admin token, so nothing is being refreshed"

# And the benefit, which is what an administrator notices: the binding exists long before the poll would
# have come round. The interval is a minute, so a handful of seconds cannot be a poll doing the work in
# any run — and if the push ever stops working this is still held by the two log assertions above rather
# than by this clock.
registered_within=""
for _ in $(seq 20); do
  if [ "$(said "$registrar_container" "accepted aor=")" -ge 1 ]; then
    registered_within=$(($(date +%s) - saved_at))
    break
  fi
  sleep 1
done
[ -n "$registered_within" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  compose logs --no-color siphon-sip | tail -n 30 >&2
  fail "the trunk did not register within 20s, so saving it is not applying it"
}
printf '   (registered %ss after the trunk was saved; the poll interval is 60s)\n' "$registered_within"

# The registrar granted a binding, which took a correct digest over a password it was told separately.
accepted=0
for _ in $(seq 90); do
  accepted="$(said "$registrar_container" "accepted aor=")"
  if [ "$accepted" -ge 1 ]; then
    break
  fi
  sleep 1
done
[ "$accepted" -ge 1 ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  compose logs --no-color siphon-sip | tail -n 30 >&2
  fail "the trunk never registered, so a trunk added while the stack runs is not followed"
}
# Once, not twice: one reconcile, one binding. The refresh interval is far longer than this step, so a
# second acceptance here would be a second registration and not a refresh of the first.
#
# It is NOT what catches a static entry left in the rendered file beside the polled source. siphon-sip's
# reconcile owns only what it created, so such an entry makes the polled row inert rather than doubling
# it, and a trunk created after the stack started is in no file either way. That case is held by the
# renderer's own test, and by the two assertions below reading the rendered file.
[ "$accepted" -eq 1 ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  fail "the trunk registered $accepted times, not once"
}
# It was the right credential, and the registrar was not merely accepting whatever arrived: a wrong
# password, or a username from somewhere else, is answered 401 and logged as refused.
[ "$(said "$registrar_container" "digest=ok")" -ge 1 ] ||
  fail "the registrar granted a binding without ever checking a digest"
[ "$(said "$registrar_container" "digest=bad")" -eq 0 ] ||
  fail "the credential siphon-sip registered with is not the trunk's"
[ "$(said "$registrar_container" "digest=unsupported")" -eq 0 ] ||
  fail "the registrar could not check the digest siphon-sip sent"
# The User-Agent half of what the branding step checked on Server: a carrier sees the deployment's brand,
# saved in the console earlier in this run, and not the stock name.
[ "$(said "$registrar_container" "user_agent=$brand_product")" -ge 1 ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  fail "the trunk registered with a User-Agent other than the brand \"$brand_product\""
}
# And siphon-sip says so itself, and siphon-pbx knows: the registration state an administrator reads on
# the Trunks page, which arrives the whole way round as a RegistrantChanged on the control plane.
wait_for_logged siphon-sip "registered successfully" $((registrations + 1))
state=""
for _ in $(seq 60); do
  state="$(api_call GET /trunks/registrations |
    jq -r --arg id "$registering_trunk" '.[] | select(.trunk_id == $id) | .state')"
  if [ "$state" = registered ]; then
    break
  fi
  sleep 1
done
[ "$state" = registered ] || fail "siphon-pbx reports the trunk's registration as \"$state\""

# The other half of "no restart": the trunk is in no file, so there is nothing a restart would read
# differently and no entries list for siphon-sip's reconcile to refuse the polled row against. Checked
# on the running configuration and again after a deliberate re-render, since a re-render is what used to
# be the way to apply a trunk at all.
for when in "as it runs" "after a re-render"; do
  rendered_config="$(compose run --rm --no-deps --entrypoint /bin/sh init-telephony \
    -ec 'cat /siphon-sip/siphon.yaml')"
  case "$rendered_config" in
  *"$registrar_password"*) fail "the trunk's password is written into siphon-sip's configuration $when" ;;
  esac
  case "$rendered_config" in
  *"entries:"*) fail "siphon-sip's configuration carries a static registrant entry $when" ;;
  esac
  # The positive control for both: it does have somewhere to read them from, so the two refusals above
  # are not merely a file with no registrant block in it.
  case "$rendered_config" in
  *"/internal/registrants"*) ;;
  *) fail "siphon-sip is not told where to read the trunks it registers to $when" ;;
  esac
done

# Deleted: the binding is cleared on the wire with Expires: 0 rather than left on the registrar until it
# ages out. This is the half that a reconcile owning only what it created gets wrong.
api_call DELETE "/trunks/$registering_trunk" >/dev/null
cleared=""
for _ in $(seq 90); do
  if [ "$(said "$registrar_container" "expires=0 digest=")" -ge 1 ]; then
    cleared=1
    break
  fi
  sleep 1
done
[ -n "$cleared" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  compose logs --no-color siphon-sip | tail -n 30 >&2
  fail "the deleted trunk was never de-registered, so it would sit on the carrier until it aged out"
}
api_call GET /trunks/registrations |
  jq -e --arg id "$registering_trunk" 'all(.[]; .trunk_id != $id)' >/dev/null ||
  fail "siphon-pbx still holds a registration for the deleted trunk"
docker rm --force "$registrar_container" >/dev/null 2>&1 || true
registrar_container=""

# Nothing above was allowed to work by restarting anything. Asserted last, so it covers the re-render too.
sip_after="$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")"
[ "$sip_after" = "$sip_before" ] ||
  fail "siphon-sip restarted during this step, so it proves nothing about following a trunk without one"

# The provisioning route is siphon-sip's alone. A read without the token is refused, and that refusal is
# only worth asserting beside the read that works — an unmounted route would answer the first one too.
# The token comes off the secrets volume, which is where siphon-sip takes it from.
internal_token="$(compose exec -T siphon-pbx cat /secrets/registration_token | tr -d '\r\n')"
[ -n "$internal_token" ] || fail "the stack has no registration token"
[ "$(internal_get "" /internal/registrants)" = 401 ] ||
  fail "the trunks to register to are served to a caller with no token"
# Read the route the way siphon-sip does: with the query its rendered file carries. This stack runs as a
# named node, so its file asks for that node's own trunks, and a read naming no node is refused.
registrants_query="$(compose run --rm --no-deps -T --entrypoint sh init-telephony \
  -c 'grep -o "/internal/registrants[^\" ]*" /siphon-sip/siphon.yaml | head -n 1')" ||
  fail "siphon-sip's rendered registrant source could not be read back"
[ "$registrants_query" = "/internal/registrants?node=$SIPHON_PBX_NODE_ID" ] ||
  fail "siphon-sip is not rendered to ask for this node's own trunks: '$registrants_query'"
[ "$(internal_get "$internal_token" "$registrants_query")" = 200 ] ||
  fail "siphon-sip's own token does not read the trunks to register to"
[ "$(internal_get "$internal_token" /internal/registrants)" = 409 ] ||
  fail "a named node serves its trunks to a poll that does not name it"

fi
# What a provisioning system does for a carrier, with no browser: a trunk set by its name with an operator
# token, a password only the secrets scope may carry, and a fake registrar that verifies the digest siphon-sip
# answers with. Two tokens issued by the one-shot, one with trunks:write alone and one with trunks:secrets too,
# so each refusal stands beside the same request succeeding. The password goes nowhere but the sealed column, so
# the registrar granting a binding over it proves the trunk a token created is the one siphon-sip registers,
# with the password the token set. The refused body is checked to have created nothing, the move of a trunk
# that holds a password is refused to the token without the scope, and deleting clears the binding.
if step 1 "a trunk set by name with an operator token registers over the password only its secrets scope may set, and is refused without that scope"; then
cp "$here/fake_registrar.py" "$work/scenarios/fake_registrar.py"
plain_trunk_token="$(provisioning_token plain trunks:read,trunks:write)"
sleep 1
secret_trunk_token="$(provisioning_token secret trunks:read,trunks:write,trunks:secrets)"
[[ "$plain_trunk_token" == spbx_op_* && "$secret_trunk_token" == spbx_op_* ]] ||
  fail "the trunk tokens were not issued"
office_id="$(operator_call GET /operator/organisations | jq -r '.[] | select(.hostnames | index("office.test")) | .id')"
[ -n "$office_id" ] && [ "$office_id" != null ] || fail "the office's id was not found"
token_trunks="/operator/organisations/$office_id/trunks"
token_trunk_name="Token carrier"
token_trunk_path="$token_trunks/by-name/$(uri_encoded "$token_trunk_name")"

sip_before="$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")"
registrations="$(logged siphon-sip "registered successfully")"
asked_registrants="$(logged siphon-sip "admin: registrant source refreshed")"
token_trunk_password="a secret only an operator token with the secrets scope set"
registrar_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$python_image" \
  python /scenarios/fake_registrar.py --host "$stack_address" --port "$REGISTRAR_PORT" \
  --realm carrier.example --username office-pbx --password "$token_trunk_password" --seconds 240)"
listening=""
for _ in $(seq 40); do
  if [ "$(said "$registrar_container" "the registrar is listening on")" -ge 1 ]; then
    listening=1
    break
  fi
  sleep 0.25
done
[ -n "$listening" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 20 >&2
  fail "the fake registrar did not start listening"
}
token_trunk_body="$(jq -cn --argjson port "$REGISTRAR_PORT" --arg host "$stack_address" --arg name "$token_trunk_name" '{
  name: $name, direction: "inbound", host: $host, port: $port, transport: "udp", authentication: "digest",
  username: "office-pbx", realm: "carrier.example", registers: true, registration_interval_secs: 600,
  source_networks: []
}')"

# Without the secrets scope the body that carries the password is refused, and says which scope it lacked; the
# registrar has been told nothing and the organisation has no such trunk.
refused="$(token_call "$plain_trunk_token" PUT "$token_trunk_path" \
  "$(jq -c --arg password "$token_trunk_password" '. + {password: $password}' <<<"$token_trunk_body")")"
[ "$(tail -n 1 <<<"$refused")" = 403 ] || fail "a token without trunks:secrets set a trunk's password: $refused"
head -n -1 <<<"$refused" | jq -e '.error.code == "missing_scope" and (.error.message | contains("trunks:secrets"))' \
  >/dev/null || fail "the password was refused for the wrong reason: $refused"
api_call GET /trunks | jq -e --arg name "$token_trunk_name" 'all(.[]; .name != $name)' >/dev/null ||
  fail "a refused request created the trunk"
# The control: the same token, with the same body and no password, is what a trunk with nothing to guard takes.
# (A digest trunk needs a password, so it is refused as invalid rather than for a scope: 422, not 403.)
needs_one="$(token_call "$plain_trunk_token" PUT "$token_trunk_path" "$token_trunk_body")"
[ "$(tail -n 1 <<<"$needs_one")" = 422 ] || fail "a digest trunk with no password was not refused as invalid: $needs_one"

# With it the trunk is created (201), the password is in no answer, and siphon-sip registers it at once.
created="$(token_call "$secret_trunk_token" PUT "$token_trunk_path" \
  "$(jq -c --arg password "$token_trunk_password" '. + {password: $password}' <<<"$token_trunk_body")")"
[ "$(tail -n 1 <<<"$created")" = 201 ] || fail "the token with trunks:secrets could not create the trunk: $created"
created="$(head -n -1 <<<"$created")"
jq -e '.has_password == true and (has("password") | not)' <<<"$created" >/dev/null ||
  fail "the created trunk's answer is not the password-free shape: $created"
[[ "$created" != *"$token_trunk_password"* ]] || fail "the password came back in the answer"
token_trunk_id="$(jq -r .id <<<"$created")"
wait_for_logged siphon-sip "admin: registrant source refreshed" $((asked_registrants + 1))
accepted=0
for _ in $(seq 60); do
  accepted="$(said "$registrar_container" "accepted aor=")"
  [ "$accepted" -ge 1 ] && break
  sleep 1
done
[ "$accepted" -ge 1 ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  compose logs --no-color siphon-sip | tail -n 30 >&2
  fail "the trunk an operator token created never registered"
}
# The registrar checked a digest over the password only the token's request carried, and nothing was refused.
[ "$(said "$registrar_container" "digest=ok")" -ge 1 ] ||
  fail "the registrar granted a binding without checking a digest"
[ "$(said "$registrar_container" "digest=bad")" -eq 0 ] ||
  fail "siphon-sip registered with a password other than the one the token set"
wait_for_logged siphon-sip "registered successfully" $((registrations + 1))

# Setting it again is an update of the same trunk, not another one. And a token without the secrets scope may
# still change what does not move the password (here the interval), and not where it is sent.
again="$(token_call "$plain_trunk_token" PUT "$token_trunk_path" \
  "$(jq -c '.registration_interval_secs = 900' <<<"$token_trunk_body")")"
[ "$(tail -n 1 <<<"$again")" = 200 ] || fail "setting the trunk again was not answered 200: $again"
head -n -1 <<<"$again" | jq -e --arg id "$token_trunk_id" '.id == $id and .registration_interval_secs == 900 and .has_password == true' \
  >/dev/null || fail "setting the trunk again made another trunk or lost its password: $again"
# The new interval reaches the carrier: siphon-sip refreshes the binding it holds with the new Expires. Waited
# for before the delete below, because siphon-sip reads a changed trunk as unregistered until that refresh is
# accepted, and a trunk removed in that window is not de-registered at all.
refreshed=""
for _ in $(seq 60); do
  if [ "$(said "$registrar_container" "expires=900 source=")" -ge 1 ]; then
    refreshed=1
    break
  fi
  sleep 1
done
[ -n "$refreshed" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  fail "the trunk's new registration interval never reached the registrar"
}
moved="$(token_call "$plain_trunk_token" PUT "$token_trunk_path" \
  "$(jq -c '.host = "other.carrier.test"' <<<"$token_trunk_body")")"
[ "$(tail -n 1 <<<"$moved")" = 403 ] || fail "a token without trunks:secrets moved a trunk that holds a password: $moved"
api_call GET /trunks | jq -e --arg name "$token_trunk_name" --arg host "$stack_address" \
  '[.[] | select(.name == $name)] | length == 1 and .[0].host == $host' >/dev/null ||
  fail "the organisation does not have exactly the one trunk, where it was"
[ "$(token_call "$plain_trunk_token" GET "$token_trunks" | tail -n 1)" = 200 ] ||
  fail "the token could not list the organisation's trunks"
token_call "$secret_trunk_token" GET "$token_trunks" | head -n -1 | jq -e --arg name "$token_trunk_name" \
  'any(.[]; .name == $name and .has_password == true)' >/dev/null || fail "the trunk is not in the token's list"
[ "$(said "$registrar_container" "digest=bad")" -eq 0 ] || fail "a refused request reached the registrar with another password"

# In the organisation's own log, as the operator, with the token's name.
api_call GET '/audit?limit=100' | jq -e --arg name "$token_trunk_name" \
  'any(.[]; .action == "trunk.created" and .subject == $name and .actor_kind == "operator"
    and (.token | startswith("issued by siphon-pbx operator-token")))' >/dev/null ||
  fail "the audit log does not name the token beside the operator for the trunk it created"

# Deleting it: the binding is cleared on the wire with Expires: 0, and the trunk is gone.
[ "$(token_call "$plain_trunk_token" DELETE "$token_trunks/$token_trunk_id" | tail -n 1)" = 204 ] ||
  fail "the token could not delete the trunk"
cleared=""
for _ in $(seq 90); do
  if [ "$(said "$registrar_container" "expires=0 digest=")" -ge 1 ]; then
    cleared=1
    break
  fi
  sleep 1
done
[ -n "$cleared" ] || {
  docker logs "$registrar_container" 2>&1 | tail -n 30 >&2
  fail "the deleted trunk was never de-registered"
}
docker rm --force "$registrar_container" >/dev/null 2>&1 || true
registrar_container=""
sip_after="$(docker inspect --format '{{.State.StartedAt}}' "$(compose ps --quiet siphon-sip)")"
[ "$sip_after" = "$sip_before" ] || fail "siphon-sip restarted during this step"

fi
if step 1 "an extension and its credential provisioned with operator tokens register a phone: refused without the credentials scope, refused with a wrong password, and a rotated-away password stops working"; then
# What a provisioning system does for a phone, with no browser: an extension set by its number, and the credential
# the phone registers with issued by a token, against the real registrar. Two tokens, one with extensions:write
# alone and one with extensions:credentials too, so the refusal stands beside the same request succeeding. A
# REGISTER that gets the 200 proves the digests a token caused to be stored are the ones siphon-sip checks, with
# its credential cache on, so each refusal (a wrong password, the password a rotate replaced) has its 200 beside
# it. The number is derived, and kept afterwards, as the step that rotates a credential does: registrations are
# shared state for the run. Port 5195 is this step's own.
plain_extension_token="$(provisioning_token extension-plain extensions:read,extensions:write)"
sleep 1
credential_extension_token="$(provisioning_token extension-credential extensions:read,extensions:write,extensions:credentials)"
[[ "$plain_extension_token" == spbx_op_* && "$credential_extension_token" == spbx_op_* ]] ||
  fail "the extension tokens were not issued"
office_id="$(operator_call GET /operator/organisations | jq -r '.[] | select(.hostnames | index("office.test")) | .id')"
[ -n "$office_id" ] && [ "$office_id" != null ] || fail "the office's id was not found"
provisioned_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$provisioned_extension" ] || fail "no numeric extension to derive a free one from"
provisioned_path="/operator/organisations/$office_id/extensions/$provisioned_extension"
provisioned_registers() {
  register_phone office.test "$provisioned_extension" "$1" 10s 5195 || {
    tail -n 40 "$work/sipp-register-$provisioned_extension-5195.log" >&2
    fail "the provisioned extension $provisioned_extension did not register with $2"
  }
}
provisioned_refuses() {
  if register_phone office.test "$provisioned_extension" "$1" 5s 5195; then
    fail "the provisioned extension $provisioned_extension still registered with $2"
  fi
}

# Created (201) by the token with extensions:write; it is the organisation's own extension, with no credential.
created="$(token_call "$plain_extension_token" PUT "$provisioned_path" '{"name": "Provisioned", "voicemail": false}')"
[ "$(tail -n 1 <<<"$created")" = 201 ] || fail "the token with extensions:write could not create the extension: $created"
api_call GET /extensions | jq -e --arg number "$provisioned_extension" \
  'any(.[]; .number == $number and .name == "Provisioned")' >/dev/null ||
  fail "the extension a token created is not in the organisation's own list"
# Set again it is the same extension (200), not another.
again="$(token_call "$plain_extension_token" PUT "$provisioned_path" '{"name": "Provisioned", "voicemail": false}')"
[ "$(tail -n 1 <<<"$again")" = 200 ] || fail "setting the extension again was not answered 200: $again"
# Without extensions:credentials no credential is issued, and the message says which scope it lacked.
refused="$(token_call "$plain_extension_token" POST "$provisioned_path/credential")"
[ "$(tail -n 1 <<<"$refused")" = 403 ] || fail "a token without extensions:credentials issued a credential: $refused"
head -n -1 <<<"$refused" | jq -e '.error.code == "missing_scope" and (.error.message | contains("extensions:credentials"))' \
  >/dev/null || fail "the credential was refused for the wrong reason: $refused"
api_call GET /credentials | jq -e --arg number "$provisioned_extension" 'all(.[]; .number != $number)' >/dev/null ||
  fail "a refused request issued a credential"

# With it: 201, the password in that answer only.
issued="$(token_call "$credential_extension_token" POST "$provisioned_path/credential")"
[ "$(tail -n 1 <<<"$issued")" = 201 ] || fail "the token with extensions:credentials could not issue a credential: $issued"
issued="$(head -n -1 <<<"$issued")"
jq -e --arg number "$provisioned_extension" '.username == $number and .realm == "office.test"' <<<"$issued" >/dev/null ||
  fail "the credential is not for the extension in the organisation's realm: $issued"
first_password="$(jq -r .password <<<"$issued")"
[ -n "$first_password" ] && [ "$first_password" != null ] || fail "the credential carried no password"
api_call GET /credentials | jq -e --arg password "$first_password" '(tostring | contains($password)) | not' >/dev/null ||
  fail "the password is in an answer other than the one that issued it"
# The phone registers with it, and not with another password.
provisioned_registers "$first_password" "the password a token issued"
provisioned_refuses "not-the-password" "a wrong password"
provisioned_registers "$first_password" "the password a token issued, after a refused one"

# A rotate retires the old password at once and the new one registers.
rotated="$(token_call "$credential_extension_token" POST "$provisioned_path/credential")"
[ "$(tail -n 1 <<<"$rotated")" = 201 ] || fail "the credential was not rotated: $rotated"
second_password="$(head -n -1 <<<"$rotated" | jq -r .password)"
[ -n "$second_password" ] && [ "$second_password" != null ] && [ "$second_password" != "$first_password" ] ||
  fail "the rotated credential carried no new password"
provisioned_registers "$second_password" "the rotated password"
provisioned_refuses "$first_password" "the password a rotate replaced"

# Revoked, the phone cannot register at all; a console session or a token without the scope never could have.
[ "$(token_call "$credential_extension_token" DELETE "$provisioned_path/credential" | tail -n 1)" = 204 ] ||
  fail "the credential was not revoked"
provisioned_refuses "$second_password" "a revoked credential's password"
[ "$(token_call "$plain_extension_token" DELETE "$provisioned_path/credential" | tail -n 1)" = 403 ] ||
  fail "a token without extensions:credentials revoked a credential"

# In the organisation's own log, as the operator, with the token's name; and nowhere does it hold a password.
audit_log="$(api_call GET '/audit?limit=200')"
for action in extension.created credential.issued credential.revoked; do
  jq -e --arg number "$provisioned_extension" --arg action "$action" \
    'any(.[]; .action == $action and .subject == $number and .actor_kind == "operator"
      and (.token | startswith("issued by siphon-pbx operator-token")))' <<<"$audit_log" >/dev/null ||
    fail "the audit log does not name the token beside the operator for $action"
done
[[ "$audit_log" != *"$first_password"* && "$audit_log" != *"$second_password"* ]] ||
  fail "a password is in the audit log"

fi
if step 3 "numbers and the default flow set with operator tokens: an organisation made by a token is given the default flow, a number is attached and a call to it reaches the flow, and detached the same call reaches nothing"; then
# What a provisioning system does after it has made an organisation and its trunk: give it the flow that hands
# every call to the voice bot, and lead a number to it, all with operator tokens and no browser. Three tokens,
# one scope family each, so every refusal stands beside the same request made with the scope it needs. The
# call proves what a 201 cannot: the number is claimed by the flow in the database the call is routed from,
# so it is answered by the voice bot, and once the number is detached the same call is a 404 where it was
# answered a moment before. The number is this step's own (+15550388), and the SIPp port 5198.
number_org_token="$(provisioning_token number-org organisations:read,organisations:write)"
sleep 1
number_flow_token="$(provisioning_token number-flow flows:write)"
sleep 1
number_number_token="$(provisioning_token number-number numbers:read,numbers:write)"
[[ "$number_org_token" == spbx_op_* && "$number_flow_token" == spbx_op_* && "$number_number_token" == spbx_op_* ]] ||
  fail "the number tokens were not issued"
number_dialled="+15550388"
number_status() { tail -n 1 <<<"$1"; }
number_body() { head -n -1 <<<"$1"; }

# The organisation, its hostname and its administrator, all from the first token: an organisation of its own, so
# its call records are its administrator's to read and nothing of the office's is touched.
number_created="$(token_call "$number_org_token" POST /operator/organisations \
  '{"name": "Number Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}')"
[ "$(number_status "$number_created")" = 201 ] || fail "the token could not create the organisation: $number_created"
number_org="$(number_body "$number_created" | jq -r .id)"
[ "$(number_status "$(token_call "$number_org_token" POST "/operator/organisations/$number_org/hostnames" \
  '{"hostname": "number-branch.test"}')")" = 201 ] || fail "the token could not give the organisation a hostname"
number_invite="$(token_call "$number_org_token" POST "/operator/organisations/$number_org/invite" \
  '{"email": "number-branch@example.com"}')"
[ "$(number_status "$number_invite")" = 201 ] || fail "the token could not invite the administrator: $number_invite"
number_link="$(number_body "$number_invite" | jq -r .link)"
number_cookies="$work/number-branch-cookies"
number_admin() { request number-branch.test "$number_cookies" "$@"; }
number_admin POST /setup "$(jq -cn --arg invite "${number_link##*invite=}" '{invite: $invite, setup: {
  organisation: {name: "Number Branch", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Jo Branch", password: "correct horse battery staple"}, extensions: null}}')" \
  >/dev/null || fail "the new organisation's administrator could not be set up"
number_admin GET /flows | jq -e 'length == 0' >/dev/null ||
  fail "the organisation was made with a flow it was not given: $(number_admin GET /flows)"
number_flow_path="/operator/organisations/$number_org/default-flow"
number_path="/operator/organisations/$number_org/numbers"

# The deployment's voice bot: the default flow needs one. When the stack already has the operator's (an earlier
# step set it, and its secret is known here), it is used as it is. Otherwise one is set here and taken away at
# the end, and the flow is refused with its own code until it is.
number_bot_set_here=""
if operator_call GET /operator/voice-bot | jq -e '. != null' >/dev/null; then
  [ -n "${operator_bot_secret:-}" ] || fail "the deployment has a voice bot this step does not know the secret of"
  number_bot_secret="$operator_bot_secret"
else
  refused="$(token_call "$number_flow_token" POST "$number_flow_path")"
  [ "$(number_status "$refused")" = 409 ] || fail "the default flow was applied with no voice bot to hand calls to: $refused"
  number_body "$refused" | jq -e '.error.code == "no_deployment_voice_bot"' >/dev/null ||
    fail "the default flow was refused for the wrong reason: $refused"
  number_admin GET /flows | jq -e 'length == 0' >/dev/null || fail "a refused default flow left a flow behind"
  number_bot_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  operator_call PUT /operator/voice-bot "$(jq -cn --arg endpoint "ws://$stack_address:$BOT_PORT/stream" \
    --arg secret "$number_bot_secret" '{name: "Operator receptionist", endpoint: $endpoint, secret: $secret}')" >/dev/null ||
    fail "the deployment's voice bot could not be set"
  number_bot_set_here=1
fi

# Neither of the other tokens may apply the flow; the token that may does, once.
[ "$(number_status "$(token_call "$number_number_token" POST "$number_flow_path")")" = 403 ] ||
  fail "a token with numbers:write applied the default flow"
[ "$(number_status "$(token_call "$number_org_token" POST "$number_flow_path")")" = 403 ] ||
  fail "a token with organisations:write applied the default flow"
number_admin GET /flows | jq -e 'length == 0' >/dev/null || fail "a refused default flow left a flow behind"
number_applied="$(token_call "$number_flow_token" POST "$number_flow_path")"
[ "$(number_status "$number_applied")" = 201 ] || fail "the token with flows:write could not apply the default flow: $number_applied"
number_flow="$(number_body "$number_applied" | jq -r .flow_id)"
[ -n "$number_flow" ] && [ "$number_flow" != null ] || fail "the default flow's id was not answered"
number_admin GET /flows | jq -e --arg id "$number_flow" 'length == 1 and .[0].id == $id
  and .[0].name == "Every call to the voice bot" and .[0].live_version == 1 and .[0].catch_all == true' >/dev/null ||
  fail "the organisation's own list does not show the default flow, live: $(number_admin GET /flows)"
# Again: a flow of that name is there, said with its id so a retry is recognised, and it is still one flow.
number_again="$(token_call "$number_flow_token" POST "$number_flow_path")"
[ "$(number_status "$number_again")" = 409 ] || fail "the default flow was applied twice: $number_again"
number_body "$number_again" | jq -e --arg id "$number_flow" '.error.code == "flow_exists" and .error.flow_id == $id' >/dev/null ||
  fail "the second apply did not say which flow exists: $number_again"
number_admin GET /flows | jq -e 'length == 1' >/dev/null || fail "a second apply made a second flow"

# A flow may claim only numbers its organisation owns, and nothing but the token has been at this organisation,
# so the number is not its own yet: the attach is refused with the words the administrator's own publish gives,
# and writes no version. Owning it is the numbers:write token's too, and no other token's.
number_owned_path="/operator/organisations/$number_org/owned-numbers"
number_refused="$(token_call "$number_number_token" PUT "$number_path/$number_dialled" '{"flow": "default"}')"
[ "$(number_status "$number_refused")" = 422 ] || fail "a number the organisation does not own was attached: $number_refused"
number_body "$number_refused" | jq -e '.error.message | contains("is not one of the organisation")' >/dev/null ||
  fail "the attach of an unowned number was refused for the wrong reason: $number_refused"
number_admin GET "/flows/$number_flow/versions" | jq -e 'length == 1' >/dev/null ||
  fail "the refused attach made a version"
[ "$(number_status "$(token_call "$number_flow_token" POST "$number_owned_path" "$(jq -cn --arg number "$number_dialled" '{from: $number}')")")" = 403 ] ||
  fail "a token with flows:write made the organisation own a number"
number_owned="$(token_call "$number_number_token" POST "$number_owned_path" "$(jq -cn --arg number "$number_dialled" '{from: $number}')")"
[ "$(number_status "$number_owned")" = 201 ] || fail "the number was not made the organisation's own: $number_owned"
number_entry="$(number_body "$number_owned" | jq -r .id)"
number_admin GET /trunks/numbers | jq -e --arg number "$number_dialled" 'any(.[]; .from == $number)' >/dev/null ||
  fail "the organisation's own list under Trunks does not show the number: $(number_admin GET /trunks/numbers)"

# Attached by the default flow's name: 201 and a version of its own; again it is 200 and writes nothing.
number_put="$(token_call "$number_number_token" PUT "$number_path/$number_dialled" '{"flow": "default"}')"
[ "$(number_status "$number_put")" = 201 ] || fail "the number was not attached: $number_put"
number_body "$number_put" | jq -e --arg id "$number_flow" --arg number "$number_dialled" \
  '.number == $number and .flow_id == $id and .live_version == 2' >/dev/null ||
  fail "the attach did not say which flow and version: $number_put"
number_put="$(token_call "$number_number_token" PUT "$number_path/$number_dialled" "$(jq -cn --arg id "$number_flow" '{flow_id: $id}')")"
[ "$(number_status "$number_put")" = 200 ] || fail "attaching the same number again was not answered 200: $number_put"
number_admin GET /flows | jq -e --arg number "$number_dialled" '.[0].live_version == 2 and .[0].numbers == [$number]
  and .[0].draft_changed == false' >/dev/null ||
  fail "the organisation's own list does not show the number on version 2 alone: $(number_admin GET /flows)"
number_admin GET "/flows/$number_flow/versions" | jq -e 'length == 2' >/dev/null ||
  fail "attaching the same number twice made a version more than once"
# The scopes: the flow token reads and writes no number, and the number token lists what it attached.
[ "$(number_status "$(token_call "$number_flow_token" PUT "$number_path/+15550389" '{"flow": "default"}')")" = 403 ] ||
  fail "a token with flows:write attached a number"
number_listed="$(token_call "$number_number_token" GET "$number_path")"
[ "$(number_status "$number_listed")" = 200 ] || fail "the numbers could not be listed: $number_listed"
number_body "$number_listed" | jq -e --arg id "$number_flow" --arg number "$number_dialled" \
  '.numbers == [{number: $number, flow_id: $id, flow_name: "Every call to the voice bot"}]
   and .ranges == [] and .catch_all == {flow_id: $id, flow_name: "Every call to the voice bot"}' >/dev/null ||
  fail "the listing is not what was attached: $number_listed"

# A call to the number reaches the flow and, through it, the deployment's voice bot.
number_bot_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work:/out" "$python_image" \
  python /scenarios/stub_bot.py --host "$stack_address" --port "$BOT_PORT" \
  --pbx "http://$stack_address:8080" --secret "$number_bot_secret" --other-secret "not-the-bots-secret-$run" \
  --finish --listen-secs 4 --linger-secs 1 --calls 1 --result /out/bot-number.json)"
number_listening=""
for _ in $(seq 40); do
  if docker logs "$number_bot_container" 2>&1 | grep "is listening on" >/dev/null; then
    number_listening=1
    break
  fi
  sleep 0.25
done
[ -n "$number_listening" ] || {
  docker logs "$number_bot_container" 2>&1 | tail -n 20 >&2
  fail "the stub standing in for the deployment's bot did not start listening for the attached number"
}
number_call_id="e2e-number-attached-$run@example.invalid"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_voice_bot_uac.xml -i "$stack_address" -p 5198 -mi "$stack_address" -mp 6198 \
  -s "$number_dialled" -cid_str "$number_call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$number_call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$number_call_id.log" >&2
  docker logs "$number_bot_container" 2>&1 | tail -n 20 >&2
  fail "the call to the attached number did not complete through the voice bot"
}
timeout 30 docker wait "$number_bot_container" >/dev/null 2>&1 || true
docker logs "$number_bot_container" >"$work/bot-number.log" 2>&1 || true
docker rm --force "$number_bot_container" >/dev/null 2>&1 || true
number_record=""
for _ in $(seq 20); do
  number_record="$(number_admin GET "/calls?call_id=$(uri_encoded "$number_call_id")" | jq -c '.[0] // empty')"
  [ -n "$number_record" ] && break
  sleep 0.5
done
[ -n "$number_record" ] || fail "the organisation kept no record of the call $number_call_id"
jq -e --arg flow "$number_flow" '.final_code == 200 and .flow_id == $flow and .flow_version == 2
  and .outcome.outcome == "hung_up" and .outcome.node == "bot-finished"
  and (.trace | any(.node == "voice-bot" and .step == "left" and .port == "completed"))' \
  <<<"$number_record" >/dev/null ||
  fail "the call to the attached number did not reach the default flow and its bot: $number_record"
[ -s "$work/bot-number.json" ] || fail "the stub standing in for the deployment's bot wrote no summary"
jq -e 'length == 1 and .[0].brief_status == 200 and .[0].report_status == 204 and .[0].audio_frames_in > 25' \
  <"$work/bot-number.json" >/dev/null ||
  fail "the deployment's bot did not serve the call to the attached number: $(cat "$work/bot-number.json")"
# The office, whose carrier placed the call, kept no record of it: it is the new organisation's alone.
api_call GET "/calls?call_id=$(uri_encoded "$number_call_id")" | jq -e 'length == 0' >/dev/null ||
  fail "the call was recorded against the office as well"

# Detached: 204, and 404 for a second; the number is nobody's again, and the same call is answered 404 where it
# reached the bot a moment ago. The call that reached the flow is the control for the one that does not.
[ "$(number_status "$(token_call "$number_flow_token" DELETE "$number_path/$number_dialled")")" = 403 ] ||
  fail "a token with flows:write detached a number"
[ "$(number_status "$(token_call "$number_number_token" DELETE "$number_path/$number_dialled")")" = 204 ] ||
  fail "the number was not detached"
[ "$(number_status "$(token_call "$number_number_token" DELETE "$number_path/$number_dialled")")" = 404 ] ||
  fail "detaching the same number twice was not answered 404"
number_admin GET /flows | jq -e '.[0].live_version == 3 and .[0].numbers == []' >/dev/null ||
  fail "the organisation's own list still shows the number: $(number_admin GET /flows)"
place_call "$number_dialled" 404 "e2e-number-detached-$run@example.invalid"
# Free of any flow, the entry goes: 204, and 404 for a second.
[ "$(number_status "$(token_call "$number_number_token" DELETE "$number_owned_path/$number_entry")")" = 204 ] ||
  fail "the owned number was not removed"
[ "$(number_status "$(token_call "$number_number_token" DELETE "$number_owned_path/$number_entry")")" = 404 ] ||
  fail "removing the same owned number twice was not answered 404"
number_admin GET "/calls?call_id=$(uri_encoded "e2e-number-detached-$run@example.invalid")" |
  jq -e 'all(.[]; .flow_id != "'"$number_flow"'")' >/dev/null ||
  fail "the call to the detached number still reached the default flow"

# In the organisation's own log, as the operator, with the token's name, for each of the writes above.
number_audit="$(number_admin GET '/audit?limit=100')"
for number_action in number.added number.removed flow.created flow.published flow.number_attached flow.number_detached; do
  jq -e --arg number_wanted "$number_action" 'any(.[]; .action == $number_wanted and .actor_kind == "operator"
    and (.token | startswith("issued by siphon-pbx operator-token")))' <<<"$number_audit" >/dev/null ||
    fail "the audit log does not name the token beside the operator for $number_action"
done
if [ -n "$number_bot_set_here" ]; then
  operator_call DELETE /operator/voice-bot >/dev/null || fail "the voice bot this step set could not be removed"
fi

fi
if step 1 "a feature code dialled from one of the organisation's own phones flips an override, and the same code from a stranger does nothing"; then
# Everything here is on the wire against the real stack. The flipping is proved by reading the override
# back through the API after the call, not by a log line: a handler that answered the call and wrote
# nothing would pass every assertion about the SIP ladder, which is exactly the hollow-handler shape.
#
# A code is only ever reached by a phone registered to the organisation, so the phone registers from the
# very port it is about to dial from, and that binding has to reach siphon-pbx before the INVITE does.
code_toggle="$(api_call POST /toggles '{"name": "Night service", "on": false}' | jq -r .id)"
[ -n "$code_toggle" ] && [ "$code_toggle" != null ] || fail "no override was created for the feature code"
wav_file "$work/confirm.wav" 700 8000 1
code_prompt="$(upload_prompt "The office is now closed" "$work/confirm.wav")"
[ -n "$code_prompt" ] && [ "$code_prompt" != null ] || fail "no confirmation prompt was uploaded"

# Two codes: one that turns it on and says so, one that flips it and says nothing. The flip is the one
# that discriminates — an implementation echoing the request back gets `on` right and `flip` wrong.
api_call POST /feature-codes "$(jq -cn --arg toggle "$code_toggle" --arg prompt "$code_prompt" '{
  code: "*72", name: "Night service on", confirmation: $prompt,
  action: { kind: "set_toggle", toggle: $toggle, state: "on" }
}')" >/dev/null || fail "*72 was not claimed"
api_call POST /feature-codes "$(jq -cn --arg toggle "$code_toggle" '{
  code: "*73", name: "Night service, the other way",
  action: { kind: "set_toggle", toggle: $toggle, state: "flip" }
}')" >/dev/null || fail "*73 was not claimed"

# A code may not be anything a number could be. Refused by the API, so the namespaces cannot be made to
# overlap from outside whatever the Rust tests say about the validators.
for not_a_code in 201 +15550100 72; do
  [ "$(office_status_for POST /feature-codes "$(jq -cn --arg code "$not_a_code" --arg toggle "$code_toggle" '{
    code: $code, name: "Not a code",
    action: { kind: "set_toggle", toggle: $toggle, state: "on" }
  }')")" = 422 ] || fail "$not_a_code was accepted as a feature code"
done

api_call GET /toggles | jq -e --arg id "$code_toggle" 'any(.[]; .id == $id and .on == false)' >/dev/null ||
  fail "the override was not off before the code was dialled"

# An extension of its own, derived rather than borrowed, and retired at the end of the step.
# Registrations are shared state for the whole run: 201 already has bindings from three other ports by
# now, and the registrar's `max_contacts` answers a fourth **503 rather than evicting one** — so reusing
# 201 here would either fail outright or, worse, pass on this machine and break a later step on a faster
# one. Nothing downstream should inherit a binding this step added either.
code_extension="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max + 1 end')"
[ -n "$code_extension" ] || fail "no numeric extension to derive a free one from"
api_call POST /extensions "$(jq -cn --arg number "$code_extension" \
  '{number: $number, name: "Feature codes", voicemail: false}')" >/dev/null
code_password="$(api_call POST "/extensions/$code_extension/credential" | jq -r .password)"
[ -n "$code_password" ] && [ "$code_password" != null ] ||
  fail "no credential was issued for extension $code_extension"
register_phone office.test "$code_extension" "$code_password" 30s 5091 || {
  tail -n 40 "$work/sipp-register-$code_extension-5091.log" >&2
  fail "extension $code_extension did not register from the port it dials the feature code from"
}
code_source=""
for _ in $(seq 40); do
  code_source="$(api_call GET /extensions/registrations |
    jq -r --arg number "$code_extension" \
      '[.[] | select(.number == $number) | .contacts[] | .source // empty |
        select(test(":5091;"))] | first // empty')"
  if [ -n "$code_source" ]; then
    break
  fi
  sleep 0.5
done
[ -n "$code_source" ] ||
  fail "extension $code_extension's binding from port 5091 never reached siphon-pbx, so no feature code \
can be tied to the phone dialling it"

# ── The code, from the phone that is entitled to it. Answered, the confirmation played, then hung up.
code_call="e2e-code-on-$run@example.invalid"
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml -i "$stack_address" -p 5091 \
  -s '*72' -cid_str "$code_call" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$code_call.log" 2>&1; then
  tail -n 40 "$work/sipp-$code_call.log" >&2
  fail "dialling *72 from the organisation's own phone did not complete"
fi

# **THE SIDE EFFECT.** The override really moved, read back the way an operator reads it.
code_on=""
for _ in $(seq 20); do
  code_on="$(api_call GET /toggles | jq -r --arg id "$code_toggle" '.[] | select(.id == $id) | .on')"
  if [ "$code_on" = true ]; then
    break
  fi
  sleep 0.5
done
[ "$code_on" = true ] || fail "dialling *72 answered the call but left the override off"

# And the call is recorded as the phone's own, dialling the code, so the call log answers who did it.
record="$(call_record "$code_call")"
jq -e --arg number "$code_extension" '.caller_extension == $number' <<<"$record" >/dev/null ||
  fail "the feature code's call does not say which extension dialled it: $record"
jq -e '.dialled_number == "*72"' <<<"$record" >/dev/null ||
  fail "the feature code's call does not say which code was dialled: $record"
# It ran as a flow, through the one executor, with the override step in its path trace — not through a
# second dialplan of its own.
jq -e '[.trace[].node] | index("action") != null' <<<"$record" >/dev/null ||
  fail "the feature code's call has no override step in its path: $record"
jq -e 'any(.trace[]; .step == "note" and (.text | test("switched on")))' <<<"$record" >/dev/null ||
  fail "the call's trace does not say what the override became: $record"

# ── THE REFUSAL, on the wire: the same code, from a source nothing has registered. It reaches no code,
# falls through to the number lookup where `*72` claims nothing, and is answered 404. The override is
# read again afterwards and must be untouched, which is the assertion that would fail if the gate were
# taken from the spoofable Request-URI host instead of from the registrar.
place_call '*72' 404 "e2e-code-stranger-$run@example.invalid"
api_call GET /toggles | jq -e --arg id "$code_toggle" 'any(.[]; .id == $id and .on == true)' >/dev/null ||
  fail "an unregistered source changed the override by dialling the code"

# ── The flip, from the entitled phone: it must go OFF, because that is what the switch now is. This is
# the case an implementation that echoed the request back would get wrong.
flip_call="e2e-code-flip-$run@example.invalid"
# `*73` plays nothing, so the flow sets the switch and hangs up without answering: the caller's own
# final response is the 480 a hang-up before an answer sends. That is the shape a code with no
# confirmation prompt has, so this step covers both halves of that choice too.
sed 's/EXPECTED_STATUS/480/' "$here/invite_final_uac.xml" >"$work/scenarios/invite_flip.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_flip.xml -i "$stack_address" -p 5091 \
  -s '*73' -cid_str "$flip_call" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$flip_call.log" 2>&1; then
  tail -n 40 "$work/sipp-$flip_call.log" >&2
  fail "dialling *73 from the organisation's own phone did not complete"
fi
code_off=""
for _ in $(seq 20); do
  code_off="$(api_call GET /toggles | jq -r --arg id "$code_toggle" '.[] | select(.id == $id) | .on')"
  if [ "$code_off" = false ]; then
    break
  fi
  sleep 0.5
done
[ "$code_off" = false ] ||
  fail "dialling the flip code left the override on, so the flip wrote what was asked for rather than \
the opposite of what the switch was"

# The override cannot be deleted while a code flips it, and the refusal names the code.
delete_refused="$(office_status_for DELETE "/toggles/$code_toggle")"
[ "$delete_refused" = 409 ] ||
  fail "an override a feature code flips was deleted anyway (status $delete_refused)"

# Retire what this step added, so the next step inherits neither the binding nor the extension. Deleting
# the extension takes its registration with it, which is what keeps the registrar's per-extension
# ceiling a property of the run rather than of the order the steps happen to be in.
office_status_for DELETE "/extensions/$code_extension" >/dev/null
for _ in $(seq 20); do
  if [ -z "$(api_call GET /extensions/registrations |
    jq -r --arg number "$code_extension" '[.[] | select(.number == $number)] | first // empty')" ]; then
    break
  fi
  sleep 0.5
done
api_call GET /extensions |
  jq -e --arg number "$code_extension" 'all(.[]; .number != $number)' >/dev/null ||
  fail "the feature code's own extension $code_extension outlived its step"

fi
if step 1 "call pickup: a call ringing at one desk is taken at another, the phone that was rung is stopped, and the two talk"; then
# **THE STEP CALL PICKUP EXISTS FOR, and the one thing no unit test can reach: a pickup is one call
# commanding another.** A caller is rung at one extension; while it is still ringing, a second phone dials
# the pickup code; and what has to come out of that is three things at once — the phone that was rung
# stopped ringing, the caller answered, and the two joined with audio crossing. Any two of the three
# without the last is a pickup that looks like it worked.
#
# **The rung phone's own exit status is the proof it was stopped.** `phone_rings_on_connecting_uas.xml`
# alerts, waits for a CANCEL, answers it and sends a 487; `phone_passed` then reads its verdict. A step
# that only asserted the caller's side would pass against a pickup that joined the two and left the other
# desk ringing on, which is the worst outcome of the three: somebody picks up a call that is already
# somewhere else.
#
# **That scenario and NOT the bridging dial's `phone_rings_on_uas.xml`**: this ring has nothing before it,
# so the caller is still waiting and the phone is offered the caller's own media by a connecting dial. The
# bridging one was written against that dial's ladder; when it still asserted an *offerless* INVITE,
# reusing it here failed on that check before the phone had sent anything, and the step then read as "the
# phone never alerted" while it had alerted perfectly. One run.
#
# **Both parties are SIPp on plain RTP, which is what makes the audio provable.** A pickup to one of the
# organisation's real phones could not be measured this far — the phone profile offers RTP/SAVP and SIPp
# cannot encrypt — so the pair here is a carrier-shaped caller and a registered phone that answers plain,
# and siphon-rtp's own per-leg counters say whether the sound crossed.
#
# Two extensions of its own, derived ten clear of the live range and from one read, for the reason the
# queue step records: the steps above both derive *and delete* extensions, so `max + 1` can hand back a
# number this run has already used, whose registration may still be bound at a port nobody listens on.
pickup_highest="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max end')"
[ -n "$pickup_highest" ] || fail "no numeric extension to derive free ones from for the pickup"
pickup_rung="$((pickup_highest + 20))"
pickup_picker="$((pickup_highest + 21))"
for pickup_pair in "$pickup_rung:Rung at this desk" "$pickup_picker:Picks it up"; do
  api_call POST /extensions "$(jq -cn --arg number "${pickup_pair%%:*}" --arg name "${pickup_pair#*:}" \
    '{number: $number, name: $name, voicemail: false}')" >/dev/null
done
pickup_rung_password="$(api_call POST "/extensions/$pickup_rung/credential" | jq -r .password)"
pickup_picker_password="$(api_call POST "/extensions/$pickup_picker/credential" | jq -r .password)"
[ -n "$pickup_rung_password" ] && [ "$pickup_rung_password" != null ] &&
  [ -n "$pickup_picker_password" ] && [ "$pickup_picker_password" != null ] ||
  fail "no credentials were issued for the pickup's two extensions"

# The code. One row serves every extension: dialled bare it takes whatever is ringing, and with an
# extension after it, that one's call.
api_call POST /feature-codes '{"code": "*8", "name": "Pick up", "action": {"kind": "pick_up"}}' >/dev/null ||
  fail "*8 was not claimed as a pickup code"
# A pickup code cannot announce anything — taking the call puts the two people straight through — and the
# API refuses one that tries, so a field nothing reads cannot be stored.
[ "$(office_status_for POST /feature-codes "$(jq -cn --arg prompt "$code_prompt" \
  '{code: "#8", name: "Pick up and say so", confirmation: $prompt, action: {kind: "pick_up"}}')")" = 422 ] ||
  fail "a pickup code was allowed to carry a confirmation prompt"

# Both phones register from the very ports they will use: the rung one is dialled at the address-of-record
# it registered under, and the picker's feature code is found only for a call tied to its own live binding.
register_phone office.test "$pickup_rung" "$pickup_rung_password" 30s 5104 || {
  tail -n 40 "$work/sipp-register-$pickup_rung-5104.log" >&2
  fail "the pickup's rung extension $pickup_rung did not register"
}
register_phone office.test "$pickup_picker" "$pickup_picker_password" 30s 5106 || {
  tail -n 40 "$work/sipp-register-$pickup_picker-5106.log" >&2
  fail "the pickup's picking extension $pickup_picker did not register"
}
# Both bindings have to have reached siphon-pbx before the calls: the ring dials the address-of-record the
# rung phone registered under, and the code is resolved against the picker's own registration.
for pickup_binding in "$pickup_rung:5104" "$pickup_picker:5106"; do
  pickup_seen=""
  for _ in $(seq 40); do
    pickup_seen="$(api_call GET /extensions/registrations |
      jq -r --arg number "${pickup_binding%%:*}" --arg port ":${pickup_binding#*:};" \
        '[.[] | select(.number == $number) | .contacts[] | .source // empty |
          select(contains($port))] | first // empty')"
    if [ -n "$pickup_seen" ]; then
      break
    fi
    sleep 0.5
  done
  [ -n "$pickup_seen" ] ||
    fail "the binding for extension ${pickup_binding%%:*} from port ${pickup_binding#*:} never reached \
siphon-pbx, so every assertion below would be measuring the wrong thing"
done

# A flow that rings the one extension for a full minute, so the pickup lands while the phone is alerting
# rather than racing a ring timeout. A flow rather than a directly-dialled extension: the caller here is a
# carrier-shaped source, and an auto-rung extension is reached only through the organisation's own SIP
# domain in the Request-URI.
pickup_flow="$(publish_flow "$(jq -cn --arg extension "$pickup_rung" '{
  name: "Rings one desk, picked up at another",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550134"]}},
    {id: "desk", position: {x: 200, y: 0},
     block: {type: "ring_extension", extension: $extension, timeout_secs: 60}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [{from: "inbound", port: "next", to: "desk"},
          {from: "desk", port: "no_answer", to: "bye"},
          {from: "desk", port: "busy", to: "bye"},
          {from: "desk", port: "unavailable", to: "bye"}]
}')")"

cp "$here/phone_rings_on_connecting_uas.xml" "$work/scenarios/phone_rings_on_connecting_uas.xml"
cp "$here/invite_picked_up_uac.xml" "$work/scenarios/invite_picked_up_uac.xml"
cp "$here/invite_picks_up_uac.xml" "$work/scenarios/invite_picks_up_uac.xml"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"

# The desk that is rung and never answers. Detached, because it has to be alerting while the pickup is
# dialled.
pickup_rung_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_connecting_uas.xml \
  -i "$stack_address" -p 5104 -mi "$stack_address" -mp 6186 \
  -m 1 -timeout 120s)"
# The caller, also detached: it has to be ringing while the code is dialled, and it is the party whose
# audio the counters below are read over.
pickup_call="e2e-picked-up-$run@example.invalid"
pickup_caller_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_picked_up_uac.xml \
  -i "$stack_address" -p 5105 -mi "$stack_address" -mp 6190 \
  -s +15550134 -cid_str "$pickup_call" \
  -m 1 -timeout 120s -timeout_error "$stack_address:5060")"

pickup_failed() {
  for pickup_container in "$pickup_caller_container" "$pickup_rung_container"; do
    docker logs "$pickup_container" 2>&1 | tail -n 30 >&2 || true
    docker rm --force "$pickup_container" >/dev/null 2>&1 || true
  done
  fail "$1"
}

# **The ring has to be under way before the code is dialled.** A `*8` that arrives first finds nothing
# ringing and takes the block's `nothing_ringing` port, which is a different outcome and a later
# assertion, so the whole step would be measuring something else.
#
# Waited on through siphon-sip's own live-call list, which is where a *branch* shows: the call appears the
# moment it is handed over, and a branch only once the flow has reached its ring block, so the branch is
# the fact that means a phone is being rung. The step above that reads this list is the precedent.
#
# **Not read from the phone's own log, which was the first attempt and cannot work**: a SIPp `<log>`
# action goes to its log *file* and needs `-trace_logs`, so it never reaches `docker logs` and `said`
# answers 0 for ever. Nothing else in this harness reads a `<log>` line, which is why nothing else has
# met it. That the phone really alerted is proven anyway, twice and on the wire: the caller's scenario
# *requires* the 180 this phone sends, and the phone's own scenario requires the CANCEL that stops it.
pickup_ringing=""
for _ in $(seq 60); do
  pickup_ringing="$(operator_call GET /operator/system/calls |
    jq -c --arg id "$pickup_call" 'first(.value[] | select(.call_id == $id)) // empty')"
  if [ -n "$pickup_ringing" ] && [ "$(jq '.branches | length' <<<"$pickup_ringing")" -ge 1 ]; then
    break
  fi
  sleep 0.5
done
[ -n "$pickup_ringing" ] && [ "$(jq '.branches | length' <<<"$pickup_ringing")" -ge 1 ] ||
  pickup_failed "no phone was being rung for the call to be picked up, so there was nothing to pick up"

engine_lines_before="$(engine_log | wc -l)"

# ── THE PICKUP. The second phone dials the code and is joined to the caller.
printf 'SEQUENTIAL\n%s;office.test\n' "$pickup_picker" >"$work/scenarios/pickup.csv"
pickup_picker_call="e2e-picks-up-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_picks_up_uac.xml -inf /scenarios/pickup.csv \
  -i "$stack_address" -p 5106 -mi "$stack_address" -mp 6194 \
  -s '*8' -cid_str "$pickup_picker_call" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$pickup_picker_call.log" 2>&1; then
  tail -n 40 "$work/sipp-$pickup_picker_call.log" >&2
  pickup_failed "dialling the pickup code did not take the ringing call"
fi

# **The phone that was rung was stopped, read off its own exit status.** Its scenario waits for a CANCEL
# and answers it, so this is the wire saying the phones were stopped rather than left ringing on while
# somebody else took the call.
phone_passed "$pickup_rung_container" \
  "the desk a picked-up call was ringing at is CANCELled rather than left ringing"
docker rm --force "$pickup_rung_container" >/dev/null 2>&1 || true
# The caller's own half: answered, re-INVITEd by the bridge, audio, then its BYE.
pickup_caller_status="$(timeout 120 docker wait "$pickup_caller_container" 2>/dev/null || echo "did not finish")"
if [ "$pickup_caller_status" != 0 ]; then
  docker logs "$pickup_caller_container" 2>&1 | tail -n 40 >&2 || true
  docker rm --force "$pickup_caller_container" >/dev/null 2>&1 || true
  fail "the picked-up caller failed its own checks (exit: $pickup_caller_status)"
fi
docker rm --force "$pickup_caller_container" >/dev/null 2>&1 || true

# **THE AUDIO, from the engine's own per-leg counters: the only oracle on this machine that says the two
# parties could hear each other.** Everything above is the ladder, and a pickup that joined two legs with
# no sound between them would pass all of it.
#
# **Each party's leg is identified by its own media socket, not by `near` / `far`.** Three engine sessions
# exist in this window — the picked-up caller's anchor, the picking phone's anchor, and the pair the
# bridge makes — and the first two are single-leg, so a `leg="near"` read across the lot could take a
# counter from the wrong session. The two sockets are unambiguous, and reading them is also the stronger
# assertion: it says the pair that carried audio was these two parties and not some other pairing. The
# same identification the call-out step makes, where the carrier's socket names the leg.
#
# The last line for each socket is the one wanted. A party's anchored session is deleted when the bridge
# forms and reports its counters then; the pair's own session reports at teardown, which is later.
pickup_legs=""
for _ in $(seq 30); do
  pickup_legs="$(engine_log | tail -n +"$((engine_lines_before + 1))" | grep -E 'leg="(near|far)"' || true)"
  if printf '%s\n' "$pickup_legs" | grep -q 'leg="far"'; then
    break
  fi
  sleep 1
done
printf '%s\n' "$pickup_legs" | grep -q 'leg="far"' ||
  fail "siphon-rtp reported no two-leg call for the pickup: $pickup_legs"
# <media port> <counter>: that party's own leg, last reported. The dots of the address are escaped
# because this is a regular expression, where an unescaped one matches any character.
pickup_field() {
  printf '%s\n' "$pickup_legs" | grep "remote=${stack_address//./\\.}:$1\\b" |
    grep -o "$2=[0-9]\+" | cut -d= -f2 | tail -n 1
}
pickup_caller_in="$(pickup_field 6190 packets_in)"
pickup_caller_out="$(pickup_field 6190 packets_out)"
pickup_picker_in="$(pickup_field 6194 packets_in)"
pickup_picker_out="$(pickup_field 6194 packets_out)"
[ -n "$pickup_caller_in" ] && [ -n "$pickup_caller_out" ] &&
  [ -n "$pickup_picker_in" ] && [ -n "$pickup_picker_out" ] ||
  fail "siphon-rtp reported no leg at one of the two parties' own media sockets, so the pair this step \
read is not the pair it joined: $pickup_legs"
# Both parties sent, and the relay carried each one's audio to the other. All four, because any three of
# them hold for a pair that can only be heard in one direction.
[ "$pickup_caller_in" -gt 0 ] ||
  fail "no audio from the picked-up caller reached the relay: $pickup_legs"
[ "$pickup_picker_in" -gt 0 ] ||
  fail "no audio from the phone that picked the call up reached the relay: $pickup_legs"
[ "$pickup_caller_out" -gt 0 ] ||
  fail "the relay carried nothing to the picked-up caller, so it could not hear the phone that took \
its call: $pickup_legs"
[ "$pickup_picker_out" -gt 0 ] ||
  fail "the relay carried nothing to the phone that picked the call up, so it could not hear the \
caller: $pickup_legs"
printf '   (the picked-up pair: the caller sent %s and was sent %s; the phone that took it sent %s and was sent %s)\n' \
  "$pickup_caller_in" "$pickup_caller_out" "$pickup_picker_in" "$pickup_picker_out"

# The call log, on both sides. The picked-up call reads exactly as a ring that extension answered would —
# answered, by the phone that took it — which is what makes a grabbed call indistinguishable in the log
# from one that was simply answered, and is the one thing an operator needs from it.
record="$(call_record "$pickup_call")"
jq -e --arg flow "$pickup_flow" --arg by "$pickup_picker" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "answered" and .outcome.by == $by' <<<"$record" >/dev/null ||
  fail "the picked-up call was kept as $record"
# And the leg that was rung is kept with what really became of it: cancelled, not answered.
jq -e --arg rung "$pickup_rung" '(.legs | length) == 1 and .legs[0].extension_number == $rung
  and .legs[0].outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the desk a picked-up call was ringing at is not kept as cancelled: $(jq -c .legs <<<"$record")"
# The picker's own call says which extension dialled the code and which code it was, so "who grabbed that
# call" is answered by the call log rather than by a second table.
record="$(call_record "$pickup_picker_call")"
jq -e --arg number "$pickup_picker" '.caller_extension == $number and .dialled_number == "*8"
  and .final_code == 200 and .outcome.outcome == "answered"' <<<"$record" >/dev/null ||
  fail "the pickup's own call was kept as $record"
jq -e --arg rung "$pickup_rung" 'any(.trace[];
  .step == "note" and (.text | test("ringing at " + $rung + " was picked up")))' <<<"$record" >/dev/null ||
  fail "the pickup's trace does not say whose call was taken: $(jq -c .trace <<<"$record")"

# ── NOTHING RINGING, which is the ordinary answer to a hopeful `*8` and a different port from a pickup
# that failed. It also proves the registry drained: the ring above ended, so there is nothing left to
# claim — and a pickup that could still claim a call nobody is ringing would fail here rather than
# reaching this port.
pickup_quiet_call="e2e-pickup-quiet-$run@example.invalid"
sed 's/EXPECTED_STATUS/480/' "$here/invite_final_uac.xml" >"$work/scenarios/invite_pickup_quiet.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_pickup_quiet.xml -i "$stack_address" -p 5106 \
  -s '*8' -cid_str "$pickup_quiet_call" \
  -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$pickup_quiet_call.log" 2>&1; then
  tail -n 40 "$work/sipp-$pickup_quiet_call.log" >&2
  fail "dialling the pickup code with nothing ringing did not end the call at its nothing-ringing port"
fi
record="$(call_record "$pickup_quiet_call")"
# The `nothing_ringing` port, and never `failed`: an office told "there is nothing to pick up" when there
# was, or told nothing when the room really was quiet, is the one answer here that misleads.
jq -e '.outcome.outcome == "hung_up" and .final_code == 480' <<<"$record" >/dev/null ||
  fail "a pickup with nothing ringing was kept as $record"
jq -e '.trace | any(.node == "action" and .step == "left" and .port == "nothing_ringing")' \
  <<<"$record" >/dev/null ||
  fail "a pickup with nothing ringing did not leave by that port: $(jq -c .trace <<<"$record")"
jq -e '[.trace[] | select(.step == "left") | .port] | index("failed") == null' <<<"$record" >/dev/null ||
  fail "a pickup with nothing ringing left by the failed port, which says the system fumbled a call that \
was there: $(jq -c .trace <<<"$record")"
# Nothing was answered for it either: a code pressed in a quiet office must not bill the phone that
# pressed it. The 480 above is a hang-up before any answer, which is what says so.
[ "$(logged siphon-pbx "nothing was ringing for this organisation")" -ge 1 ] ||
  fail "siphon-pbx did not record that there was nothing to pick up"

# Retire what this step added, so no later step inherits the bindings or the extensions.
for pickup_extension in "$pickup_rung" "$pickup_picker"; do
  office_status_for DELETE "/extensions/$pickup_extension" >/dev/null
done
api_call DELETE "/feature-codes/$(uri_encoded '*8')" >/dev/null ||
  fail "the pickup code was not given up"

fi
if step 1 "an organisation's live calls: a connected call is listed, ended through the API, and both legs get a BYE, the caller's naming why"; then
# **THE STEP THE ORGANISATION'S LIVE-CALLS VIEW EXISTS FOR, and the one thing a unit test cannot reach: the
# end request has to come out of the call's own actor as a BYE on EVERY leg.** The list is the actors' own
# snapshots, so it is asserted on a call that is really connected (the phone answered, siphon-sip bridged the
# pair), and the end is asserted on the wire: the caller's SIPp and the phone's SIPp each wait for a BYE that
# carries a Reason header and fail by their own timeout if none comes. An endpoint that answered 204 and
# tore nothing down is the stub this step is here to catch.
#
# Both parties are SIPp, as the call pickup step's are: a carrier-shaped caller that stays on the line, and a
# registered phone that answers. The phone answers SRTP (the phone profile's only offer) and SIPp cannot
# encrypt, so this proves the ladder and the teardown, not audio.
#
# Its own extension, derived from one read, for the reason the pickup step records.
live_highest="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max end')"
[ -n "$live_highest" ] || fail "no numeric extension to derive a free one from for the live-calls step"
live_extension="$((live_highest + 30))"
api_call POST /extensions "$(jq -cn --arg number "$live_extension" \
  '{number: $number, name: "Takes the live call", voicemail: false}')" >/dev/null
live_password="$(api_call POST "/extensions/$live_extension/credential" | jq -r .password)"
[ -n "$live_password" ] && [ "$live_password" != null ] ||
  fail "no credential was issued for the live-calls extension"
register_phone office.test "$live_extension" "$live_password" 30s 5300 || {
  tail -n 40 "$work/sipp-register-$live_extension-5300.log" >&2
  fail "the live-calls extension $live_extension did not register"
}
live_seen=""
for _ in $(seq 40); do
  live_seen="$(api_call GET /extensions/registrations |
    jq -r --arg number "$live_extension" --arg port ":5300;" \
      '[.[] | select(.number == $number) | .contacts[] | .source // empty |
        select(contains($port))] | first // empty')"
  [ -n "$live_seen" ] && break
  sleep 0.5
done
[ -n "$live_seen" ] ||
  fail "the binding for extension $live_extension from port 5300 never reached siphon-pbx"
live_flow="$(publish_flow "$(jq -cn --arg extension "$live_extension" '{
  name: "Live calls line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550138"]}},
    {id: "desk", position: {x: 200, y: 0}, label: "The desk",
     block: {type: "ring_extension", extension: $extension, timeout_secs: 60}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [{from: "inbound", port: "next", to: "desk"},
          {from: "desk", port: "no_answer", to: "bye"},
          {from: "desk", port: "busy", to: "bye"},
          {from: "desk", port: "unavailable", to: "bye"}]
}')")"
cp "$here/phone_answers_ended_uas.xml" "$work/scenarios/phone_answers_ended_uas.xml"
cp "$here/invite_ring_answered_held_uac.xml" "$work/scenarios/invite_ring_answered_held_uac.xml"
live_phone_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_ended_uas.xml \
  -i "$stack_address" -p 5300 -mi "$stack_address" -mp 6300 \
  -m 1 -timeout 120s)"
live_call="e2e-livecalls-$run@example.invalid"
live_caller_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_ring_answered_held_uac.xml \
  -i "$stack_address" -p 5301 -mi "$stack_address" -mp 6304 \
  -s +15550138 -cid_str "$live_call" \
  -m 1 -timeout 100s -timeout_error "$stack_address:5060")"

# Listed as connected: the call is up the moment it is handed over, and who it is connected to is known only
# once the phone has answered, so waiting for that is what makes the assertions below about a connected call.
live_listed=""
for _ in $(seq 80); do
  live_listed="$(api_call GET /calls/live |
    jq -c --arg id "$live_call" --arg extension "$live_extension" \
      'first(.calls[] | select(.id == $id and .connected_to == $extension)) // empty')"
  [ -n "$live_listed" ] && break
  sleep 0.5
done
if [ -z "$live_listed" ]; then
  api_call GET /calls/live >&2 || true
  docker logs "$live_caller_container" 2>&1 | tail -n 30 >&2 || true
  docker logs "$live_phone_container" 2>&1 | tail -n 30 >&2 || true
  fail "the connected call is not in the organisation's live calls"
fi
printf '   (%s)\n' "$live_listed"
jq -e --arg flow "$live_flow" --arg extension "$live_extension" \
  '.flow_id == $flow and .flow_name == "Live calls line" and .flow_version >= 1
   and .direction == "inbound" and .dialled_number == "+15550138" and .caller_number == "+15550142"
   and .connected_to == $extension and .ringing == [] and .answered_at != null
   and .block == "The desk" and (.node | length > 0) and (.started_at | length > 0)' \
  <<<"$live_listed" >/dev/null ||
  fail "the live call does not say what it is: $live_listed"
# Nobody without a session sees the calls that are up.
[ "$(curl --silent --output /dev/null --write-out '%{http_code}' \
  --resolve "office.test:$port:$stack_address" "http://office.test:$port/api/v1/calls/live")" = 401 ] ||
  fail "the live calls were listed to a caller with no session"
# A call that is not up is not found, and nothing is ended on its account.
[ "$(office_status_for POST "/calls/live/$(uri_encoded "e2e-no-such-call-$run")/hang-up")" = 404 ] ||
  fail "ending a call that is not up was not answered 404"

# The end, through the call's own actor. 204 only once the hang-up was carried out.
[ "$(office_status_for POST "/calls/live/$(uri_encoded "$live_call")/hang-up")" = 204 ] ||
  fail "the connected call was not ended through the API"
# The side effect, not the answer: BOTH legs were sent a BYE (each SIPp scenario answers it 200 and exits
# non-zero without one), and the caller's names why.
if ! timeout 60 docker wait "$live_caller_container" | grep -q '^0$'; then
  docker logs "$live_caller_container" 2>&1 | tail -n 40 >&2 || true
  fail "the caller was not sent a BYE naming why, though the API said the call was ended"
fi
docker rm --force "$live_caller_container" >/dev/null 2>&1 || true
phone_passed "$live_phone_container" "the phone is sent a BYE when the call is ended from the console"
docker rm --force "$live_phone_container" >/dev/null 2>&1 || true
# Over: gone from the list, and ending it again is not found rather than a second success.
live_gone=""
for _ in $(seq 40); do
  live_gone="$(api_call GET /calls/live | jq -r --arg id "$live_call" 'all(.calls[]; .id != $id)')"
  [ "$live_gone" = true ] && break
  sleep 0.5
done
[ "$live_gone" = true ] || fail "the call is still listed after it was ended"
[ "$(office_status_for POST "/calls/live/$(uri_encoded "$live_call")/hang-up")" = 404 ] ||
  fail "ending a call that is over was not answered 404"
# The record says who: answered, ended by the PBX on a person's say-so, and the path's last line names them.
live_record="$(call_record "$live_call")"
jq -e --arg flow "$live_flow" '.flow_id == $flow and .outcome.outcome == "answered" and .ended_by == "flow"
  and (.trace | last | .step == "note" and (.text | startswith("ended by ")))' \
  <<<"$live_record" >/dev/null ||
  fail "the ended call was kept as $live_record"
api_call GET /audit | jq -e --arg call "$live_call" \
  'any(.[]; .action == "call.ended" and .subject == $call)' >/dev/null ||
  fail "ending the call was not written to the audit log"

# Retire what this step added.
office_status_for DELETE "/extensions/$live_extension" >/dev/null

fi
if step 1 "a call queue: the caller waits with hold music, an agent is rung, and the one who answers is bridged onto the caller"; then
# **THE STEP A LIVE QUEUE EXISTS FOR, and the first of four that are one feature between them.** A queue is
# the only block whose state is not the call's own — several callers wait in one line and several agents
# staff it — so it is driven by a host beside the calls, which asks each caller's own actor for the hold
# music, the rings and the stopping of them. What that costs is everything below: four steps, because a
# queue has four endings and three of them are only reachable by the thing that used to be impossible.
#
# Four queues rather than one, each with the one caller it serves. Not tidiness: a queue's engine remembers
# which agents are wrapping up and which are resting after an offer they did not take, so one queue across
# four steps would have the agent of step two unavailable in step three for a reason that has nothing to do
# with what step three is testing. Each queue also keeps the settings it started with, so they are
# independent in both directions.
#
# **The agents' extensions are derived rather than written down**, with the `max + 1` idiom the steps above
# use, and the registration is the queue's own: a registration is shared state for the whole run, and a
# second binding on an extension another step rings makes *that* step fork to a port nobody is listening on.
#
# **`max + 1` is not enough here.** The steps above that derive an extension also *delete* it, so the
# number comes free again and `max + 1` hands out one a step earlier in this same run already registered,
# whose binding can outlive the extension. (This is also where siphon-sip's credential cache first showed:
# a recycled number's new password was checked against the deleted extension's hash. That cache is now
# off, and the credential step near the top proves it.) Ten clear of the live range is a number no step has
# used, and both are derived from one read so they cannot collide with each other either.
queue_highest="$(api_call GET /extensions |
  jq -r '[.[].number | select(test("^[0-9]+$")) | tonumber] | if length == 0 then empty else max end')"
[ -n "$queue_highest" ] || fail "no numeric extension to derive free ones from for the queue"
queue_agent="$((queue_highest + 10))"
queue_nobody="$((queue_highest + 11))"
api_call POST /extensions "$(jq -cn --arg number "$queue_agent" \
  '{number: $number, name: "Queue agent", voicemail: false}')" >/dev/null
queue_agent_password="$(api_call POST "/extensions/$queue_agent/credential" | jq -r .password)"
[ -n "$queue_agent_password" ] && [ "$queue_agent_password" != null ] ||
  fail "no credential was issued for the queue's agent $queue_agent"
# A second extension that is deliberately never registered: a queue nobody staffs is one of the four
# endings, and it cannot be told from a queue whose agent happens to be busy unless the member really has
# no phone.
api_call POST /extensions "$(jq -cn --arg number "$queue_nobody" \
  '{number: $number, name: "Nobody", voicemail: false}')" >/dev/null
register_phone office.test "$queue_agent" "$queue_agent_password" 30s 5093 || {
  tail -n 40 "$work/sipp-register-$queue_agent-5093.log" >&2
  fail "the queue's agent $queue_agent did not register"
}
# The binding has to have reached siphon-pbx before any of this runs, for two reasons rather than one: an
# offer dials the address-of-record the phone registered under, and — new with a live queue — the queue
# reads the registrations to decide who is free at all. An agent whose binding has not arrived is one the
# queue will not ring, and the caller would wait out the maximum with the phone sitting idle.
queue_agent_registered=""
for _ in $(seq 40); do
  queue_agent_registered="$(api_call GET /extensions/registrations |
    jq -r --arg number "$queue_agent" '[.[] | select(.number == $number) |
      select((.contacts | length) >= 1) | .number] | first // empty')"
  if [ -n "$queue_agent_registered" ]; then
    break
  fi
  sleep 0.5
done
[ -n "$queue_agent_registered" ] ||
  fail "the queue's agent $queue_agent never reached siphon-pbx as registered, so the queue would ring \
nobody and every step below would be measuring the wrong thing"

# create_queue <name> <max wait secs> <agent ring secs> <join when empty> <member extension>: the queue,
# with hold music. Wrap-up and the retry pause are zero: both are real queue behaviour and both are
# already covered by the engine's own tests on a logical clock, and a real fifteen-second wrap-up here
# would only make the step after this one wait for it.
create_queue() {
  api_call POST /queues "$(jq -cn --arg name "$1" --argjson wait "$2" --argjson ring "$3" \
    --argjson empty "$4" --arg member "$5" --arg music "$prompt_id" '{
      name: $name, strategy: "ring_all", max_wait_secs: $wait, join_when_empty: $empty,
      leave_when_empty: false, hold_music: $music, agent_ring_secs: $ring, agent_retry_secs: 1,
      wrap_up_secs: 0, members: [{extension: $member, priority: 1}]
    }')" | jq -r .id
}

# queue_flow <number> <queue id> <breakout key or ""> : inbound -> the line -> a hang-up per port, so the
# port a caller left by is the node its record names and the three endings cannot be confused.
queue_flow() {
  local number="$1" queue="$2" breakout="$3"
  # The breakout's own hang-up is added only where there is a breakout key, node and edge together: a
  # block nothing can reach is a warning, and `publish_flow` holds a flow to saying nothing at all.
  publish_flow "$(jq -cn --arg number "$number" --arg queue "$queue" --arg breakout "$breakout" '{
    name: ("Queue line " + $number),
    nodes: ([
      {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: [$number]}},
      {id: "line", position: {x: 200, y: 0}, block: ({type: "queue", queue: $queue}
        + (if $breakout == "" then {} else {breakout_key: $breakout} end))},
      {id: "gave-up", position: {x: 400, y: 0}, block: {type: "hang_up"}}
    ] + (if $breakout == "" then []
         else [{id: "pressed", position: {x: 400, y: 120}, block: {type: "hang_up"}}] end)),
    edges: ([{from: "inbound", port: "next", to: "line"},
             {from: "line", port: "failover", to: "gave-up"}]
            + (if $breakout == "" then [] else [{from: "line", port: "breakout", to: "pressed"}] end))
  }')"
}

answered_queue="$(create_queue "Answered" 120 60 true "$queue_agent")"
[ -n "$answered_queue" ] && [ "$answered_queue" != null ] || fail "the answered queue was not created"
answered_queue_flow="$(queue_flow "+15550130" "$answered_queue" "")"

cp "$here/phone_answers_bridged_uas.xml" "$work/scenarios/phone_answers_bridged_uas.xml"
cp "$here/phone_rings_on_uas.xml" "$work/scenarios/phone_rings_on_uas.xml"
cp "$here/invite_prompt_then_ring_uac.xml" "$work/scenarios/invite_prompt_then_ring_uac.xml"
cp "$here/invite_answered_uac.xml" "$work/scenarios/invite_answered_uac.xml"
cp "$here/invite_menu_digit_uac.xml" "$work/scenarios/invite_menu_digit_uac.xml"
cp "$here/menu_digit_one.pcap" "$work/scenarios/menu_digit_one.pcap"

hold_music_before="$(logged siphon-pbx "the queue's hold music is playing to the waiting caller")"
queue_agent_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_answers_bridged_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6150 \
  -m 1 -timeout 120s)"
call_id="e2e-queue-answered-$run@example.invalid"
# The caller's own ladder is the prompt-then-ring one, and that is not an accident: a queue answers the
# caller before anybody is rung, so the phone that picks up is BRIDGED onto that answer rather than
# connected to a waiting caller. The scenario's `recv INVITE` for the bridge has no `optional`, so a run in
# which no agent was ever rung fails there instead of reporting a connected call.
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_prompt_then_ring_uac.xml \
  -i "$stack_address" -p 5094 -mi "$stack_address" -mp 6154 \
  -s +15550130 -cid_str "$call_id" \
  -m 1 -timeout 90s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$queue_agent_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
  fail "a queued caller was not bridged onto the agent who answered"
fi
phone_passed "$queue_agent_container" "an agent rung by a queue is shown the caller at the organisation's domain"
docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
jq -e --arg flow "$answered_queue_flow" --arg agent "$queue_agent" '.flow_id == $flow
  and .final_code == 200 and .outcome.outcome == "answered" and .outcome.by == $agent' <<<"$record" >/dev/null ||
  fail "the answered queue call was kept as $record"
# The call ended AT the queue block: the agent answering is the queue's own ending, not the failover port
# and not a ring's answered port (a queue block has neither).
jq -e '[.trace[] | select(.step == "entered") | .node] == ["inbound", "line"]' <<<"$record" >/dev/null ||
  fail "a queued caller connected to an agent should end at the queue block: $(jq -c .trace <<<"$record")"
# The agent was rung as a leg of its own, under its own Call-ID, and answered. One leg: the queue offers
# the caller at the front of the line to the agents it chose, and this queue has one.
jq -e --arg agent "$queue_agent" --arg call "$call_id" '(.legs | length) == 1
  and .legs[0].extension_number == $agent and .legs[0].outcome == "answered"
  and .legs[0].sip_call_id != $call' <<<"$record" >/dev/null ||
  fail "the queue did not ring its agent as a leg of its own: $(jq -c .legs <<<"$record")"
# The hold music really ran, and the engine really armed it as endless. The pair is the assertion: the
# first line says the loop was started, and the absence of the second says siphon-sip constructed an
# endless play rather than dropping the `inf` token and arming one that ends — which is how a caller on
# hold came to hear the music once and then silence, with nothing anywhere saying so.
[ "$(logged siphon-pbx "the queue's hold music is playing to the waiting caller")" \
  -gt "$hold_music_before" ] || fail "no hold music was started for the queued caller"
[ "$(logged siphon-pbx "the media engine armed a playback that ends")" -eq 0 ] ||
  fail "the hold music was armed as a playback that ends, so a waiting caller hears it once and then \
silence"

fi
if step 1 "a queued caller whose wait runs out: the agent's phone is stopped ringing first, and only then does the caller take the failover route"; then
# **THE RACE THE PUBLISH REFUSAL EXISTED FOR.** A queue's maximum wait can run out at any instant, routinely
# while an agent's phone is ringing — and with no way to stop that ring, the agent who picked up a moment
# later was bridged onto a caller who was already somewhere else in the flow: into a voicemail recording, or
# onto a prompt. siphon-sip 1.13.0's `cancel_dial` is the primitive, and this is where it is proven against
# the real stack.
#
# **The agent's scenario is the proof and it cannot pass vacuously**: `phone_rings_on_uas.xml` alerts, never
# answers, and then *waits for a CANCEL*, failing the run if none arrives inside sixty seconds. So "the
# phone stopped ringing" is read off the wire at the phone rather than inferred from our own log.
#
# The ring is thirty times the wait, deliberately: a ring shorter than the wait would end by itself
# before the maximum passed, and this whole step would pass with no cancel sent at all. Both numbers sit
# at the edge of what a queue admits — ten seconds is the shortest wait and three hundred the longest
# ring (`queues::checked`) — because the shortest wait is what keeps this step short.
impatient_queue="$(create_queue "Impatient" 10 300 true "$queue_agent")"
[ -n "$impatient_queue" ] && [ "$impatient_queue" != null ] || fail "the impatient queue was not created"
impatient_queue_flow="$(queue_flow "+15550131" "$impatient_queue" "")"
queue_agent_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6150 \
  -m 1 -timeout 120s)"
call_id="e2e-queue-maxwait-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml \
  -i "$stack_address" -p 5095 -mi "$stack_address" -mp 6158 \
  -s +15550131 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$queue_agent_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
  fail "a queued caller whose wait ran out was not hung up through the failover route"
fi
# The phone's own run is what says it stopped ringing: its scenario ends on the CANCEL and the ACK for the
# 487 it answers with. A non-zero exit here is a phone that was left ringing.
# `docker wait` prints the container's exit status, so the status is read straight from it
# rather than through a file.
queue_agent_exit="$(docker wait "$queue_agent_container" 2>/dev/null || echo 1)"
if [ "$queue_agent_exit" != 0 ]; then
  docker logs "$queue_agent_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
  fail "the agent's phone was not CANCELled when the caller's wait ran out (its scenario exited \
$queue_agent_exit), so an agent answering a moment later would have been joined to a caller who had gone"
fi
docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
jq -e --arg flow "$impatient_queue_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "hung_up" and .outcome.node == "gave-up"' <<<"$record" >/dev/null ||
  fail "the caller whose wait ran out was kept as $record"
# The leg says what happened to the phone, and it says cancelled rather than declined: the phone never
# refused the call, siphon-sip stopped it.
jq -e --arg agent "$queue_agent" '(.legs | length) == 1 and .legs[0].extension_number == $agent
  and .legs[0].outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the agent's leg is not recorded as cancelled: $(jq -c .legs <<<"$record")"
# Nothing answered, which is the other half of "no misconnection": a leg answered here would be the very
# fault this step exists to show cannot happen.
jq -e 'all(.legs[]; .outcome != "answered")' <<<"$record" >/dev/null ||
  fail "an agent answered a caller who had left the line: $(jq -c .legs <<<"$record")"
# And siphon-sip was told *why*, in the cause that distinguishes a queue withdrawing its offer from a
# caller leaving the line — which is the whole of what the next step changes. Read through
# `logged_field`, not `logged`: the cause arrives as a tracing field (`reason=...`) and `logged` cannot
# match one, silently, in both directions.
[ "$(logged_field siphon-sip "queue_offer_withdrawn")" -ge 1 ] ||
  fail "siphon-sip was not told why the dial was cancelled, so its own log and CDR cannot say"

fi
if step 1 "a queued caller who presses the breakout key: the same ring is stopped, under its own cause, before the caller goes anywhere"; then
# The second way a caller leaves a line with a phone ringing, and the one with the sharper ordering: the
# flow leaves the queue block in the same breath as it is told about the keypress, and the commands of
# whatever the caller is going to instead are in the same batch. So the ring has to be stopped *inside*
# that batch — an agent answering between the breakout and the next block's first verb is the same
# misconnection by another route.
#
# The maximum wait is long and the ring is long, so the keypress is the only thing that can end this wait.
# The cause siphon-sip is given differs from the step above, which is how the two are told apart in its
# log and its CDR: one is the queue withdrawing an offer, the other is the caller gone.
breakout_queue="$(create_queue "Breakout" 120 300 true "$queue_agent")"
[ -n "$breakout_queue" ] && [ "$breakout_queue" != null ] || fail "the breakout queue was not created"
breakout_queue_flow="$(queue_flow "+15550132" "$breakout_queue" "1")"
caller_left_before="$(logged_field siphon-sip "queue_caller_left")"
queue_agent_container="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/phone_rings_on_uas.xml \
  -i "$stack_address" -p 5093 -mi "$stack_address" -mp 6150 \
  -m 1 -timeout 120s)"
call_id="e2e-queue-breakout-$run@example.invalid"
# The IVR menu's own caller: it answers, waits for the audio to be running, and sends digit 1 as RFC 4733.
# Reused rather than copied because what it does is exactly what a queued caller pressing the breakout key
# does — and the breakout key is 1 for that reason.
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_menu_digit_uac.xml \
  -i "$stack_address" -p 5097 -mi "$stack_address" -mp 6162 \
  -s +15550132 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  docker logs "$queue_agent_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
  fail "a queued caller who pressed the breakout key did not leave the line"
fi
# `docker wait` prints the container's exit status, so the status is read straight from it
# rather than through a file.
queue_agent_exit="$(docker wait "$queue_agent_container" 2>/dev/null || echo 1)"
if [ "$queue_agent_exit" != 0 ]; then
  docker logs "$queue_agent_container" 2>&1 | tail -n 40 >&2
  docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
  fail "the agent's phone was not CANCELled when the caller pressed the breakout key (its scenario \
exited $queue_agent_exit)"
fi
docker rm --force "$queue_agent_container" >/dev/null 2>&1 || true
record="$(call_record "$call_id")"
# The breakout port and not the failover one, which is the discrimination this step buys: both leave the
# line with a phone ringing, and only the node says which happened.
jq -e --arg flow "$breakout_queue_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "hung_up" and .outcome.node == "pressed"
  and (.trace | any(.node == "line" and .step == "left" and .port == "breakout"))' <<<"$record" >/dev/null ||
  fail "the breakout keypress did not take the queue's breakout port: $record"
jq -e --arg agent "$queue_agent" '(.legs | length) == 1 and .legs[0].extension_number == $agent
  and .legs[0].outcome == "cancelled"' <<<"$record" >/dev/null ||
  fail "the agent's leg is not recorded as cancelled after the breakout: $(jq -c .legs <<<"$record")"
[ "$(logged_field siphon-sip "queue_caller_left")" -gt "$caller_left_before" ] ||
  fail "siphon-sip was not told the ring was stopped because the caller left the line"

fi
if step 1 "a queue nobody is staffing: the caller is turned away at once, with nothing rung at all"; then
# The fourth ending, and the control for the three above: a queue that admits nobody when it is unstaffed
# sends the caller straight out of its failover port. It is the one shape in which NO ring is placed, so it
# is what says the three steps above were really ringing somebody — and it is the one that depends on a
# queue reading who is registered at all, which is the directory change this feature needed.
unstaffed_queue="$(create_queue "Unstaffed" 120 60 false "$queue_nobody")"
[ -n "$unstaffed_queue" ] && [ "$unstaffed_queue" != null ] || fail "the unstaffed queue was not created"
unstaffed_queue_flow="$(queue_flow "+15550133" "$unstaffed_queue" "")"
call_id="e2e-queue-unstaffed-$run@example.invalid"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_answered_uac.xml \
  -i "$stack_address" -p 5099 -mi "$stack_address" -mp 6166 \
  -s +15550133 -cid_str "$call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 40 "$work/sipp-$call_id.log" >&2
  fail "a caller reaching an unstaffed queue was not turned away through its failover route"
fi
record="$(call_record "$call_id")"
jq -e --arg flow "$unstaffed_queue_flow" '.flow_id == $flow and .final_code == 200
  and .outcome.outcome == "hung_up" and .outcome.node == "gave-up"
  and (.legs | length) == 0' <<<"$record" >/dev/null ||
  fail "the unstaffed queue's caller was kept as $record"
# **And the refusal is really gone.** A queue used to map to a step the adapter could not carry out, which
# ended the call as a flow error and counted itself here. Four queue calls have run above; this counter is
# the one place that says none of them was refused, and it is read after them rather than before.
[ "$(metric 'siphon_pbx_flow_steps_unsupported_total{command="join_queue"}')" = 0 ] ||
  fail "a queue was still reported as a step this release cannot carry out"
# Retire what these four steps added, so nothing after them inherits a registration or a number. The
# order is the dependency order and is not negotiable: a queue a published flow names cannot be deleted
# and an extension a queue names cannot either, both refused 409 with the user named — so the flows go
# first, then the queues, then the extensions. Read through `office_status_for` rather than `api_call`:
# this script runs under `set -e`, and a refusal there would abort the run inside its own cleanup.
for queue_flow_id in "$answered_queue_flow" "$impatient_queue_flow" "$breakout_queue_flow" \
  "$unstaffed_queue_flow"; do
  office_status_for DELETE "/flows/$queue_flow_id" >/dev/null
done
for queue_id in "$answered_queue" "$impatient_queue" "$breakout_queue" "$unstaffed_queue"; do
  office_status_for DELETE "/queues/$queue_id" >/dev/null
done
for queue_extension in "$queue_agent" "$queue_nobody"; do
  office_status_for DELETE "/extensions/$queue_extension" >/dev/null
done
# Deleting the agent's extension takes its registration with it, which is what keeps the registrar's
# per-extension ceiling a property of the run rather than of the order the steps happen to be in.
for _ in $(seq 20); do
  if [ -z "$(api_call GET /extensions/registrations |
    jq -r --arg number "$queue_agent" '[.[] | select(.number == $number)] | first // empty')" ]; then
    break
  fi
  sleep 0.5
done
api_call GET /extensions | jq -e --arg agent "$queue_agent" --arg nobody "$queue_nobody" \
  'all(.[]; .number != $agent and .number != $nobody)' >/dev/null ||
  fail "the queue's own extensions outlived its steps"

fi
if step 1 "call detail records: each call reached the operator's receiver once, signed, with its disposition and the organisation's reference, a refused first delivery was retried, and a range can be sent again"; then
# **What no unit test can prove: the record the freeze stored is the body that went over the wire, signed.** The
# receiver (cdr_receiver.py) checks the Bearer token, the event header, the timestamp and the HMAC over the exact
# bytes with Python's own hmac, which shares no code with the PBX, and logs each verdict, so a delivery that is
# unsigned, signed with another key or altered fails here and not in a unit test of the PBX's own signer.
#
# The calls are the ones earlier steps of this part placed: an answered one (a phone picked up, then the call was
# ended from the console) and a flow that refused with 480, which the record calls unanswered.
cdr_answered="e2e-livecalls-$run@example.invalid"
cdr_unanswered="e2e-480-$run@example.invalid"
cdr_good='.status == 200 and .bearer_ok and .event_ok and .content_type_ok and .timestamp_ok and .signature_ok'
wait_for_cdr "$cdr_answered" "$cdr_good and .disposition == \"answered\" and .external_ref == \"$cdr_external_ref\""
wait_for_cdr "$cdr_unanswered" "$cdr_good and .disposition == \"no_answer\" and .external_ref == \"$cdr_external_ref\""
# One record per call, the same record name on every attempt, and nothing delivered that failed a check.
for cdr_call in "$cdr_answered" "$cdr_unanswered"; do
  [ "$(cdr_received "$cdr_call" ".status == 200")" = 1 ] ||
    fail "the call $cdr_call was not delivered exactly once: $(cat "$cdr_dir/received.jsonl")"
done
if jq -e -s 'any(.[]; .status == 401 or .status == 400 or .status == 422)' "$cdr_dir/received.jsonl" >/dev/null; then
  fail "a delivery failed the receiver's checks: $(cat "$cdr_dir/received.jsonl")"
fi
# The refused first delivery was tried again and went through under the same cdr_id, which is what a receiver
# dedupes on. Only one delivery was refused, so the others are the control that the refusal is the injected one.
[ "$(jq -s '[.[] | select(.injected_failure == true)] | length' "$cdr_dir/received.jsonl")" = 1 ] ||
  fail "exactly one delivery should have been refused on purpose: $(cat "$cdr_dir/received.jsonl")"
jq -e -s '([.[] | select(.injected_failure == true) | .cdr_id] | first) as $injected
  | any(.[]; .cdr_id == $injected and .status == 200)' "$cdr_dir/received.jsonl" >/dev/null ||
  fail "the refused delivery was not delivered by its retry: $(cat "$cdr_dir/received.jsonl")"
# The operator sees them delivered, none given up, and the organisation (which set no receiver) sees none.
operator_call GET "/operator/cdr-deliveries?state=delivered&limit=500" |
  jq -e 'length >= 2 and all(.[]; .receiver == "deployment" and .last_status == 200)' >/dev/null ||
  fail "the operator's list does not show the deliveries as delivered"
operator_call GET "/operator/cdr-deliveries?state=dead" | jq -e 'length == 0' >/dev/null ||
  fail "a delivery was given up"
api_call GET /cdr-deliveries | jq -e 'length == 0' >/dev/null ||
  fail "the organisation was shown the operator's deliveries"
# A range sent again, as after the receiver was down: the answered call's record arrives a second time under the
# same cdr_id, and a start in the future queues nothing (the control).
cdr_future="$(operator_call POST /operator/cdr-deliveries/resend-from \
  '{"receiver": "deployment", "since": "2999-01-01T00:00:00Z"}' | jq -r .queued)"
[ "$cdr_future" = 0 ] || fail "a resend from the future queued $cdr_future deliveries"
cdr_resent="$(operator_call POST /operator/cdr-deliveries/resend-from \
  '{"receiver": "deployment", "since": "2020-01-01T00:00:00Z"}' | jq -r .queued)"
[ "$cdr_resent" -ge 2 ] || fail "the resend queued $cdr_resent deliveries, not every record"
wait_for_cdr "$cdr_answered" ".status == 200" 2
cdr_ids="$(jq -s --arg call "$cdr_answered" '[.[] | select(.sip_call_id == $call and .status == 200) | .cdr_id] | unique | length' \
  "$cdr_dir/received.jsonl")"
[ "$cdr_ids" = 1 ] || fail "the resent record came under another cdr_id"

# Pulled by cursor, the same records the webhook delivered. An operator token with `cdrs:read` and no other scope
# reads them, a token without it is refused (the control that the scope is what opens the route), and paging two
# at a time with `next_cursor` returns every record exactly once and ends.
# No waiting and no retry: a record is delivered only after the freeze that stored it committed, and a stored
# record is readable at once, so everything the webhook received is in the pull.
cdr_pull_token="$(operator_call POST /operator/tokens '{"name": "CDR pull", "scopes": ["cdrs:read"]}' | jq -r .token)"
cdr_other_token="$(operator_call POST /operator/tokens '{"name": "No CDRs", "scopes": ["organisations:read"]}' | jq -r .token)"
{ [ -n "$cdr_pull_token" ] && [ "$cdr_pull_token" != null ] && [ -n "$cdr_other_token" ] && [ "$cdr_other_token" != null ]; } ||
  fail "the operator tokens for pulling records were not issued"
[ "$(token_call "$cdr_other_token" GET "/operator/cdrs" | tail -n 1)" = 403 ] ||
  fail "an operator token without cdrs:read was not refused the records"
cdr_pulled="$work/cdr-pulled.jsonl"
: >"$cdr_pulled"
cdr_cursor=""
cdr_pages=0
while :; do
  cdr_path="/operator/cdrs?limit=2"
  [ -z "$cdr_cursor" ] || cdr_path="$cdr_path&cursor=$cdr_cursor"
  cdr_reply="$(token_call "$cdr_pull_token" GET "$cdr_path")"
  [ "$(tail -n 1 <<<"$cdr_reply")" = 200 ] || fail "pulling the records answered: $cdr_reply"
  cdr_page="$(head -n -1 <<<"$cdr_reply")"
  jq -c '.cdrs[]' <<<"$cdr_page" >>"$cdr_pulled"
  cdr_pages=$((cdr_pages + 1))
  [ "$cdr_pages" -le 200 ] || fail "paging through the records did not end"
  cdr_cursor="$(jq -r '.next_cursor // empty' <<<"$cdr_page")"
  [ "$(jq -r .more <<<"$cdr_page")" = true ] || break
  [ -n "$cdr_cursor" ] || fail "a page that has more gave no cursor: $cdr_page"
done
[ "$cdr_pages" -ge 2 ] || fail "the records fit one page of two, so the paging was not exercised"
[ -n "$cdr_cursor" ] || fail "the last page gave no cursor to resume from: $cdr_page"
jq -e -s 'length == (map(.cdr_id) | unique | length)' "$cdr_pulled" >/dev/null ||
  fail "a record was returned twice while paging: $(cat "$cdr_pulled")"
# Every record the webhook delivered is in the pull, and the two calls above are there as the webhook said.
while IFS= read -r cdr_delivered; do
  jq -e -s --arg id "$cdr_delivered" 'any(.[]; .cdr_id == $id)' "$cdr_pulled" >/dev/null ||
    fail "the record $cdr_delivered was delivered by the webhook and is not in the pull"
done < <(jq -s -r '[.[] | select(.status == 200) | .cdr_id] | unique | .[]' "$cdr_dir/received.jsonl")
for cdr_call in "$cdr_answered:answered" "$cdr_unanswered:no_answer"; do
  jq -e -s --arg call "${cdr_call%%:*}" --arg disposition "${cdr_call##*:}" --arg ref "$cdr_external_ref" \
    'any(.[]; .sip_call_id == $call and .disposition == $disposition and .organisation.external_ref == $ref and .version == 1)' \
    "$cdr_pulled" >/dev/null || fail "the pull does not hold ${cdr_call%%:*} as the webhook delivered it"
done
# Caught up: asking again from the last cursor is an empty page that gives the cursor back, so a poller resumes.
cdr_again="$(token_call "$cdr_pull_token" GET "/operator/cdrs?cursor=$cdr_cursor" | head -n -1)"
jq -e --arg cursor "$cdr_cursor" '.cdrs == [] and .next_cursor == $cursor and .more == false' <<<"$cdr_again" >/dev/null ||
  fail "a poll from the last cursor was not an empty page giving the cursor back: $cdr_again"
# One organisation, by id and by external reference, is the same records; a cursor made up is refused.
for cdr_filter in "organisation=$organisation" "external_ref=$cdr_external_ref"; do
  token_call "$cdr_pull_token" GET "/operator/cdrs?$cdr_filter&limit=1000" | head -n -1 |
    jq -e --arg call "$cdr_answered" 'any(.cdrs[]; .sip_call_id == $call)' >/dev/null ||
    fail "the pull filtered by $cdr_filter does not hold the answered call"
done
[ "$(token_call "$cdr_pull_token" GET "/operator/cdrs?cursor=not-a-cursor" | tail -n 1)" = 400 ] ||
  fail "a cursor that is not one was not refused with 400"

# Prompts with a token, so a provisioning system can upload the audio a transfer's hold prompt names. An operator token
# with `prompts:write` uploads a WAV, `prompts:read` lists it, `organisations:write` sets it as the hold prompt, and a
# token without the scope is refused (the control that the scope is what opens the route). Then the same upload, list
# and refusal with the organisation's own token.
prompt_org="$(operator_call GET /operator/organisations | jq -r '.[] | select(.hostnames | index("office.test")) | .id')"
[ -n "$prompt_org" ] || fail "the organisation of the prompt steps was not found"
wav_file "$work/token-prompt.wav" 1000 8000 1
prompt_write_token="$(operator_call POST /operator/tokens '{"name": "Prompt writer", "scopes": ["prompts:write", "prompts:read", "organisations:write"]}' | jq -r .token)"
prompt_other_token="$(operator_call POST /operator/tokens '{"name": "No prompts", "scopes": ["organisations:read", "organisations:write"]}' | jq -r .token)"
{ [ -n "$prompt_write_token" ] && [ "$prompt_write_token" != null ] && [ -n "$prompt_other_token" ] && [ "$prompt_other_token" != null ]; } ||
  fail "the operator tokens for prompts were not issued"
# operator_prompt_upload <token> <name>: the WAV as the raw body of an operator token's upload; the body, then the status.
operator_prompt_upload() {
  curl --silent --show-error --resolve "pbx.test:$port:$stack_address" --request POST \
    --header "authorization: Bearer $1" --header "content-type: audio/wav" --data-binary "@$work/token-prompt.wav" \
    --write-out '\n%{http_code}' "http://pbx.test:$port/api/v1/operator/organisations/$prompt_org/prompts?name=$(uri_encoded "$2")"
}
[ "$(operator_prompt_upload "$prompt_other_token" "Refused hold" | tail -n 1)" = 403 ] ||
  fail "an operator token without prompts:write was not refused an upload"
prompt_reply="$(operator_prompt_upload "$prompt_write_token" "Token hold")"
[ "$(tail -n 1 <<<"$prompt_reply")" = 201 ] || fail "the operator token's upload answered: $prompt_reply"
token_prompt_id="$(head -n -1 <<<"$prompt_reply" | jq -r .id)"
[ "$(token_call "$prompt_other_token" GET "/operator/organisations/$prompt_org/prompts" | tail -n 1)" = 403 ] ||
  fail "an operator token without prompts:read was not refused the list"
token_call "$prompt_write_token" GET "/operator/organisations/$prompt_org/prompts" | head -n -1 |
  jq -e --arg id "$token_prompt_id" 'any(.[]; .id == $id and .name == "Token hold")' >/dev/null ||
  fail "the prompt the operator token uploaded is not in its list"
token_call "$prompt_write_token" PUT "/operator/organisations/$prompt_org/transfer-destinations" \
  "$(jq -cn --arg id "$token_prompt_id" '{destinations: [], allow_any_number: false, hold_prompt: $id}')" | head -n -1 |
  jq -e --arg id "$token_prompt_id" '.hold_prompt == $id' >/dev/null ||
  fail "the uploaded prompt was not accepted as the hold prompt"
# Named as the hold prompt, it is kept: the delete is refused until the setting is cleared.
[ "$(token_call "$prompt_write_token" DELETE "/operator/organisations/$prompt_org/prompts/$token_prompt_id" | tail -n 1)" = 409 ] ||
  fail "a prompt that is the hold prompt was deleted"
token_call "$prompt_write_token" PUT "/operator/organisations/$prompt_org/transfer-destinations" \
  '{"destinations": [], "allow_any_number": false}' >/dev/null
[ "$(token_call "$prompt_write_token" DELETE "/operator/organisations/$prompt_org/prompts/$token_prompt_id" | tail -n 1)" = 204 ] ||
  fail "the prompt was not deleted once it was no longer the hold prompt"

# The organisation's own token, at its own hostname.
prompt_org_write="$(api_call POST /tokens '{"name": "Prompt backend", "scopes": ["prompts:write", "prompts:read"]}' | jq -r .token)"
prompt_org_other="$(api_call POST /tokens '{"name": "Calls only", "scopes": ["calls:originate"]}' | jq -r .token)"
# organisation_prompt_call <token> <method> <path>: the WAV body for a POST; the body, then the status.
organisation_prompt_call() {
  local arguments=(--silent --show-error --resolve "office.test:$port:$stack_address" --request "$2"
    --header "authorization: Bearer $1" --write-out '\n%{http_code}')
  if [ "$2" = POST ]; then
    arguments+=(--header "content-type: audio/wav" --data-binary "@$work/token-prompt.wav")
  fi
  curl "${arguments[@]}" "http://office.test:$port/api/v1$3"
}
[ "$(organisation_prompt_call "$prompt_org_other" POST "/prompts?name=Refused" | tail -n 1)" = 403 ] ||
  fail "an organisation token without prompts:write was not refused an upload"
prompt_reply="$(organisation_prompt_call "$prompt_org_write" POST "/prompts?name=Backend%20prompt")"
[ "$(tail -n 1 <<<"$prompt_reply")" = 201 ] || fail "the organisation token's upload answered: $prompt_reply"
backend_prompt_id="$(head -n -1 <<<"$prompt_reply" | jq -r .id)"
[ "$(organisation_prompt_call "$prompt_org_other" GET /prompts | tail -n 1)" = 403 ] ||
  fail "an organisation token without prompts:read was not refused the list"
organisation_prompt_call "$prompt_org_write" GET /prompts | head -n -1 |
  jq -e --arg id "$backend_prompt_id" 'any(.[]; .id == $id)' >/dev/null ||
  fail "the prompt the organisation token uploaded is not in its list"
[ "$(organisation_prompt_call "$prompt_org_write" DELETE "/prompts/$backend_prompt_id" | tail -n 1)" = 204 ] ||
  fail "the organisation token could not delete its prompt"

fi
if step 3 "a forgotten password or a lost second factor is reset from the command line: that account's sessions end and the account signs in again"; then
[ "$(office_status /session)" = 200 ] || fail "the administrator was not signed in before the reset"
[ "$(operator_status /operator/session)" = 200 ] || fail "the operator was not signed in before the reset"
office_password="$(reset_password --organisation office.test admin@example.com)"
[ "${#office_password}" -eq 24 ] || fail "reset-password printed no new password for the administrator"
[ "$(office_status /session)" = 401 ] || fail "the administrator's session outlived the reset"
[ "$(operator_status /operator/session)" = 200 ] || fail "resetting the administrator's password ended the operator's session"
if api_call POST /session '{"email": "admin@example.com", "password": "correct horse battery staple"}' >/dev/null 2>&1; then
  fail "the forgotten password still signs the administrator in"
fi
api_call POST /session "$(jq -cn --arg password "$office_password" \
  '{email: "admin@example.com", password: $password}')" >/dev/null
[ "$(office_status /session)" = 200 ] || fail "the new password did not sign the administrator in"
api_call GET '/audit?limit=20' |
  jq -e 'any(.[]; .action == "password.reset" and .subject == "admin@example.com")' >/dev/null ||
  fail "the organisation's audit log does not show the reset"
operator_password="$(reset_password --operator operator@example.com)"
[ "${#operator_password}" -eq 24 ] || fail "reset-password printed no new password for the operator"
[ "$(operator_status /operator/session)" = 401 ] || fail "the operator's session outlived the reset"
[ "$(office_status /session)" = 200 ] || fail "resetting the operator's password ended the administrator's session"
operator_call POST /operator/session "$(jq -cn --arg password "$operator_password" \
  '{email: "operator@example.com", password: $password}')" >/dev/null
[ "$(operator_status /operator/session)" = 200 ] || fail "the new password did not sign the operator in"
operator_call GET '/operator/audit?limit=20' |
  jq -e 'any(.[]; .action == "password.reset" and .subject == "operator@example.com")' >/dev/null ||
  fail "the audit log does not show the operator's reset"
# A lost second factor is reset the same way, by an operator named on the command line: the account's
# sessions end and the audit log names the operator. A run naming nobody who signs in is refused first, so
# the success below is the command acting and not a command that exits 0 whatever it is given.
if compose run --rm --no-deps -T siphon-pbx operator reset-second-factor \
  --organisation office.test nobody@example.com --as operator@example.com >/dev/null 2>&1; then
  fail "reset-second-factor succeeded for an account that does not exist"
fi
[ "$(office_status /session)" = 200 ] || fail "the administrator was not signed in before the second factor reset"
compose run --rm --no-deps -T siphon-pbx operator reset-second-factor \
  --organisation office.test admin@example.com --as operator@example.com >/dev/null ||
  fail "siphon-pbx operator reset-second-factor failed for the administrator"
[ "$(office_status /session)" = 401 ] || fail "the administrator's session outlived the second factor reset"
[ "$(operator_status /operator/session)" = 200 ] || fail "resetting the administrator's second factor ended the operator's session"
api_call POST /session "$(jq -cn --arg password "$office_password" \
  '{email: "admin@example.com", password: $password}')" >/dev/null
[ "$(office_status /session)" = 200 ] || fail "the administrator could not sign in again after the second factor reset"
api_call GET '/audit?limit=20' |
  jq -e 'any(.[]; .action == "second_factor.reset" and .subject == "admin@example.com")' >/dev/null ||
  fail "the organisation's audit log does not show the second factor reset"

fi
# Wrong passwords for one account are counted in the database, not per source address, so spreading them over
# addresses (and nodes) locks the account all the same. Ten wrong passwords come from two addresses, five each,
# which is half of what the per-address throttle allows one address (SIGN_IN_FAILURES, 10 in the API): so the
# 429 below is the account's lock, `account_locked`, and could not be the throttle, `too_many_sign_ins`, which a
# single address reaches only on its eleventh. The administrator is the account, as in the step above: the
# reset that ends the lock also ends their sessions, and the password it prints is signed in with again at the
# end, so nothing after this step sees a locked account.
if step 3 "ten wrong passwords from two addresses lock an account that no single address could, and a password reset lifts it"; then
lockout_headers="$work/lockout-headers"
# lockout_sign_in <x-forwarded-for> <email> <password>: the status and the body, from the address named.
lockout_sign_in() {
  curl --silent --show-error --dump-header "$lockout_headers" --write-out '\n%{http_code}' \
    --resolve "office.test:$port:$stack_address" --request POST \
    --header "x-requested-with: siphon-pbx" --header "x-forwarded-for: $1" \
    --header "content-type: application/json" \
    --data "$(jq -cn --arg email "$2" --arg password "$3" '{email: $email, password: $password}')" \
    "http://office.test:$port/api/v1/session"
}
# The positive control: the right password signs in from a stranger's address before any wrong one, so the refusals
# after are the lock and not a password that never worked.
lockout_reply="$(lockout_sign_in 192.0.2.100 admin@example.com "$office_password")"
[ "$(tail -n 1 <<<"$lockout_reply")" = 200 ] || fail "the right password did not sign in before the lockout: $lockout_reply"
for lockout_guess in 1 2 3 4 5; do
  for lockout_address in 192.0.2.101 192.0.2.102; do
    lockout_reply="$(lockout_sign_in "$lockout_address" admin@example.com "not the password")"
    [ "$(tail -n 1 <<<"$lockout_reply")" = 401 ] ||
      fail "wrong password $lockout_guess from $lockout_address was not refused 401: $lockout_reply"
  done
done
for lockout_password in "$office_password" "not the password"; do
  lockout_reply="$(lockout_sign_in 192.0.2.103 admin@example.com "$lockout_password")"
  [ "$(tail -n 1 <<<"$lockout_reply")" = 429 ] ||
    fail "a third address was not refused 429 once ten wrong passwords had come in: $lockout_reply"
  [ "$(head -n -1 <<<"$lockout_reply" | jq -r .error.code)" = account_locked ] ||
    fail "the refusal was not the account's lock (the per-address throttle would say too_many_sign_ins): $lockout_reply"
  grep -qi '^retry-after: [0-9]' "$lockout_headers" || fail "the locked reply carries no Retry-After"
done
# Not an oracle: an address that is no account, after ten wrong passwords, is refused with the same code.
for lockout_guess in 1 2 3 4 5; do
  for lockout_address in 192.0.2.104 192.0.2.105; do
    lockout_sign_in "$lockout_address" nobody@example.com "not the password" >/dev/null
  done
done
lockout_reply="$(lockout_sign_in 192.0.2.103 nobody@example.com "not the password")"
[ "$(head -n -1 <<<"$lockout_reply" | jq -r .error.code)" = account_locked ] ||
  fail "an address that is no account was not locked like one that is: $lockout_reply"
# The session the administrator already holds is untouched by the lock, and the lock is in the audit log.
[ "$(office_status /session)" = 200 ] || fail "locking password sign-in ended the administrator's open session"
api_call GET '/audit?limit=20' |
  jq -e 'any(.[]; .action == "account.locked" and .subject == "admin@example.com")' >/dev/null ||
  fail "the organisation's audit log does not show the lock"
# The reset lifts the lock: its new password signs in at once, from an address that was refused a moment ago.
office_password="$(reset_password --organisation office.test admin@example.com)"
[ "${#office_password}" -eq 24 ] || fail "reset-password printed no new password for the locked administrator"
api_call POST /session "$(jq -cn --arg password "$office_password" \
  '{email: "admin@example.com", password: $password}')" >/dev/null
[ "$(office_status /session)" = 200 ] || fail "the new password did not sign the locked administrator in"

fi
# The operator-token one-shot is profiled out of `up` like brand-apply, and in the host-namespace shape it
# is another database client that could be left where `postgres` resolves to nothing, so it runs here in
# both shapes. What it proves end to end: the token lands in a file made new with mode 0600 and nowhere in
# what the command prints, a second run refuses to overwrite it, and a program holding it creates an
# organisation with no cookie and no X-Requested-With, is refused 403 where only a session may go, and is
# named in the audit log beside the operator it acts as.
if step 3 "an operator token from the one-shot creates an organisation, and is refused where only a session may go"; then
operator_token_dir="$work/operator-token"
mkdir -p "$operator_token_dir"
issue_operator_token() {
  SIPHON_PBX_OPERATOR_TOKEN_DIR="$operator_token_dir" \
    SIPHON_PBX_OPERATOR_TOKEN_OPERATOR=operator@example.com \
    SIPHON_PBX_OPERATOR_TOKEN_SCOPES=organisations:read,organisations:write \
    compose --profile operator-token run --rm --no-deps -T operator-token 2>&1
}
issued_line="$(issue_operator_token)" || {
  printf '%s\n' "$issued_line" >&2
  fail "the operator-token one-shot could not issue a token"
}
token_file="$operator_token_dir/operator-token"
[ "$(stat -c '%a' "$token_file")" = 600 ] || fail "the token file is not mode 0600: $(stat -c '%a' "$token_file")"
# The file is root's, as it would be under configuration management, so it is read the way that would read
# it: as root, from the same image.
operator_token="$(SIPHON_PBX_OPERATOR_TOKEN_DIR="$operator_token_dir" \
  compose --profile operator-token run --rm --no-deps -T --entrypoint cat operator-token /out/operator-token)" ||
  fail "the token file could not be read"
[[ "$operator_token" == spbx_op_* ]] || fail "the token file does not hold an operator token"
[[ "$issued_line" != *"${operator_token#spbx_op_}"* ]] || fail "the one-shot printed the token it issued"
[[ "$(tail -n 1 <<<"$issued_line")" == "operator-token: issued "* ]] ||
  fail "the one-shot did not say what it issued: $issued_line"
if again="$(issue_operator_token)"; then
  fail "a second run overwrote the token file: $again"
fi
[[ "$again" == *"never overwrites"* ]] || fail "a second run was refused for the wrong reason: $again"
[ "$(SIPHON_PBX_OPERATOR_TOKEN_DIR="$operator_token_dir" \
  compose --profile operator-token run --rm --no-deps -T --entrypoint cat operator-token /out/operator-token)" = "$operator_token" ] ||
  fail "the refused second run changed the token file"

# token_call <method> <path> [json body]: as a program holding the token, at the operator address. No cookie
# and no X-Requested-With, which is what a program sends. Prints the body, then the status on its own line.
token_call() {
  local method="$1" path="$2" body="${3:-}"
  local arguments=(--silent --show-error --resolve "pbx.test:$port:$stack_address" --request "$method"
    --header "authorization: Bearer $operator_token" --write-out '\n%{http_code}')
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://pbx.test:$port/api/v1$path"
}
created="$(token_call POST /operator/organisations '{"name": "Token Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}}')"
[ "$(tail -n 1 <<<"$created")" = 201 ] || fail "the token could not create an organisation: $created"
token_branch_id="$(head -n -1 <<<"$created" | jq -r .id)"
# A link into an organisation opens on its first hostname, so it gets one, from the token too.
named="$(token_call POST "/operator/organisations/$token_branch_id/hostnames" '{"hostname": "token-branch.test"}')"
[ "$(tail -n 1 <<<"$named")" = 201 ] || fail "the token could not give the organisation a hostname: $named"
view="$(token_call POST "/operator/organisations/$token_branch_id/view")"
[ "$(tail -n 1 <<<"$view")" = 403 ] || fail "the token entered an organisation: $view"
head -n -1 <<<"$view" | jq -e '.error.code == "session_only"' >/dev/null ||
  fail "the token was refused the view for the wrong reason: $view"
# The control on the same path: the operator's session makes the link the token was refused.
operator_call POST "/operator/organisations/$token_branch_id/view" | jq -e '.link | test("/view\\?token=")' >/dev/null ||
  fail "the operator's session could not make the link the token was refused"
operator_call GET '/operator/audit?limit=50' |
  jq -e '[.[] | select(.action == "organisation.created" and .subject == "Token Branch")][0]
    | .actor == "Robin Hale" and (.token | startswith("issued by siphon-pbx operator-token"))' >/dev/null ||
  fail "the audit log does not name the token beside the operator for the organisation it created"

fi
# What a provisioning system does with that token: make sure an organisation exists, by its own reference, in
# one request, as often as it runs. The first run creates it with its hostname, SIP domain and invite, and is
# the only answer that carries the invite's link; every run after is answered with the same organisation,
# unchanged, whatever its body says. The link then really sets the organisation up, on the hostname the same
# request gave it, and its administrator starts in the language the invite named.
if step 3 "an organisation provisioned by reference is created once with its hostname, SIP domain and invite, then answered unchanged"; then
provision_ref="E2E-PROVISION-$run"
provision_path="/operator/organisations/by-ref/$(uri_encoded "$provision_ref")"
provision_body='{"name": "Provisioned Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": {"country_code": "1", "national_prefix": "1", "international_prefix": "011", "emergency_numbers": ["911"]}, "hostname": "provisioned.test",
  "sip_domain": "provisioned.test", "invite": {"email": "provisioned@example.com", "locale": "nl"}}'
first="$(token_call PUT "$provision_path" "$provision_body")"
[ "$(tail -n 1 <<<"$first")" = 201 ] || fail "provisioning by reference did not create the organisation: $first"
first="$(head -n -1 <<<"$first")"
jq -e --arg ref "$provision_ref" '.external_ref == $ref and .hostnames == ["provisioned.test"]
  and .sip_domain == "provisioned.test" and .invitation.email == "provisioned@example.com"
  and (.invitation.link | startswith("http://provisioned.test:8080/setup?invite="))' <<<"$first" >/dev/null ||
  fail "the organisation was not created with every part the request named: $first"
provisioned_id="$(jq -r .id <<<"$first")"
again="$(token_call PUT "$provision_path" "$(jq -c '.name = "Renamed Branch" | .hostname = "elsewhere.test"' <<<"$provision_body")")"
[ "$(tail -n 1 <<<"$again")" = 200 ] || fail "provisioning the same reference again was not answered 200: $again"
head -n -1 <<<"$again" | jq -e --arg id "$provisioned_id" '.id == $id and .name == "Provisioned Branch"
  and .hostnames == ["provisioned.test"] and (has("invitation") | not)' >/dev/null ||
  fail "provisioning again changed the organisation or handed out its invite again: $again"
found="$(token_call GET "/operator/organisations?external_ref=$(uri_encoded "$provision_ref")")"
[ "$(tail -n 1 <<<"$found")" = 200 ] || fail "the organisation could not be looked up by its reference: $found"
head -n -1 <<<"$found" | jq -e --arg id "$provisioned_id" 'length == 1 and .[0].id == $id' >/dev/null ||
  fail "looking the reference up did not answer the one organisation: $found"
head -n -1 <<<"$(token_call GET "/operator/organisations?external_ref=E2E-NOBODY-$run")" | jq -e '. == []' >/dev/null ||
  fail "a reference nobody has did not answer an empty list"
[ "$(operator_call GET '/operator/audit?limit=100' | jq --arg id "$provisioned_id" \
  '[.[] | select(.organisation_id == $id and .action == "invite.issued")] | length')" = 1 ] ||
  fail "the replay issued a second invite"
provisioned_link="$(jq -r .invitation.link <<<"$first")"
provisioned_cookies="$work/provisioned-cookies"
request provisioned.test "$provisioned_cookies" POST /setup "$(jq -cn --arg invite "${provisioned_link##*invite=}" '{invite: $invite,
  setup: {organisation: {name: "Provisioned Branch", time_zone: "Europe/Amsterdam"},
  administrator: {name: "Kim Lee", password: "correct horse battery staple"}}}')" >/dev/null ||
  fail "the provisioned invite did not set the organisation up on the hostname provisioned with it"
request provisioned.test "$provisioned_cookies" GET /session | jq -e '.locale == "nl"' >/dev/null ||
  fail "the administrator did not start in the language the invite named"

fi
# An organisation's own access rules on the wire. The run's two addresses are the two sources: the stack's own,
# and the second address of its /24, which calls and registers in this step and the geo step after it, and
# nowhere else. In one step, so each refusal stands beside the same thing succeeding: the denied source's
# INVITE to the office is answered 403 while the stack's own address still reaches the flow, the same denied
# source still reaches the other organisation's number (no organisation's rules can refuse another's calls),
# and a phone registers from the allowed address while the same credential from the denied one is refused.
#
# The first call, before the rule, fills the resolver's copy of the office's rules. The refusal straight after
# the rule is saved therefore also proves the API and the call path share one copy: on a copy of its own the
# resolver would still hold the empty rules for up to five seconds and let the call through.
if step 3 "an organisation's access rules refuse a denied source's calls and registrations and nobody else's, and never another organisation's"; then
refused_before="$(metric 'siphon_pbx_calls_ended_total{outcome="access_refused"}')"
[ -n "$refused_before" ] || fail "siphon-pbx serves no counter for calls its organisations' access rules refuse"
# The other organisation's number: the provisioned branch from the step above claims one of its own.
access_branch() { request provisioned.test "$provisioned_cookies" "$@"; }
access_branch POST /trunks/numbers '{"from": "+15550189"}' >/dev/null || fail "+15550189 was not added to the branch's numbers"
access_flow="$(access_branch POST /flows '{"name": "Branch access line"}' | jq -r .id)"
access_branch PUT "/flows/$access_flow/draft" '{"revision": 1, "flow": {"name": "Branch access line",
  "nodes": [{"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550189"]}},
            {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]}}' >/dev/null
access_branch POST "/flows/$access_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the branch's access flow was not published"
# An extension no step has used: walked up from a number of its own rather than `max + 1`, for the reason the
# disabled-organisation step gives.
access_extension=8810
while api_call GET /extensions | jq -e --arg number "$access_extension" 'any(.[]; .number == $number)' >/dev/null; do
  access_extension=$((access_extension + 1))
done
api_call POST /extensions "$(jq -cn --arg number "$access_extension" \
  '{number: $number, name: "Access rules phone", voicemail: false}')" >/dev/null
access_password="$(api_call POST "/extensions/$access_extension/credential" | jq -r .password)"
[ -n "$access_password" ] && [ "$access_password" != null ] ||
  fail "no credential was issued for extension $access_extension"

place_call +15550100 480 "e2e-access-before-$run@example.invalid" "$stranger_address"
access_rule="$(api_call POST /settings/access "$(jq -cn --arg network "$stranger_address" \
  '{action: "deny", network: $network, note: "e2e"}')" | jq -r .id)"
[ -n "$access_rule" ] && [ "$access_rule" != null ] || fail "the office could not deny $stranger_address"
call_id="e2e-access-denied-$run@example.invalid"
place_call +15550100 403 "$call_id" "$stranger_address"
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 403"))'
place_call +15550100 480 "e2e-access-allowed-$run@example.invalid"
place_call +15550189 480 "e2e-access-elsewhere-$run@example.invalid" "$stranger_address"
for _ in $(seq 20); do
  refused_after="$(metric 'siphon_pbx_calls_ended_total{outcome="access_refused"}')"
  [ "$refused_after" = "$((refused_before + 1))" ] && break
  sleep 0.5
done
[ "$refused_after" = "$((refused_before + 1))" ] ||
  fail "exactly the one refused call was not counted: the counter went from $refused_before to $refused_after"
[ "$(logged siphon-pbx "the organisation's own access rules refuse the address this call came from")" -ge 1 ] ||
  fail "siphon-pbx did not log the refused call"

# Registrations, last: whatever siphon-sip scores a refused REGISTER for is then spent on an address only the
# geo step calls from again, and that step registers from it once its rules are cleared, so a ban the refusals
# had earned would show there as a registration that fails.
register_phone office.test "$access_extension" "$access_password" 30s 5117 || {
  tail -n 40 "$work/sipp-register-$access_extension-5117.log" >&2
  fail "extension $access_extension did not register from an address the office's rules allow"
}
if register_phone office.test "$access_extension" "$access_password" 30s 5118 "$stranger_address"; then
  fail "extension $access_extension registered from $stranger_address, which the office's rules deny"
fi
refused_registers=0
for _ in $(seq 20); do
  refused_registers="$(compose logs --no-color siphon-sip |
    grep -F "REGISTER $access_extension@office.test tenant=office.test from $stranger_address:" |
    grep -c -F "refused by the access rules" || true)"
  [ "$refused_registers" -ge 1 ] && break
  sleep 0.5
done
[ "$refused_registers" -ge 1 ] ||
  fail "siphon-sip did not refuse the REGISTER from $stranger_address for the office's access rules"
[ "$(logged siphon-pbx "the organisation's own access rules refuse the address a phone registered from")" -ge 1 ] ||
  fail "siphon-pbx did not log the refused registration"

api_call DELETE "/settings/access/$access_rule" >/dev/null || fail "the office's access rule could not be removed"
office_status_for DELETE "/extensions/$access_extension" >/dev/null
access_branch DELETE "/flows/$access_flow" >/dev/null || fail "the branch's access flow could not be deleted"

fi
# The deployment's own country and network rules on the wire. The run's own addresses are loopback or a
# private bridge, which no database places, so on SIP they are `UNK` in both dimensions: that is the shape a
# real deployment's own containers have too, and the rules name `UNK` explicitly. The web side uses the
# fixture's documentation networks through `X-Forwarded-For`, which siphon-pbx believes from the run's own
# address (loopback and the private ranges are its default trusted proxies): 192.0.2.10 is NL and AS64496,
# 198.51.100.7 is DE and AS64497. So in one step an allowed country is served and a denied one refused on an
# organisation's hostname and on the console, a call and a registration from a denied network are refused,
# and once the rules are cleared the same source calls and registers.
#
# Every request while the rules stand names an NL address, since the run's own (UNK, and its network denied)
# is refused like any other: which is also what makes saving them from NL, rather than from UNK, the only
# write the self-lockout check lets through.
if step 3 "the deployment's geo rules refuse a denied country on every site and a denied network's calls and registrations, until they are cleared"; then
geo_from() { # <x-forwarded-for> <host> <cookie jar> <method> <path> [body]: the status, then the body
  local from="$1" host="$2" jar="$3" method="$4" path="$5" body="${6:-}"
  local arguments=(--silent --show-error --cookie "$jar" --resolve "$host:$port:$stack_address"
    --request "$method" --header "x-requested-with: siphon-pbx" --header "x-forwarded-for: $from"
    --write-out '\n%{http_code}')
  if [ -n "$body" ]; then
    arguments+=(--header "content-type: application/json" --data "$body")
  fi
  curl "${arguments[@]}" "http://$host:$port/api/v1$path"
}
geo_status_of() { tail -n 1 <<<"$1"; }
geo_body_of() { head -n -1 <<<"$1"; }
geo_nl=192.0.2.10
geo_de=198.51.100.7
geo_state="$(geo_from "$geo_nl" pbx.test "$operator_cookies" GET /operator/security/geo)"
[ "$(geo_status_of "$geo_state")" = 200 ] || fail "the console did not answer the geo state: $geo_state"
geo_body_of "$geo_state" | jq -e '.configured and .country.state == "loaded" and .asn.state == "loaded"
  and .country.database_type == "GeoLite2-Country" and .ignored == []' >/dev/null ||
  fail "the mounted geo databases were not both loaded: $(geo_body_of "$geo_state")"
geo_refused_before="$(metric 'siphon_pbx_calls_ended_total{outcome="geo_refused"}')"
[ -n "$geo_refused_before" ] || fail "siphon-pbx serves no counter for calls the geo rules refuse"
geo_extension=8830
while api_call GET /extensions | jq -e --arg number "$geo_extension" 'any(.[]; .number == $number)' >/dev/null; do
  geo_extension=$((geo_extension + 1))
done
api_call POST /extensions "$(jq -cn --arg number "$geo_extension" \
  '{number: $number, name: "Geo rules phone", voicemail: false}')" >/dev/null
geo_password="$(api_call POST "/extensions/$geo_extension/credential" | jq -r .password)"
[ -n "$geo_password" ] && [ "$geo_password" != null ] || fail "no credential was issued for extension $geo_extension"

# Saving from a place the rules would refuse is refused, and stores nothing.
geo_rules='{"countries": {"allow": ["NL", "UNK"], "deny": []}, "asns": {"allow": [], "deny": ["UNK"]}}'
geo_lockout="$(geo_from "$geo_de" pbx.test "$operator_cookies" PUT /operator/security/geo "$geo_rules")"
[ "$(geo_status_of "$geo_lockout")" = 409 ] || fail "rules refusing their own writer were saved: $geo_lockout"
geo_saved="$(geo_from "$geo_nl" pbx.test "$operator_cookies" PUT /operator/security/geo "$geo_rules")"
[ "$(geo_status_of "$geo_saved")" = 200 ] || fail "the geo rules were not saved from NL: $geo_saved"

# The web: NL served and DE refused, on the organisation's hostname and on the console, the status open.
for site in "office.test $office_cookies /organisation" "pbx.test $operator_cookies /operator/security/geo"; do
  read -r geo_host geo_jar geo_path <<<"$site"
  geo_served="$(geo_from "$geo_nl" "$geo_host" "$geo_jar" GET "$geo_path")"
  [ "$(geo_status_of "$geo_served")" = 200 ] || fail "$geo_host refused NL under an NL allow list: $geo_served"
  geo_denied="$(geo_from "$geo_de" "$geo_host" "$geo_jar" GET "$geo_path")"
  [ "$(geo_status_of "$geo_denied")" = 403 ] || fail "$geo_host served DE under an NL allow list: $geo_denied"
  geo_body_of "$geo_denied" | jq -e '.error.code == "access_refused"' >/dev/null ||
    fail "$geo_host refused DE without access_refused: $geo_denied"
done
geo_body_of "$(geo_from "$geo_de" office.test "$office_cookies" GET /status)" |
  jq -e '.access_refused and .refused_by_deployment' >/dev/null ||
  fail "the organisation's status did not say the deployment's rules refuse DE"

# SIP: the run's own addresses are UNK, whose network is denied.
geo_call="e2e-geo-denied-$run@example.invalid"
place_call +15550100 403 "$geo_call" "$stranger_address"
for _ in $(seq 20); do
  geo_refused_after="$(metric 'siphon_pbx_calls_ended_total{outcome="geo_refused"}')"
  [ "$geo_refused_after" = "$((geo_refused_before + 1))" ] && break
  sleep 0.5
done
[ "$geo_refused_after" = "$((geo_refused_before + 1))" ] ||
  fail "exactly the one call was not counted as geo_refused: $geo_refused_before to $geo_refused_after"
[ "$(logged siphon-pbx "the deployment's country and network rules refuse the address this call came from")" -ge 1 ] ||
  fail "siphon-pbx did not log the call the geo rules refused"
[ "$(compose logs --no-color siphon-pbx | grep -F "refusing it 403" | grep -F "the deployment's country" |
  grep -c -F "$geo_call" || true)" -ge 1 ] || fail "the geo refusal's log line does not name the Call-ID"
if register_phone office.test "$geo_extension" "$geo_password" 30s 5119 "$stranger_address"; then
  fail "extension $geo_extension registered from a network the geo rules deny"
fi
[ "$(logged siphon-pbx "the deployment's country and network rules refuse the address a phone registered from")" -ge 1 ] ||
  fail "siphon-pbx did not log the registration the geo rules refused"

# Cleared, from NL: the same source calls the same number and registers.
[ "$(geo_status_of "$(geo_from "$geo_nl" pbx.test "$operator_cookies" DELETE /operator/security/geo)")" = 204 ] ||
  fail "the geo rules could not be cleared"
place_call +15550100 480 "e2e-geo-cleared-$run@example.invalid" "$stranger_address"
register_phone office.test "$geo_extension" "$geo_password" 30s 5120 "$stranger_address" || {
  tail -n 40 "$work/sipp-register-$geo_extension-5120.log" >&2
  fail "extension $geo_extension did not register once the geo rules were cleared"
}
[ "$(geo_status_of "$(geo_from "$geo_de" office.test "$office_cookies" GET /organisation)")" = 200 ] ||
  fail "DE is still refused once the geo rules were cleared"
office_status_for DELETE "/extensions/$geo_extension" >/dev/null

fi
# Disabling refuses an organisation's calls and closes its hostnames, and keeps everything; enabling restores
# it on the same paths. What only the live stack proves: a carrier's INVITE to its number gets the 403 the
# resolver chose, a REGISTER from one of its phones is still accepted (registration is deliberately left
# alone, so the office's address is never scored toward a ban by phones that cannot authenticate), and a
# call from that phone is refused 403 too. Deleting it is refused while one of its flows claims a number.
if step 3 "a disabled organisation's calls are refused 403 and its hostname is closed; enabled, the same calls go through"; then
disabled_before="$(metric 'siphon_pbx_calls_ended_total{outcome="organisation_disabled"}')"
[ -n "$disabled_before" ] || fail "siphon-pbx serves no counter for calls refused as a disabled organisation's"
# A number no earlier step has used, rather than `max + 1`: steps before this one create and delete their
# own `max + 1`, and siphon-sip caches a credential it has read for minutes, so a number reused that soon
# registers against the deleted extension's password and is refused 401.
disabled_extension=8800
api_call GET /extensions | jq -e --arg number "$disabled_extension" 'all(.[]; .number != $number)' >/dev/null ||
  fail "extension $disabled_extension already exists"
api_call POST /extensions "$(jq -cn --arg number "$disabled_extension" \
  '{number: $number, name: "Disabled office phone", voicemail: false}')" >/dev/null
disabled_password="$(api_call POST "/extensions/$disabled_extension/credential" | jq -r .password)"
[ -n "$disabled_password" ] && [ "$disabled_password" != null ] ||
  fail "no credential was issued for extension $disabled_extension"
# phone_call <expected status> <call id>: a call to the closed line from the phone's own port.
phone_call() {
  local status="$1" call_id="$2" scenario="invite_phone_$1.xml"
  sed "s/EXPECTED_STATUS/$status/" "$here/invite_final_uac.xml" >"$work/scenarios/$scenario"
  if ! docker run --rm $(sipp_network) \
    --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
    -sf "/scenarios/$scenario" -i "$stack_address" -p 5092 -s +15550100 -cid_str "$call_id" \
    -m 1 -timeout 30s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
    tail -n 40 "$work/sipp-$call_id.log" >&2
    fail "the call from extension $disabled_extension's phone did not end in $status"
  fi
}
register_phone office.test "$disabled_extension" "$disabled_password" 30s 5092 || {
  tail -n 40 "$work/sipp-register-$disabled_extension-5092.log" >&2
  fail "extension $disabled_extension did not register while the organisation was enabled"
}
# The controls, enabled: the carrier's call and the phone's reach the flow that hangs up, 480.
place_call +15550100 480 "e2e-enabled-carrier-$run@example.invalid"
phone_call 480 "e2e-enabled-phone-$run@example.invalid"
[ "$(office_status /session)" = 200 ] || fail "the administrator's session did not work while the organisation was enabled"

disabled="$(token_call POST "/operator/organisations/$organisation/disable")"
[ "$(tail -n 1 <<<"$disabled")" = 200 ] || fail "the operator token could not disable the organisation: $disabled"
head -n -1 <<<"$disabled" | jq -e '.disabled_at != null' >/dev/null || fail "the organisation does not say it is disabled: $disabled"
# Refused 403 from a carrier and from its own phone, and the refusal is a final answer, never a ring.
call_id="e2e-disabled-carrier-$run@example.invalid"
place_call +15550100 403 "$call_id"
captured operator_call /operator/captures "$call_id" 'any(startswith("INVITE ")) and any(startswith("SIP/2.0 403"))'
# A REGISTER is still accepted: registration is not what is refused.
register_phone office.test "$disabled_extension" "$disabled_password" 30s 5092 || {
  tail -n 40 "$work/sipp-register-$disabled_extension-5092.log" >&2
  fail "extension $disabled_extension's REGISTER was refused while the organisation was disabled"
}
phone_call 403 "e2e-disabled-phone-$run@example.invalid"
for _ in $(seq 20); do
  disabled_after="$(metric 'siphon_pbx_calls_ended_total{outcome="organisation_disabled"}')"
  [ "$disabled_after" = "$((disabled_before + 2))" ] && break
  sleep 0.5
done
[ "$disabled_after" = "$((disabled_before + 2))" ] ||
  fail "the two refused calls were not counted: the counter went from $disabled_before to $disabled_after"
# Its hostname is closed to its own administrator, signing in included, and says why.
[ "$(office_status /session)" = 403 ] || fail "the administrator's session still worked while the organisation was disabled"
[ "$(office_status_for POST /session '{"email": "admin@example.com", "password": "correct horse battery staple"}')" = 403 ] ||
  fail "the administrator could sign in while the organisation was disabled"
curl --silent --resolve "office.test:$port:$stack_address" "http://office.test:$port/api/v1/status" |
  jq -e '.site == "organisation" and .disabled == true' >/dev/null ||
  fail "the status of a disabled organisation's hostname does not say it is disabled"
# Deleting the office is refused: it still has numbers its flows claim.
refused_delete="$(token_call DELETE "/operator/organisations/$organisation")"
[ "$(tail -n 1 <<<"$refused_delete")" = 409 ] || fail "an organisation with numbers was deleted: $refused_delete"
head -n -1 <<<"$refused_delete" | jq -e '.error.message | test("numbers")' >/dev/null ||
  fail "the refused delete did not name the numbers: $refused_delete"

# Enabled again: the same calls and the same session work, with nothing reconfigured.
operator_call POST "/operator/organisations/$organisation/enable" | jq -e '.disabled_at == null' >/dev/null ||
  fail "the organisation was not enabled again"
place_call +15550100 480 "e2e-reenabled-carrier-$run@example.invalid"
phone_call 480 "e2e-reenabled-phone-$run@example.invalid"
[ "$(office_status /session)" = 200 ] || fail "the administrator's session did not work again once the organisation was enabled"
office_status_for DELETE "/extensions/$disabled_extension" >/dev/null

fi
if step 3 "an organisation is deleted only once disabled and free of numbers, and its reference then creates a new one"; then
# The provisioned branch from the step above: its administrator publishes a flow claiming a number.
branch_call() { request provisioned.test "$provisioned_cookies" "$@"; }
branch_call POST /trunks/numbers '{"from": "+15550188"}' >/dev/null || fail "+15550188 was not added to the branch's numbers"
branch_flow="$(branch_call POST /flows '{"name": "Branch line"}' | jq -r .id)"
branch_call PUT "/flows/$branch_flow/draft" '{"revision": 1, "flow": {"name": "Branch line",
  "nodes": [{"id": "inbound", "position": {"x": 0, "y": 0}, "block": {"type": "inbound", "numbers": ["+15550188"]}},
            {"id": "bye", "position": {"x": 200, "y": 0}, "block": {"type": "hang_up"}}],
  "edges": [{"from": "inbound", "port": "next", "to": "bye"}]}}' >/dev/null
branch_call POST "/flows/$branch_flow/publish" '{"revision": 2}' | jq -e '.result == "published"' >/dev/null ||
  fail "the branch's flow was not published"
branch_path="/operator/organisations/$provisioned_id"
enabled_delete="$(token_call DELETE "$branch_path")"
[ "$(tail -n 1 <<<"$enabled_delete")" = 409 ] || fail "an enabled organisation was deleted: $enabled_delete"
token_call POST "$branch_path/disable" >/dev/null
# Disabled, its number is refused on the wire like any disabled organisation's.
place_call +15550188 403 "e2e-branch-disabled-$run@example.invalid"
numbered_delete="$(token_call DELETE "$branch_path")"
[ "$(tail -n 1 <<<"$numbered_delete")" = 409 ] || fail "an organisation whose flow claims a number was deleted: $numbered_delete"
head -n -1 <<<"$numbered_delete" | jq -e '.error.message | test("1 number")' >/dev/null ||
  fail "the refused delete did not name the number: $numbered_delete"
token_call POST "$branch_path/enable" >/dev/null
[ "$(request provisioned.test "$provisioned_cookies" DELETE "/flows/$branch_flow" >/dev/null 2>&1; echo $?)" = 0 ] ||
  fail "the branch's administrator could not delete its flow"
# And the numbers it owns, which a carrier routes here by whether or not a flow claims them: the delete is
# refused until the list is empty too.
for branch_number in $(branch_call GET /trunks/numbers | jq -r '.[].id'); do
  branch_call DELETE "/trunks/numbers/$branch_number" >/dev/null ||
    fail "the branch's administrator could not remove an owned number"
done
# A call held open across the delete. It reaches an extension by the branch's SIP domain, which no number
# claims, so nothing but the call itself stands in the way. The caller leaves a long message, and the branch
# is disabled while it does: the call is not torn down (the caller's own BYE is answered, which the scenario
# checks), and deleting is refused while it is up, naming it.
branch_call POST /extensions '{"number": "301", "name": "Branch desk", "voicemail": true}' >/dev/null ||
  fail "the branch could not create an extension"
sed -e 's/@office\.test/@provisioned.test/g' -e 's/<pause milliseconds="2500" \/>/<pause milliseconds="10000" \/>/g' \
  "$here/invite_auto_ring_voicemail_uac.xml" >"$work/scenarios/invite_held_voicemail_uac.xml"
[ "$(grep -c 'milliseconds="10000"' "$work/scenarios/invite_held_voicemail_uac.xml")" = 2 ] ||
  fail "the held call's scenario does not hold the call"
cp "$here/voicemail.pcap" "$work/scenarios/voicemail.pcap"
held_call="e2e-branch-held-$run@example.invalid"
# From the branch's own carrier: the loopback carrier is the office's, and an extension is rung only by its own
# organisation's phones and trunks. A source of its own, because one address is not two organisations' trunk.
branch_trunk="$(direct_dial_carrier branch_call "$second_carrier_address")"
held_phone="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_held_voicemail_uac.xml -i "$second_carrier_address" -p 5107 -mi "$second_carrier_address" -mp 6107 \
  -s 301 -cid_str "$held_call" -m 1 -timeout 60s -timeout_error "$stack_address:5060")"
# Up once siphon-pbx has answered it, which is after it claimed the call.
captured operator_call /operator/captures "$held_call" 'any(startswith("SIP/2.0 200"))'
token_call POST "$branch_path/disable" >/dev/null
busy_delete="$(token_call DELETE "$branch_path")"
[ "$(tail -n 1 <<<"$busy_delete")" = 409 ] || fail "an organisation with a call in progress was deleted: $busy_delete"
head -n -1 <<<"$busy_delete" | jq -e '.error.message | test("1 call in progress")' >/dev/null ||
  fail "the refused delete did not name the call in progress: $busy_delete"
phone_passed "$held_phone" "a call held open across the delete was torn down or failed"
docker rm --force "$held_phone" >/dev/null 2>&1 || true
# A trunk is something the organisation has to be rid of before it can be deleted. A disabled organisation's
# console is closed to its own administrator, so it is enabled for the delete and disabled again after.
token_call POST "$branch_path/enable" >/dev/null
branch_call DELETE "/trunks/$branch_trunk" >/dev/null || fail "the branch's administrator could not delete its trunk"
token_call POST "$branch_path/disable" >/dev/null
# Once the call has ended and been recorded, the same delete goes through.
deleted=""
for _ in $(seq 20); do
  deleted="$(token_call DELETE "$branch_path")"
  [ "$(tail -n 1 <<<"$deleted")" = 204 ] && break
  sleep 0.5
done
[ "$(tail -n 1 <<<"$deleted")" = 204 ] || fail "a disabled organisation with no numbers and no call was not deleted: $deleted"
[ "$(tail -n 1 <<<"$(token_call GET "$branch_path")")" = 404 ] || fail "the deleted organisation is still there"
# Its number is nobody's now, and its hostname serves nothing.
place_call +15550188 404 "e2e-branch-deleted-$run@example.invalid"
curl --silent --resolve "provisioned.test:$port:$stack_address" "http://provisioned.test:$port/api/v1/status" |
  jq -e '.site == "unknown"' >/dev/null || fail "the deleted organisation's hostname still answers as an organisation"
operator_call GET '/operator/audit?limit=100' |
  jq -e --arg ref "$provision_ref" 'any(.[]; .action == "organisation.deleted" and .organisation_id == null
    and (.subject | contains($ref)))' >/dev/null ||
  fail "the operator's audit log does not record the deletion"
recreated="$(token_call PUT "$provision_path" "$provision_body")"
[ "$(tail -n 1 <<<"$recreated")" = 201 ] || fail "provisioning the deleted organisation's reference did not create a new one: $recreated"
head -n -1 <<<"$recreated" | jq -e --arg id "$provisioned_id" '.id != $id and .disabled_at == null' >/dev/null ||
  fail "provisioning the deleted organisation's reference answered the deleted organisation: $recreated"

fi
if step 2 "a trunk with an outbound proxy registers and places a call through the proxy while its domain, which resolves nowhere, stays in the Request-URI, To and From"; then
# **AWAITS the siphon-sip release that reads `proxy`** in the registrant and gateway rows. Until the stack
# pins it this step cannot pass: siphon-sip ignores the key and tries to send to the domain, which does not
# resolve. It is written now so the pin bump only has to run it.
#
# The trunk's host is `carrier.invalid`, a name nothing resolves (RFC 6761), so the only way anything reaches
# the SIPp SBC below is the trunk's `proxy`. The registrar is the domain, the address of record is on the
# domain, and the call's Request-URI is on the domain: all of that must survive, on the wire, while the
# datagram goes to the proxy. A step that only saw requests arrive would pass for a proxy that rewrote the
# domain away, so the lines the SBC received are asserted, not just that something came.
cp "$here/proxy_uas.xml" "$work/scenarios/proxy_uas.xml"
cp "$here/invite_out_final_uac.xml" "$work/scenarios/invite_out_final_uac.xml"
api_call PUT /organisation/dialling-plan \
  '{"plan":{"country_code":"1","national_prefix":"1","international_prefix":"011"}}' >/dev/null
mkdir -p "$work/proxy-sbc"
rm -f "$work"/proxy-sbc/proxy_uas_*_messages.log
cp "$here/proxy_uas.xml" "$work/proxy-sbc/proxy_uas.xml"
# `-m 10` as the other carriers here: siphon-sip may probe the destination with an OPTIONS on this port, which
# SIPp aborts a call instance for rather than answering.
proxy_sbc="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" --volume "$work/proxy-sbc:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/proxy_uas.xml \
  -i "$stack_address" -p 5097 -mi "$stack_address" -mp 6097 -m 10 -timeout 180s -trace_msg)"
proxy_trunk="$(api_call POST /trunks "$(jq -cn --arg proxy "sip:$stack_address:5097;transport=udp" '{
  name: "Carrier behind an SBC",
  direction: "both",
  host: "carrier.invalid",
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  password: "carrier secret for the office",
  realm: "carrier.invalid",
  registers: true,
  proxy: $proxy,
  source_networks: []
}')" | jq -r .id)"
[ -n "$proxy_trunk" ] && [ "$proxy_trunk" != null ] || fail "the trunk with a proxy was not created"
api_call GET "/trunks/$proxy_trunk" | jq -e '.host == "carrier.invalid" and (.proxy | startswith("sip:"))' >/dev/null ||
  fail "the trunk with a proxy was not stored with its domain and its proxy"
# The REGISTER reaches the SBC, with the registrar and the address of record on the domain.
proxy_received=""
for _ in $(seq 60); do
  proxy_received="$(cat "$work"/proxy-sbc/proxy_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
  grep -q '^REGISTER ' <<<"$proxy_received" && break
  sleep 2
done
grep -q '^REGISTER sip:carrier.invalid' <<<"$proxy_received" || {
  docker logs "$proxy_sbc" 2>&1 | tail -n 20 >&2 || true
  fail "the REGISTER never reached the proxy with the domain as its Request-URI: $proxy_received"
}
grep -qiE '^(To|t):.*sip:office-pbx@carrier.invalid' <<<"$proxy_received" ||
  fail "the REGISTER's To is not the address of record on the domain: $proxy_received"
grep -qiE '^(From|f):.*sip:office-pbx@carrier.invalid' <<<"$proxy_received" ||
  fail "the REGISTER's From is not the address of record on the domain: $proxy_received"
printf '   (the REGISTER reached the proxy, naming the domain in its Request-URI, To and From)\n'

# A call out through the trunk: the Request-URI is on the domain, the INVITE arrives at the proxy.
proxy_flow="$(publish_flow "$(jq -cn --arg trunk "$proxy_trunk" '{
  name: "Calls out through the SBC",
  nodes: [
    {id: "start", position: {x: 0, y: 0}, block: {type: "outbound"}},
    {id: "carrier", position: {x: 200, y: 0}, block: {type: "dial_out", trunks: [$trunk],
      number: {form: "e164"}, caller_id: {from: "trunk"}, ring_secs: 30}}
  ],
  edges: [{from: "start", port: "next", to: "carrier"}]
}')")"
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$proxy_flow" '{flow_id: $flow}')" >/dev/null
call_id="e2e-proxy-$run@example.invalid"
sed "s/EXPECTED_STATUS/486/" "$here/invite_out_final_uac.xml" >"$work/scenarios/invite_out_486_uac.xml"
if ! docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_out_486_uac.xml \
  -i "$stack_address" -p 5086 -mi "$stack_address" -mp 6086 \
  -s +15550194 -cid_str "$call_id" -key caller_extension "$media_extension" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$call_id.log" 2>&1; then
  tail -n 30 "$work/sipp-$call_id.log" >&2
  docker logs "$proxy_sbc" 2>&1 | tail -n 20 >&2 || true
  compose logs --no-color siphon-sip | tail -n 30 >&2 || true
  fail "the call out through the trunk with a proxy did not end in the SBC's 486"
fi
proxy_received="$(cat "$work"/proxy-sbc/proxy_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
grep -qE '^INVITE sip:\+15550194@carrier.invalid' <<<"$proxy_received" ||
  fail "the INVITE did not reach the proxy with the trunk's domain as its Request-URI: $proxy_received"
printf '   (the INVITE reached the proxy, naming the domain in its Request-URI)\n'

# Put back what the suite had.
api_call PUT /organisation/outbound-flow \
  "$(jq -cn --arg flow "$media_previous_flow" '{flow_id: $flow}')" >/dev/null
api_call DELETE "/trunks/$proxy_trunk" >/dev/null || fail "the trunk with a proxy could not be removed"
docker rm --force "$proxy_sbc" >/dev/null 2>&1 || true

fi
if step 2 "a trunk with a registration number registers as the number in the Request-URI's domain, To and From and Contact, answers the challenge with its username, and a call to that Contact reaches the number's flow"; then
# The carrier keys its accounts by phone number: a REGISTER whose To and From carry the Digest username is
# answered 404. The trunk's account is `office-pbx`, its registration number `+15550123` (a documentation
# number), and its host `carrier.invalid`, a name nothing resolves (RFC 6761), so the SIPp registrar below,
# the trunk's `proxy`, is the only place a request can go. What the registrar received is asserted line by
# line, because a REGISTER that merely arrived would pass for one that still named the username.
#
# The same carrier then dials the Contact it was given. The flow that owns the number is published first, so
# an answered call is distinguishable from a call that never reaches a flow; it plays a prompt and hangs up.
# This needs a siphon-sip that renders the registrant row's `contact_user` as the Contact's user part: before
# it the Contact is the username's and the assertions below fail, which is the point of them.
number_prompt="$(upload_prompt "Registration number greeting" "$here/prompt.wav")"
[ -n "$number_prompt" ] && [ "$number_prompt" != null ] || fail "the prompt for the registration number's flow was not created"
number_flow="$(publish_flow "$(jq -cn --arg prompt "$number_prompt" '{
  name: "Registration number line",
  nodes: [
    {id: "inbound", position: {x: 0, y: 0}, block: {type: "inbound", numbers: ["+15550123"]}},
    {id: "greeting", position: {x: 200, y: 0}, block: {type: "announcement", prompt: $prompt}},
    {id: "bye", position: {x: 400, y: 0}, block: {type: "hang_up"}}
  ],
  edges: [
    {from: "inbound", port: "next", to: "greeting"},
    {from: "greeting", port: "next", to: "bye"}
  ]
}')")"
number_call_id="e2e-registration-number-$run@example.invalid"
cp "$here/register_challenge_uas.xml" "$work/scenarios/register_challenge_uas.xml"
mkdir -p "$work/number-registrar"
rm -f "$work"/number-registrar/register_challenge_uas_*_messages.log
cp "$here/register_challenge_uas.xml" "$work/number-registrar/register_challenge_uas.xml"
# `-m 10` as the other carriers here: siphon-sip may probe the destination with an OPTIONS on this port, which
# SIPp aborts a call instance for rather than answering.
number_registrar="$(docker run --detach $(sipp_network) \
  --volume "$work/number-registrar:/carrier" --workdir /carrier \
  "$sipp_image" -sf /carrier/register_challenge_uas.xml \
  -i "$stack_address" -p 5098 -mi "$stack_address" -mp 6098 -m 10 -timeout 180s -trace_msg)"
number_trunk="$(api_call POST /trunks "$(jq -cn --arg proxy "sip:$stack_address:5098;transport=udp" '{
  name: "Carrier that registers by number",
  direction: "outbound",
  host: "carrier.invalid",
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  registration_user: "+15550123",
  password: "carrier secret for the office",
  realm: "carrier.invalid",
  registers: true,
  proxy: $proxy,
  source_networks: []
}')" | jq -r .id)"
[ -n "$number_trunk" ] && [ "$number_trunk" != null ] || fail "the trunk with a registration number was not created"
api_call GET "/trunks/$number_trunk" |
  jq -e '.username == "office-pbx" and .registration_user == "+15550123"' >/dev/null ||
  fail "the trunk was not stored with its username and its registration number"
# Both REGISTERs reach the registrar: the one it challenges and the authorised retry.
number_received=""
for _ in $(seq 60); do
  number_received="$(cat "$work"/number-registrar/register_challenge_uas_*_messages.log 2>/dev/null | tr -d '\r' || true)"
  [ "$(grep -c '^REGISTER ' <<<"$number_received")" -ge 2 ] && break
  sleep 2
done
[ "$(grep -c '^REGISTER ' <<<"$number_received")" -ge 2 ] || {
  docker logs "$number_registrar" 2>&1 | tail -n 20 >&2 || true
  compose logs --no-color siphon-sip | tail -n 30 >&2 || true
  fail "the REGISTER was not retried with credentials after the registrar's 401: $number_received"
}
grep -q '^REGISTER sip:carrier.invalid' <<<"$number_received" ||
  fail "the REGISTER's Request-URI is not the registrar domain: $number_received"
grep -qiE '^(To|t):.*sip:\+15550123@carrier.invalid' <<<"$number_received" ||
  fail "the REGISTER's To does not carry the registration number: $number_received"
grep -qiE '^(From|f):.*sip:\+15550123@carrier.invalid' <<<"$number_received" ||
  fail "the REGISTER's From does not carry the registration number: $number_received"
! grep -qiE '^(To|t|From|f):.*sip:office-pbx@carrier.invalid' <<<"$number_received" ||
  fail "a REGISTER still names the username in its To or From: $number_received"
grep -qiE '^Authorization:.*username="office-pbx"' <<<"$number_received" ||
  fail "the retried REGISTER's Authorization does not carry the account username: $number_received"
# The registrar challenged with "DIGEST" in capitals and bare commas: the retry answers it with qop=auth.
number_authorization="$(grep -iE '^Authorization:' <<<"$number_received" | tail -n 1)"
grep -qiE 'qop="?auth"?' <<<"$number_authorization" && grep -qiE 'nc=0*1' <<<"$number_authorization" &&
  grep -qiE 'cnonce="[^"]+"' <<<"$number_authorization" ||
  fail "the retry did not answer the capitalised qop=auth challenge with qop, nc and cnonce: $number_authorization"
# It answers the challenge it was given: that realm and nonce, the REGISTER's Request-URI as uri, MD5.
grep -qE 'realm="carrier\.invalid"' <<<"$number_authorization" &&
  grep -qE 'nonce="6f1c9a52d0e84b37a1c5f2e90b7d3a44"' <<<"$number_authorization" ||
  fail "the retry's Authorization does not echo the challenge's realm and nonce: $number_authorization"
number_request_uri="$(grep -E '^REGISTER ' <<<"$number_received" | tail -n 1 | awk '{print $2}')"
[[ "$number_request_uri" == sip:carrier.invalid* ]] ||
  fail "the retried REGISTER's Request-URI is $number_request_uri, not the registrar domain"
grep -qF "uri=\"$number_request_uri\"" <<<"$number_authorization" ||
  fail "the retry's Authorization uri is not the REGISTER's Request-URI $number_request_uri: $number_authorization"
! grep -qiE 'algorithm=' <<<"$number_authorization" || grep -qiE 'algorithm="?MD5"?' <<<"$number_authorization" ||
  fail "the retry's Authorization names an algorithm other than the challenge's MD5: $number_authorization"
# The Contact's user is the number too, and not the username: this is what the carrier is told to call.
grep -qiE '^(Contact|m):.*<?sip:\+15550123@' <<<"$number_received" ||
  fail "the REGISTER's Contact does not carry the registration number as its user: $number_received"
! grep -qiE '^(Contact|m):.*sip:office-pbx@' <<<"$number_received" ||
  fail "a REGISTER's Contact still carries the username as its user: $number_received"
printf '   (the REGISTER named the number in To, From and Contact, and the Authorization answered as the username)\n'
# The carrier calls exactly the Contact it was given, rnode token and all, from the address it registered
# through. The registrar is stopped first: the call leaves from the same port.
number_contact="$(grep -iE '^(Contact|m):.*<?sip:\+15550123@' <<<"$number_received" | tail -n 1 |
  sed -E 's/^[^:]+:[[:space:]]*<?//; s/[>[:space:]].*$//')"
[ -n "$number_contact" ] || fail "no Contact with the registration number to call: $number_received"
docker rm --force "$number_registrar" >/dev/null 2>&1 || true
cp "$here/invite_contact_hung_up_uac.xml" "$work/scenarios/invite_contact_hung_up_uac.xml"
docker run --rm $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/invite_contact_hung_up_uac.xml -i "$stack_address" -p 5098 -mi "$stack_address" -mp 6098 \
  -s "+15550123" -key request_uri "$number_contact" -cid_str "$number_call_id" \
  -m 1 -timeout 60s -timeout_error "$stack_address:5060" >"$work/sipp-$number_call_id.log" 2>&1 || {
  tail -n 40 "$work/sipp-$number_call_id.log" >&2
  fail "the carrier's call to the REGISTER's Contact $number_contact did not complete"
}
# The carrier's call to that Contact reaches the number's flow: answered by the flow, played to, hung up by it.
number_record="$(call_record "$number_call_id")"
jq -e --arg flow "$number_flow" '.final_code == 200 and .flow_id == $flow and .direction == "inbound"
  and .outcome.outcome == "hung_up" and .outcome.node == "bye"
  and (.trace | map(.node) | any(. == "greeting"))' <<<"$number_record" >/dev/null ||
  fail "the call to the REGISTER's Contact did not run the registration number's flow: $number_record"
printf '   (a call to the Contact reached the number'"'"'s flow: answered, announced and hung up by it)\n'
api_call DELETE "/trunks/$number_trunk" >/dev/null || fail "the trunk with a registration number could not be removed"
api_call DELETE "/flows/$number_flow" >/dev/null || fail "the registration number's flow could not be removed"
docker rm --force "$number_registrar" >/dev/null 2>&1 || true

fi
if step 2 "a trunk's health is what siphon-sip's OPTIONS probes see: healthy while its carrier answers, down once it stops"; then
# One trunk, both halves. The carrier answers every probe, so the health endpoint reads the trunk healthy;
# the same carrier is then removed and the same trunk must go down, after siphon-sip has missed
# `failure_threshold` probes in a row. Without the second half a trunk that always read healthy would pass.
# Digest rather than by address, with no source network, so this trunk claims no network another step's does.
cp "$here/gateway_options_uas.xml" "$work/scenarios/gateway_options_uas.xml"
probed_carrier="$(docker run --detach $(sipp_network) \
  --volume "$work/scenarios:/scenarios:ro" "$sipp_image" \
  -sf /scenarios/gateway_options_uas.xml \
  -i "$stack_address" -p 5181 -m 100000)"
probed_trunk="$(api_call POST /trunks "$(jq -cn --arg host "$stack_address" '{
  name: "Carrier that answers probes",
  direction: "outbound",
  host: $host,
  port: 5181,
  transport: "udp",
  authentication: "digest",
  username: "office-pbx",
  password: "carrier secret for the office",
  realm: "carrier.example",
  registers: false,
  source_networks: []
}')" | jq -r .id)"
[ -n "$probed_trunk" ] && [ "$probed_trunk" != null ] || fail "the probed trunk was not created"
trunk_health() { # <trunk id>: its state in this node's health reading, or nothing
  api_call GET /trunks/health |
    jq -r --arg id "$1" '.value // [] | map(select(.trunk_id == $id)) | .[0].state // empty'
}
# siphon-sip probes every 30 seconds by default, so the first answer can take that long.
health=""
for _ in $(seq 100); do
  health="$(trunk_health "$probed_trunk")"
  [ "$health" = healthy ] && break
  sleep 2
done
[ "$health" = healthy ] || {
  api_call GET /trunks/health >&2
  docker logs "$probed_carrier" 2>&1 | tail -n 20 >&2
  fail "the trunk whose carrier answers every probe never read healthy (last: ${health:-nothing})"
}
# The negative half, on the same trunk: no one is answering now.
docker rm --force "$probed_carrier" >/dev/null 2>&1 || true
probed_carrier=""
health=""
for _ in $(seq 150); do
  health="$(trunk_health "$probed_trunk")"
  [ "$health" = down ] && break
  sleep 2
done
[ "$health" = down ] || {
  api_call GET /trunks/health >&2
  fail "the trunk whose carrier stopped answering never read down (last: ${health:-nothing})"
}
api_call GET /trunks/health |
  jq -e --arg id "$probed_trunk" '.value | map(select(.trunk_id == $id)) | .[0]
    | .up == 0 and .total == 1 and .checks_missed >= .failure_threshold and .failure_threshold > 0' >/dev/null ||
  fail "the down trunk does not report its missed probes against the threshold"
api_call DELETE "/trunks/$probed_trunk" >/dev/null

fi
if step 3 "digest algorithms: the default challenges with MD5 then SHA-256, SIPHON_PBX_SIP_DIGEST_ALGORITHMS=MD5 with MD5 alone, and a phone registers either way"; then
# Last step of the script, on purpose: it restarts siphon-sip twice, and the registrar is in memory here, so
# every phone's binding is lost. Nothing after it needs one: only the exit trap's teardown and the totals
# below follow, and the SIPp call counters are per call, so a restart cannot count against them.
#
# Read off the wire: the SIPp trace of the REGISTER holds the 401 siphon-sip really sent, one
# WWW-Authenticate per algorithm offered, in the order offered. Some softphones never answer a 401 that
# carries two challenges, which is what the knob is for. The default is asserted beside the narrowed case, so
# the narrowed one is distinguishable from a stack that only ever offers MD5.
digest_challenges() {
  tr -d '\r' <"$work/register-trace-201-5071/messages.log" |
    sed -n 's/^WWW-Authenticate:.*algorithm=\([A-Za-z0-9-]*\).*$/\1/Ip' | paste -sd, -
}
digest_apply() {
  local connections container rendered applied
  connections="$(logged siphon-sip "siphon-rtp control connection established")"
  container="$(compose ps --quiet siphon-sip)"
  upped="$(compose up --detach --no-build 2>&1)" || {
    printf '%s\n' "$upped" >&2
    fail "docker compose up failed with SIPHON_PBX_SIP_DIGEST_ALGORITHMS=${SIPHON_PBX_SIP_DIGEST_ALGORITHMS:-unset}"
  }
  rendered="$(compose logs --no-color --no-log-prefix init-telephony | tail -n 1)"
  case "$rendered" in
  *"replaced "*) ;;
  *) fail "the up did not replace siphon-sip's configuration: $rendered" ;;
  esac
  # siphon-sip's reload does not apply auth.algorithms (it is reported as needing a restart), so
  # apply-telephony has to restart it.
  applied="$(compose logs --no-color --no-log-prefix apply-telephony | tail -n 1)"
  # Either apply-telephony restarted it, or the up itself replaced the container after init-telephony had
  # written the file (compose recreates a service whose dependency was recreated), and apply-telephony then
  # found the new process current: both leave a siphon-sip that has read the new algorithms, and a container
  # that was neither restarted nor replaced is the failure. The challenges read below prove the algorithms.
  case "$applied" in
  *"restarted onto it"*) ;;
  *)
    [ "$(compose ps --quiet siphon-sip)" != "$container" ] ||
      fail "apply-telephony did not restart siphon-sip onto the new algorithms: $applied"
    ;;
  esac
  if [ "$(compose ps --quiet siphon-sip)" = "$container" ]; then
    wait_for_logged siphon-sip "siphon-rtp control connection established" "$((connections + 1))"
  else
    wait_for_logged siphon-sip "siphon-rtp control connection established" 1
  fi
  wait_until_connected
}
register_phone office.test 201 "$password_201" 30s 5071 ||
  fail "extension 201 did not register with the default algorithms"
[ "$(digest_challenges)" = "MD5,SHA-256" ] ||
  fail "the default 401 should offer MD5 then SHA-256, and offered: $(digest_challenges)"
export SIPHON_PBX_SIP_DIGEST_ALGORITHMS=MD5
digest_apply
register_phone office.test 201 "$password_201" 30s 5071 || {
  tail -n 40 "$work/sipp-register-201-5071.log" >&2
  fail "extension 201 did not register when only MD5 is offered"
}
[ "$(digest_challenges)" = "MD5" ] ||
  fail "SIPHON_PBX_SIP_DIGEST_ALGORITHMS=MD5 should offer exactly one MD5 challenge, and offered: $(digest_challenges)"
if register_phone office.test 201 "not-the-password" 5s 5071; then
  fail "a wrong password registered extension 201 with only MD5 offered"
fi
# Back to the default, and a phone registers against it again.
unset SIPHON_PBX_SIP_DIGEST_ALGORITHMS
digest_apply
register_phone office.test 201 "$password_201" 30s 5071 ||
  fail "extension 201 did not register after the default algorithms came back"
[ "$(digest_challenges)" = "MD5,SHA-256" ] ||
  fail "the default did not come back: the 401 offered $(digest_challenges)"

fi
# What this run took, so a part that quietly ran nothing shows up here rather than as a green job.
if [ -n "$part_selected" ]; then
  printf '== part %s/%s ran %s of %s scenarios: %s its own, %s for the others to build on\n' \
    "$part_selected" "$e2e_parts" "$((scenarios_owned + scenarios_setup))" "$scenarios_seen" \
    "$scenarios_owned" "$scenarios_setup"
  [ "$scenarios_owned" -gt 0 ] || fail "part $part_selected/$e2e_parts ran none of its own scenarios"
else
  printf '== ran all %s scenarios\n' "$scenarios_seen"
  [ "$scenarios_owned" -gt 0 ] || fail "no scenario ran"
fi

printf '== passed\n'
