# Changelog

All notable changes to siphon-pbx are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [1.0.21] - 2027-01-02

### Added

- **A voice bot set to `full` is told what the call went through before it reached the bot.** Its brief and the
  Prepare request gain an optional `context.before`, oldest first: each extension rung, queue waited in, ring group,
  bot or number the call was sent to, with `kind`, `extension`, `name`, `outcome` (the port the block was left by,
  `unavailable` for an extension that could not be rung, do-not-disturb included) and `secs`. It is the same step
  model the call history answers, read from the call's path, and is left out when nothing came first and at
  `organisation` and `none`. Still version 1 of the context. A remote announcement endpoint and a consult are not told it.
- **A program can read what happened to one call, while it is up and after it.** `GET /api/v1/calls/history?sip_call_id=`
  (or `?call_id=`) at the organisation's hostname, for a token with the new scope `calls:history`, and the same at
  `GET /operator/organisations/{organisation}/calls/history` for an operator session or an operator token with that
  scope. It answers `{call_id, sip_call_id, state, started_at, ended_at, steps}`; each step is a phone rung, a ring
  group, a queue, a voice bot or a number, with the extension, a name, how it ended (`no_answer`, `busy`,
  `unavailable`, `failover`, `answered`, ...; null for the step the call is in) and when. A call that is up is read
  from its call on whichever node carries it, a finished one from its record, so the answer has one shape either
  side of the end. The steps come from the flow's trace, whose `entered` lines now carry what the block is (an older
  trace still gives kinds and outcomes). Another organisation's call is not found. Migration 0173 adds the scope to
  both token kinds (contracting: `compatible_from` 173).
- **An operator token can set the number a trunk presents.** `PUT /operator/organisations/{id}/trunks/{trunk_id}/presented-number`
  (scope `trunks:write`) takes `{"presented_number": "+15550140"}`, or null for the carrier's choice, and is the
  console's own write: a number the trunk does not hold among its own is refused 422. The trunk reads it as
  `presented_number`. No migration.
- **An operator token can read whether a trunk is registered.** `GET /operator/organisations/{id}/trunks` and
  `.../trunks/{trunk_id}` (scope `trunks:read`) carry a read-only `registration`:
  `{"state": "registered" | "registering" | "refused" | "not_registering", "code", "at"}`, aggregated over the
  running nodes (one node holding it outweighs another that was refused), so a wrong carrier password shows up as
  `refused` with the carrier's code. No migration.
- **A dial out can try the trunk the call came in on first, and present the number the caller dialled.** On the
  Dial out block, `inbound_trunk_first: true` tries that trunk first and then the others in the order they were
  tried before, and the caller ID `{"from": "called_number"}` presents the organisation's number that was dialled
  when it is assigned to the trunk the leg leaves through, the trunk's own number otherwise. A call with no inbound
  trunk (a phone's, or one placed through the API) and a flow that sets neither behave exactly as before. A voice
  bot's transfer to a number goes through the outbound flow, so it gets both. `POST
  /operator/organisations/{organisation}/default-outbound-flow` takes them as `"trunks": "inbound_first"` and
  `"caller_id": {"from": "called_number"}`; the flow editor, the flow schema and the simulator request (`inbound`) carry
  them. A divert refuses the new caller ID, and so does a dial out to WhatsApp either setting. No migration.
- **An operator token can move an owned number to another trunk in one request.** `PATCH
  /operator/organisations/{id}/owned-numbers/{entry}` (scope `numbers:write`) takes `trunk_id`, `label` or both, in
  one transaction: the number stays owned throughout, the entry keeps its id and the flow it is attached to is not
  touched. A trunk of another organisation or an unknown entry is a 404. No migration.
- **A voice bot can answer the prepare step with a number, and the flow dials it.** `{"dial": "+15550142"}` in the
  ready post leaves a Prepare bot block by its new optional port `dial`, or by `dial_record` when the bot also sends
  `"record": true` (by `dial` when only that is connected). The number is in the variable `prepared.number`, and a
  Dial out calls it when its new setting `to` names it; without `to` nothing changes. The caller hears ringing until
  that person answers and the bot is not on the call: it is sent the usual `cancelled`, and a pool does not count it.
  One of the organisation's own extensions is rung directly, and a number shaped like an extension that is nobody's
  here goes only over a trunk that carries extensions. Refused with `422 {"reason", "message"}`, after which the bot
  may post again: `any_number_not_allowed`, `not_a_number`, `emergency_number`, `dial_not_connected`,
  `dial_beside_connect`, `outbound_flow_refuses` and `no_outbound_flow`. A number the dialling plan does not read
  as an extension must be one its outbound flow places, as for a bot's transfer, so its premium and
  international rules hold; the emergency services are refused whatever the flow says. Variable names starting with `prepared.` are now the engine's: a flow that sets one
  of its own must rename it before it is published again. No migration.

### Fixed

- **Deleting an extension disconnects its phone.** The phone's registration stayed in siphon-sip until it lapsed,
  so an extension created later with the same number was rung at the old phone, and the old phone's connection
  could place calls as the new extension. Deleting an extension now drops its bindings on every node and its
  registration rows, and deleting an organisation or moving it to another SIP domain drops every binding under
  the domain it gave up.
- **A phone that took a call through a voice bot's warm transfer can now transfer it.** Its REFER arrives on the
  consult's call, which nothing answered, so siphon-sip declined it `603 Decline` at its decision deadline with no
  cause. Once the caller is joined, a transfer to an extension or to a number the outbound flow places is carried
  out: the phone gets `202` and a `100 Trying` NOTIFY, the caller is taken off the consult and rung through to the
  target, and when it answers the phone is told `200` and its leg is hung up. A target that is busy, does not
  answer or cannot be reached ends in the matching NOTIFY, and the caller is put back with the phone. While the
  bot is still asking its question the REFER is refused at once with `603 Consult In Progress`, and an attended
  transfer, a Teams leg or a number the phone may not call get the refusals a dialled leg gets.
- **A voice bot reads an extension that rings a Teams user as reachable, and a queue's agents as present or not.** In
  `GET /voice/sessions/{token}/destinations` an extension bound to a Teams user (and a ring group's `available`
  count) read `unavailable` because no phone of it is registered. It now reads `available`, or `busy` while the
  cluster has it on a call, as a queue judges its agents; one with neither a phone nor Teams still reads
  `unavailable`. A queue destination gains `agents_present`, the members logged in and not away whatever they are
  doing (the queue status's `away` and `logged_out` are left out), so 0 `agents_available` with some present means
  everybody is busy and not that nobody is there. No migration.
- **A phone rung through another node can transfer the call.** Its REFER was refused `603` by the node that
  rang it, which holds no flow for the call. That node now accepts it (`202`, `100 Trying`) and asks the node
  that owns the call, which judges it as it would a phone of its own and carries it out; the answer is reported
  to the phone, and an owner that does not answer in time is reported `503 Call Owner Not Answering`. The
  final `200` NOTIFY of a transfer that lands is not sent, because the owner releases the phone's leg at once.
  A transfer from a carrier's call-out hop is still refused. No migration.
- **A warm transfer or a placed call to an extension registered only from a browser now connects.** It failed at
  once before, because the leg was offered a desk phone's media and a browser's leg could not be joined to the
  caller. The consult or placed leg is now offered the browser's own media (DTLS-SRTP, ICE, Opus), and the caller
  is joined to the browser once it answers.

### Changed

- **siphon-sip 1.32.0.** A bridge that joins a browser's leg into the other leg's relay (siphon-rtp `join_leg`)
  is formed in place, with no re-INVITE to either party, where 1.27.0 to 1.31.0 refused it. A join the engine
  refuses (`join_leg_refused`) fails the transfer with the engine's reason in the log and the legs as they were; a
  joined pair the engine parts (`join_error`) ends the call instead of leaving two silent legs up.
- **siphon-rtp 1.15.0.** Adds joining a browser's leg into another call's relay in place (`join_leg`), DTLS on
  both legs included, with recordings, DTMF blocks, tees, SIPREC and captures carried across the join, and fixes
  a re-offer of a call the engine answered itself, a prompt or DTMF burst cutting the other party out of
  recordings, and two crossed joins both answering busy.

## [1.0.20] - 2026-12-31

### Added

- **How full the database pool is, in the metrics and the log.** `siphon_pbx_database_pool_connections`,
  `_in_use`, `_idle` and `_waiting` gauges and a `siphon_pbx_database_slow_acquires_total` counter, read from the
  pool itself so a scrape answers while every connection is held. Getting a connection that takes longer than half
  a second logs a warning with how long it waited for a free slot, how long a new connection took to open, and how
  full the pool was. Every call's flow is looked up through this pool, and siphon-sip answers a call the PBX has
  not acted on within its handover deadline with 503, so a stall here is what to look for first.
- **An extension can be bound to a Teams user on a shared main number (#724).** A Teams line's number takes an
  extension, `+15550100;ext=201`, so Teams users no longer each need a number of their own. The extension is sent
  in the Request-URI of a call to Teams and read from the caller a call from Teams asserts. A main number cannot be
  bound on its own beside extensions of it (`409`), and a call from Teams that names only a shared main number is
  refused `404` with a warning rather than taken for one of its users. **An extension already bound to a main number
  on its own, whose Teams user has an extension of it in Teams, has to be bound again with that extension**: Teams
  asserts it, so the user's calls out, matched on the main number before, are refused `404` until then. The console
  quotes the number in the PowerShell command it shows, since a bare `;` ends a command there. Migration 0172. Not
  yet confirmed against Microsoft: that it rings the user from a Request-URI with both `;ext=` and `user=phone`.
- **The queue status says where each agent stands and how the day went.** `GET /api/v1/queues/status` (and the
  operator's) adds `agents.ringing`, `on_call`, `wrap_up`, `away` and `logged_out`, which with `available` add up to
  `total`, and `today` with `entered`, `answered`, `abandoned` and `failed_over`, counted from the call detail records
  of calls that ended today in the organisation's time zone. Migration 0171 records whether an agent's claim is an
  offer or a wrap-up.
- **An agent logs in to their queues and takes a break from their own account.** A member who holds an extension in
  a queue can log it in, out and on a break, with an optional reason, from their You page or the same API routes with
  their session; they see and change only the extensions they hold, in the queues those are in. A new read,
  `GET /api/v1/queues/agents`, lists every queue with the agents the caller may see (a member's own, everything for
  an administrator or a `queues:agents` token). No migration and no new scope.
- **A Listen step's listener can bring a voice bot into the call it is listening to.** `POST /voice/sessions/{token}/join`
  on the listener's session token takes `bot` (one of the organisation's bots, or `operator`), `mode` (`take_over`,
  `join` or `whisper`), `party` (`caller` or `callee`: required for a take-over, refused for a join, the whisper's
  target and the callee when absent), `other_party` (`hold`, the default, or `silence`, a take-over's) and a
  `reason`. The bot is told the mode, the party and the reason in its brief (`kind: "join"`) and in the `start`
  frame's `metadata.joined`. Answered `200 started`, `409` for a call that cannot take it (not answered, not
  connected to a second party, a voice block's bot on it, a bot already joined, a queue, transfer, translation or
  pickup in the way, or the engine's `invalid_state`), `422` for a bad body or a bot the organisation cannot
  reach, `503` for an engine without joining, `410` when the call ended; a refusal leaves the call as it was.
  A take-over gives the other party hold music and both end when the bot hangs up or fails, which resumes the
  call and never ends it; it is also given back at once if the media engine says the bot took a party other than
  the one asked for. The listener's copy and the recording keep running throughout (unlike a voice block's
  bot, a join does not stand the Listen copy down). A join or a whisper hears a mono mix of both parties with no
  echo cancellation, noise suppression or speech detection (of the bot's audio settings only its wire rate
  applies). Only a listener's token may ask (`403 not_a_listener` otherwise). The call's path records when the
  bot came in, which, how, which party and why, and when it let go. The Listen step is the consent for the bot
  being sent the call's audio, as it is for the copy. Needs siphon-sip 1.31.0, and siphon-rtp 1.12.0 for a join
  or a whisper (1.11.0 for a take-over).
- **A program can follow calls and queues as they happen.** `GET /api/v1/calls/events` with an organisation API token
  is a server-sent events stream: `call.started`, `call.ringing`, `call.answered`, `call.ended`, `queue.entered`,
  `queue.offered`, `queue.answered` and `queue.left`, each with the call's id (the detail record's), the SIP Call-ID, the
  queue and the extension or voice bot, so a desktop app can pop up the caller when an agent's phone rings. Events are
  logged by whichever node carries the call into one table (`call_events`, migration 0170) that every node reads, so
  the order is the same on all of them, and kept 24 hours. A client resumes from the last `id` with `Last-Event-ID` or
  `?after=`; one that waited past retention gets `410 cursor_expired`. A new scope, `calls:events`, token only, with the
  contracting migration that admits it, as 0152 was. An organisation may hold 10 streams per node (`429` beyond).

- **A program can read how the queues are doing right now.** `GET /api/v1/queues/status` with an organisation API
  token, and `GET /operator/organisations/{id}/queues/status` with an operator token, give each queue's callers
  waiting, longest wait and agents (`total` and `available`), added up over the cluster, with `partial` when a node
  could not be asked. Counts only: no caller and no agent is named. The scope is a new one, `queues:read`, on both
  token kinds (migration 0166, contracting, as 0152 was).
- **An organisation API token can read the calls that are up.** The new scope `calls:live` (migration 0167,
  contracting, as 0152 was) opens `GET /api/v1/calls/live` to a program: every call of the organisation, as an
  administrator sees them. It reads only; ending a call still takes a console session, and operator tokens have no
  such scope. The OpenAPI document and `docs/integrator-api.md` describe the route.
- **An agent can be logged in to a queue and out of it.** A queue member set to log in was never offered a live call,
  because nothing could log them in. `PUT /api/v1/queues/{id}/agents/{number}` with `{"logged_in": true}` now does, and
  `GET /api/v1/queues/{id}/agents` lists who is, with a console session or an organisation API token; the operator has
  the same two routes under `/operator/organisations/{id}`. The scope is a new one, `queues:agents`, on both token
  kinds (migration 0168, contracting, as 0152 was). Per queue, kept apart from its settings, on every node within a few
  seconds, and in the audit log. An agent who logs out during a call keeps it. A voice bot reading its destinations
  counts a logged-in agent as available.
- **An agent can take a break from a queue.** The same route takes `{"paused": true, "reason": "lunch"}`: the agent
  stays in the queue and is offered no caller until `{"paused": false}` or a logout, and does not count as staffing it:
  a queue whose agents are all on a break behaves as one nobody has logged in to (`leave_when_empty`,
  `join_when_empty`). It works for every phone in a queue, also one that does not log in. The reason is optional, only stored and shown, and gone when the break ends.
  Kept in its own table (migration 0169).
- **A call record names the queues the caller waited in.** The CDR carries `queues`: each queue's id and name, when the
  caller joined and left it, `wait_ms`, and how the wait ended (`answered`, `abandoned`, `failed_over`, `broke_out` or
  `ended`), whether a Queue block or a voice bot's transfer put them there. So a caller who gave up in the queue can be
  told from one an agent took, which `disposition` cannot say. Added within version 1 and absent when the call joined
  no queue. No migration: it is read from two new lines of the call's trace, which the call log shows too.

### Changed

- **siphon-sip 1.26.0 and control SDK 0.23.0.** A device registering two outbound flows (two `reg-id`s) now
  keeps both bindings instead of only the last one. Push notification bindings are not enabled.
- **siphon-rtp 1.10.1.** The echo canceller now finds and holds the echo of speech on noisy lines, and
  recovers when it has learned the caller instead of the echo; a call's pcap capture is written in time order.
- **siphon-sip 1.27.0.** siphon-sip refuses a bridge that would re-anchor a WebRTC leg
  (`webrtc_peer_reanchor_unsupported`) rather than join the two parties into silence.
- **A warm transfer or a placed call to an extension registered only from a browser fails at once, saying why.**
  The leg was offered a desk phone's media, which a browser cannot answer, so it rang until the ring timeout and a
  voice bot heard `no_answer` for a destination that was on; a leg the browser could answer could not be joined to
  the caller yet. The bot now hears `failed` with the reason and keeps the caller, and a placed call ends with it.
  A desk phone of the same extension on another node is still reached. Browsers become reachable this way with the
  siphon-sip release that joins a WebRTC leg.
- **siphon-sip 1.28.0.** Adds optional OAuth2 client credentials for its HTTP gateway and registrant sources;
  siphon-pbx does not configure them, so nothing changes in behaviour.
- **siphon-sip 1.30.0.** A trunk's carrier is no longer taken as up before it has answered a probe: a new trunk, or
  any trunk just after siphon-sip starts, is used only when no other destination of the trunk answers, and one that
  never answers goes down on its first failed probe instead of after about 90 seconds. Trunk health reads such a
  trunk as `checking` (the Trunks page says so) rather than `down` until its first probe round trip. 1.29.0's LCR
  additions are not configured by siphon-pbx.
- **siphon-rtp 1.11.0.** A DTMF burst no longer shifts the audio timestamps after it, and a prompt toward one party
  of a bot's call no longer cuts the other party's audio to the bot and the recording. Its new takeover of either
  party is not used by siphon-pbx yet.
- **siphon-rtp 1.11.1.** Ending a lawful interception while a capture runs on the same call no longer hangs every
  interception on the node, and stopping a prompt whose download was cancelled no longer reports an error.
- **siphon-rtp 1.12.0.** Adds a WebSocket bot joining a running call as a third party (join and whisper), which
  siphon-pbx does not use until siphon-sip exposes it.
- **siphon-sip 1.31.0.** An answer refused while a held call is still being handed back to its bridge is retried
  instead of failing. Its takeover of either party and its join and whisper modes are not used by siphon-pbx yet.
- **Control SDK 0.25.0** (from 0.23.0). A refused control command now carries siphon-sip's machine-readable details
  (the engine's refusal token and the argument at fault); no behaviour change on its own.
- **A queue says why the caller at the front of its line is rung for by nobody.** One info line, `a waiting caller
  is offered to nobody`, names every member with its reason in `members` (`unavailable`, `not_logged_in`,
  `on_break`, `busy`, `on_queue_call`, `offered`, `wrap_up(12s)`, `retry(3s)`, `on_call(<call id>@<node>)`,
  `held(12s)`, `claimed`, and for a voice bot `bot_gone`, `bot_tried`, `bot_full`), and is said again only when
  the reasons change. An agent passed over because the cluster says they are on a call is logged at info, once per
  call that keeps them busy, with that call's id and node; it was a debug line with neither. A caller who has
  waited longer than an agent is rung for, while members who could take a call are passed over and none is on a
  call of the queue, is warned of once. Until now a caller left on hold music beside silent phones left no trace
  of why at the default log level.

### Fixed

- **A deploy now reaches siphon-sip's script while siphon-sip keeps running.** The script was mounted as a single file,
  and a deploy that writes a new copy of it left a running siphon-sip on the old one until its next restart, so a
  changed script (the INVITE challenge of the entry below, for one) did nothing on an upgraded stack. The scripts
  directory is mounted instead (`deploy/siphon-sip/scripts/`), and siphon-sip reloads the new copy in place. The first
  `up` after this upgrade recreates siphon-sip once, because its mounts changed.

- **A registered phone calling on a connection it did not register on is no longer dropped.** That happened on every
  call that reached the other node of a SIP domain served by two, and on any phone that opened a new connection to
  call. Such an INVITE, when its From names an organisation's SIP domain, is now challenged with a 407 under that
  domain, and the call is the extension that answers with its own digest (main or device credential), provided that is
  the extension the From names. A wrong digest is challenged again and counts towards siphon-sip's ban of the source.
  An INVITE naming none of our domains from a source nobody configured is still dropped in silence.

- **A voice bot's warm transfer reaches an app phone on the node it registered with.** The consult to a phone
  found on this node went out with no SDP in its INVITE, which a phone over WebSocket answers `415`, while the same
  phone on the other node was offered early and rang. Every call the PBX places to a registered extension is now
  offered early, here or through another node's hop; only a carrier leg still goes out offerless.
- **A voice bot reading its destinations no longer counts an extension on do-not-disturb as available.** It read
  each extension by its registration alone, so a phone on do-not-disturb showed as `available`, and counted in a ring
  group and among a queue's free agents, while no flow or queue would ring it. The destinations are now read from the
  directory a call runs against, so an Extension status block, a queue and the bot give one answer.
- **An agent on a break no longer counts as available in `GET /api/v1/queues/status`.**
- **An administrator can choose the flow a Go to flow block hands the call to.** The console never loaded the flow
  list for an administrator, so the block's picker said "No other flow goes in yet" (or "goes out") whatever flows
  the organisation had, and a block that already named a flow showed it as one the organisation no longer has. A
  member holding the flows section was not affected: their flows come from the read-only directory route.
- **A deleted trunk can be taken out of a Divert or Dial out block.** The block's form showed a switch only for the
  trunks the organisation has, so the id of a deleted one stayed in the block and the flow could not be published
  ("trunk … does not exist"), whichever trunk was chosen instead. It is now shown as a trunk this organisation no
  longer has, switched on, and can be switched off. The card says "a trunk that is gone" instead of "no trunk".

## [1.0.19] - 2026-12-22

### Added

- **A trunk can limit its calls: how many at once, and how many may start per second.** Set on the trunk's
  editor or with `max_concurrent_calls` / `max_calls_per_second` on the trunk API (1 to 100000, blank or `null`
  for no limit; migration 0165). Both count calls in and calls out together, across every node. A call in over a
  full trunk is refused 503 before its flow runs; a dial out, divert or transfer skips a full trunk for the next
  one it names, and leaves by `no_route` (503 unwired) when none has room; a placed call tries the next trunk or
  fails. A trunk read carries `calls_up`, the calls it holds now. Calls already up when a limit is set are not
  counted, and a limited trunk needs a source address no other trunk of its organisation shares. If the limits
  cannot be read the call is refused 503 rather than let through. The telephony e2e proves both directions on
  the wire.
- **A deployment-wide ceiling on calls into siphon-sip.** `SIPHON_PBX_INBOUND_MAX_CONCURRENT_CALLS` and
  `SIPHON_PBX_INBOUND_MAX_CALLS_PER_SECOND` render siphon-sip's `b2bua.inbound_limit`: an INVITE past either is
  refused `503` with `Retry-After: 1` before it reaches siphon-pbx, as flood protection in front of every
  organisation's own trunk limits. Per siphon-sip instance; a whole number from 1 (a `0` is refused, since siphon-sip
  would read it as unlimited). siphon-sip reads the ceiling only at start, so changing it restarts siphon-sip on the
  next `docker compose up`. Unset, the default, renders the same file as before. The telephony e2e proves the
  restart, the refusal and the control on the wire.
- **Ringing an extension bound to an Arnacon identity rings its app beside its phones.** A Ring block, a ring
  group, a queue's offer and a divert add `sip:<identity>@<SIPHON_PBX_ARNACON_DOMAIN>` to the same dial as the
  extension's phones, so the first to answer takes the call; siphon-sip's app listener wakes the app. An app that
  cannot be reached ends only its own branch; an app that declines ends the ring, as a `603` does. A queue
  counts an agent with an app as reachable with no phone registered, unless on do-not-disturb. A transfer to the
  extension, a placed call and a bot's consult ring its phones only, and only a single node is supported. Calls
  from the app are not routed yet. Covered by unit and simulator tests; the end-to-end test against the stack comes next.
- **On a cluster, a queue is one line, kept by one node.** One node owns each (organisation, queue) through a Postgres
  lease (migration 0164, six-second term, renewed every two). A caller on another node keeps their call and hold
  music there, and their call drives the owner's engine over the signed node-to-node request: join, report, act. So
  FIFO order and announced positions hold across nodes, and a free agent is offered to one caller. If the owner dies
  its callers re-join the next owner with their original join time and remaining wait, and the music does not
  restart. A node without the capability keeps the per-node line and the 1.0.14 claims until every node runs this
  release.
- **A caller a voice bot queued can press a key to go back to it.** A transfer destination that targets a queue may set
  `breakout_key` (`0`-`9`, `*` or `#`; migration 0163; refused 422 on any other target or key, and a field on the
  Transfer destinations page). Pressed while the caller waits, it takes them out of the queue and hands them back
  to the same bot session on a new socket whose `start` frame carries `"metadata": {"resumed": "breakout"}`
  (siphon-sip 1.25.1); a first attach and a warm hand-back send no metadata. `GET .../transfer` reads `breakout`.
  The telephony e2e proves it on the wire.
- **A call can be listened to and transcribed at once.** A Listen step and a Transcribe step may now be on one path: each copy is its own tee under its own `stream_id` (siphon-sip 1.25.1, siphon-rtp 1.9.0), both are re-attached after a bridge, and the Listen copy still pauses under a voice bot without touching the transcript.
- **The operator's default-flow, default-outbound-flow and default-placed-flow routes take an optional `pool` and `listen`.** `pool` is the editor's bot pool in place of the one bot the voice blocks name, and `listen` is its Listen step put first in the flow (both ports leading on); each is checked by the flow validator and refused as 422 naming the field. Setting `listen` is the organisation's consent to the call's audio leaving the machine for its listener.
- **A queue can offer its calls by percentage.** The strategy `weighted` ("By percentage" in the queue form) gives
  each member a `weight` (1 to 1000, default 1; the form shows it as its share of the members' total, so the
  weights need not add up to 100) and offers each caller to the free member of the best priority tier who is
  furthest below its share of the day's answered queue calls. No random number: ties go to member order, a member
  who is busy, in wrap-up, at its `max_concurrent` or not logged in is skipped, and the caller is never held for a
  particular one. It is the rule a voice bot pool already splits by (one `choose`), for phones and voice bot
  agents alike. An agent who is away or logged out is left out of the split, and is credited its share of each
  answer it missed so it does not take a burst of calls on its return; one that is only busy stays in. An answer
  is counted when the member answers, never when the call ends, in Postgres
  (`pool_member_taken`, under the scope `queue:<id>`, so no new table), per local day of the organisation's time
  zone, pruned after a week and removed with the queue. A weight is refused on any other strategy. The simulator
  counts the same way, so a split holds there as on a live call.
- **A Listen block streams a live copy of the call's audio to the organisation's own listener.** It names one of
  the organisation's voice bots and takes `direction` (caller, callee or both), `channels` (stereo or mono) and
  `sample_rate` (8000 to 48000 Hz, whole kilohertz), leaves by `next` or `failed`, and the call carries on either
  way. The listener reads a `listen` brief on the voice session route and may report nothing. The copy pauses
  while a voice bot holds the leg (the engine refuses a tee on a takeover call) and resumes when it lets go, and
  is re-issued after a bridge. Streaming a call's audio to a listener needs the parties' consent.
- **A queue's engine can have a voice bot as an agent.** A member is an extension or a voice bot, in the same
  strategy and priority tiers; a bot is free while it holds fewer calls than its `max_concurrent`, counted
  across every flow and queue it serves, and has no wrap-up or retry pause. A bot agent that transfers its caller
  back into the same queue is refused, so the caller cannot loop. The simulator takes `bot_calls` and
  `bot_agent_answers_after_ms`. A bot member is stored in the queue's settings (`{"bot", "priority",
  "max_concurrent"}`) and checked against the organisation's bots; an offer to one starts a bot session on the
  call with the queue's name and the caller's wait in its brief, its place is taken on the same count a voice block's
  pool uses, and a bot a queue names cannot be deleted. The bot's own transfer request into its own queue is refused
  `queue_self_transfer`.

- **The queue form lists the organisation's voice bots as agents.** "Add an agent" offers its voice bots beside its
  free phones, a bot agent has a limit of calls at once instead of a login box, and a queue is summarised as
  `3 agents (1 bot)`. `GET /api/v1/directory` lists a queue's bot agents apart from its phones (`bots`). The
  call-level proof is a SIPp step: a caller waits in a queue whose only agent is a bot, the bot takes the call and is
  told the queue it answers for.

- **A voice bot can read the state of its latest transfer.** `GET /voice/sessions/{token}/transfer` answers
  `{"state", "mode", "destination" | "number", "reason"?}` with `state` one of `pending`, `queued`, `completed`,
  `failover`, `declined`, `no_answer`, `busy`, `refused`, `failed`, and `404` before any transfer. The token still
  reads after a completed transfer, and after a queue's failover it is kept narrowed to this read alone, so a bot
  told `queued` can learn how the wait ended. A cheap read from the call's own state, to poll a few seconds apart.
- **The flow editor draws a voice block's pool.** A Voice bot, Prepare bot or Spoken menu block can switch from one
  bot to several: a rule (by percentage or least busy), a bot per row with its weight shown as a share of the total
  and an optional maximum, and the canvas card says how the calls are split. The live calls page names the bot
  that took each call. A telephony step runs two stub bots behind one pooled block and proves the split and the
  skip of a bot that does not connect.
- **A voice block can spread its calls over a pool of bots.** The Voice bot, Prepare voice bot and Spoken menu
  blocks accept `pool` (two to ten bots) in place of `bot`, with a rule: `percentage` (a weight per bot, the bot
  furthest below its share of the day's calls takes the next, counted per organisation-local day, so 10 calls at
  70/30 end 7 and 3) or `load` (the bot holding the fewest calls). A bot may carry a `max_concurrent` and is
  skipped at it; a bot that does not connect is skipped and the next tried, and with none left the block takes
  `unavailable`. A Prepare block makes the choice and a later block naming the same bots reuses it. Counts and
  active calls live in Postgres (migration 0162), so they hold across nodes. The live calls list names the bot
  that took each call. A block naming one bot is unchanged.
- **A voice bot can transfer a caller into a queue.** A transfer destination may target a queue (cold only); the
  bot's request is answered `{"outcome": "queued"}` as soon as the caller is in the line, and a queue that cannot
  take the caller is refused at once with the caller still at the bot. An agent answering bridges the caller and
  ends the session like a completed transfer. A wait that runs out leaves the voice block by a new optional exit,
  `queue_failover` (on the voice bot and spoken menu blocks), or by `unavailable` where it is not drawn. A queue
  destination that lists warm or refer is refused 422. The telephony e2e proves the three endings on the wire.
- **Several SIP credentials per extension, one per device.** An extension can hold device credentials beside its
  main one, each with a username of its own (`<number>-<suffix>`) and an optional lifetime of 60 seconds to a year
  (migration 0161). One is revoked or expires on its own: its bindings go and the extension's other devices keep
  theirs. siphon-sip maps each onto the extension and refuses it at its expiry. The registration list says which
  credential each binding registered with. The API (`/extensions/{number}/credentials` and the
  operator mirror) is in, and the Extensions page has a Devices section: add a device with a name and an expiry
  (the password is shown once), see which are registered, and revoke one. The telephony e2e proves it on the wire.

### Fixed

- **On a cluster, a blind transfer to an extension registered only on another node no longer fails `480`.** The
  transfer asked siphon-sip for `{aor}`, which it resolves against its own node's registrar, so a phone registered
  elsewhere was refused as unavailable. It now goes to that node's siphon-sip with the signed hop, as a ring does,
  and that node rings its own binding with the profile it needs (phone or browser). An extension registered on the
  node that holds the call is still transferred by `{aor}`. A bot's cold transfer already rang through the hop.
- **A transfer to an extension registered only from a browser is offered the browser's media.** The new leg was
  always dialled with the desk-phone profile (SDES-SRTP, no ICE, no DTLS), which a browser cannot answer, so the
  transfer failed and the caller stayed where they were. It now takes the form a ring to that browser takes (full
  ICE, DTLS-SRTP, Opus), chosen by who stays on the call: a WhatsApp caller handed to a browser keeps Meta's Opus
  over SDES on its own half. A transfer to a phone is unchanged. The browser e2e now transfers a call to a browser.
  Part of #615.
- **A voice bot's warm-transfer consult and a call placed to an extension reach one registered on another node.**
  Both asked siphon-sip for `{aor}`, which resolves against this node's registrar only, so an extension held only
  by another node was refused (the caller was handed back to the bot, a placed call failed). The leg now goes to the
  other node's siphon-sip with the signed hop, as a ring does. An extension registered on this node is unchanged.
  An extension registered only from a browser is still offered the desk-phone media on a consult: the bridge that
  joins the caller re-anchors the browser's leg on a new engine call without a new DTLS association, so the joined
  call would be silent; that waits on siphon-sip and siphon-rtp. The cluster e2e consults an extension on each node.
- **A caller joining a queue in the instant its task retires is no longer left on hold music with no engine.** The
  send into the task's mailbox succeeded because the task had not dropped it yet, and the message was dropped unread.
  A join now waits for the task to say it has the caller; a task that stops (idle retire or lost lease) closes its
  mailbox first and drops what it never read, so the join looks for the task that runs the queue now.
- **An inbound flow's dial out sends on a number delivered without its leading `+`.** A carrier that delivers the
  full international number without the `+` reached the flow claiming it, but a Dial out in the E.164 or national
  form read the digits as a desk phone's dial, found no number in them and ended the call with a 500 at
  `no_route`. On an inbound flow the dial out now reads the number the way the router does (the delivered
  reading `caller.number` already uses); an outbound flow still reads a phone's dial by its prefixes. The
  telephony e2e proves it on the wire.
- **The hop leg between two nodes no longer latches onto an old media endpoint.** A call that crosses nodes (a phone
  registered on the other node, a trunk it owns) keeps its hop leg's source gate on the signalled address and never
  learns one from media, so a re-offer moves the destination at once instead of leaving the leg refusing the new
  port ("latch refused"). The profiles for that leg are rendered as `*_to_node` and `*_from_node` twins, only on a
  node that has a cluster address, and carry siphon-rtp's `asymmetric` flag on the hop's half alone; phone, trunk
  and browser legs are untouched. The two-node e2e now runs a bot's cold transfer through the owner node's trunk
  five times.
- **A voice bot on a WebSocket takeover hears every format its answer settled.** The takeover decoded only the first
  answered format, so a far end that sent the second had every packet refused (siphon-rtp 1.7.0).
- **A call placed to a WhatsApp user answers Meta's challenge with the number's digits.** The digest username was
  the business number with its `+`, where Meta's SIP guide has the digits alone (the `+` stays in From and
  `P-Asserted-Identity`), so Meta refused every placed call.

### Changed

- **siphon-sip 1.25.3.** A call an app client places keeps its data channel's media on every engine call a
  controller dial or bridge mints for it, a call to an app whose channel is up rings on it without a wake, and an
  originate group's losing branches are cancelled with `Reason: SIP;cause=200`.
- **siphon-sip 1.25.1, siphon-rtp 1.9.0, control client 0.22.0.** A bridge offer answered 491 is retried and a
  re-INVITE waits for its ACK, and a fast 401/407 on an outbound leg is answered instead of forwarded, which
  removes two races between nodes. A gateway setting always comes from the leg's own group. RTCP is translated
  across rewrites, and a secure takeover leg is re-keyed when the caller re-offers.
- **siphon-rtp 1.7.0.** Adds the `asymmetric` profile flag the hop leg uses and the takeover fix above.
- **siphon-sip 1.25.0, control client 0.21.0.** A registration binding now records the digest username that
  registered it, and bindings can be removed per credential, which per-device credentials build on.

## [1.0.18] - 2026-12-18

### Added

- **Outbound WhatsApp calls.** A business number can hold Meta's SIP password (sealed, write-only, `has_password`
  in the API; migration 0160), and a `Dial out` block can call a WhatsApp user from it. The leg goes through the
  `whatsapp` gateway group barred per leg, presents the business number as From and `P-Asserted-Identity`, answers
  Meta's digest challenge with the number's password and offers SDES-SRTP and Opus (`phone_to_whatsapp` and
  `browser_to_whatsapp` profiles; bots reuse the WhatsApp bot profile). Only registered phones and browsers and
  API-started bots may place one; any other caller, an unbound or password-less number and a deployment without
  WhatsApp take the `no_route` port with the reason logged. Transfers, forwards and click-to-call do not place
  WhatsApp calls yet.
- **A deployment-level WhatsApp setting.** `SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS` (Meta's published ranges) turns
  it on, and `SIPHON_PBX_WHATSAPP_PROXY` names Meta's SIP host (default `wa.meta.vc:5061`). siphon-sip is rendered
  with a static `whatsapp` gateway group whose `session_modification` is `barred`, since Meta fails a call on any
  re-INVITE or UPDATE, with no health probe, and Meta's ranges join the abuse-control exemptions. It needs the TLS
  proxy and is refused with a single organisation. Compose deployments turn it on with the new
  `docker-compose.whatsapp.yml` layer, on top of the TLS layer.
- **Inbound WhatsApp calls.** An organisation binds its owned numbers to WhatsApp (`PUT /whatsapp/numbers/{number}`,
  the WhatsApp page under Integrations; migration 0157). A call from Meta's networks to a bound number runs the
  flow that claims it, else the organisation's catch-all, with SDES-SRTP and Opus on Meta's leg and a WhatsApp
  variant of every media profile for what rings, forwards or transfers it. Meta receives no re-INVITE or UPDATE
  for a hold, resume or blind transfer. A number nobody binds is `404`, and a source outside the networks is never a
  WhatsApp call. An owned number that takes WhatsApp calls cannot be removed until it is unbound. Calls toward a
  WhatsApp user are not placed yet.
- **A WhatsApp call never leaves through an outside line.** Meta's terms do not allow bridging a WhatsApp call to
  the telephone network, so no leg to a carrier is built for one: a call out, a hunt, a forward, a phone's transfer to
  an outside number, a bot's cold, warm or REFER transfer to a number, and the hop to another node's trunk. The
  step takes the port it takes when no trunk can be reached (no route, unavailable), so the flow carries on, to a
  phone or voicemail; a phone's transfer is answered `480` and a bot's is refused (`whatsapp_no_breakout`), the
  caller staying where they are. Phones, browsers, Teams users, bots, rings and queues are unaffected, and so is
  every call that did not come from WhatsApp. The carrier profile pair for WhatsApp callers is gone
  (`whatsapp_to_trunk_srtp`).
- **ICE servers for a provisioned extension.** `POST /operator/organisations/{organisation}/extensions/{number}/ice-servers`
  (operator token scope `extensions:credentials`) answers the same `{"ice_servers": [...]}` as the signed-in user's
  route, with a short-lived TURN credential tagged with the extension and `turns:` URIs on the organisation's own
  hostname. The list is empty when no relay is configured, and an unknown extension is a 404.
- **A flow for the calls an organisation places, from the operator API.** `POST /operator/organisations/{id}/default-placed-flow`
  (scope `flows:write`) makes and publishes an outbound flow: an optional announcement (`announcement`, a prompt of the
  organisation), the recording, then a voice bot (`voice_bot`, `operator` or one of the organisation's bots, limited to
  `max_secs`, 600 when absent), so a call placed with `destination.flow` is recorded without anybody drawing the flow in the
  console. `name` keeps one such flow per bot (`Calls we place` when absent); a name that is taken answers 409 `flow_exists`
  with the existing `flow_id`. `PUT` on the same path sets the flow of a name to a new body as a new published version.
  Each wrong field is a 422 that begins with its name.
- **An organisation can bind its extensions to Arnacon app identities; calls are not wired yet.** The sponsor's
  phone app calls over HTTPS and a data channel instead of SIP. Naming the app listener's domain
  (`SIPHON_PBX_ARNACON_DOMAIN`) makes the deployment an Arnacon endpoint, and an organisation's administrator
  (the integrations section) binds an extension to an identity, an ENS-style name or a DID, in the new Arnacon
  page or at `/arnacon`; `GET /operator/arnacon` reports the deployment. An identity is one extension's across
  the whole deployment, so one held elsewhere is refused (`arnacon_identity_taken`). Nothing routes a call by a
  binding yet, and siphon-sip is not configured for the app: those come in later changes.
- **siphon-sip can be configured as the Arnacon app listener, and a withdrawn identity loses its session.** A new
  `docker-compose.arnacon.yml` layer renders siphon-sip's `app_clients` listener for the domain, which the TLS
  proxy serves and carries to it; it needs a siphon-sip with `app_clients`, which no release has yet. The
  listener asks siphon-pbx `POST /internal/arnacon/auth` and `POST /internal/arnacon/wake`. **Both refuse every
  request for now**: checking an app's signature and pushing to its device come in later changes, and calls from
  the app after that. Taking a line away, rebinding it, deleting its extension or disabling or deleting its
  organisation now has every node's siphon-sip end that identity's app sessions (migration 0159). The operator's
  organisation page shows whether the deployment is an Arnacon endpoint.
- **An Arnacon app's sign-in is checked against the chain.** siphon-pbx recovers the wallet that signed the
  request (EIP-191 `personal_sign`) and allows it only when that wallet owns the identity on Polygon (the
  NameWrapper's `ownerOf`), asked of a JSON-RPC endpoint the deployment names in the new
  `SIPHON_PBX_ARNACON_RPC_URL`, which `SIPHON_PBX_ARNACON_DOMAIN` now requires. Each owner is believed for a minute,
  an identity bound nowhere costs no lookup, and an endpoint that cannot be reached refuses the sign-in. A DID
  cannot sign in yet (`did-unsupported`), and a wake is still refused until the push lands.
- **An Arnacon app that is not connected is woken by the push plan its wallet has on the chain.** A wake from
  siphon-sip resolves the identity's wallet through the ENS registry, reads its plan from Arnacon's notifier
  (`getApplicationTokenPlan`) and runs it, as Arnacon's own server does: push-service token exchanges, pushes
  with one fallback each, and the plan's local steps (ids, an ephemeral signature, ABI encoding and decoding,
  JSON fields, conditions, chain reads). The offer siphon-sip woke the app with travels in the push; a cancel
  stops it the same way. The notifier and the ENS registry default to Arnacon's own on Polygon and can be moved
  (`SIPHON_PBX_ARNACON_NOTIFIER`, `SIPHON_PBX_ARNACON_ENS_REGISTRY`), and siphon-sip now waits 15 seconds for a
  wake. A step to Apple's push service goes over HTTP/2, the only protocol it speaks. Calls to and from the app
  are still not routed.

### Changed

- **siphon-sip 1.24.3, control client 0.20.0; each digest trunk's legs carry that trunk's own credentials.** Every leg
  toward a carrier now names the digest account of the trunk it goes through (its username, password and, where the
  trunk stores one, realm), opened from the stored password for that call only: a call out, a hunt, a forward, a
  phone's transfer out and REFER, a bot's cold, warm and REFER transfer, a placed call and a call-back. Trunks sharing
  one carrier host and port therefore never answer each other's challenges. A trunk that authenticates by address
  carries none, and a digest trunk whose password cannot be opened (no master key, an unreadable row) is not placed on:
  the call takes the next trunk or the flow's no-route port. The hop to another node carries no password; the node
  that owns the trunk opens it for the leg it puts on the carrier.
- **siphon-sip 1.24.1.** siphon-sip now retransmits its own 2xx to a re-INVITE it answers (a re-offer, a leg whose
  session may not be modified, an offerless refresh) until the ACK arrives (RFC 3261 section 13.3.1.4), so a lost
  2xx no longer leaves the far end's re-INVITE unanswered. No API change; the control client stays 0.19.0.

### Fixed

- **A call placed with a flow keeps its `external_ref` inside that flow.** The label given as
  `destination.external_ref` reached only the call's record when the destination was a flow: the voice bot and
  Prepare bot blocks of that flow briefed their bot without it, and a Remote announcement request carried only the
  organisation's context. The label now travels with the call, so each of those briefs has it at the top level and
  each announcement request has `external_ref` beside `call_id`. A call that was not placed with a label has none,
  as before.
- **A browser extension rings when the call comes from another node.** A call on one node that rang a browser
  registered on a second node offered the browser a desk phone's SDES-SRTP (no DTLS fingerprint, no ICE), which
  the browser refuses with 488. The node serving the ring now reads what is registered under the address as a ring
  it starts itself does, through one shared function, so a browser gets the browser form and a desk phone or a TLS
  phone keeps its own. The phone profiles now also resolve each contact by its transport (siphon-sip
  `webrtc: auto`), so an extension with a browser and a desk phone rung together gives each its own form, on the
  same node as well as through another. Changing the rendered profiles restarts siphon-sip once on upgrade.

- **A trunk saved on one node applies on every node at once.** The node that saved it already told its own
  siphon-sip straight away, but every other node's siphon-sip read the change only at that node's next heartbeat,
  up to about ten seconds later; in that window a call there could not use the trunk's credential (a challenge to
  an in-dialog request from the carrier was refused as coming from no gateway with credentials). A trunk write now
  also asks every other live node, over the signed node-to-node route, to resolve the trunk hosts, re-read the
  trunks and decide trunk ownership again. A node that cannot be reached is logged and catches up at its next
  heartbeat as before; the save never waits for it.

- **A call placed through the API to an extension is listed among the live calls and can be ended there.** Only
  calls running a flow were listed, so a call `POST /calls` placed with an extension destination could be neither
  seen in the console's Live calls nor hung up from it while it rang the extension or was connected to the number.
  It is now listed from the moment the extension is rung (the extension as the caller and as ringing, the number as
  dialled, outbound), shows as answered once the number answers, and is ended from the console as any live call is,
  with the same `Reason` on the BYE and "ended by" on its record. Switching translation on for one is refused: no
  flow is there to put a translator on the call.

- **A transfer, a placed call and a voice bot's consult reach an extension bound to a Teams user.** They rang
  the extension's registrar address, where a Teams-bound extension has no contact, so a desk phone's blind
  transfer to one was declined, a call placed through the API from one failed, and a bot's warm transfer to
  one could not place its consult. All three now go to the Teams user through Microsoft's first proxy,
  presenting the organisation's derived trunk. The placed call and the consult carry an offer the media
  engine makes itself (`offer: "early"`, siphon-sip 1.24.0), since Direct Routing refuses an INVITE without
  SDP; a Teams SBC renders four more media profiles for them (`teams_anchor` and three Teams voice-bot
  profiles). The Teams e2e covers all three again, against a fake that now refuses a delayed offer
  (#571, #572, #573).

## [1.0.17] - 2026-12-16

### Fixed

- **The console works again on a deployment served at the root.** Since 1.0.14 the web app read where it is
  served from out of `document.baseURI`, which, with no `<base>` in the page, is the page's own URL. Any deep link
  (`/calls`) or the first click (an organisation in the operator's list) made that path the base, so API requests
  went under it, got the app's HTML back, and the app failed with "The PBX cannot be reached". The base is now
  read only from the `<base>` the server writes under a path prefix, and is `/` without one; a deployment under a
  prefix behaves as before. A start-up fault that is not a failed request now says the console could not start
  instead of claiming the PBX is down, and a status without a brand shows the stock brand.

## [1.0.16] - 2026-12-16

### Added

- **The System Overview describes the whole cluster.** `GET /operator/system/cluster` gives one row per node
  (release, schema, siphon-sip version and readiness, siphon-rtp state, uptime, last heartbeat, leader, trunks
  owned, calls in progress) and cluster totals. A node that stopped beating is shown as down and one that is
  live but did not answer as unreachable, with the reason; a release or schema difference between nodes is a
  banner, and the header names the node that answered instead of passing its release off as the cluster's. A
  single node reads as before, plus its name. siphon-rtp's release is not shown: the engine does not expose it
  over HTTP.

- **`context.called.routed`: the number the call was routed by.** A carrier that delivers to a registering trunk's
  contact often writes the registration's username as the Request-URI user, so a voice bot's brief and a Remote
  announcement endpoint's request named the username in `called.number` and nothing named the number that was rung.
  `called.routed` is the number the inbound lookup matched (one a flow claims, or one the organisation owns that the
  call reached its catch-all by), in E.164, and is absent when it matched none. The call's record and the call detail
  record carry the same value as `dialled_number` and `callee.number`, so the three agree; a call with no routed
  number keeps the delivered user part there. `called.number` and `called.uri` are unchanged (#576).
  **A registration identity stands for its trunk's one number.** When the Request-URI user matches no number and
  no flow, and it is the registration identity of the one trunk at the source address (its registration number when
  it has one, else its username), and that trunk has exactly one number assigned in the organisation's numbers (a
  single number, not a block), the call is routed as if that number had been dialled: the flow that claims it runs,
  else the catch-all as before, and `routed` names it. A trunk with no numbers, a block or several, another user,
  or an address while a DNS-named trunk host is unresolved, is left as it was.

- **A voice bot's warm-transfer consult is in the call's recording.** When the destination answers the consult,
  the consult is mixed into the caller's open recording (caller on the left, destination and consult bot on the
  right, the hold audio left out), so the recording is one part that is true to the clock. It is taken out before
  the bridge and when a consult ends unbridged. Needs siphon-sip 1.24.0 (siphon-rtp 1.4.0); on an older engine
  the call carries on as before with the consult out of the recording, and the PBX logs an error.

### Changed

- **The operator console's System > Logs covers every node of a cluster.** `GET /operator/system/pbx/log` and
  `/operator/system/sip/log` merge the lines of every live member by time, each labelled with its node, gathered
  over a signed internal route; a member that does not answer is named in `unreachable` and in the page, never
  left as a silent gap. The new query parameters `node`, `before` and `after` filter to one node, page back and
  follow, by a per-node cursor that tells a restarted node's reset sequence from a quiet one. The response shape
  changed: lines carry `node` and `seq`, the per-node ring details moved under `nodes`, and the console shows a
  node filter, a follow-live switch and a load-older button. A single node answers as before, labelled with its
  own id. siphon-pbx's ring gives each line a sequence number (memory bound unchanged).

- **The operator console's System > Registrations, Live calls and Blocked sources cover every node.** Each row names
  the node whose siphon-sip holds it, and a node that did not answer is named in the view rather than left out
  silently. Registrations has a second section, trunks registered out, read from what each live node reported
  (trunk, organisation, owner node, state, expiry, last refresh, last response, failures). Dropping a registration
  and ending a call go to the node that holds it, and lifting a block goes to every node; each answer reports what
  each node did, and an unreachable node is reported as that. `GET /operator/system/registrations`, `/calls` and
  `/bans` keep their fields and add `node`, `nodes` and `unreachable`; the three actions add `nodes` to their
  answer and the first two take an optional `node`. New: `GET /operator/system/trunk-registrations`.

- **siphon-sip 1.24.0 and siphon-control-client 0.19.0.** Brings `record_add_source` and `record_remove_source`,
  which the consult recording above uses.

## [1.0.15] - 2026-12-15

### Fixed

- **A call whose trunk is deleted while it ends is still recorded (#586).** The record looked the trunk up inside its insert,
  which still saw a trunk whose delete was in flight; the foreign key check then failed and the whole record was lost,
  so the call had no history or CDR and its organisation counted it as in progress until the claim aged out. The trunk
  (and the API token) are now locked before the insert, and a call whose trunk is gone is recorded with no trunk. A
  database error in the log now carries what Postgres said rather than the bare "db error".

- **A call pickup settles on the bridge's real outcome (#585).** The `bridge` verb's reply is only the local action,
  so a refused re-INVITE after it left the caller answered with nobody on the far side while the picking phone was told
  it had succeeded. The pickup now settles when the picked-up call's bridge forms. When the bridge is refused the picking
  phone is told the pickup failed, and the caller goes where the stopped ring's own outcome sends it.

- **A voice bot's warm transfer is settled on the bridge's real outcome (#582).** The bridge verb's reply is only
  the local action; the caller's carrier can still refuse the re-INVITE, which siphon-sip reports as a failed bridge
  after the verb answered. The transfer used to be answered "completed" at once and the refusal went unread, leaving
  the call with nothing driving it. It now completes when the caller's bridge forms, and when the bridge fails the
  destination is hung up, the bot is told the transfer failed with siphon-sip's stage and status, and the caller is
  given back to the bot. The two-node e2e has a case for it.

- **One-way audio after a voice bot's warm transfer on a cluster (#1026).** When the carrier challenged the bridge
  re-INVITE, the media engine on the node that owns the trunk re-latched to the consult's old hop port and refused
  the new one, so the caller heard nothing. siphon-rtp 1.5.0 bars a port a renegotiation has superseded. The
  two-node e2e now runs this transfer with the challenge on and off.

### Changed

- **siphon-rtp 1.5.0.** Besides the fix above, the engine now terminates DTLS-SRTP on both legs of a call between
  two browsers. Every other profile siphon-pbx renders sets `dtls: off` or names the transport, so its behaviour is
  unchanged. No end-to-end test covers a browser-to-browser call yet.

## [1.0.14] - 2026-12-14

### Not in this release

- Queue ownership across nodes (#560): the FIFO order and the announced positions of callers on different nodes stay per node.
- A bot transfer into a queue with breakout (#552).
- A desk phone's blind transfer to an extension bound to a Teams user (#571): declined at once, as before.
- A call placed through the API to an extension bound to a Teams user (#572): refused, as before.

### Changed

- **siphon-sip 1.23.3.** Reads the gateway `listener` the Teams rows now carry, so calls toward Teams and their ACK and
  BYE leave from the Teams listener on a host-namespace deploy. On a cluster, a registration whose holding node is
  gone is now taken over once its hold has run out, rather than only after a lookup failed.

### Added

- **The operator API can make an organisation's default flow name the operator's bot.** `POST
  /operator/organisations/{id}/default-flow` takes an optional body `{"voice_bot": "operator"}`; without it
  nothing changes. The new `PUT` on the same path (`flows:write`) amends an existing default flow the same way,
  or back with `null`: a new version of the live flow with only the bot of its voice block changed, 200 and no
  version when it already says it, 404 without a default flow, 409 `no_voice_block` when the block is gone and
  409 `no_deployment_voice_bot` while the deployment has no bot. This lets an integrator add an organisation bot
  for placed calls without silently moving that organisation's inbound calls to it. A default flow that names a
  bot is no longer the plain default, so the operator's update of default flows leaves it alone (#547).
- **The web interface can be served under a path a trusted proxy gives it.** A request from the trusted proxy
  (its network and its secret, as for its sign-in) that carries `X-Forwarded-Prefix: /pbx` gets the page with
  `<base href="/pbx/">`, and the interface resolves every API call, link, download, route and deep link against
  that base, so one siphon-pbx can sit under `/pbx/` locally and `/api/cores/{id}/pbx/` in a cloud. A `Location`
  the server sends for a path of its own goes under the prefix. The header is ignored from anywhere else, and from
  the proxy a value that is not a plain path (no leading `/`, a `//`, `..`, `?`, `#`, `\`, `%`, a space or control
  character, over 256 bytes, or given twice) is a 400. Only that page's policy says `base-uri 'self'` in place of
  `'none'`, which a browser needs to honour a `<base>`; no other part of the policy changes. Without the header
  nothing changes: the page is served for `/` as before.
  The identity-provider redirect URI (what the operator registers at the provider), the invite, join and view
  links and the phone provisioning link carry the prefix as well, and a sign-in keeps the prefix it started
  with (migration 0156) so the token request repeats the same redirect URI. The page is sent with
  `Vary: X-Forwarded-Prefix`. Limitation: the `__Host-` session cookie has `Path=/`, so two consoles under
  different prefixes on one host share it and one sign-in replaces the other. The voicemail email link and the
  first-start setup link have no request to take the prefix from and stay at the root.
- **`SIPHON_PBX_FRAME_ANCESTORS` accepts the keyword `'self'`.** Alone or next to origins, it goes into
  `frame-ancestors` as the keyword, for a page that frames the interface from the origin the browser sees it on.
- **A voice bot can read whether its destinations can be reached, and a queue's live state.**
  `GET /voice/sessions/{token}/destinations`, authenticated like a transfer, lists each destination the bot's voice
  block allows with its state: an extension is `available`, `busy` or `unavailable`, a ring group is how many members
  are available of its size, a number is `unknown`, and a queue is `waiting`, `agents_available`,
  `longest_wait_secs` and `expected_wait_secs` (`null` for now; no estimate yet). No phone, address or caller is in
  it. Busy is cluster-wide and is the same answer the Extension status block gives in a flow, which now also reads an
  extension on a call another node carries as busy. Queue counts are summed over every node over a signed
  node-to-node route, and `partial` says when a live node could not be asked. Queue order across nodes is still per
  node until the queue ownership fix (#560). Closes #550 and #551.

### Fixed

- **The "acting as" banner no longer lands in the flow editor's block palette.** It was a bare child of the editor grid and got auto-placed into the 220px palette cell; it now has its own full-width row under the editor head (the grace banner too), so the text, countdown and Leave stay on one line and the palette stays whole.
- **The SIP capture of a call placed through the API is complete for its organisation, and the call detail no longer
  invents an inbound leg.** A placed call's own Call-ID is the leg this PBX placed, and the carrier leg a trunk's
  owning node places for it (`outbound_via_owner`) has a Call-ID of its own; neither was claimed for the
  organisation, so the organisation read two packets of the call and the carrier exchange showed as no
  organisation's. The originate driver now claims each leg it places as it is created (a claim reaches back only a
  minute), and the owning node claims the carrier leg of a hop call out for the organisation the hop names. The
  call detail of a call placed by this PBX (`origin` `api`) lists the legs it placed and no inbound leg, so no
  Call-ID appears twice. The node that rings a phone for another node's call claims that leg too, for the
  organisation that has the domain of the address rung (read on that node, so the hop header is unchanged and
  a node of an older release still accepts it); an address in no organisation's domain is rung as before and
  not claimed.
- **A call placed through the API can run a flow when the number answers.** `destination.flow` names one of the
  organisation's published flows that starts with the outbound block, for example an announcement, then a
  recording, then a voice bot. The call is pinned to the flow's live version when it is placed, and its record names
  that flow and version. The flow's own voice block carries the bot and its maximum conversation, so `instructions` and
  `max_secs` beside a `flow` are 422. Another organisation's or a missing flow is 404, one never published is 409
  `not_published`, an inbound flow is 422.
- **A conversation with a voice bot can be set up to four hours.** A voice block's `max_secs` in a flow and
  `destination.max_secs` on a call placed through the API (only beside `voice_bot`) share one rule: 1 to 14400
  seconds. A call placed through the API with none keeps 600, and a flow's blocks keep whatever they were saved with
  (600 was their ceiling). A value outside the range
  is 422 on the API and a validation error in a flow. Flows already published with 600 or less are unchanged.
- **A bot call cut at its limit no longer reports that the bot "did not report".** The voice block's time is the
  longest the conversation may last, counted from the answer, and a bot still talking when it passes is cut; the
  flow error and the call's trace now say `the conversation reached its N s limit`. The port it leaves by is still
  `unavailable`, so no flow changes route. The console's hint on the voice block says the same ("Longest
  conversation").
- **Calls toward Teams, with their ACK and BYE, leave from the Teams listener on a host-namespace deploy.** The
  phones' TLS hop there binds a port of its own and advertises the public address on 5061, which makes it
  siphon-sip's default TLS identity, so a B-leg dialled to Microsoft (a queue's offer, a ring group, a forward)
  could present the Contact and Via of the phones, which Microsoft
  refuses. The Teams gateway rows now carry `listener`, the Teams listener as bound (the value of
  `probe_listener`), which pins every call of the group, and the ACK and BYE of its dialogs, to it. The Teams
  end-to-end now runs with the hop on a port of its own and checks the Via, Contact and certificate of every
  request toward Microsoft for each of those calls.
- **A queue with callers on both nodes of a cluster no longer rings one agent twice, keeps ringing an agent who is
  on a call on the other node, or skips the agent's wrap-up.** Each node runs its own queue engine for a queue and
  they shared nothing, so both offered the same free agent (the phone got two INVITEs), an agent talking to a
  caller on one node was still free to the other, and wrap-up held only on the node that carried the call. Before
  an offer a node now asks the cluster whether the agent is on a call anywhere, and takes a short-lived claim on
  the agent in Postgres (migration 0155, `queue_agent_claims`) that another node cannot take until it is let go or
  has expired; the same row holds an agent for the queue's wrap-up across nodes. If a node cannot be asked, the
  offer goes ahead and the claim is the guard. **First come, first served order and announced positions still
  hold per node only**, and wait for the queue ownership fix in 1.0.15 (#560). Dynamic queue login is unchanged.
- **A node that stopped answering no longer slows every queue offer by 3 seconds.** The cluster-wide busy check
  before an offer waits up to 3 seconds for each other node, and while a node was still a live member but not
  answering, every offer and every retry of every waiting caller paid that. A node that failed to answer (timeout,
  connection error, refusal, unreadable answer) is now left unasked by the queues for 15 seconds, still named as
  unreachable, and asked again the moment the window passes; one that answers is never skipped. The offer claim
  remains the guard against ringing an agent twice. The live calls list still asks every node.
- **Upgrading to 1.0.14 adds migration 0155** (`queue_agent_claims`, expanding): it runs when siphon-pbx starts, and
  needs nothing done beforehand.

## [1.0.13] - 2026-12-11

### Changed

- **siphon-sip 1.23.1, siphon-rtp 1.3.0 and the control SDK 0.18.0.** The telephony stack and the e2e pins move up
  together.

### Fixed

- **Microsoft refused every Teams probe (SIP cause 63) on a host-namespace deploy, broken since 1.0.1 by the TLS
  hop advertise.** Since 1.0.1 the phones' TLS hop on a port of its own advertises the public address and 5061, and
  as the first TLS listener with an advertise it became siphon-sip's default TLS identity, so the probe to
  Microsoft's proxies named that bare address in Via and Contact rather than the SBC FQDN. The Teams gateway rows
  now carry `probe_listener`, the Teams listener the rendered file binds, so the probe leaves from it and
  advertises the FQDN whatever the other listeners advertise. Needs a siphon-sip that reads `probe_listener` on
  gateway source rows (1.23.1). The Teams end-to-end's fake Microsoft now checks the probe's Contact and Via
  host, which the certificate check alone did not. **Corrected note: on a host-namespace deploy this release does
  not fully fix Teams.** A call toward Teams can still leave with the phones' TLS identity (seen on a queue's
  offer to a Teams-bound agent), as can the ACK and BYE of calls toward Teams, until 1.0.14; the probe is fixed.
- **An operator's password sign-in no longer leaves the console on the sign-in page.** Since 1.0.9 an operator's
  signed-in answer carries `second_factor` (where the session stands), and the console read any `second_factor` as a
  request for a code: the session was open, but the form stayed up, still showing "Your session ended" from before.
  Only a pending sign-in inside it asks for a code now. Organisation users were not affected (their answer holds it
  inside `user`). The notice is an info notice above the fields instead of bare text under the password.

## [1.0.12] - 2026-12-11


### Changed

- **A trunk that registers now sends its calls out from the node that registers it, unless set otherwise.**
  `outbound_via_owner` defaulted to false; it now defaults to true for a trunk that registers (and stays false for
  one that does not, which has no owner node), in the API, the OpenAPI document and the console form. Migration
  0153 switches on every existing registering trunk. Set it to false on a trunk whose carrier accepts calls from
  any node. A single node is unaffected: the node that owns the trunk places the call itself.

### Fixed

- **A call placed through the API over a registering trunk left from whichever node took the request.** A carrier
  that accepts calls only from the address that registered the account answered 403 on the node that did not
  register the trunk. The leg now goes to the owning node over the signed hop, as a flow's call out through such a
  trunk already did once `outbound_via_owner` was set, which is now the default (#538).

### Added

- **The web interface can be framed by named origins.** `SIPHON_PBX_FRAME_ANCESTORS` (YAML `frame_ancestors`) takes a
  comma-separated list of exact origins. Set, every response's content security policy names them in
  `frame-ancestors` and `X-Frame-Options` is left out, since it cannot name an origin. Unset, nothing changes:
  `X-Frame-Options: DENY` and `frame-ancestors 'none'`. An entry that is not one exact origin (a wildcard, a path, a
  user, a bad port or host) stops the start, naming the variable.

- **A voice block can name the operator's bot.** The reserved value `operator` in a voice, spoken menu or prepare
  bot block's bot field hands the call to the deployment's bot whatever bots the organisation has of its own, so an
  organisation that adds a bot for the calls it places (`destination.voice_bot`) keeps its inbound flows on the
  operator's. Publishing a flow naming it is refused while the deployment has no bot, and a call that meets that
  later takes the block's unavailable output. The flow editor's bot picker offers it, and the flow schema lists it.
- **A trusted reverse proxy can sign people in.** With single-organisation mode, `SIPHON_PBX_TRUSTED_PROXY_SOURCES`
  and `SIPHON_PBX_TRUSTED_PROXY_SECRET_FILE` make every request the user named by the proxy's identity headers, when
  it comes from the proxy's networks with its secret, and 401 otherwise. The user is created on first sight and kept
  as the headers say, role and groups included, on every request; no session cookie is set or read, and the other
  ways to sign in, sign out and change an account's own way in are refused. The e-mail address is required and
  unique, so two people the proxy names can never become one account.
- **Group mappings are the organisation's.** `GET` and `PUT /api/v1/group-mappings` read and replace which group
  puts a person in which permission group, with or without an identity provider; the provider's settings still
  write the same mappings, and removing the provider keeps them.

## [1.0.11] - 2026-12-10

### Changed

- **The integrator API says what a voice bot's socket sees across a warm transfer's consult.** The caller's socket
  ends when the consult starts with no stop message, the outcome comes only as the answer to the open transfer
  request, and a consult that does not go through opens a new socket (same session, or the `connect` instance)
  before that answer.

### Fixed

- **A call a voice bot warm-transferred can be switched to the translator, and is listed as connected to the
  extension it was handed to.** Once the bot's consult joined the caller to the destination, the call still
  counted as not connected: the live calls list showed it connected to nobody, and
  `POST /calls/live/{id}/translation` answered `409 not_connected`. It is now a connected call like one a ring
  left. The `409 not_two_party` refusal is gone: no call could reach it, and this one would have been refused
  by it.
- **A capture no longer shows a made-up round trip and a MOS of 1.00.** A round trip is measured only against a
  sender report captured in the same call, sent by the stream the report block describes and travelling the other
  way (RFC 3550 section 6.4.1), as the time between the two captures less the stated delay. Before, every report
  block was read as if it echoed a local clock, so a relayed leg that sends no sender reports (a consult leg bridged
  to a bot) showed a round trip such as 1777 ms and a MOS of 1.00. With nothing to measure against, the round trip
  is unknown (null in the API, "unknown" on the capture page) and the score carries no delay impairment. Jitter is
  converted on the clock rate of the audio the call's SDP negotiated (48 kHz for Opus, 8 kHz for G.722 per RFC 3551)
  instead of a fixed 8 kHz, falling back to 8 kHz only when no SDP was captured.

### Added

- **An organisation API token can read and set the transfer settings.** Two new scopes, `transfers:read` and
  `transfers:write` (migration 0152, contracting, as 0145 was), open `GET` and `PUT /api/v1/settings/transfer-destinations`
  at the organisation's own hostname, so an integrator can set destinations, including each one's `caller_id`, without
  an operator token. It is the console's write and its checks, one code path: the organisation's own numbers only,
  the refer and internal refusals, the same 409 and 422. The change is in the audit log as the issuing account with the
  token beside it. The console session works as before; the token pages offer the scopes, and the OpenAPI document and
  `docs/integrator-api.md` describe them.
- **A call record names the caller ID each leg presented.** A leg that dialled a number (a carrier dial, a cold
  transfer, a warm transfer's consult) carries `presented_caller` in the CDR (the number it asserted, or
  `withheld`), added within version 1 and absent when none was presented (migration 0151, expanding).
- **A transfer destination can choose the caller ID its far side sees.** An optional `caller_id` on a destination
  of `PUT /api/v1/settings/transfer-destinations` and its operator route (migration 0150, expanding):
  `{"kind":"caller"}` (the original caller's number; a caller who withheld theirs stays withheld),
  `{"kind":"number","number":"+15550100"}` (one of the organisation's own numbers, else 422; checked again when a
  call uses it, and a number given up since falls back to what the outbound flow presents, with an error logged) or
  `{"kind":"withheld"}` (`Privacy: id`, RFC 3323). It applies to a cold transfer to a number and to the consult call of
  a warm one, through the identity a call out already carries (`From`, `P-Asserted-Identity`), so there is no second
  way to present a caller. Refused with 422 on an extension, ring group or queue, and on a destination reached only
  by refer; ignored for a refer listed beside other modes, because the caller's own side places that call. Absent is
  what it always was. The console's transfer settings card has the choice, and a SIPp scenario asserts what the
  carrier receives for each kind and for a warm consult.

## [1.0.10] - 2026-12-10

### Added

- **A placed call can carry a label of the caller's own.** An optional `destination.external_ref` (1 to 128 printable
  ASCII characters, else 422 naming the rule; migration 0149, expanding) on `POST /api/v1/calls` and
  `POST /operator/organisations/{id}/calls`, for either kind of destination. It is stored with the call, comes back
  as `external_ref` in the call's record (both `GET`s once the call is over, and the call history), is told to the
  voice bot at the top level of its session brief, and is carried in the call detail record (a field added within
  version 1; absent, not null, where there is none). It is not part of `instructions`, so it does not reach the
  model. `docs/integrator-api.md` also says what the bot session of a placed call sees: no Prepare event, the brief's
  `call_id` is the SIP Call-ID, and the `202` id is the record's and the CDR's `call_id`.

- **An operator token can place a call for an organisation.** A new operator scope, `calls:originate` (migration 0148,
  contracting, as 0140 and 0145 were; it also marks a call an operator placed), implied by no other scope as
  `calls:web` is: `POST /operator/organisations/{id}/calls` takes the body of an organisation's own `POST /api/v1/calls`,
  checks it with the same code, is held to the organisation's limits (the count its own tokens spend) and answers
  `202`, `403`, `404`, `429` and `503` the same way, and
  `GET /operator/organisations/{id}/calls/{call_id}` reads back what became of a call an operator placed there, in the
  same shape; a call of another organisation or one placed any other way is 404. The audit log names the operator
  with the token beside it and the call's record names the token as who asked. Without it, a provisioning system
  needed a token issued by hand in the console for every organisation before it could place one call. The token
  page offers the scope and `docs/integrator-api.md` and the OpenAPI document describe the routes.
- **A voice bot behind an internal load balancer can name its instance by IP address.** A bot has a new optional
  `instance_network`, a list of one to eight CIDRs (migration 0147, expanding), set wherever `instance_domain` is: the
  organisation's and the operator's bot routes, the operator's by-name route, `voice-bot.yaml` and the console. A
  `connect` that is an IP address inside it is accepted on a ready callback and on a warm transfer, over `wss://` or
  `ws://` to a named private network; a name is still accepted under `instance_domain`. Each CIDR must lie wholly
  inside a private network `SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS` names (else the save is 422), not merely
  anywhere in them, since those networks are shared and a bot must not steer media to other hosts there. A refused
  `connect` now says which of the two it missed, and a bot with neither setting is told it has no instance domain or
  instance network.

- **Prompts can be uploaded with an operator token or an organisation API token.** Two new scopes, `prompts:read` and
  `prompts:write`, on both kinds of token (migration 0145, contracting, as 0140 was): an operator token lists,
  uploads, replaces the audio of and deletes an organisation's prompts at
  `/operator/organisations/{id}/prompts`, and an organisation's own token does the same at `/prompts`, so a
  provisioning system can upload the prompt a transfer's `hold_prompt` names. The checks are the console's (WAV
  only, the upload limit, a prompt still in use cannot be deleted); a change is in the audit log as the issuing
  account with the token beside it. The token pages offer the scopes and the OpenAPI document and
  `docs/integrator-api.md` describe the routes.

### Changed

- **A caller held for a warm transfer hears the regional ringback tone instead of silence.** An organisation with no
  hold prompt used to leave the caller in silence while the voice bot consulted the destination, which sounded like a
  dropped line. It now plays the ringback tone of its dialling plan's country (North American, British or European,
  the last for an organisation with no plan), on a loop, stopped where the prompt stops. This changes what callers
  of existing organisations hear: set `silent_hold: true` in the transfer settings (migration 0146, off by default)
  to keep silence. A set hold prompt still wins.

### Fixed

- **A voice bot's warm transfer consults the bot instance that holds the caller.** Behind a load balancer with
  several bot instances the consult was placed at the bot's configured address, so it landed on a random instance
  and failed whenever the per-call state sat on another. The consult now goes to the instance the caller's session
  was dialled on (the one a Prepare bot's ready callback named), on its own new token. The transfer request also
  takes an optional `connect` for a warm transfer, checked against the bot's instance domain exactly like a ready
  callback's: the consult is placed there, and a consult that is declined, unanswered or fails gives the caller
  back to it. A `connect` outside the domain, or on a cold transfer or REFER, is `422 {reason}` and nothing is
  placed.
- **A warm transfer's consult leg is attributed to its organisation.** The consult's own SIP dialog was never
  claimed, unlike every other outgoing leg, so its packet capture read as belonging to no organisation and only
  the operator could open it. It is now claimed as the leg is created.

### Security

- **Outbound email moves to lettre 0.11.26**, which fixes header and SMTP command injection through line breaks
  (RUSTSEC-2026-0668, RUSTSEC-2026-0669) and three lesser advisories. serde moves off the yanked 1.0.229 to 1.0.230.

## [1.0.9] - 2026-12-08

### Added

- **A voice bot can stop its call's recording.** `POST /voice/sessions/{token}/recording/stop`, with the bot's
  own Bearer secret like a report or a transfer, stops the recording the call is having, whether a Record step
  or the organisation's default recording started it. `200 {"stopped": true}` when it was running;
  `200 {"stopped": false, "reason": "already_stopped" | "no_recording"}` for a repeat or a call nobody records;
  `503 {"stopped": false, "reason": "engine_refused"}` when the media engine would not stop it, in which case it
  is still running and the bot may ask again. What was recorded up to then is kept and delivered like any
  recording, nothing starts it again (a bridge after a transfer included), and a later Record step takes
  `failed`. The call's path notes the stop; the recording delivery's metadata has no field for it. After a
  transfer that completed, the token stays valid until the call hangs up, for this one request only: it stops
  the recording of the call now carrying it, and every other route on that token is the bare `404`.
- **A Prepare bot block has a third exit, `ready_record`.** A bot says `{"record": true}` in its ready post and
  the call leaves by `ready_record` when that port is connected, so a flow can send it through a Record step.
  `ready_record` is optional: left unconnected, or with `record` false or absent, the call takes `ready`, so
  flows and bots written before it are unchanged.

### Fixed

- **Every SDP siphon-sip sends within a call continues one session (RFC 3264 §8).** siphon-sip 1.22.4 keeps the
  `o=` username and session id of the first SDP it sent a party and moves the version on by one each time the
  session changes. Before, a caller answered from the media engine that held and resumed before a bridge got the
  engine's own `o=`, and then a bridge re-INVITE under another username at an older version, which a strict phone
  may refuse.
- **A hold relayed to a party that is holding the call itself is offered `inactive`, not `sendonly`** (RFC 3264
  §8.4, siphon-sip 1.22.4). A phone that has the call on hold could refuse the `sendonly` offer and end the call.

### Security

- **An account is locked after repeated wrong passwords, and idle sessions end.** The only sign-in throttle
  counted one address, in one node's memory, so wrong passwords spread over many addresses or nodes were never
  slowed. Now 10 wrong passwords for one account within 15 minutes lock password sign-in for that account for
  15 minutes, counted in the database whoever sends them: 429 `account_locked` with `Retry-After`, answered
  before the password is looked at, so it is the same for a right password, a wrong one and an address that is no
  account. Passkey and identity provider sign-in keep working, so a deliberate lockout costs its victim little.
  The lock is audited as `account.locked`, and `siphon-pbx reset-password` lifts it. The failures, window and
  lock time are `SIPHON_PBX_ACCOUNT_LOCKOUT_FAILURES`, `SIPHON_PBX_ACCOUNT_LOCKOUT_WINDOW_MINUTES` and
  `SIPHON_PBX_ACCOUNT_LOCKOUT_MINUTES`. Sessions now record when they were last used: an operator's session ends
  after 60 idle minutes (`SIPHON_PBX_OPERATOR_SESSION_IDLE_MINUTES`, `0` is off), and an organisation's does not
  unless `SIPHON_PBX_SESSION_IDLE_MINUTES` opts in, so a browser phone that is waiting is never signed out. The
  console says the session ended when a signed-in session is refused. Migration 144 is expanding.
- **siphon-sip can now drop what it bans in the kernel, as an opt-in.** Add `docker-compose.kernel-firewall.yml`
  and set `SIPHON_PBX_SIP_KERNEL_FIREWALL=on`, and siphon-sip mirrors the sources banned by failed
  authentication (and the APIBAN feed, when a key is set) into an nf_tables set, so the kernel drops their
  packets before they reach it. The layer gives siphon-sip `CAP_NET_ADMIN`, which nothing else gets. Off by
  default and then nothing changes; any value but `on` or `off` stops the start. The drop matches the source
  address alone, so in the host shape a banned source loses every port of the machine, and in the telephony
  shape every port of the stack's namespace but the TLS proxy's. Trusted networks (trunks, S-CSCFs, the proxy,
  cluster peers) are never in the sets, and `rate_limit` bans are not mirrored. Turning it on or off restarts
  siphon-sip, since a reload does not apply the block. A new CI job bans a scanner and checks the kernel drops
  it. `docs/deployment.md` covers lifting a ban and what a host firewall manager must leave alone.
- **A second factor can be required, by the deployment or by one organisation.** Authenticator apps and passkeys
  were optional everywhere. `SIPHON_PBX_REQUIRE_SECOND_FACTOR_OPERATORS` and
  `SIPHON_PBX_REQUIRE_SECOND_FACTOR_ORGANISATIONS` require one of every operator, or of every user of every
  organisation, and an organisation's administrator can require it of their own organisation in the API
  (`PUT /organisation/second-factor-policy`; a deployment-wide requirement cannot be turned off from there). An
  account without one has `SIPHON_PBX_SECOND_FACTOR_GRACE_DAYS` (default 14) to set one up, counted from the
  latest of its creation and the moment the requirement began; after that its session can only enrol and sign
  out, and every other route answers 403 `second_factor_enrolment_required`. It is decided on every request, so a
  switch reaches sessions already open and enrolling lifts it at once. A passkey counts, a sign-in through the
  organisation's identity provider is exempt, and API tokens, operator tokens and SIP are not touched. An
  account cannot turn off its last factor while one is required. `siphon-pbx operator reset-second-factor`
  recovers an account that lost its device, and the users list shows who has enrolled. In the console, an account
  in its grace sees a notice with the deadline, one past it gets a screen that only enrols (an authenticator app or
  a passkey) or signs out, and an administrator turns the organisation's requirement on in Settings. Nothing
  changes until a switch is turned on. Migration 143 is expanding.
- **The TLS proxy no longer serves siphon-pbx's `/internal` routes.** They are siphon-sip's (trunk registrations
  with their credentials, carrier gateways, message-waiting and dialog-state lookups), which it asks on the
  telephony address, but they also answered on 443 through the proxy, behind only the shared token. The proxy now
  answers `/internal` and everything under it `404` on every name it serves. A deployment picks this up from its
  next proxy render, which the upgrade itself does.
- **siphon-pbx serves `/internal` on its internal listener alone.** The main listener (8080), which the stack
  publishes on the host, answered siphon-sip's routes too, so a server with no firewall in front exposed them
  directly. They are now served only on the internal listener (`SIPHON_PBX_METRICS_LISTEN`, 9109, never
  published), siphon-sip is rendered with that port, and 8080 answers them `404`. A stack with telephony now
  refuses to start without the internal listener. Upgrading needs nothing: siphon-sip keeps its trunks
  registered across the moment its next poll moves port.
- **A wide trunk network is exempt from the SIP abuse controls only once the operator approves it.** A trunk's
  networks are exempt from siphon-sip's ban list, rate limit, scanner block and blocklist feed for the whole
  machine, and any organisation could enter one as wide as a `/16`. Now only an IPv4 `/24` or an IPv6 `/48` or
  narrower is exempt as entered; a wider one is listed under **Security → Carrier networks** in the console until
  the operator approves it (or a network holding it), and keeps routing to its trunk meanwhile. Approvals are
  audited and take effect at the next `docker compose up -d`, which siphon-sip reloads without a restart. **After upgrading, check that list**: a wide trunk
  network that was exempt before is not until it is approved.

## [1.0.8] - 2026-12-07

### Fixed

- **A call through a trunk that challenges every request no longer ends when it is connected.** siphon-sip
  1.22.3 answers a 401 or 407 to the re-INVITEs, UPDATEs and REFERs it sends inside a call with credentials:
  the trunk's, or, for a call that came in on an outbound registration, that registration's. Before, a carrier
  that challenges every INVITE refused the re-INVITE that joins the two legs, and the call ended there.
- **A recording client sending many sessions from one address is no longer rate limited or banned.** The source
  networks an organisation lists for SIPREC recording (while it has SIPREC on and is not disabled) now join
  siphon-sip's `security.trusted_cidrs`, as a trunk's networks do, so the rate limit, the auto-ban, the scanner
  block and the connection ceilings leave them alone. Before, a busy SBC sending recordings and OPTIONS from one
  address could trip the limit and have every recording dropped for the length of the ban. Only networks of an
  IPv4 `/24` or longer, or an IPv6 `/48` or longer, are exempted; a wider one is skipped with a warning and
  still records, it is just not exempt. A change applies at the next `docker compose up -d`, as a trunk's does.

## [1.0.7] - 2026-12-07

### Added

- **Every call gets one call detail record, which can be sent, pulled and read in the console.** When a call
  ends, a frozen record of it is made a few seconds later: the organisation, direction, caller and dialled
  number, times, billable time, how it ended (answered, no answer, busy, failed or cancelled), who hung up, who
  dealt with it (an extension, a ring group, a queue, a voicemail box, a voice bot, a trunk), each leg with its
  own billable time, the trunk a call out left through (also `trunk_id` on `/calls`), and the ids of its
  recordings. The record is kept apart from the call history, so it outlives it, and the retention policy has a
  new kind, `cdrs`, which is kept for ever until a rule says otherwise. Its JSON Schema is published as
  `docs/schemas/cdr-v1.schema.json`.
  - **Sent to a receiver, signed, and retried.** The operator names one receiver that gets every organisation's
    records and an organisation (where the operator allows it) names its own, which gets that organisation's as
    well. Each record is one `POST` of the frozen JSON with `Authorization: Bearer`, `X-Siphon-Event: cdr` and
    the same `X-Siphon-Timestamp` and `X-Siphon-Signature` recording delivery uses, over the exact bytes sent. A
    refusal, an error or a timeout is tried again after 1, 2, 4 ... minutes up to 8 attempts, then kept as dead;
    delivery is at least once and a receiver dedupes on `cdr_id`. The deliveries can be listed and one sent again
    (`/cdr-deliveries`, `/operator/cdr-deliveries`), the operator can queue a range again after an outage
    (`/operator/cdr-deliveries/resend-from`), and `siphon-pbx cdr-delivery apply` sets the operator's receiver
    from files.
  - **Pulled by cursor.** `GET /cdrs` returns an organisation's own records and `GET /operator/cdrs` every
    organisation's (or one's, with `organisation` or `external_ref`), a page at a time (`limit` 1 to 1000, 100 by
    default) with `next_cursor` to carry on: oldest first for a poller, or `order=newest` to walk back from the
    newest. A cursor can never skip a record that commits out of order, an empty page gives the cursor back so a
    poller can resume, and the records are the frozen JSON the webhook sends, for a nightly reconciliation
    against it. A new token scope, `cdrs:read`, opens each: an organisation API token for its own, an operator
    token for all (neither reaches where records are delivered). The console's session reads them too, an
    organisation's administrator or a member whose groups grant the calls section.
  - **In the console.** A Call records page (the calls section) lists the records newest first, a row opening on
    its legs, who hung up and the call it is of while that call is still in the call log, and saves what is shown
    as CSV; the date and outcome controls narrow the records already loaded. A CDR delivery page (data sharing)
    sets the organisation's receiver, shows the signing secret once and lists the deliveries with a Resend. The
    operator console has the same receiver page with the resend-from form and every organisation's deliveries,
    and a call records list across organisations with an organisation choice. See the call detail record page of
    the documentation.
- **A call keeps the SIP status and reason it ended with, and which side hung up.** `/calls` and the call
  detail show `hangup_sip_code` (487 for a CANCEL, 408 for a ring that ran out, a far end's refusal such as
  486; empty for a plain BYE) and `hangup_reason`. `ended_by` now follows the party siphon-sip names for a BYE
  (the caller, or the person they were bridged to) instead of guessing, and a call placed through the API keeps
  when it was answered, how it ended and who hung up, where it was null before.
- **Calls that belong together are linked, and a call between the office's own phones is told apart.** A call
  gets its id as it begins, so a voice bot's callback is linked to the call it asked from by id
  (`linked_call_id` on `/calls`, and `GET /calls?linked_call_id=` lists them), where before it was named only in
  text; a callback of a callback names the first call. A call one of the organisation's extensions placed to
  something inside it (an extension, a ring group, a queue, a mailbox, a feature code) is now `internal` in
  `direction`, beside `inbound` and `outbound`; an older node listing calls refuses a page holding one, so
  finish a rolling upgrade before relying on it. A desk phone's blind transfer is now a leg of the call (`kind`
  `transfer`, answered under the target's Call-ID when siphon-sip reports the target in place, or rejected or
  timed out with its status when it reports the transfer did not happen), and every leg says whether it is a
  `branch`, a `consult` or a `transfer`.

### Fixed

- **A caller who hangs up while a phone rings after a prompt no longer goes down the ring's unavailable port.**
  When the flow had already answered the call (a greeting, a menu) and was ringing an extension or a ring group,
  the caller hanging up was first read as the phones being unreachable, so the call's trace, and its call detail
  record, showed it going on to whatever the flow drew there, such as voicemail, before it ended. The call now
  ends at the ring, recorded as the caller hanging up there.
- **The hangup cause reads as words.** The call log and the call records page now say, for example, "Hung up (BYE)"
  or "Rejected (486 Busy Here)" instead of a bare code and siphon-sip's reason word ("no SIP code bye").

### Security

- **`serde_json` 1.0.157**, for RUSTSEC-2026-0650 (parsing untrusted JSON into a `Value` could overflow the
  stack) and RUSTSEC-2026-0649 (a `RawValue` deserialized from a map skipped validation).

## [1.0.6] - 2026-12-06

### Added

- **A documentation site, siphon-pbx.org.** Getting started, deploying to a server, how call flows work and a
  reference of every flow block, which is generated from the flow schema and the designer's catalogue at build
  time so it cannot fall behind the release. The configuration reference, integrator API, architecture and
  supply-chain pages are published there too. It is published from each release tag; the README keeps a short
  quick start and links to it.
- **A provisioning system can give an organisation a default outbound flow.** `POST
  /operator/organisations/{id}/default-outbound-flow` (scope `flows:write`) makes an outbound flow that dials every
  number out over the organisation's outbound trunks, publishes it and sets it as the organisation's default
  outbound flow, which a voice bot's transfer to a number and a bot's callback go out through. Before this, an
  organisation set up over the operator API refused those with `no_outbound_flow`. The body picks the number form
  and caller id (`{}` for E.164 and the trunk's own). It answers 409 `flow_exists` with the flow's id when the
  organisation already has a default outbound flow, which it keeps, so it is safe to call on every provisioning run.
- **A dial out can use every outbound trunk.** The Dial out block's new "Every outbound trunk" option
  (`every_outbound_trunk`) tries the organisation's trunks that carry calls out, in name order, as they are when the
  call is placed, instead of a list. It names no trunk, so replacing a trunk does not leave the flow pointing at one
  that has gone. With no outbound trunk the call takes `no_route`.
- **The transfer destinations routes are in the integrator API guide.** `GET` and `PUT
  /operator/organisations/{id}/transfer-destinations` (`organisations:read` / `organisations:write`), including
  `allow_any_number`, which lets an organisation's voice bot transfer to a number it names, have been part of the API
  since 1.0.0 but were documented only in the OpenAPI document.
- **A bill of materials on every release.** The crate graph as SPDX and CycloneDX and the web packages as
  CycloneDX are attached to each GitHub release, generated from the tagged commit. Until now they were only
  CI run artifacts.

### Changed

- **Phones stay registered when siphon-sip restarts.** The telephony stack now runs its own Valkey (`valkey`,
  on the internal address, password-protected, with an append-only file on its own volume), and siphon-sip
  keeps its registrar there instead of in memory. An upgrade, or a setting siphon-sip takes only on a restart,
  used to drop every phone until it registered again. The upgrade to this release restarts siphon-sip onto the
  new store while the bindings are still in memory, so it drops them one last time; each phone is back at its
  next refresh. A Redis or Valkey elsewhere is still named with
  `docker-compose.redis.yml`, which sends it no password unless one is given there. Move the port with
  `SIPHON_PBX_VALKEY_PORT` if the internal address already has something on 6379.

### Fixed

- **A call out over a trunk the carrier knows by its account now carries the number the trunk registers
  under.** A trunk set to be recognised by its account put its digest username in the `From`, so a carrier that
  knows the account by its registration number refused the call before any challenge. The registration number
  is used when the trunk has one, and the username otherwise.
- **A phone comes back within five minutes after siphon-sip restarts.** siphon-sip's registrar keeps its
  bindings in memory unless a Redis or Valkey is configured, so an upgrade or a setting that restarts it
  forgot every phone. The phone was not told, so it showed as unregistered and could not be called until its
  next refresh, up to an hour later. Registrations are now granted for at most five minutes by default, so
  every phone refreshes within that; `SIPHON_PBX_REGISTRATION_MAX_EXPIRES` sets another ceiling, not below 60 s.
- **A trunk with an outbound proxy is recognised by the proxy's address.** The address sweep looked up the
  trunk's registrar domain, which for such a carrier commonly has no DNS record, so it was reported unresolved
  on every sweep and every organisation's calls were treated as unsettled. The proxy is looked up, by A/AAAA as
  calls out reach it. The registrar domain is still looked up, for a carrier that sends calls in from it, but
  its not resolving no longer counts.
- **Two organisations whose trunk names resolve to one address are no longer taken for one.** The sweep kept
  only the first trunk at an address, so the other organisation's calls from there could reach the first's
  catch-all and ring its desk phones. Every trunk at an address is kept, and a shared address has no single
  owner.
- **A call from a carrier several organisations share reaches the catch-all of the organisation that owns the
  dialled number.** It was refused `404` whatever the number. The number now decides among the organisations
  with a trunk at the source; a number none of them owns is still refused, and a desk phone is still rung
  directly only from a carrier a single organisation has.

## [1.0.5] - 2026-12-05

### Changed

- **siphon-rtp 1.2.0.** The telephony layer pins the new media engine. Since 1.1.0 it sends RTP only in the
  directions the SDP negotiated (RTCP still flows both ways), so a held party no longer receives audio the hold did
  not allow; the hold, music-on-hold and transfer end-to-end runs check that on this pin. It also adds WebRTC data
  channels, which nothing in siphon-pbx uses yet.

### Fixed

- **A trunk host that does not resolve no longer stops every organisation's catch-all.** A DNS-named trunk host
  that could not be resolved, in any organisation, made calls from trunks known by address or source network
  unroutable to a catch-all: they were answered 404. The organisation behind an address is now found whatever
  state DNS is in, and while names are unsettled its catch-all takes only the organisation's own numbers (numbers
  are unique system-wide, so another organisation's number can never land there). A phone is still rung directly
  only once every name is settled. The sweep's warning now also lists `trunks=` as organisation/trunk (host).
- **A remote announcement block can name the announcement endpoint the operator provides.** The flow designer
  never loaded it, so the block said "No announcement endpoints yet" while the organisation's Announcement
  endpoints page listed it under "Provided by the operator", and a default-flow template, which may only take a
  remote announcement from the operator's endpoint, could not be built with one. It now loads beside the
  operator's voice bot, for administrators, an operator acting as an organisation, and members who hold data
  sharing.

## [1.0.4] - 2026-12-04

### Added

- **A SIPREC session sent to the PBX's address is attributed by its participants' numbers.** When the
  Request-URI host is no organisation's SIP domain (an address such as `sip:192.0.2.10;user=phone`, or a host
  nobody has), every participant of the initial metadata is read (the `nameID aor` of RFC 7865, a `sip:`,
  `sips:` or `tel:` address; the user part, or the number of a `tel:` URI, with or without a leading `+`) and
  looked up as an organisation's own number, a number on its own or inside a block. An organisation takes the
  session only when it is enabled, has SIPREC switched on and lists the source, and the deployment's country
  and network rules and its own access rules allow it. When several organisations qualify (one tenant calling
  another) each gets a call of its own, its own stored copy of the audio, and so its own retention and
  recording delivery; the session stays one session with one 200. An organisation that owns a number but does
  not qualify gets nothing and is logged. No participant number that belongs to an organisation is refused 404,
  and numbers that belong to organisations that all refused is 403. A session sent to an organisation's domain
  is decided exactly as before. The decision is made at the INVITE from the metadata it carries. The number that
  selected the organisation is kept on the call (`calls.siprec_selected_by`, migration 0132, expanding),
  returned as `siprec_selected_by` on calls and recordings, and shown in the call's details as "Selected by
  number". The organisations a session was taken for are kept on its channel, so a session survives a restart of
  siphon-pbx for all of them, and one an earlier release took for a single organisation still resumes.

### Fixed

- **A trunk registers with a carrier whose challenge spells the scheme `DIGEST`.** siphon-sip 1.22.2 reads the
  `WWW-Authenticate` scheme case-insensitively (RFC 3261 section 25.1), so a registrar that answers a REGISTER
  with `DIGEST realm="...",qop="auth",...` gets an authorised retry instead of a trunk that never registers. The
  same release accepts SIPREC metadata sent as bare `application/rs-metadata`. The telephony compose file pins
  siphon-sip 1.22.2 by index digest.

## [1.0.3] - 2026-12-03

### Added

- **A trunk can register under a number of its own.** A carrier that answers a REGISTER with 404 because the
  address of record carries the account username wants `sip:<phone number>@<registrar>` in the To and From
  while the username is used only in the Digest `Authorization`. A trunk takes an optional registration number
  (`registration_user`, the console's "Registration number", a SIP user part such as `+15550123`) that is the
  address of record's user part in the registrant row, in the lookup siphon-sip uses to de-register, and in
  matching a reported registration state to its trunk. The Digest username is unchanged. The number is also the user part of the REGISTER's Contact (the
  registrant row's `contact_user`), so a call the carrier sends to the Contact it was given arrives for the
  number and reaches the flow that owns it.
  Changing it on a trunk that holds a password needs `trunks:secrets`, as changing the host does. Migration 0131
  adds the nullable column, so every trunk keeps registering under its username.

## [1.0.2] - 2026-12-02

### Fixed

- **With TURN over TLS on, a new hostname gets its certificate.** The site that holds the on-demand certificate
  policy when 443 belongs to the layer4 server was bound to a unix socket, and Caddy uses a site's bind as the
  address its ACME challenge listeners open: the listen failed, every HTTP-01 and TLS-ALPN-01 challenge failed
  before the authority was asked, and a hostname given to an organisation (or the operator address, on a fresh
  install) hung on its first TLS handshake. Names that already had a certificate were unaffected. The site is
  bound to 127.0.0.1 now, so the challenges are answered on 80 and 443 as without TURN. **After upgrading, restart
  Caddy once (`docker compose restart caddy`) if a name failed while TURN over TLS was on:** a certificate request
  that started under the old configuration keeps retrying with it until Caddy restarts. A new end to end
  issues real certificates from Pebble with 443 on layer4.
- **An operator can act as an organisation that has no administrator yet.** The console offered "Act as this
  organisation" only once somebody had accepted the organisation's first-admin invite, although the server needs
  only a hostname to open the view. An organisation provisioned and run through the operator API is now entered
  the same way, its changes are written into its log under the operator, and its first administrator can still
  accept the invite afterwards. The console's state for such an organisation reads "No administrator yet" (and
  "Has administrator" once somebody has accepted) instead of "Not invited" and "Set up".

### Added

- **A trunk can send its requests through an outbound proxy.** For a carrier whose registrar domain has no DNS
  record and whose requests must reach its SBC, a trunk takes an optional `proxy`, a SIP URI such as
  `sip:sbc.example.com:5060;transport=udp` (`sips:` is TLS; a `sip:` or `sips:` URI with a host, an optional port
  and a `transport` of `udp`, `tcp` or `tls`, no user part, no other parameter), on the trunk form ("Outbound
  proxy"), in the trunk API and the operator trunk API (`trunks:write`; changing it on a trunk that holds a
  password needs `trunks:secrets`, as changing the host does) and in migration 0130. The host stays the registrar
  and address-of-record domain, so a REGISTER and a call out keep the domain in their Request-URI, To and From
  while they are sent to the proxy; it is served to siphon-sip as `proxy` in the registrant and gateway rows
  (siphon-sip 1.22.0, which the telephony stack now pins) and used as the `next_hop` of a dial. The proxy host is found by
  A/AAAA records, never SRV, so a URI with no port is sent to 5060 (5061 over TLS): give a port when the
  carrier's is not that. Left empty, nothing changes.
- **Cap and meter translated calls.** The operator can limit how many calls may be translated at once, for the whole
  deployment and for each organisation (none means unlimited, 0 allows none), from the Translator page of the console
  or with `GET`/`PUT /operator/translation-limits` and `PUT /operator/organisations/{id}/translation-limit` (an operator
  session, or a token with the `voice-bot:write` scope); each change is in the audit log. A call holds a slot from the
  moment its translation is set up until it ends or translation is switched off, counted in the database so the cap
  holds across nodes (the check and the insert are one step under a lock) and a node that stops running stops counting.
  Past a cap a flow's Translate step takes its `failed` port, logging which limit it was, and the call connects
  directly; a switch-on during a call is answered `409 translation_limit_reached` naming the limit. Translated seconds
  are counted per organisation on `siphon_pbx_translation_seconds_total{organisation}` as each translated stretch
  closes, and the Storage page shows them per organisation for a chosen month (`GET /operator/storage?month=YYYY-MM`),
  counted from the calls that ended in it, for billing.

## [1.0.1] - 2026-12-01

### Added

- **A SIPREC call keeps the address of the recording client that sent it.** It is stored on the call
  (`calls.siprec_source`, migration 0128, expanding), kept on the channel so it survives a restart of siphon-pbx
  (a session an earlier build remembered is still finished, without one), and returned as `siprec_source` on the
  call and on the call of a recording. A session whose metadata names nobody with a number reads "recorded by
  192.0.2.20" in the calls and recordings lists, and the call detail lists the address as "Recorded by".

### Fixed

- **A SIP-over-TLS leg through the TLS proxy is captured at the PBX's public address.** siphon-sip reports the local
  end of the proxy's re-encrypted hop, so on the host-namespace layout a proxied phone's leg showed the internal
  address and port 5062 as the PBX in the capture page and the pcap. The collector now rewrites that one end (exact
  match on the `SIPHON_PBX_SIP_TLS_LISTEN` address and port, TCP SIP only) to `SIPHON_PBX_SIP_ADDRESS` and port 5061
  before the packet is stored, so rows, page and pcap agree. A phone's, a trunk's or a UDP leg is untouched, and a
  listener bound to every interface (the compose network) is left as reported. Packets stored earlier keep their
  address. The host layer now passes `SIPHON_PBX_SIP_TLS_LISTEN` to siphon-pbx.
- **On the host's namespace, siphon-sip's Contact over TLS names the port the proxy serves.** The internal TLS hop
  binds a loopback port of its own there (5062), and siphon-sip wrote that port into the Contact and Record-Route of
  every TLS dialog, including the SIPREC server's 200 OK. A phone or a recording client that opens a new connection
  for its ACK or BYE reached nothing. The hop now advertises the advertised address on 5061, and the TLS end to end
  asserts the port the phone is handed.
- **A SIPREC recording whose client wrote sloppy metadata is shown as a careful one would be.** A participant's
  `aor` written as a name-addr (`"Name" <sip:...>`) rather than the bare URI RFC 7865 asks for now gives its number
  and display name, and a participant with no address and no name is no longer a side or a row. A recording
  session's call shows no flow (it ran none here), the calls and recordings lists drop the arrow when no dialled party
  was named, and a session that named nobody with a number reads "recorded by another PBX" instead of "unknown".
  Stored metadata is kept as the client sent it and read this way when shown, so sessions stored earlier are shown
  the same way. The From of an incoming call and SIPREC participants now share one name-addr reading.

## [1.0.0] - 2026-12-01

The first release. What follows the highlights is the full list of changes since the project started.

### Highlights

- **A PBX that drives siphon-sip and siphon-rtp over one control plane.** siphon-sip runs from its stock release
  image with no routing script, siphon-rtp 1.0.0 is the media engine behind it, and siphon-pbx is the controller.
- **Multi-tenant from the start.** Many organisations on one deployment, each on its own hostname with its own
  extensions, numbers, trunks, flows and settings. Or one organisation, with no hostnames to manage.
- **Call flows are versioned data, not a dialplan.** Drawn on a canvas from blocks (schedules with holidays, menus,
  spoken menus, ring groups, queues, voicemail, park and pick up, record, webhook, go to flow, voice bots). A call
  pins the version it entered on, and the simulator runs any flow on a logical clock before a phone rings.
- **Voice AI you bring yourself.** Voice bots built on pipecat-siphon or any WebSocket endpoint, prompts spoken by
  the organisation's own provider (OpenAI, Anthropic, Deepgram, Cartesia and others) or any OpenAI-compatible
  endpoint on your own hardware, transcripts, and a copilot that drafts flows for review. An operator can give every
  organisation its bot and lock it.
- **The PBX basics.** Extensions, ring groups, queues, IVR, voicemail with message waiting, call pickup, park,
  forwarding and do not disturb (also from a desk phone), trunks with failover, call recording with delivery,
  SIPREC, feature codes, per-section permissions and sign-in through an organisation's identity provider.
- **In the browser.** WebRTC legs with TURN over TLS on 443, and web calls: a single-use token lets a browser call
  into one flow, with per-organisation limits and an origin allowlist.
- **Behind an IMS core.** The application server and the media resource in one: call diversion, number privacy,
  anonymous call rejection and handset settings over XCAP, announcements, menus and voicemail, and recording and
  transcription of VoLTE and VoNR calls.
- **Microsoft Teams Direct Routing**, and deployment branding (one brand per deployment, set in the console).
- **Shipped as a compose stack.** Clone, `docker compose up`, finish setup in the browser.

### Changed

- **siphon-rtp 1.0.0.** The telephony layer pins the first stable media engine: its control wire, CLI and config are
  held until 2.0.0. Over 0.30.3 it holds each live call behind a pointer, so the call table no longer keeps memory at
  its peak concurrency, and can hold, split and seat a call bridged between DTLS-SRTP and SDES.
- **The telephony stack runs siphon-rtp 0.30.3 (was 0.30.1), so a browser that may use only the relay gets audio and the relay sees who it is.**
  0.30.2 relays to the engine's own media endpoints by default (`--turn-peers own-media`) and lets an SDES-SRTP desk
  phone call a DTLS-SRTP browser; 0.30.3 answers a browser's connectivity checks that arrive before the engine's
  answer, replies to a TURN request from the address it reached on a wildcard-bound UDP listener, and writes its own
  `o=` line in an answer it makes. New `SIPHON_PBX_TURN_CLUSTER_PEERS` (`<ip>:<min>-<max>,...`, each node's advertised
  media and window) lets a TURNS name that resolves to several nodes relay to the other nodes' media; blank keeps
  the own-media default. Caddy now writes a PROXY v2 header on the `turns:` hop to siphon-rtp, which trusts it from the
  proxy's one address (a /32) in every layer, so an allocation, its limits and its logs carry the browser's own
  address and not the proxy's. The browser end to end asserts a relay-only call over `turns:` and `turn:` with audio both
  ways in Opus, a relay candidate selected, siphon-rtp's relayed bytes rising and no refused permission, and that the
  allocation is recorded under the browser's address; its capture now covers all UDP and TCP, starts only once
  tshark is capturing, and reads RTP by port and STUN and DTLS by their own heuristics, so one packet's reading cannot
  hide the rest of a leg from the count.
- **The documentation no longer says every call survives a siphon-pbx restart.** Calls siphon-pbx placed and
  recording sessions are re-owned; a flow call, a web call included, in progress when the process restarts is ended
  with a 500, because no state for it survives. A rolling upgrade drains calls first.
- **The telephony stack runs siphon-rtp 0.30.1 (was 0.30.0) with `--ice-full`.** Every shape of the stack (telephony,
  host, TURN, TURN on the host) starts the engine with a full ICE agent, so a browser leg is no longer ICE-lite. 0.30.1
  fixes what 0.30.0 refused: an announcement or voicemail answered to a browser, a voice bot's WebSocket takeover for a
  browser caller, a SIP caller's audio reaching a browser, and a DTLS-SRTP browser calling an SDES-SRTP desk phone. The
  browser end to end now asserts all of it with audio both ways in Opus; the one limit left, the relayed media through
  TURN (siphon-rtp 0.31.0), stays detected and dated.

### Fixed

- **A siphon-pbx restart no longer stops siphon-sip registering every trunk.** siphon-pbx asked siphon-sip to re-read
  its trunks and carriers before its own HTTP listener was bound, so that read failed; siphon-sip counts a failed read
  toward its registrant `hold_secs`, and after a restart long enough to pass it, it stopped registering every trunk
  until its next poll (about 40 s on a test host). The refresh now waits until siphon-pbx is listening.
- **A voice bot's transfer to a number that is one of the organisation's own extensions rings that extension.** It used to leave through the outbound flow as an outside call. With "any number" on, a number the bot names that is an extension's number (exact digits, as a desk phone dials it; emergency numbers and `+` forms excluded) now rings the extension beside the bot, and an extension on do-not-disturb refuses the transfer (`extension_unavailable`). A DID still goes through the outbound flow, and with "any number" off nothing changes. Extension forwards are not read by a transfer's ring, as for a named extension destination.
- **`operator-create` pulls the released image like every other one-shot.** It named the local tag and carried its own build
  section, so the first step of the documented bootstrap built siphon-pbx from source on a host that runs released images.
  The build layer now builds it alongside the others.
- **A web call lost to a siphon-pbx restart frees its concurrent slot at once.** The refused handback now releases the
  call's token as lost, once, looked up by the browser's Call-ID on this node. Before, the slot was held until the
  startup reconcile or, after a crash, until the old process stopped beating.
- **A console page with a long table scrolls instead of cutting its rows off.** On a page laid out as a stack (the AI providers page with five providers at 1080 px, and every other page of stacked cards), a table card shrank to the window height and clipped the rows past the fold. The children of a stacked page now keep their height and the page scrolls.
- **An upgrade's `docker compose up` loads the new proxy render into the running Caddy.** init-proxy only wrote the
  file, and an upgrade recreates it while Caddy keeps running, so the old configuration stayed live (the WebSocket
  origin allowlist and the TURNS render were missing until someone ran `siphon-pbx proxy apply` by hand). init-proxy
  now loads its render over the admin socket when a Caddy answers, the way `proxy apply` does. With no Caddy
  answering (a first start) it only writes the file; a Caddy that answers and refuses the render fails init-proxy,
  and the `up`, with Caddy's reason, and keeps the configuration it had.

### Added

- **Switch a live call to the translator, and back, while it is up.** `POST /calls/live/{id}/translation` hands both
  parties of a connected call to the organisation's translator and `DELETE` takes the split down, for a session (an
  administrator, or a member on their own calls, from a Translate button beside End call on the live calls page) or an
  API token with the new `calls:translate` scope. The answer is the media engine's: `204` once it accepted or took down
  the split, `409` when the call is not connected to a second party, is already (or not) translated or the engine
  refused (its reason in the message), `422` when the organisation has no translator or a party has no spoken
  language, `410` for a call over meanwhile. Each party speaks what the user holding their extension has said; a body
  naming `caller_language` and `callee_language` covers a party with no such user, a carrier call. Switching off clears
  the intent, so a later transfer does not split the call again, and a split that cannot be taken down ends the call
  rather than leave it silent. It works across nodes: the node asked hands the request to the node that owns the call.
  Each use is audited, the call list says where each call stands (`off`, `on`, `ending`) and whether the organisation
  has a translator, and the call's record keeps `switched_off` as how the translation ended. Migration 0127 adds the
  scope.

- **An operator API for an organisation's own voice bots.** `GET /operator/organisations/{id}/voice-bots`,
  `PUT .../voice-bots/by-name/{name}` (201 created, 200 set, idempotent by name) and `DELETE .../voice-bots/{bot_id}`,
  under a new secret-bearing scope `organisations:bots` that reaches neither the deployment's own bot nor any flow. The
  write is the organisation route's own (endpoint screening, write-only sealed secret, media and audio checks, the
  flow-reference guard on delete) and is audited in the organisation's log as the operator. An organisation holds one
  bot this way: a second of another name is a 409, because a second bot makes a voice block that names none ambiguous.
  Writing a bot changes where the next call goes with no restart, since each call reads the organisation's bots afresh.
- **The console manages the WebSocket origin allowlist.** An "Allowed web origins" card in the organisation's
  Settings, and on the operator's page for one organisation, lists, adds and removes the origins that may open the
  browser SIP connection. The server judges each entry (`https://host[:port]`, `http://` for localhost only) and its
  refusal is shown as it words it; an empty list is described as
  enforcing nothing.
- **A Translate step translates a live call.** When the second party connects, the media engine splits the call to the
  organisation's translator over one duplex stereo socket (channel 0 the caller, channel 1 the party reached), and each
  party hears only what the translator sends for them. The translator reads its brief from
  `GET /translation/sessions/{token}` with its own secret: the call, both parties (role, name, number, language,
  Call-ID) and which of them is on which channel, which the brief waits up to two seconds for. The callee's language is
  settled when the dial is answered, from the user who answered. The split is started again after every re-bridge,
  such as a transfer. A translator that stops or fails leaves both parties isolated and the call silent, so the PBX
  stops the split at once and the call carries on untranslated; if that cannot be sent the call is ended with a cause.
  The call record gains `translated_secs` and `translation_end_reason` (migration 0126), shown on the call. The step
  now publishes (`translate_not_yet_live` is gone), and an organisation with no translator takes `failed` and
  connects direct. The telephony end to end covers a translated call, a translator that hangs up mid-call, and the
  same flow for an organisation with none.
- **A web call that names no flow and no number enters the organisation's default flow.** `POST /web-calls` (and the
  operator's form) resolves the flow siphon-pbx made from the default flow for the organisation, at its live version,
  when the token is asked for, and pins its id in the token, so a later change of the default leaves issued tokens
  alone. Naming both is still 422. The default is found by its provenance, never by its name; where it cannot be used
  the answer is 409 `no_default_flow`, `default_flow_unpublished`, `default_flow_not_inbound`, or
  `ambiguous_default_flow` when more than one flow carries the provenance (none is guessed).
- **An organisation can name the origins that may open its WebSocket SIP.** A browser page on another website could
  open WSS to an organisation's `/sip` and nothing checked its `Origin`. With a list set
  (`GET`/`PUT /api/v1/organisation/websocket-origins`, and the operator's
  `/api/v1/operator/organisations/{id}/websocket-origins`), the TLS proxy asks siphon-pbx's internal `/ws/allowed`
  for every upgrade that carries an `Origin` and refuses `403` one that is neither listed nor the organisation's own
  hostname, `null` included. An upgrade with no `Origin` (not a browser) is never asked about, and an empty list, the
  default, enforces nothing. Exact origins only, no wildcard, at most 32; refusals are counted in
  `siphon_pbx_websocket_origin_refused_total`. Defence in depth against other websites driving a visitor's browser,
  not access control: `Origin` is forgeable by a program, the web-call token is what gates the call. Migration 123.
- **TURN over TLS (`turns:`) on the organisation's own host, over 443.** A browser behind a network that lets out
  only TCP 443 reaches siphon-rtp's relay as `turns:<its organisation's host>:443?transport=tcp`, the host it opens
  `/sip` on: no TURN name, no extra DNS record, no extra certificate. `SIPHON_PBX_TURN_TLS=true` registers one URI per
  node that each answer (`GET /api/v1/webrtc/ice-servers` and a web call's token answer) fills in with that host.
  The proxy's 443 becomes a layer4 server that terminates the TLS with the host's own certificate, tells a STUN
  message from HTTP by its first eight bytes (Caddy's `regexp` matcher, no new module), sends the STUN stream to
  siphon-rtp's TURN TCP listener and everything else to the HTTPS site, now plain HTTP on loopback behind a PROXY v2
  header, so the address rules, the rate limit and the logs keep the real client; HTTP/2, WebSocket on `/sip` and
  certificate issuance are unchanged. Two opt-in layers: `docker-compose.turns.yml` (with `turns-host`) beside
  `turn:` on 3478, and `docker-compose.turns-only.yml` (with `turns-only-host`, in place of the `turn` layer) with
  no UDP listener and nothing published on 3478. siphon-rtp 0.30.1 reads no PROXY header on its TURN listener, so it
  sees the proxy as every browser's address; turning PROXY v2 on later is two lines. Without the switch the
  proxy's render is unchanged. The browser end to end runs section t in both modes and adds a turns-only browser
  in the mixed one, in a second job for the turns-only stack; `tls.sh` runs again with `TURNS=1`.
- **Recording and transcription of a call an S-CSCF hands over.** A flow that claims an IMS line's number (a
  terminating session) or a number the line dials (an originating one) can record the call and transcribe it
  like any other: the Record step answers the call on the media engine, the Transcribe step copies its audio,
  and ringing the colleague's IMS line back through the S-CSCF bridges the pair, after which the recording
  carries on as a second part and the copy is asked for again. `deploy/e2e/ims.sh` proves both directions with
  audio from both ends: two stereo Ogg Opus parts decoded by ffmpeg and listed for the call, the engine's own
  closures, the transcriber dialled twice, and a stored transcript with both parties in it.
- **The browser phone places web calls.** The end-to-end browser phone takes `action: "web-call"` with a token: no
  account, no registration, the token in `X-Siphon-Web-Call-Token` on its INVITE, the ICE servers the token's answer
  carried, and the Call-ID and the final status of a refusal reported. `docs/integrator-api.md` has the JsSIP
  example. Section e of the browser end-to-end run proves a web call into a flow (the token read back in progress
  then ended under the browser's Call-ID, its marker on the call's record), a spent token and another organisation's
  refused 403, and a WebSocket INVITE with no token dropped and counted.
- **Web-call tokens.** An organisation's backend asks for a single-use token (`POST /api/v1/web-calls`, a new
  `calls:web` scope for organisation and operator tokens; `GET /web-calls/{id}` reads back what became of it) and
  hands it to a page, which calls into one flow or number of the organisation over WebSocket without registering.
  The token lives 10 to 120 seconds and is spent only when the call is admitted: an organisation's limits (5 up at
  once and 20 tokens a minute, set by the operator at `.../web-call-limits`) and its disabled, geo and address rules
  refuse a call without spending it. The call runs as a browser that is not a registered client, the calls record
  and a voice bot's brief carry the token's id and marker, and the answer carries TURN credentials tagged `wc-<id>`.
  Migration 0122 (contracting).
- **TURN for browser phones.** An opt-in `turn` compose layer (`docker-compose.turn.yml`, plus
  `docker-compose.turn-host.yml` beside the host layer) starts siphon-rtp's built-in relay on 3478 over UDP and TCP.
  `init-secrets` creates `turn_secret`, which siphon-rtp and siphon-pbx both read with the same trimming. A signed-in
  user's `GET /api/v1/webrtc/ice-servers` answers one entry per distinct set of live nodes' relays (each node records
  `SIPHON_PBX_TURN_URIS` with its heartbeat) under a credential `<expiry>:m-<user id>` good for
  `SIPHON_PBX_TURN_CREDENTIAL_TTL_SECS`; without a relay the list is empty. The relay never reaches private peers.
  The browser phone takes the servers and a relay-only policy, and the end-to-end run (section t) proves a call
  went through the relay and that an expired credential is refused.

- **Optional TLS and mutual TLS on the XCAP listener.** `SIPHON_PBX_XCAP_TLS_CERT_FILE` and
  `SIPHON_PBX_XCAP_TLS_KEY_FILE` (PEM) make the listener speak TLS, and `SIPHON_PBX_XCAP_TLS_CLIENT_CA_FILE` also
  requires a client certificate chaining to that bundle. A half-set trio, unreadable or unparseable PEM, or a key
  that does not match the certificate stops the start naming the variable. The trusted sources and the bearer token
  are checked as before.
- **Anonymous communication rejection per extension (TS 24.611 ACR).** An extension that rejects anonymous callers
  answers a call placed to it whose caller withheld their identity (`Privacy: id`, `user` or `header`, or an
  anonymous From) with `433 Anonymity Disallowed`, before its forwards and do-not-disturb apply. It covers a direct
  dial, a terminating call for its IMS line, a number it claims and a flow's Ring extension block; a ring group
  skips that member and rings the others. Set from the extension's page and the You page, over the API
  (`PUT /extensions/{number}/reject-anonymous`, an audit row when it changes), and from an IMS handset over XCAP as an
  `incoming-communication-barring` rule with the `anonymous` condition and `<allow>false</allow>`; every other
  incoming or outgoing barring is still a 409 that says why. The simulator takes `caller_withheld`. Migration 0120.
- **A per-extension "withhold my number" default (TS 24.607 originating identification restriction).** Set from the
  extension's page and the You page, over the API (`PUT /extensions/{number}/withhold-caller-id`, an audit row when it
  changes), and from an IMS handset over XCAP (`default-behaviour` `presentation-restricted` or
  `presentation-not-restricted`, which was refused with a 409 before). A call the extension places is anonymous (an
  anonymous From and `Privacy: id`, the real identity kept asserted for the trust domain) unless the call carries
  `Privacy: none`; an emergency call always presents. Migration 0119.
- **A caller whose call is forwarded while it still rings is sent `181 Call Is Being Forwarded`** (RFC 3261 21.1.2,
  TS 24.604), once per diversion and before the diverted leg is placed, for an extension's forward always, busy and
  no-answer and for a flow's divert block. It is bare: no History-Info and no Diversion go back to the caller, so a
  served user who withholds their identity is not named. A caller a flow already answered cannot be sent a provisional
  response and gets none. It is not a per-user setting, so the XCAP `notify-caller` is now accepted as true (also the
  default when absent) and refused as false; a handset's document that says true is no longer a 409.
- **An XCAP server for an IMS line's call forwarding, on a listener of its own** (`SIPHON_PBX_XCAP_LISTEN`, with
  `SIPHON_PBX_XCAP_TRUSTED_SOURCES` and `SIPHON_PBX_XCAP_TOKEN_FILE`, all required once it is set; unset serves
  nothing). An IMS front-end reads and writes the line's `simservs` document (TS 24.623) at
  `/simservs.ngn.etsi.org/users/<XUI>/simservs.xml`, whole or by node selector, with strong ETags, `If-Match` and
  `If-None-Match`. A request is served only from a trusted network, with the bearer token and no `Origin`, and the
  line is the one the asserted identities (`X-3GPP-Asserted-Identity`) name, which must include the XUI; a handset's
  temporary identity works as the XUI. Anything the PBX cannot keep is a 409 with the reason in the error body.
- **The no-answer time of a forward is 5 to 180 seconds, up from 120.** In the console, the API and the call itself;
  stored values are unchanged (migration 0118).
- **A voice bot is told the caller the network asserted on a handed-over call.** The brief's `caller` gains an optional
  `asserted`: the first `P-Asserted-Identity` number, read into E.164 as `number` is, sent only when the call came
  from a configured S-CSCF with a `P-Served-User` and a session case. `number` still reads the From. Absent from any
  other source with the same headers, without a `P-Asserted-Identity`, and for a withheld caller. Within context
  version 1.
- **`SIPHON_PBX_SINGLE_ORGANISATION=<external reference>` serves exactly one organisation whatever the host.** For an
  install embedded behind another product's reverse proxy: every request is the organisation's once the operator API
  has created it by reference (until then, as an unknown host), and the operator console, hostnames, invites,
  `/join`, `/view`, the setup page and the TLS proxy's certificate gate answer 404. The operator API still works with
  a token. Start-up refuses it with Teams or the TLS proxy settings, naming the key.
- **`siphon-pbx operator create` and the `operator-create` one-shot make an operator without the console.** It has no
  password and cannot sign in; it exists to own operator tokens (`SIPHON_PBX_OPERATOR_CREATE_EMAIL`). Idempotent by
  address and audited.
- **A Translate flow step, in the simulator only. A flow holding one cannot be published yet.** The step declares that the
  call is to be translated between its two parties once a ring, queue, dial out or divert after it connects: the caller's
  language, and the callee's as either the answering user's own spoken language (with a fallback for a user who has none)
  or one fixed language. It leaves by `next` when the organisation has a translator and `failed` when it has none, and it
  is the consent, as a Transcribe step is. The validator refuses a voice block reachable from `next` (the engine will not
  split a call it answered for a bot), a step that reaches no second party, and a fixed callee language equal to the
  caller's, and, until the live call path exists, every flow holding the step at publish (`translate_not_yet_live`), so no
  live call can reach it. The simulator takes a `translation` answer like `transcription`, the flow schema and MCP
  catalogue list the block, and the editor has a Translate block with its two language fields. A live call that somehow
  reached the step would take `failed` and log an error.
- **A translator can be configured per organisation, and each person has a spoken language. Nothing uses either yet.**
  A translator is a WebSocket service the media engine will dial with both parties of a connected call. An organisation
  sets one at `/translator` (address, secret, sample rate of 8, 16, 24 or 48 kHz, default 16 kHz); the address is held to
  the transcriber's rule (`wss://`, or `ws://` to a loopback address written out), and the secret is sealed and never
  read back. The operator may provide one for every organisation at `/operator/translator` (also for a token with the
  `voice-bot:write` scope, and in the OpenAPI document), and may turn off organisations adding their own: an
  organisation's save is then a 409 `translators_provided_by_deployment`, and the row it already has is kept but ignored.
  Resolution is the organisation's own, else the operator's, else none. A user's `spoken_language` (a BCP 47 tag such as
  `en`, `zh-Hant`, `en-GB` or `es-419`, normalised in case, migration 0116) is set by the user at
  `/session/spoken-language` or by an administrator at `/users/{id}/spoken-language`, and is separate from the console
  language. The console gains a Translator page beside Transcription, an operator Translator page beside the voice bot,
  and the field on the You and Users pages. No flow step starts a translator and no call is translated.
- **Release images for amd64 and arm64 on ghcr.io.** A `v*` tag builds each platform natively, publishes
  `ghcr.io/siphon-project/siphon-pbx` as `X.Y.Z`, `X.Y`, `X` and `latest`, and creates a GitHub release whose
  notes are the version's CHANGELOG section; the tag must equal the workspace version. The compose files now
  default to that image and only pull it (`SIPHON_PBX_IMAGE` names another); `docker-compose.build.yml` and the
  telephony and TLS build layers build it from the checkout as `siphon-pbx:local`. The end-to-end runs and the
  remote deploy script still use the image built from the checkout and never pull the published one.
- **`SIPHON_PBX_SIP_DIGEST_ALGORITHMS` chooses the digest challenges a REGISTER gets.** A comma-separated list of `MD5`
  and `SHA-256`, most preferred first, default `MD5,SHA-256` as before, rendered as siphon-sip's `auth.algorithms`.
  Some softphones never answer a 401 that carries two challenges and register when only `MD5` is offered. An empty
  list, an unknown name or a duplicate stops init-telephony naming the variable. siphon-sip applies it on a restart,
  which apply-telephony does. The compose job checks the default's two challenges and, with `MD5`, exactly one and a
  registration.
- **The telephony stack runs siphon-rtp 0.30.0 (was 0.23.0), pinned by digest, and siphon-control-client 0.15.0.**
  The engine now reports a key a caller presses on a bot's leg to the bot as a `dtmf` text message, once per press.
  The spoken-menu e2e step has a call that presses "1" mid-conversation: the stub bot is told exactly that digit, the
  same call with no press tells it none, and the flow still leaves by the port the bot reports. The control client
  gains the split stream mode, which nothing uses yet.
- **A browser can call and be called, over WebRTC on its own leg and plain media on the other.** A caller or
  a rung extension whose contact is a WebSocket one (`transport=ws`/`wss`) gets ICE-lite, DTLS-SRTP over
  `UDP/TLS/RTP/SAVPF`, multiplexed RTCP and Opus toward it; the leg across from it keeps what its own party
  takes (a desk phone's SDES-SRTP, a carrier's RTP) with G.722, PCMA and PCMU only, so siphon-rtp terminates
  the DTLS and transcodes. Ten new media profiles are rendered (`browser_anchor`, `browser_to_phone`,
  `browser_to_trunk`, `browser_to_trunk_srtp`, `browser_to_browser`, `to_browser`, `phone_to_browser` and
  three `browser_voice_bot*`, with `browser_to_teams` on a Teams SBC), so a browser also reaches prompts, voicemail
  and a voice bot, a trunk, a transfer and a pickup. A browser's registration over WSS accepts the extension's
  password, as a desk phone's does. **Not yet:** an extension with a browser and a desk phone registered
  together is rung as a phone, so its browser is offered what the phone is and does not ring (siphon-sip
  applies one media profile to all of an address-of-record's contacts); and a browser registered on another
  node is rung through that node as a phone is. The new browser phone job (`deploy/e2e/browser.sh`) drives
  headless Chromium running the pinned JsSIP, no browser driver, and asserts on the SDP the browser negotiated, the
  statistics it keeps, what a desk phone, a SIP caller and a voice bot each heard, and what Wireshark reads out
  of a capture taken in the stack: the DTLS handshake, the ICE checks and the RTP of each leg.
- **JsSIP 3.13.9, exactly pinned, in the web packages.** Installed everywhere with `npm ci --ignore-scripts`; its
  `debug` and `events` dependencies are replaced by files of our own (`web/shims`), so `sdp-transform` is the one
  package it adds to a bundle. `docs/supply-chain.md` has the publisher, owners and tree.
- **SIP over WebSocket reaches siphon-sip through the TLS proxy.** A browser can open `wss://<organisation hostname>/sip`
  (subprotocol `sip`, RFC 7118) on 443: the proxy sends an upgrade on that path to a new siphon-sip `listen.ws` listener
  (`SIPHON_PBX_SIP_WS_LISTEN`, default `0.0.0.0:5080`, loopback on the host namespace, published by no layer), behind a
  PROXY protocol v2 header taken from the proxy's networks alone, so a browser's registration carries its own address.
  Every other request on that path is siphon-pbx's as before. `stream_close_delay 5m` keeps a connection open through
  the reload each saved address rule causes. The TLS-proxy job registers two browsers from two addresses through it
  and checks each binding's address and `ws` transport, a wrong password and a plain `GET /sip`. No call is placed over
  it yet.
- **A node killed without a shutdown no longer leaves its trunk registered at the carrier.** The telephony stack runs
  siphon-sip 1.18.0 (was 1.17.0), pinned by digest. With the registrar in Valkey the rendered `registrant.http` block
  gains `lookup_url: <internal url>/internal/registrants/lookup?aor={aor}`, so the restarted siphon-sip can answer a
  carrier's digest challenge to the `Expires: 0` it sends for a binding no live entry owns (a trunk whose lease moved
  to another node). Without the store nothing is recorded and no lookup is rendered. The binding records keep
  siphon-sip's default prefix, shared by the nodes, because its check for another node's registration of the same
  contact reads every node's records. The two-nodes-on-Valkey job kills a node's siphon-sip and asserts the
  de-REGISTER, its challenge answered and the 200.
- **JSON logs and call detail records for a log shipper.** `SIPHON_PBX_LOG_FORMAT=json` makes siphon-pbx write one
  JSON object per line (timestamp, level, target, fields, spans, no colour codes) and renders `log.format: json`
  into siphon-sip's configuration; the console's log view is unchanged. Unset or `pretty` is what every release
  wrote, and any other value stops the start. siphon-rtp has no JSON option yet and stays text. The new
  `docker-compose.cdr.yml` layer has siphon-sip write a JSON-lines call detail record per call to
  `SIPHON_PBX_CDR_DIR` (rotated at `SIPHON_PBX_CDR_ROTATE_SIZE_MB`) and optionally POST each to
  `SIPHON_PBX_CDR_HTTP_URL` with a bearer token read from `SIPHON_PBX_CDR_HTTP_TOKEN_FILE`. A record's `call_id` is the
  SIP Call-ID the call history keeps, which is the join. Needs tracing-subscriber's `json` feature, which adds
  `tracing-serde`.
- **A compose layer for an external Postgres.** `deploy/docker-compose.external-database.yml` (with a telephony
  and a TLS half) runs a node against a database it does not host: `postgres` is behind a profile nothing
  activates, no service depends on it, and `SIPHON_PBX_DATABASE_URL` (and, with telephony,
  `SIPHON_PBX_SIP_CREDENTIALS_DATABASE`) must be set rather than defaulting to the compose service. Every
  layer combination is rendered and checked in CI.
- **The operator console can pick, clear and apply the default-flow template.** The operator's Voice bot page has a
  Default-flow template section: it shows the current template (source organisation and flow, version, short digest,
  who set it and when) or that none is set, lets the operator choose an organisation and use the flow that takes its
  catch-all as the template, and clears it after a confirmation. A `422 template_refused` is listed reason by reason
  with the block each is about, and `no_deployment_voice_bot` says to set the bot first. An organisation's page has a
  Replace default flow with template button behind a confirmation (new published version, name and number claims
  kept, previous version kept, draft edits discarded), disabled with a reason while no template is set.
- **`GET /internal/registrants/lookup?aor=<aor>` answers one registrant by its address-of-record.** For siphon-sip's
  registrant source (`lookup_url`): with a persistent registrar it de-registers, at startup, registrations it holds
  but no longer serves, and needs that trunk's credential. The body is one row in the list's own shape, matched on
  the AoR the list derives (`sip:username@host`, exact), whichever node owns the trunk and whether or not it is
  still set to register (`enabled: false` then). Same bearer token as the list; `400` without an `aor`, `404` for
  no trunk, `503` without the master key. Not held back until the node's first ownership beat. A shared AoR
  answers the trunk set to register, then the first by organisation and name.
- **The operator can make an organisation's flow the default-flow template.** `PUT
  /operator/voice-bot/default-flow-template {organisation_id, flow_id}` takes a snapshot of that flow's live version
  (`GET` reads it, `DELETE` clears it; `voice-bot:write`) and, while it is set, every default flow is a copy of it
  instead of the built-in one: a new organisation's, `POST /operator/organisations/{id}/default-flow`, and the
  update that brings organisations up to the current default, recorded as version `template/<sha256>` so changing
  the template puts organisations made from the old one behind. A flow is accepted only if it means the same in
  every organisation: the catch-all as its only entry, no bot named on a voice block (each organisation then
  reaches the operator's bot, or its own once it adds one), only the operator's announcement endpoint, only the
  organisation's copy of the operator's recording notice as a prompt, nothing else of one organisation's (extension,
  mailbox, schedule, toggle, queue, trunk, flow, transfer destination), and no source organisation name in what a
  bot is told: `{organisation}` stands for it, and each organisation's copy has its own name and its own copy of the
  notice. A refusal is `422 template_refused` with every reason, each with a machine code and the block.
  `POST /operator/organisations/{id}/default-flow/replace {confirm: true}` (`flows:write`) publishes the template as
  a new version of the flow that holds the organisation's catch-all (so it can be rolled back), for organisations
  with no provenance that the update never touches; the flow keeps its name and the numbers it claimed, and its
  unpublished draft edits are discarded. Removing the operator's announcement endpoint is refused while the template
  names it, and removing the recording notice is refused (409 `notice_used_by_default_flow_template`) while it plays
  the notice. Migration 0115.

- **A voice bot on a call placed through the API can transfer it and place a call back.** Once the called party
  answers, the call is served by the same actor and executor as a call that rang in, so the bot's transfer by name
  (cold, warm, REFER) and its `originate` work exactly as they do in a flow, against every destination the
  organisation lists, with the same limits, the same rows in the call's record (the outcome, the transfer on its
  path, the extension's leg, the bot's report) and in the audit log. Before this they were refused
  `not_yet_supported_on_placed_calls`, which is no longer answered. A conversation that runs to the longest a
  bot may hold a call is now recorded as the bot's failure. No migration.

- **A voice bot can place a call back while it holds a call.** `POST /voice/sessions/{token}/originate
  {destination | number, instructions}` (the bot's secret, like a report) asks the PBX to call a destination or
  a number; it is allowed exactly as a transfer is, for the mode `cold`, and a number needs the organisation's
  "any number" setting and its outbound flow. The call is placed with the same limits as `POST /api/v1/calls`,
  served by the same bot with the instructions given, and answered `202 {placed}`, `403`, `429` or `422`. The
  call it was asked from is untouched. The new call's record names the call that asked, and the bot's request
  is audited either way. No migration.

- **New organisations can start with a recording notice and a record step.** With the new operator setting
  `record_new_organisations` on (off by default), the flow a new organisation starts with plays the operator's
  notice, records the call and then hands it to the voice bot; a call that cannot be recorded is still served.
  The notice is one WAV file the operator uploads on the Voice bot page (or names as `recording_notice_file` in
  `voice-bot.yaml`), checked as a prompt is and copied into each new organisation as a prompt of its own. The
  setting cannot be on without a notice and the notice cannot be removed while it is on. Organisations that
  already exist are not touched. Migration 0113 (expanding) adds the columns.

- **The operator can bring organisations up to the current default flow.** `POST /api/v1/operator/voice-bot/default-flow`
  (`voice-bot:write`, or the console's button with a preview and a confirm step) updates only the organisations whose
  default flow is still exactly what was provisioned, as a new published version each so the previous one can be made
  live again, and copies the recording notice into an organisation that has none when recording is on. An organisation
  whose flow was edited, is no longer the live one, or was provisioned before this was recorded is listed and left
  alone. `dry_run` lists without writing. Nothing runs it but that request: not a deploy, a start or `voice-bot apply`.
  Each default flow now records which default produced it and the hash of what was published. Migration 0114
  (expanding) adds two columns to `flows`.

- **`POST /api/v1/calls` is in the OpenAPI document.** The document now also describes placing a call with an
  organisation API token (`calls:originate`): the body, every status the route answers and its error codes, under
  a second `apiToken` security scheme. Tests hold it to the route table, to the request type and to real answers.
- **An OpenAPI 3.1 document for the operator API.** `GET /api/v1/openapi.json` describes every route an operator
  token can reach (67 operations): parameters, request and response bodies, the error envelope and the scope each
  route needs. It needs no token, so an integrator can read it before it has one. Tests hold it to the route
  table, to the types the handlers read and to real answers.
- **The operator sees what each organisation stores.** A Storage page in the console shows bytes, items and the
  oldest item per organisation and per kind (recorded audio, voicemail, transcripts, call history, audit log, SIP
  traces), with the deployment's totals and what each kind is kept for beside it, and says when the oldest item is
  already past its window. It reads the leader's last measurement, taken after each retention sweep, so it costs
  nothing on a large database (`GET /operator/storage`, `organisations:read`). Metrics:
  `siphon_pbx_stored_bytes{kind,organisation}` (leader only; SIP traces and system audit rows are
  `organisation="deployment"`) and `siphon_pbx_retention_deleted_total{kind}`. Migration 0112 (expanding) adds
  `storage_measurements`.
- **Retention now covers voicemail.** The operator can set a window for heard and for unheard messages (an
  organisation its own, where allowed) and a most-messages-per-mailbox cap. A heard message ages from when it was
  first heard, one heard before this release from its arrival, an unheard one from its arrival. Over the cap the
  oldest heard messages go; an unheard message is never deleted for it. A message that came in on a call under legal
  hold is kept, and so is every message of a held organisation. A mailbox that loses messages tells its extension's
  phone, so the waiting light follows, and each message in the Mailboxes page says when it expires. Migration 0111
  (expanding) adds `voicemail_messages.heard_at`.
- **Retention now covers call history, transcripts and the audit log.** The operator can set a window for each (and an
  organisation its own, where allowed); the sweep deletes calls with their legs, transcripts and finished uploads,
  transcripts alone, and audit rows, never a held call or organisation, never a call still holding recorded audio or a
  queued upload (the next sweep takes it). Rows of no organisation follow the deployment default. A call shows
  whether it is under legal hold and who placed it, and an organisation administrator can hold or lift its own hold
  on the Calls page; the operator's hold cannot be lifted there. Migration 0110 adds an audit log index.
- **The operator bounds how long data is kept, and can put an organisation under legal hold.** A policy per kind
  gives a default and the range an organisation may choose within (recorded audio, SIP traces and finished
  recording uploads in this release; the other kinds are refused until their sweeps exist, so nothing is accepted
  that nothing enforces). With no policy everything is kept exactly as before. The operator sets it at the
  console (Retention), with `siphon-pbx retention apply <dir> --as <operator> [--check]` (the whole policy from
  `retention.yaml`), or an organisation's own value with an `organisations:write` token; an organisation
  chooses its own only where the operator allows, inside the range. SIP traces also take a size limit: the
  oldest whole day goes while they exceed it, never today. A legal hold keeps everything of an organisation (the
  operator's, at the console), and an organisation can hold a single call, which keeps its recording; it cannot
  lift a hold the operator placed. The sweep now works per organisation in small batches, and removes abandoned
  engine files of both kinds (`.opus` as well as `.wav`). Migration 0109 (expanding); policy and hold writes are
  409 while a node running an older schema is live.

- **Registrations are read again the moment the control connection is back.** The control client now
  announces a reconnect (siphon-control-client 0.14.0, siphon-sip 1.17.0), before any event of the new
  connection. Events pushed while it was away are never replayed, so a phone that registered or dropped in that
  window was only noticed at the next event or the five-minute re-read. The registration task now reads every
  registration again on the announcement, through the same read a skipped event number triggers; the
  five-minute read stays as a backstop. The cluster end-to-end test no longer waits for the reconnect before
  registering a phone on a restarted siphon-sip.

- **A signed-in person can link their account to the organisation's identity provider, and people can be
  renamed.** A person whose provider address differs from their account's was given a second account with the
  same name on their first provider sign-in. The You page now links the signed-in account through the same
  ceremony as a sign-in, bound to the user who started it. The provider's redirect carries no `SameSite=Strict`
  cookie, so the callback only verifies the ID token and parks the result, and a same-site request of the
  starting user completes it; anybody else finds nothing and uses nothing up. An identity already linked to
  another account is refused, saying so. Unlinking (by the person or an administrator) is refused when it
  would leave no sign-in method the organisation allows. Administrators rename anybody and each person renames
  themselves (1 to 80 characters, audited), and the extension "Held by" picker and the group member lists show
  the address beside the name. Migration 0101 (expanding).
- **Recordings are granted separately from the call log.** The `calls` permission section used to widen both the
  call log and every recording to a member. It now covers the call log, path traces and transcripts, and a new
  `recordings` section covers listing, playing, downloading and deleting recordings. A transcript lives with
  its call (it is read at `/calls/{id}/transcript` and exists without a recording), so it stays with `calls`.
  Migration 0102 gives every group that held `calls` the new section, so nobody loses access; it is
  contracting (`compatible_from` 102). A member's own calls and recordings are unchanged.
- **The organisation has a list of the numbers it owns, and a trunk can present one.** Trunks has a Numbers
  card (add a number or a block, give it a trunk, remove it) and each trunk a "Number to present". A flow
  dialling out with "the trunk's own number" now shows that number in the From and the P-Asserted-Identity
  instead of leaving it to the carrier; a trunk with none behaves as before. A flow may claim only numbers in the
  list, an extension's caller ID is chosen from it (a number used only for calls out no longer needs a flow
  behind it), and the designer's fixed caller ID picks from it. Existing flow claims become the list when the
  update runs, given to the organisation's only trunk when it has exactly one. API: `/trunks/numbers` and
  `PUT /trunks/{id}/presented-number`.
- **An organisation sees its live calls and can end one.** A Live now tab beside the call log lists the calls
  that are up (caller, dialled number, flow and version, block, who it is ringing or connected to, direction,
  age) from the call actors themselves, across every node, and an End call button (with a confirmation) hangs
  the call up through the call's own actor: every leg gets a BYE with a `Reason`, the call's path ends with
  `ended by <name>`, and the audit log records it. A member sees and ends only calls on their own extensions.
  `GET /api/v1/calls/live` and `POST /api/v1/calls/live/{id}/hang-up`; the nodes ask each other over the cluster
  network under a signed request (`X-Siphon-Cluster-Request`).
- **A remote announcement endpoint may answer Ogg Opus as well as a WAV.** The format is read from the bytes,
  not the `Content-Type`; an Ogg Opus stream (mono or stereo, any source rate) is decoded in the controller to the
  48 kHz mono WAV the media engine plays, with pre-skip and end trimming honoured, under the same size limit as a
  prompt. Ogg Vorbis, a corrupt or truncated file and an over-long stream take the block's unavailable port with
  the reason logged. The endpoint's Test decodes the same way. Adds siphon-rtp's codec crate (git tag, no default
  features) as the decoder; the control plane is still siphon-sip's only interface.
- **An operator token leads an organisation's numbers to its flows and gives it the default flow.** New operator
  token scopes `numbers:read`, `numbers:write` and `flows:write`, and routes under
  `/operator/organisations/{id}`: `GET .../numbers` (every number, block and catch-all of the live flows and the
  flow each leads to), `PUT`/`DELETE .../numbers/{number}` and `.../number-ranges/{from}-{to}`, and `POST
  .../default-flow`. Attaching a number is a new published version of the named flow (or of the organisation's
  `Every call to the voice bot` with `{"flow": "default"}`), made from its live version in one transaction
  through the publish an administrator uses, so the number's rules and their 409s are the publish's own: 201 when
  a version was made, 200 and no version when the live version already names the number, 409 `draft_pending`
  when the flow has unpublished changes, so nobody's edit is published or overwritten, and 422 for a flow that is
  not inbound or has not exactly one inbound block. A flow may claim only numbers its organisation owns, so a
  number is owned first with `POST .../owned-numbers` (`GET` with `numbers:read`, `DELETE .../owned-numbers/{id}`
  with `numbers:write`: the administrator's own numbers, by the same functions) and attached second; attaching one
  it does not own is the publish's own 422. Detaching answers 404 for what is not attached. The default
  flow needs a deployment voice bot, and not the setting for new organisations: 201, 409 `flow_exists` with the
  flow's id when the organisation has one, 409 `no_deployment_voice_bot`, 409 when another flow holds its
  catch-all. Every write is in the organisation's audit log as the operator with the token's name. The contract
  is in `docs/integrator-api.md`.

- **An operator token provisions an organisation's extensions and their SIP credentials.** New operator token
  scopes `extensions:read`, `extensions:write` and `extensions:credentials`, and routes under
  `/operator/organisations/{id}/extensions`: list, read, `PUT .../extensions/{number}` (creates with 201,
  renames with 200, idempotent by the number, and two requests at once leave one extension), delete, and the
  registration, outbound caller id, outbound flow and mailbox of one. `voicemail` takes effect at creation: a
  different value on an extension that exists is 422 and says to use the mailbox route. `POST .../credential`
  issues or rotates the SIP credential (201, `no-store`, the password in that answer only) and `DELETE` revokes
  it; they need `extensions:credentials`, which `extensions:write` does not include, and issuing or revoking now
  takes the secret authority in the write, so a console session or a token without the scope is refused.
  Every write is in the organisation's audit log as the operator with the token's name. The contract is in
  `docs/integrator-api.md`. The promise that no token reaches an organisation's secrets unless it carries a
  secret scope now names `extensions:credentials` beside `trunks:secrets`.

- **An operator token provisions an organisation's trunks.** New operator token scopes `trunks:read`,
  `trunks:write` and `trunks:secrets`, and routes under `/operator/organisations/{id}/trunks`: list, read, `PUT
  .../trunks/by-name/{name}` (creates with 201, changes with 200, idempotent by the trunk's name, and two
  requests at once leave one trunk) and delete. Without `trunks:secrets` a token cannot set or clear a
  trunk's password or move a trunk that holds one to another host, port or transport, which would send the
  stored password there: 403 `missing_scope`, recorded against the token; a console view stays refused as
  before. Every write is in the organisation's audit log as the operator with the token's name. The contract
  is in `docs/integrator-api.md`. The promise that no token reaches an organisation's secrets is now "never,
  unless the token carries a secret scope" (SECURITY.md, the architecture notes, the token page). Migration
  104 widens the scopes a token may hold, to those the later extension and number routes will take too; it is
  contracting, since the release before reads a token's scopes into a closed set.
- **siphon-sip's registrar can live in a Redis or Valkey outside the node.** Set `SIPHON_PBX_REDIS_URL`
  (`redis://`, `rediss://`, `redis+sentinel://` or `rediss+sentinel://`). The password, the Sentinels' password and
  a private CA come from files (`SIPHON_PBX_REDIS_PASSWORD_FILE`, `SIPHON_PBX_REDIS_SENTINEL_PASSWORD_FILE`,
  `SIPHON_PBX_REDIS_CA_FILE`; compose layer `docker-compose.redis.yml`), and a URL carrying a secret is refused.
  - Each node keeps its own keys, so a restarted node, or a replacement with the same `SIPHON_PBX_NODE_ID`, comes
    back with the phones it held.
  - Several nodes on one server never see each other's phones; a call for a phone on another node still goes
    through that node.
  - Unset renders exactly what it did before.
  - A phone registered over TCP or TLS still has to register again after a restart.
- **siphon-pbx records the calls another PBX sends it (SIPREC, RFC 7866).** A recording session sent to an
  organisation's SIP domain, from a network it lists and with SIPREC switched on, is recorded as one stereo Ogg Opus
  file and kept as a call: listed in the history as recorded from another PBX with its participants, playable, and
  sent to the organisation's receiver like any recorded call, with `source: "siprec"` and the participants and
  their side of the recording added to the upload's metadata. Migration 0108 (expanding). Anything else is refused 404 or 403 before it is
  answered. A session survives a restart of siphon-pbx, and an abandoned session's files are swept after a day.
  Needs a siphon-sip with `srs.backend: none`; the stack mounts the recordings volume into siphon-sip read-only.

- **Which organisations take SIPREC recording sessions, and from where.** Each organisation has a switch and a list of
  networks a recording client may send from (`/api/v1/siprec`; the operator at
  `/api/v1/operator/organisations/{id}/siprec`, with `organisations:read` / `organisations:write` tokens too). A
  session is attributed by its Request-URI host, the organisation's SIP domain, and refused 404 for a domain nobody
  has and 403 when the organisation is disabled, has SIPREC off, or the source is in no listed network. **An empty
  list refuses every session.** Organisations may change their own only while the operator allows it
  (`/api/v1/operator/siprec`, off by default). The operator sets it on an organisation's page, and the
  organisation sees it on its Recording delivery page. Migration 0107 (expanding).

- **The deployment announcement endpoint in the operator console and the designer.** The operator console has an
  Announcement endpoint page (name, address, optional signing secret shown once, a new secret, what it is told,
  the switch for organisations adding their own, and removal that says why it is refused). An organisation's
  Announcement endpoints page shows it read only with a Test and holds Add back while the switch is off, and a
  Remote announcement block can pick it in the designer, labelled as the operator's, even with no endpoint of the
  organisation's own.

- **The deployment announcement endpoint can be applied from a file.** `siphon-pbx announcement-endpoint apply <dir>
  --as <operator> [--check]` (compose: `announcement-endpoint-apply`, profile `announcement-endpoint`) reads
  `announcement-endpoint.yaml` (`name`, `url`, `signing_secret_file`, optional `context` and
  `organisations_may_add_endpoints`) and the secret file it names, checks the address against the
  `remote_announcements` policy, and writes it as the console does. Idempotent, and `--check` writes nothing.

- **The operator can provide one announcement endpoint for every organisation.** Set at
  `/api/v1/operator/announcement-endpoint` (name, https address, signing secret made once or supplied, how much
  of a call it is told, and whether organisations may add endpoints of their own), it is admitted in every
  organisation's flows beside their own, and an organisation sees its id and name at
  `/api/v1/provided-announcement-endpoint`. Every endpoint address is now checked against the
  `remote_announcements` policy when it is saved, and that policy can be set with
  `SIPHON_PBX_REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS` and `SIPHON_PBX_REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE`.

- **A short number nobody owns is a wrong extension, not a call out.** A desk phone that dials a number the
  length of an extension (say 250, when only 205 exists) is now refused with a Not Found instead of falling
  through to the organisation's outbound flow and reaching a trunk. The dialling plan has a new "Longest
  extension number" setting (2 to 6 digits, 6 for plans that already exist): numbers up to that length are
  extensions, longer ones are numbers to dial, so an organisation with three-digit extensions can still reach
  national short codes. The setting cannot be shorter than an extension the organisation already has.
  Emergency numbers still go out.

- **A trunk can carry extension numbers to another phone system.** A new "Carries extension numbers" switch on
  a trunk (not on one that only takes calls) lets numbers shaped like extensions that no extension here
  answers go out over it, for tenants linking two systems. While any trunk of the organisation has it on, a
  desk phone's unclaimed short number reaches the outbound flow instead of being refused; the flow then sends
  it only over trunks that carry extensions, and takes its "no route" port when it names none. Creating an
  extension longer than the dialling plan's longest extension number is now refused, naming the limit.

- **A desk phone switches its own do-not-disturb and forwarding with feature codes.** Claim a code in the
  console (Feature codes, with suggestions for `*72`/`*73` forward and cancel every call, `*90`/`*91` busy,
  `*92`/`*93` no answer and `*78`/`*79` do-not-disturb on and off) or through the API with the actions
  `set_do_not_disturb` (`state`), `forward` (`when`) and `cancel_forward` (`when`, or `all`). A forward code takes
  its target from the digits dialled after it: `*72201` forwards to extension 201, and a number outside is
  dialled the way the phone dials it, read with the organisation's dialling plan and stored in international
  form. The codes change the extension of the phone that dialled and no other's, are refused for anything but one
  of the organisation's registered phones, and go through the same checks as the console (an emergency number,
  the extension itself or an extension that does not exist is refused, and the caller hears nothing of the
  confirmation). Each may play a confirmation. A new Set call handling block does the same from a flow. Needs
  migration 0097, after which an older release cannot list the organisation's feature codes.
- **An extension can be put on do-not-disturb and can forward its calls.** In the extension's details, under
  "Calls in" (or `PUT /api/v1/extensions/{number}/do-not-disturb`, `{"on": true}`, and
  `PUT /api/v1/extensions/{number}/forwarding`, `{"always", "busy", "no_answer", "no_answer_seconds"}`), and by
  the member who holds the extension on the You page. Do-not-disturb means its phone is not rung: a call
  placed to it takes the flow's `unavailable` route, which for a direct dial is its own mailbox, and it reads as
  unavailable to a status block, a queue and a ring group. A forward goes to another extension of the
  organisation or to a number outside written with a `+`: every call (the phone is not rung), a call that finds
  the phone busy, and a call it rang for the extension's own ring time (5 to 120 seconds, 20 by default, which
  governs over the ring block's own) without an answer or could not ring at all. A forwarded extension rings
  with its own do-not-disturb and forwards applying, cut after 5 forwards so a ring of them cannot loop; a
  forward to a number goes out through the organisation's outbound trunks with the same `Diversion` and
  `History-Info` a Divert block sends, naming the forwarding extension and the reason. Forwards apply to a call
  placed to the extension itself, a direct dial or a Ring extension block, and **not** to a member of a ring
  group or queue, which a call reaches as part of the group; do-not-disturb does take a member out of both.
  A forward to an emergency number, to the extension itself or to an extension that does not exist is refused,
  and an extension another one forwards to cannot be deleted. A member lists, and sets this on, only the
  extensions they hold.

- **Registration can be switched off for an extension.** A switch in the extension's details (or
  `PUT /api/v1/extensions/{number}/registration`, `{"allowed": false}`) for a desk phone that is retired, an
  account that is suspended, or an extension that exists only as a forward target. Off, the phone's REGISTER is
  refused, the bindings its siphon-sip holds are dropped on every node so it stops receiving calls at once, and
  nothing is rung or accepted for it; a flow can still name the extension, where it reads as unavailable. The
  password is kept, so switching it back on registers the phone with the one it has. The extension list marks
  an extension whose registration is off.

- **An extension can run its own outbound flow.** Chosen in the extension's details (or
  `PUT /api/v1/extensions/{number}/outbound-flow`) from the organisation's outbound flows, in place of the
  organisation's own: a flow that sends international numbers to a Reject block keeps that extension from
  calling abroad, with no second set of rules. It applies to the extension's phone, its Teams user, its IMS
  line, a call placed for it through the API and a transfer to an outside number it asks for. A flow never
  published refuses the extension's calls rather than falling back to the organisation's, and deleting the
  flow returns the extension to the organisation's. Emergency numbers always take the organisation's flow.

- **An extension can have an outbound caller ID.** One of the organisation's own numbers, set in the
  extension's details (or `PUT /api/v1/extensions/{number}/outbound-caller-id`) and refused unless a live flow
  claims it. A dial-out block that shows "whoever is calling" now presents it for a call from that extension,
  and the trunk's own number when the extension has none, where it used to present the bare extension a carrier
  cannot place. The dial-out and divert blocks' fixed caller ID is a picker over the organisation's numbers.

- **A flow can hand the call to another flow: the Go to flow block.** The other flow, the one live when the call
  reaches the block, carries on from its entry with the call's variables, which lets an administrator split a big
  flow (languages, departments) into smaller ones. It leaves only by `unavailable`, for a flow that was deleted,
  has no live version or goes the other way. Both flows must go the same way, a flow cannot name itself, and a
  call is cut after 16 hand-overs so two flows cannot pass it back and forth. An inbound flow that claims no
  number now publishes with a warning instead of an error, since this block is how a call reaches it. A flow
  another flow hands calls to cannot be deleted. The call's record names every flow it was handed to and the
  call log draws the path across them; the simulator, the planning copilot and `list_directory` know the
  organisation's flows. In the designer the block's inspector picks the flow by name from the organisation's other
  flows that go the same way (one with no live version is marked, one that is gone says so), the card shows the
  name, and the inspector opens the flow after saving this one. A simulated call lights up only the blocks of the
  flow being edited and marks the Go to flow block with where it carried on.

- **An organisation's people can sign in through its own identity provider (OpenID Connect).** An administrator
  configures one provider (`/api/v1/identity-provider`, administrators only, audited) with its issuer, client and
  a write-only client secret, and chooses which ways in the organisation allows: passwords and passkeys only,
  the provider only, or all. Signing in is the authorization code flow with PKCE and a nonce; the ID token is
  checked (RS256 or ES256, issuer, audience, expiry, nonce) and a person is found by their subject, linked by a
  verified e-mail address, or created as a member when the organisation allows it. The provider's groups map to
  permission groups and to the administrator role on every sign-in, taking back only what a provider gave and
  never touching what an administrator set by hand or the last administrator. An identity-provider sign-in does
  not ask for the authenticator-app code. With the provider only, the password and passkey routes answer 403
  `sign_in_method_not_allowed`. Where a provider may be is the operator's setting
  (`identity_providers.allow_private_networks`, `trust_anchors_file`; public addresses only by default). No new
  crates. The console follows the API: the sign-in page offers the provider (and hides the password and
  passkey where it is the only way in, with a sentence for each refusal the provider's return can carry),
  Settings has an Identity provider card (redirect addresses to copy, write-only secret, ways in with a
  lock-out warning, group mappings; a refused save shows the server's reason), and Users marks who is linked
  to the provider and which administrator role and permission groups it gave.
  - **An operator can undo a lock-out.** An organisation that allows its provider only has no way in while the
    provider is down. The operator's organisation page, `POST /api/v1/operator/organisations/{id}/sign-in-methods/reset`
    and `siphon-pbx reset-sign-in-methods --organisation <hostname> --as <operator email>` set it back to all
    ways in, change nothing else (the secret and mappings are untouched) and are audited as the operator.
  - **Migration 0099 is CONTRACTING** (`compatible_from: 99`). An account the provider creates has no
    password, which the release before reads as a `String`, and that release ignores which ways in an
    organisation allows. So a release that needs it cannot be rolled back by swapping the image: rolling back
    below 99 is a dump restore.

- **Permission groups let an administrator hand a member part of the console.** A group names a set of
  sections (flows, schedules, prompts, queues, extensions, mailboxes, calls, feature codes, trunks,
  settings, integrations, data sharing) and has members; a member holds the union of their groups' sections on top of
  their own extensions, voicemail and calls, and an administrator already has all. Users, invitations,
  roles, groups, API tokens, access rules, the audit log and captures cannot be granted, since a grant
  over them would be a way to become an administrator. `mailboxes` and `calls` widen what a member sees
  to every mailbox or call. `/api/v1/permission-groups` manages them (administrators only, audited) and
  `/session` lists the sections the user holds; every handler now names its section in its type, so a new
  one cannot skip the question. Data sharing (AI providers, the transcriber, recording delivery, announcement
  endpoints, voice bots) is its own section, and `flows` also opens a read-only `GET /api/v1/directory` of
  names and ids so the designer works without the lists behind other sections; the flow designer loads it for
  such a member. The console follows the sections: its navigation is one list in which each page names the
  section it needs, so a member sees their own voicemail, calls and recordings plus the pages of the sections
  they hold, and it never calls a route their groups do not grant (settings reads, the live-call status,
  captures and the users list among them). Inside the flow designer a member without the schedules, queues
  or prompts section can pick what exists but not make or change it, with the reason shown. The Users page
  gains a Permission groups card (create, rename, delete, choose sections and members, with what each
  section lets a member do, data sharing decides where caller audio and data go) and each member's groups; a
  member's You page lists what they were granted; and a refusal for want of a section reads "Ask an
  administrator for <section>".

- **Announcement endpoints are managed in the console, and the Remote announcement block picks one.** A new
  Announcement endpoints page (administrators, beside Voice bots) lists, adds, changes and removes endpoints
  and the same "what it is told about a call" setting a voice bot has, shows the
  API's refusal when a flow still names one, and has a Test button that says what played or why not. The
  block's inspector is a picker over the organisation's endpoints instead of a field for an id, and its card
  shows the endpoint's name. The planning copilot is told the endpoints (id and name only) so it can draft a
  flow naming one.

- **A flow can play audio fetched per call: the Remote announcement block.** It asks one of the organisation's
  announcement endpoints for audio when the call reaches it, tells it the call's id and as much of the call as
  the endpoint is set to be told, and plays what comes back. The audio is converted as an uploaded prompt is.
  It leaves by `next` when it played to the end, and by `unavailable` for anything else (endpoint deleted,
  address refused, no answer within 5 seconds, not a playable WAV), which a flow must wire. An endpoint a flow
  names cannot be deleted. The simulator takes a scripted outcome for it, and `list_directory` lists the
  organisation's endpoints.

- **An organisation can keep announcement endpoints.** `/api/v1/announcement-endpoints` stores a name, an
  https address and the signing secret its requests are signed with (see Changed), plus how
  much of the call the endpoint is told (`context`, default `full`). `POST .../{id}/test` asks the endpoint
  once and says whether it answered a WAV that plays. An endpoint on a private network needs the operator to
  set `remote_announcements.allow_private_networks` (and `trust_anchors_file` for a private authority) in the
  YAML configuration.

- **A voice bot has a prepare URL and an instance domain.** Both are optional settings of a bot somebody else
  runs, on an organisation's bots and on the operator's bot (`prepare_url` and `instance_domain` on
  `/api/v1/voice-bots` and `/api/v1/operator/voice-bot`, the Voice bots pages, and `voice-bot.yaml`). The
  prepare URL is where a call's brief is to be sent while the caller is still ringing: `https://`, or plain
  `http://` only to loopback or a private address the operator named, and a bot with no secret only to those.
  The instance domain is a bare DNS suffix, such as `bots.example.com`, under which the bot may ask the media
  connection to go. Left out of a change they keep what they were; an empty string clears them. They are
  read by the Prepare bot block below. An operator acting as an organisation cannot set a prepare URL.
- **A Prepare bot flow block, live.** It keeps the call unanswered and ringing (a bare 180) while a voice bot
  gets ready, then leaves by `ready`, or by `unavailable` if the bot refuses, cannot be reached or is not ready
  within the wait (1 to 60 s). The bot is told about the call by a signed POST to its prepare URL (3 s deadline,
  the signature headers a recording delivery carries) with the call's context at the bot's own level, where it
  reads its brief and where it posts `/voice/sessions/{token}/ready`, optionally naming the instance that is to
  take the media connection (`connect`, which must be under the bot's instance domain). A later Voice bot or
  Spoken menu naming the same bot dials that instance, or the configured address, on the same session token;
  a different bot, a hang-up or the wait running out closes the session and posts `{"event":"cancelled"}`. The
  deployment's own runtime has no prepare step and is ready at once. In the editor, the simulator and
  `simulate_flow` (new `prepare` scenario field) it behaves the same way.

- **Each recorded call is sent to the organisation's receiver.** After a call that recorded something ends and
  its audio is imported, one signed `multipart/form-data` POST carries the call's facts (JSON) and every audio
  part to the receiver the organisation names, or the operator's for every organisation. It has a Bearer token
  the receiver supplied and a separate signing secret siphon-pbx generates and shows once, and goes through an
  outbox: retried with a doubling wait, given up after 8 attempts but kept, listed on the new Recording delivery
  page (organisation and operator) with a Resend button, and counted on `/metrics`. A call that recorded nothing
  sends nothing. `recording-delivery.yaml` sets the operator's receiver from code
  (`siphon-pbx recording-delivery apply`). The receiver contract is in `docs/architecture.md`.

- **A call keeps the facts its recording's receiver needs.** Each call now stores when the caller was
  answered, who ended it (the caller, a bridged party, the voice bot, the PBX or a transfer), the direction of
  the flow it entered, whether the caller withheld their identity, the trunk it came in on, and every voice bot
  it was handed to with its name and what it reported. They are on `GET /calls` and in the call detail, and
  null on a call recorded before they were kept. A bridged call's hang-up is `bridged_party` rather than the
  caller or the callee: siphon-sip reports one `bye` whichever side sent it.

- **A Record step may come before a voice bot, and records the whole conversation.** `Inbound, Record, Voice
  bot, Hang up` now publishes (the validator no longer refuses a bot under a recording; a bot under a
  transcript is still refused, because a tee still refuses a takeover). siphon-rtp 0.15.4 records a call a bot
  has taken over, carrying one recording across the takeover, a re-point and the hand-back, so the bot's
  conversation is one part. A bot that puts the caller through to a phone adds a second part, as a bridge
  always has. This needs siphon-rtp 0.15.4 or later.

- **The Trunks page shows each trunk's health.** The Status column used to show only outbound registration, so
  a trunk that does not register showed a dash. It now adds siphon-sip's own OPTIONS probe result for every
  trunk that places calls: "up", "down, n/3 missed", "host does not resolve" (siphon-sip has no address for it),
  or "unknown" when siphon-sip's admin API cannot be read. `GET /api/v1/trunks/health` answers it as a reading
  for the acting organisation's trunks only, from this node's siphon-sip.

- **A voice bot's audio, setting by setting, under Advanced.** Each bot keeps its `media` preset and can now
  change the media engine's settings on top of it: echo cancellation and its window, tail and residual
  suppressor, noise suppression, the speech detector (on, engine, minimum speech, threshold, hangover),
  barge-in and the wire rate, under the engine's own names. Set as `audio` on `/voice-bots` and
  `/operator/voice-bot`, as `audio:` in `voice-bot.yaml` (`voice-bot: changed (audio)`), and on a new Advanced
  tab of both voice-bot forms, which shows each preset's value greyed beside the field and resets a row or the
  whole tab. The object replaces what is stored; left out keeps it, `{}` clears it. A value the engine would
  not run is refused when saved, `400` with the setting named and what it takes. `GET /voice-bot-audio` lists
  the settings. The hand-over sends only what the bot changes, as siphon-sip's per-call `media_flags` beside
  the preset's profile, so nothing restarts; a bot that changes nothing sends exactly what it sent before.
  The brief tells the bot every setting as it runs. While the operator keeps organisations to its own bot an
  organisation cannot change a bot's audio. A call this PBX places to a bot, and a warm transfer's consult,
  carry them on the originate. **Needs siphon-sip 1.15.4 or later, which takes per-call `media_flags`**: the
  stack now pins siphon-sip 1.15.5 and the control SDK 0.11.0. Migration 0084, expanding
  (`compatible_from: 83`).

- **Every transfer a voice bot asks for is in the organisation's audit log**, a refused one included, with the
  bot as the actor: `actor_kind: voice_bot` and the bot's name (the organisation's own, or the operator's
  deployment bot). One entry per attempt, `transfer.<verdict>` (`completed`, `refused`, `declined`, `busy`,
  `no_answer`, `failed`), its subject naming the destination by name (never where it leads) or the number,
  the mode, the call's SIP Call-ID and the reason. Writing it never holds up or fails the call.
  - **Migration 0083 is CONTRACTING.** The release before it reads the new kind as a corrupt entry and fails
    the whole audit page, so rolling back below 83 needs a dump restore, not an image swap.

- **A voice bot can transfer the caller warm: it consults the destination before connecting them.** Asked
  for with `{"mode": "warm"}` on the same transfer route. The caller is taken off the bot and hears the
  organisation's hold prompt in a loop (a looping play, never siphon-sip's `hold` verb), while the same bot
  calls the destination on a consult session of its own, whose brief says `kind: consult` and carries the
  summary the bot sent and no destinations. That bot reports `accept` or `decline` (new report outcomes,
  taken on a consult only; a consult may not choose or transfer, `403 not_on_a_consult`).
  - Accepted: the music stops and the caller and the destination are joined, both bot streams closed;
    the bot is answered `completed` and the call leaves by `transferred`.
  - Declined, busy, unanswered, hung up, or the consult's bot ending without a verdict: the consult is hung
    up, the music stopped, the caller given back to the bot on the same session, and the bot told
    `declined`, `busy`, `no_answer` or `failed`. A caller who hangs up mid-consult has it hung up too.
  - Bounded by the ring time plus 60 s on one timer; the route now holds a transfer for at most 210 s.
  - The hold prompt is a new organisation setting beside the destinations (`hold_prompt`, migration 0082,
    expanding); unset, the caller waits in silence. A warm transfer to a ring of several extensions is refused
    at the write, since a consult asks one person.
  - The call's path records the consult (answered, accepted) and its leg. Briefs now say `kind` (`call` or
    `consult`) and offer `warm` where a destination lists it. Audit rows for a bot's transfers: see below.

- **A voice bot can transfer the caller, cold or by REFER.** The bot asks over its own session route,
  `POST /voice/sessions/{token}/transfer {destination | number, mode, summary}`, with its own secret, and is
  answered once the transfer is settled: `{outcome: completed | declined | no_answer | busy | refused |
  failed, reason?}`, held for at most 150 s. Anything but `completed` leaves the caller with the bot.
  - Checked against the call's own organisation's destinations, the voice block's subset of them and the mode
    each allows; a number needs "any number", and goes through the organisation's outbound flow and its cap on
    calls this PBX places. Anything else is `403 {reason}` and nothing rings.
  - `cold` rings the destination while the caller stays with the bot, and joins them on the answer (the bot's
    stream closes then). `refer` sends a REFER on the caller's own leg and reads the far side's verdict.
  - A queue destination is refused for now (`queue_not_yet_supported`), as is a transfer from a call placed
    through the API.
  - Voice bot and spoken menu blocks gain a `transferred` port, which ends the flow: it cannot be wired.
  - Every attempt is on the call's path in the call log, refused ones included; the call ends `transferred`.
    No migration.

- **Transfer destinations: where a voice bot may hand a caller on, per organisation.** An administrator lists
  them on the Settings page (or `PUT /api/v1/settings/transfer-destinations`): a name the bot chooses, a
  description it is told, a target (an extension, a number, several extensions rung together, or a queue) and
  the modes it may be reached in (cold, warm, refer). Every target is checked against the organisation's own
  extensions and queues, and an extension or queue a destination leads to cannot be deleted from under it.
  - A bot set to `organisation` or `full` context is told `destinations` (name, description, modes) and
    `any_number` in its brief, still version 1. Never a target, and always the call's own organisation's list,
    so the one operator bot serving every organisation tells each call only its own. `none` is told neither.
  - A voice block may narrow its bot to some of them (`destinations` on `voice_bot` and `voice_menu`); a name
    the organisation does not list is refused at publish, and removing one a flow names is refused.
  - `allow_any_number` is off by default. The operator can forbid it for every organisation from the console's
    Voice bot page (`/api/v1/operator/transfer-policy`); while forbidden an organisation cannot turn it on and
    is told it is off.
  - The operator sets an organisation's list over `/api/v1/operator/organisations/{id}/transfer-destinations`
    with an `organisations:write` token, recorded in the organisation's own audit log.
  - Migration 0081 is expanding (`compatible_from: 79`): an older release tells a bot no destinations.

- **A wildcard certificate keeps organisations' hostnames out of the certificate transparency logs.** The
  console's Security section has a Certificate card: a base you own (`pbx.example.com`), a DNS provider
  (Route 53 or Cloudflare) and its credentials. The TLS proxy then serves `*.<base>` for every name one label
  under the base, issued once by an ACME DNS-01 challenge, so an organisation's hostname there never gets a
  certificate of its own and never appears on crt.sh. The certificate gate refuses such a name too, in case
  the proxy ever asks. A name outside the base, and the base itself, is issued on demand as before.
  - The site shares the on-demand site's handling: address refusals, the rate limit, the proxy to siphon-pbx.
  - Credentials are sealed under the master key, write-only (`/operator/security/certificate`: GET never
    returns one, a PUT that leaves one out keeps it where it still belongs), and checked to be a single token
    of the provider's own form before anything is rendered. Cloudflare's plugin repeats a malformed token in
    its error, so it is never given one, and every proxy refusal is cleaned of the credentials before it is
    logged or answered.
  - The render carries them in the proxy's own file (mode 0640, group 10001, on a volume only Caddy and
    siphon-pbx mount), not in Caddy's environment, so a change applies with no restart. With a wildcard the
    render adds `persist_config off`, so Caddy keeps no second copy in its autosave.
  - Written the same way as the address rules: loaded into Caddy, committed only once Caddy took it.
    `proxy reset` keeps it (it is not an access rule).
  - Route 53 needs an IAM user's access key; the machine's own role is not offered, since it only works when
    the instance allows a second metadata hop, which nothing here can check. A base the console sits one label
    under is refused: the wildcard is not issued on demand, so a failed issuance would lock the console out.
  - Under `SIPHON_PBX_CERTIFICATE_ISSUER=internal` the wildcard is issued by Caddy's own authority and the DNS
    provider is not used. init-proxy and siphon-pbx now read that variable too, and init-proxy reads the
    master key.
  - **Real issuance through Route 53 or Cloudflare is proven only live.** The e2e proves the render, the
    reload, and that a tenant name and a SIP domain under the base are served `*.<base>` while a name outside
    it gets its own, with Caddy's internal issuer in place of DNS-01.
  - Unset, the proxy's configuration is exactly what it was. Migration 0080, expanding.
- **Recordings across calls, in the API and the console.** `GET /api/v1/recordings` lists an organisation's
  recordings newest first, a page at a time on a cursor, filtered by `from`, `to` and `source`, each with its
  call (caller, called number, direction, start and length); `GET /api/v1/recordings/{id}` reads one and
  `/audio` serves its bytes with the content type of its format. A Recordings page in the console lists,
  filters, plays and downloads them and links each to its call. A new token scope, `recordings:read`, lets a
  program list and download them without a session. An operator acting as an organisation sees the
  recordings but not their audio, as before. Migration 0078 gives every recording an id, a source, a format
  and a channel count (expanding); **migration 0079 adds the scope and is contracting**: a release before it
  fails an organisation's token list once a `recordings:read` token exists, so rolling back past it is a
  database restore.
- **The operator can set an organisation's dialling plan.** `GET` and `PUT
  /api/v1/operator/organisations/{id}/dialling-plan`, for an operator session or a token with
  `organisations:read` / `organisations:write`, read and write the plan in exactly the shape and with exactly
  the refusals of the organisation's own route; a plan is still never removed. Recorded in the organisation's
  audit log as the operator, naming the token when one was used. The console's organisation page now edits
  the plan in place. So an organisation created before a plan was required can be given one by a provisioning
  program. When a voice bot's `full` call context is built for an organisation with no plan, a warning naming
  the organisation is logged once per process; the context still leaves the national forms out.
- **Several nodes can share the TLS proxy's certificates through Postgres.** Set
  `SIPHON_PBX_CADDY_STORAGE_DSN` and Caddy keeps its certificates, keys, ACME account and issuance locks in
  that database rather than on its `caddy-data` volume, so a certificate is issued once and served by every
  node behind the same names, and an ACME challenge is answered by whichever node the authority reaches.
  The rendered Caddyfile gains one global option, `storage postgresql { dsn "{env.CADDY_STORAGE_DSN}" }`,
  only when it is set; the connection string reaches Caddy alone, and init-proxy and siphon-pbx see only
  `SIPHON_PBX_CADDY_STORAGE=postgresql`, so the password is never in the render or in Caddy's autosaved
  config. Give Caddy its own role and schema (`search_path=caddy`) and `sslmode=verify-full`. Unset, nothing
  changes.
- **A voice bot's call context says a number at home the domestic way too.** `called` and `caller` in a
  `full` context carry `national` beside `number`: the same number with the organisation's national prefix in
  place of `+` and the country code, so a bot can read a domestic caller their own number back the way they
  say it. Only for an E.164 number in the organisation's own country; absent abroad, for a number that is not
  E.164, without a dialling plan, and for a withheld caller. Additive and optional, so the context stays at
  `version: 1`.
- **The operator can rate-limit every address, enforced by the TLS proxy.** The Addresses card in the
  console's Security section takes a limit of requests per address in a window, and Caddy answers an address
  past it `429` with `Retry-After` on every organisation's site and on the console, before the request
  reaches siphon-pbx. An IPv6 address counts with the rest of its /64. SIP over TLS is not limited. The limit
  sits after the address refusals, so a refused address is still answered `403`. A limit below 100 requests
  in its window, or below 100 a minute, is refused: one load of the console costs about thirty requests and
  the console polls while it is open, so less could lock the operator out of the page that changes it. The
  window is 1 to 3600 seconds. It is saved with the address rules (`rate_limit` on
  `/operator/security/addresses`; a write without it removes it), loaded into Caddy before it is kept,
  rendered by `init-proxy`, and cleared by `siphon-pbx proxy reset`. With no limit the proxy's configuration
  is exactly what it was. Needs caddy-siphon 0.3.0, which the TLS layer now pins. X to Postgres.** A database URL with `sslmode=require` now connects over TLS (rustls, ALPN
  `postgresql`), for the server, init-database and the one-shots alike, and verifies the server's certificate
  against the roots and the host connected to, as libpq's `verify-full` does. The roots are the compiled-in
  web roots, or the PEM file `SIPHON_PBX_DATABASE_CA_FILE` names for a private CA. `channel_binding=require`
  works too: the password exchange becomes SCRAM-SHA-256-PLUS, bound to the certificate's
  `tls-server-end-point` hash (RFC 5929), so a database reached over a network takes
  `?sslmode=require&channel_binding=require`. Every other `sslmode`, the default `prefer` included, connects
  in plaintext and never asks the server for TLS, exactly as before. A CA file that cannot be read, holds no
  certificate, or is set without `sslmode=require` stops startup. No new dependencies: the adapter is our own,
  on the rustls and ring already in the build. Client certificates are not supported.
- **The operator can allow and deny addresses for the whole deployment, enforced by the TLS proxy.** An
  Addresses card in the console's Security section holds deployment-wide allow and deny lists of networks
  (CIDR, or single addresses) and a list for the console alone. Caddy enforces them by the address that
  connects to it: a refused address is answered `403` on every organisation's site and on the console before
  it reaches siphon-pbx, and its SIP over TLS connection on 5061 is closed before the handshake; the console
  list applies at the operator address only. Deny wins; an allow list admits only what it names. Saving
  loads the rules into Caddy at once and keeps them only if Caddy took them, with Caddy's own reason when it
  did not. Rules that would shut out the address you save them from are refused. `init-proxy` now reads the
  stored rules, so it needs the database (the TLS layer gives it the database settings and the operator
  address). `siphon-pbx proxy reset --as <operator>` clears the rules for an operator locked out of the
  console, and a "Reload proxy" button loads what is stored again. `GET`, `PUT`, `DELETE
  /operator/security/addresses` and `POST /operator/security/addresses/apply`, console sessions only.
  `SIPHON_PBX_PROXY_DIR` (set by the TLS layer) is where siphon-pbx finds the proxy. With no rules the
  proxy's configuration is exactly what it was. Migration 0076, expanding.
- **siphon-pbx runs on a highly available or managed Postgres.** `SIPHON_PBX_DATABASE_URL` may name a host
  list with `target_session_attrs=read-write`, and the pool now survives a failover without a restart: a
  statement a standby refuses (SQLSTATE 25006) runs again once on a fresh connection, which finds the
  promoted primary; a read that lost its connection runs again too, a write never does (it may have
  committed); and a transaction begins `READ WRITE`, so a pooled connection to a demoted primary is found
  before any of its writes. A connection that met a failover is never pooled again. The System view shows
  which server siphon-pbx writes to and how many statements it retried. A new one-shot,
  `siphon-pbx init-database`, does the privileged setup with `SIPHON_PBX_DATABASE_ADMIN_URL` (and
  `SIPHON_PBX_DATABASE_ADMIN_PASSWORD_FILE`): the `siphon_sip_auth` and `siphon_sip` roles, the latter's
  password, and the grants siphon-pbx's own role needs to migrate. After it siphon-pbx starts without
  `CREATEROLE`; without it, a role that cannot create roles stops at start with a message naming
  init-database. Compose runs it before siphon-pbx when the `init-database` profile is active. A single box
  is unchanged: siphon-pbx's role there is the superuser and still does it all itself. Every compose
  service that reads the database (init-telephony, init-proxy and the one-shots included) now takes
  `SIPHON_PBX_DATABASE_URL` and `SIPHON_PBX_DATABASE_PASSWORD_FILE` from the environment, defaulting to
  the compose database as before. Migration 0008 now creates `siphon_sip_auth` only when it is missing; a
  database that applied it already is unaffected. No new migration.
- **The operator can allow and deny countries and networks for the whole deployment.** A new Security
  section in the console holds country (ISO 3166 alpha-2) and network (ASN) allow and deny lists, with `UNK`
  for an address the database cannot place. They apply to every organisation's web interface, the console,
  every call that reaches an organisation (`403 Forbidden`, counted as `geo_refused`) and every phone
  registration, ahead of an organisation's own rules. Deny wins; an allow list admits only what it names. The
  databases are GeoLite2 (or GeoIP2) Country and ASN files you download under your own MaxMind licence and
  mount with the new `docker-compose.geoip.yml` layer (`SIPHON_PBX_GEOIP_DIR`); siphon-pbx never downloads
  them, verifies each on load and reloads a file when it changes, keeping the old one when a new one is
  refused. Without them geo is unavailable and a rule is refused. **A rule whose database disappears is
  ignored**, with a warning and a console banner, so a missing file never locks anyone out. Saving rules that
  would refuse your own address is refused; `siphon-pbx geo clear --as <operator>` clears them from the
  server. `GET`, `PUT` and `DELETE /operator/security/geo`, console sessions only. Adds the `maxminddb` crate
  (and `ipnetwork`). Migration 0075, expanding.
- **siphon-pbx renders the TLS proxy's configuration and loads it into the running Caddy.** Caddy no longer
  runs a file from the repository: a new one-shot, `init-proxy`, renders the Caddyfile onto a `proxy` volume
  before Caddy starts, and `docker compose exec siphon-pbx siphon-pbx proxy apply /proxy` loads a fresh render
  with no restart, writing it to the volume only once Caddy has taken it. A render Caddy refuses is reported
  with Caddy's reason and leaves both the running proxy and the file it would restart on as they were.
  Caddy's admin API listens on a unix socket on that volume, which only Caddy and siphon-pbx mount, and on no
  network; the two share it through group 10001, which both containers are given. What is rendered is
  today's configuration plus that admin option, so nothing a deployment serves changes. Deploying it
  recreates Caddy once.
- **A voice bot is served by whichever node it asks.** With several nodes behind one name, a bot's brief
  and report requests may reach a node that does not hold the call's session. A node with
  `SIPHON_PBX_CLUSTER_ADDRESS` now mints session tokens as `<hex>.<node id>`, and a node that misses hands
  the request once, unchanged, to the live member the token names at its cluster address (inside
  `SIPHON_PBX_CLUSTER_NETWORK` only), marking it `x-siphon-pbx-forwarded` so it is never forwarded twice.
  The owning node authenticates it as it always did. Where the HTTP server binds another address, the
  cluster address gets a listener serving the two session routes and nothing else. A single node, and a
  token minted before the upgrade, behave exactly as before. No migration.
- **A voice bot can run its own turns.** Each bot has a `media` setting: `engine_turns` (the default, what
  every bot had: noise suppression, echo cancellation, the engine's speech events and barge-in), `bot_turns`
  (echo cancellation and the 16 kHz wire stay, the suppressor, speech events and barge-in go, for a model
  that detects speech and interruptions itself) or `raw` (only the 16 kHz wire). Set on the Voice bots page,
  the console's Voice bot page, `media` on `/voice-bots` and `/operator/voice-bot`, or `media:` in
  `voice-bot.yaml`; left out it keeps the stored value. Each setting is its own siphon-sip media profile,
  chosen at hand-over, and the bot's brief carries `media` on every call. **The upgrade re-renders
  `siphon.yaml` once**, adding the four new profiles (the two existing ones are unchanged), so siphon-sip
  restarts on that deploy: a media profile is not something its config reload applies. Migration 0074,
  expanding.
- **A call out can leave from the node that registers its trunk.** For a carrier that accepts calls only
  from the address that registered, a registering trunk can be set to `outbound_via_owner` ("Calls out
  leave from the node that registers this trunk" on the Trunks page; off by default). A node that does not
  own the trunk then sends that leg to the owner over the signed cluster hop (`kind=trunk`, which signs the
  number and the caller-ID decision too), and the owner places it through its own siphon-sip, built exactly
  as a call out placed there would be, relaying the carrier's own final response. With no reachable owner
  the trunk is skipped and the hunt moves on. A hop for a trunk the receiving node does not own, or one of
  another organisation, is answered `503` and counted as `cluster_hop_refused`. A transfer out does not use
  it yet (siphon-sip's `accept_refer` takes no Contact host). Migration 0073, expanding.
- **An organisation can say which addresses may use its web interface.** Its administrator adds allow and
  deny rules (a network or one address, with a note) under Settings > Access. A deny rule always wins; once
  there is an allow rule only the allowed networks are served; with no rules everyone is, as before. A
  refused request is answered `403 access_refused`, and the page says the address is not allowed. The rules
  are checked only after a request has resolved to that organisation by its hostname, so they never touch
  another organisation or the console. A change that would refuse the address it is made from is
  refused (`409 access_would_refuse_you`), and an operator can read and clear an organisation's rules from
  its page in the console. An operator acting as the organisation is held to its rules too. On a deployment
  of several nodes, a change reaches the other nodes within five seconds. Migration 0072 (expanding).
- **An organisation's access rules apply to its calls and its phones' registrations too.** A call that
  resolves to an organisation is checked against that organisation's rules by the address it came from, and
  a refused one is answered `403` before anything runs, logged at `info` with the organisation, the address
  and the Call-ID, and counted as `outcome="access_refused"`. Every source is judged, carriers, Microsoft
  Teams and an IMS core included, so denying your carrier (or allowing only your office) stops your inbound
  calls; the Access card says so. A REGISTER whose digest has passed is checked the same way by the
  REGISTER script and refused `403`; if siphon-pbx cannot be asked, the phone registers anyway and the script
  logs a warning. A phone already registered from an address a new rule denies keeps its binding until it
  expires. Only the organisation a call or registration resolved to is ever read, so one organisation's rules
  never refuse another's calls or phones. Behind the TLS proxy the address is the phone's own, from the PROXY
  header.
- **A phone registered on another node rings.** With several nodes on one database, a ring, ring group,
  queue offer or divert that reaches a phone registered on another node sends that leg to the other node's
  siphon-sip with a signed hop header (HMAC-SHA256 under a key derived from the shared master key, 60-second
  window, one use), and that node rings the phone from its own registrar and relays the outcome. A ring group
  with members on both nodes is one parallel dial. A hop is acted on only from `SIPHON_PBX_CLUSTER_NETWORK`
  and from a live member; anything else is dropped and counted (`cluster_hop_refused`). siphon-sip gets an
  extra TCP listener on the cluster address when SIP binds another single address. A transfer asked for by a
  phone rung this way is refused, and a pickup is served only by the node that placed the ring.

- **Password sign-in is throttled per client address**, on the console and on every organisation's
  hostname: 10 wrong passwords from one address (an IPv6 client by its /64) in 5 minutes, then every
  sign-in from it is answered `429` with `too_many_sign_ins` and `Retry-After` until the window ends, a right
  password included, so the refusal says nothing about which guess was right. Right passwords are not
  counted, so an office behind one address is not locked out by its own colleagues, and another address is
  served throughout. Counted in memory on each instance.
- **siphon-pbx knows the client's address behind its proxy.** `X-Forwarded-For` is believed only from a
  trusted proxy (`SIPHON_PBX_TRUSTED_PROXIES`, by default loopback and the private ranges), read from the
  right; a client reaching the HTTP port directly is its own address whatever header it sends.
- **The operator can make its voice bot the only one organisations use.** A new setting, "Organisations may
  add their own voice bot" (`organisations_may_add_bots`), on by default, on the console's Voice bot page, in
  `PUT /api/v1/operator/voice-bot` and in `voice-bot.yaml`. Off, every voice block of every organisation
  reaches the operator's bot at call time, whatever bot it names; adding a bot is refused
  (`409 organisation_bots_not_allowed`) and existing ones are kept but unused; a flow naming one still
  publishes, with a warning saying where its calls go. `/api/v1/provided-voice-bot` now carries the setting
  too. Removing the operator's bot is refused while it is off. Migration 0071, expanding: an older release
  ignores the setting.
- **A configuration reference, `docs/configuration.md`, for every `SIPHON_PBX_*` variable**: what it does,
  its default, the compose layer that passes it, who reads it and what restarts when it changes, kept
  complete by a test.
- **A voice bot may be reached over plain `ws://` on a private network the operator names.**
  `SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS` takes comma-separated CIDRs inside `10.0.0.0/8`, `172.16.0.0/12`,
  `192.168.0.0/16`, `100.64.0.0/10` or `fc00::/7`; anything else (a public range, `/0`, link-local, a typo)
  stops siphon-pbx and `voice-bot apply` at start. Inside a named network, `ws://` to an IP address written
  out is accepted for the operator's bot and for an organisation's, by the console, the API and
  `voice-bot apply` through one shared check; a name is refused, since what it resolves to can change after
  the check. **Over `ws://` every caller's voice and the bot's secret (`Authorization: Bearer` on the
  upgrade) cross that network in clear text.** Unset, as by default, nothing changes. Migration 0070
  (expanding) widens the organisation bot table's plain-ws check from loopback to those private ranges.
- **siphon-sip caches SIP credential lookups again, for five minutes, and every credential change flushes
  it.** Issuing, resetting or revoking a phone's password, deleting an extension, giving or changing an
  organisation's SIP domain, and deleting an organisation each record which credentials they changed, in
  the same transaction (migration 0068, expanding). Every node reads those records and asks its own
  siphon-sip to drop the cached entries (`POST /admin/auth/cache/invalidate`, siphon-sip 1.15.1): at once
  on the node that took the write, within five seconds on the others. So a reset or deleted password stops
  registering at once while a REGISTER refresh no longer costs a database lookup each time. A flush that
  cannot be delivered is logged as an error and retried; a node that has never flushed since it started,
  or that missed changes old enough to be pruned (after a day), drops siphon-sip's whole cache. Rendering
  the new cache length restarts siphon-sip once, on the deploy that brings it.
- **`SIPHON_PBX_SIP_CREDENTIALS_DATABASE` points siphon-sip's credential lookups at another database**, as
  `host:port/database` (a read replica, or a server outside the compose stack). Unset renders exactly what
  it did, `postgres:5432/siphon_pbx`. Anything else (a user, connection options, a path, a missing port)
  stops `init-telephony` with a message naming the variable. The connection is plaintext, as siphon-sip's
  credential backend speaks it, so a managed database that requires TLS cannot be used this way yet.

- **Groundwork for running more than one siphon-pbx node on one database: node identity, membership and
  one leader.** `SIPHON_PBX_NODE_ID` names the node (letters, digits, `.`, `_`, `-`, at most 63
  characters, starting with a letter or digit). It is stored on the process's registry row and rendered
  into that node's siphon-sip as `server.instance_id`, replacing the fixed value. **Unset, it defaults to
  `siphon-pbx`, the value every earlier release rendered, deliberately not the hostname:** the media
  engine holds and re-attaches calls by that identity, and a container's hostname changes every time it is
  recreated, so a hostname default would have stranded every call up during the upgrade restart and after
  every recreate. A single-node deployment changes nothing; each node of several needs its own stable id.
  Membership is every process whose heartbeat the database saw in the last 30 seconds, and one process
  holds a leader lease (20 seconds, renewed each 10-second heartbeat in one statement, expiry measured by
  the database's clock). A node that stops renewing is replaced within two heartbeats; one that stops
  cleanly hands over at the next beat. The operator console's System view lists the nodes and marks the
  leader, and `siphon_pbx_leaders` reports how many live processes hold the lease. Migration 0063,
  expanding.
- **Recording and capture retention now run on the leader only, and the advisory locks they took are
  gone.** Each sweep runs inside a transaction that re-reads the lease and locks it, so a node that lost
  the lease cannot start one and a takeover waits for one in progress. A node that does not lead asks
  again at its next heartbeat, so a new leader sweeps within a beat instead of hours later. Clearing
  abandoned engine recordings off the recordings volume, and creating capture partitions, stay on every
  node: each node has its own volume and writes its own captures. A phone registered on another node cannot
  be rung yet.
- **With several siphon-pbx nodes on one database, each registering trunk is registered from exactly one
  node.** Each trunk is owned by one node under a 30-second lease the node renews every heartbeat, and a node
  serves its own siphon-sip only the trunks it owns. Trunks are split evenly; a node that stops or dies has
  its trunks taken over within a lease, and a node that joins takes over one trunk per heartbeat, make
  before break: the old node keeps a trunk registered until the new node's siphon-sip reports it
  registered. A registering trunk can be pinned to a node (`preferred_node`); a pin to a node that is not
  running leaves the trunk to the others. The Trunks page shows which node registers each trunk and lets
  an administrator set the preferred node. `SIPHON_PBX_CLUSTER_ADDRESS` (an IP address) records where the
  other nodes reach this one, shown in the System view. `/internal/registrants` now answers `503` until the
  node has decided which trunks it owns, and the gateway route always carries each trunk's own credential.
  A single-node deployment renders the same siphon-sip configuration as before and owns every trunk, so
  nothing re-registers on upgrade. Every node needs the same master key. Migration 0070, expanding.
  **Known limit:** a node that lets a trunk go leaves its contact at a carrier that challenges the
  de-REGISTER, until it expires, because siphon-sip sends that de-REGISTER without credentials.
- **An operator can disable, enable and delete an organisation**, from its page in the operator console or
  through the operator API (`POST /operator/organisations/{id}/disable`, `/enable`, and
  `DELETE /operator/organisations/{id}`, all under the `organisations:write` scope). The list shows a
  disabled organisation as such.

  A disabled organisation keeps all of its data. Every **new** call to one of its numbers, extensions or
  IMS lines, and every new call from one of its phones, is refused with `403 Forbidden` (final, so a
  carrier does not retry it on another route). A call already up is not torn down, but a transfer out of
  it is refused. Its hostnames answer nothing but the status and the brand's files, so its people cannot
  sign in, an open session stops working, and its API tokens, `/mcp` and provisioning links are refused,
  all with `403 organisation_disabled`; the page says the organisation is disabled rather than offering a
  sign-in. Its phones may still **register**, on purpose: a phone refused at the digest retries forever and
  each failure is scored toward a ban of the office's address, which would outlast enabling it again. Its
  trunks keep registering with their carriers for the same reason. Enabling restores everything at once.
  Both are recorded in the organisation's audit log, and repeating either changes nothing.

  Deleting takes two steps: the organisation must be disabled, and it is refused with a 409 naming what is
  in the way while one of its flows claims a number, a block of numbers or a catch-all, or it has a trunk
  or an IMS line, since another system still routes calls here by those, and while it has a call in
  progress, naming how many. A call a flow took counts from its capture claim in the database until its
  record is written, so it is seen on any instance; a call that was never recorded (a record that failed, a
  process that died mid-call) keeps counting for four hours, siphon-sip's longest call, so a delete errs
  toward refusing. A call placed through the API is counted from the originator's registry, which is one
  process's memory: with more than one node, a call another node placed is not seen. Everything else it
  has goes with it, its own audit log included; the deletion is recorded in the operator's log. Captured SIP attributed
  to it ages out with its partition as before. Its external reference is free again, so provisioning by
  that reference creates a new organisation.

  **Rollback hazard:** migration 0064 adds `tenants.disabled_at` and is expanding, so an older release
  starts against it, but an older release knows nothing of disabling and **serves a disabled organisation
  as if it were enabled**: its calls, its sign-ins and its tokens all work again until the newer release is
  back. A deleted organisation stays deleted.

- **Call pickup: a phone can take a call ringing on somebody else's desk.** A new **Pick up** block,
  reached in practice by a feature code: `*8` takes whichever call has been ringing longest anywhere in
  the organisation, and `*8201` takes the call ringing at 201 — the form a desk phone's busy-lamp pickup
  key is configured with. One stored code serves every extension, because the target comes from the
  digits dialled after it rather than from the row.

  Taking a call does three things in one act, and none of them is useful without the others: the phones
  that were ringing are stopped (`cancel_dial`, whose reply siphon-sip holds until the ring has really
  ended, so nothing from it can still answer), the phone that dialled the code is answered and anchored,
  and the two are joined. That last step waits out the offer/answer exchange the second one just created
  — a caller answered microseconds earlier has not ACKed yet, and a bridge may not collide with an
  exchange in flight (RFC 3261 §14.1) — so it is retried briefly rather than given up on. The call that was ringing is the **anchor** of that pairing, deliberately: the
  anchor keeps its media session, so a recording or a transcript of the call somebody grabs survives the
  grab, and `ChannelBridged` on its own channel is what puts them back.

  **The picked-up call records exactly as a ring that extension answered**, naming the phone that took
  it, with the leg that was rung kept as cancelled. So "who grabbed that call" is answered by the call
  log rather than by a second record, and the picker's own call names the code it dialled.

  Three outcomes, and telling them apart is the whole of being honest about it. The call is taken, which
  takes no port at all: the two are talking and the flow is over, exactly as it is when a ring is
  answered. **Nothing was ringing** is the ordinary answer to a code pressed hopefully, and it has its
  own port — the phone is never answered on that path, so nobody is billed for it. And there was a call
  and it could not be taken, which is `failed`, with the reason in the call's trace. An office told
  "there is nothing to pick up" when something was ringing would be the one answer here that misleads,
  which is why those last two are not one port.

  Who may do it is the same question a transfer asks, asked with the same type: the call's own caller,
  authorised by the registrar. A carrier reaching a Pick up block an administrator drew into an inbound
  flow, and a registered phone of another organisation, are both refused — and neither ever reaches one
  of the organisation's ringing calls. One organisation's calls are invisible to another's.

  Proven end to end against the real stack: a caller rung at one desk, the code dialled at another while
  it alerts, the first desk's own `CANCEL` read off that phone's exit status, and audio crossing in both
  directions on the engine's own per-leg counters.

  A call ringing on an IMS line is offered for pickup the same way, and so is one diverted to an
  extension. Picking up an IMS line's call cancels the one leg sent back through the S-CSCF, which ends
  every device it forked to; `deploy/e2e/ims.sh` proves it with the line forked to a mobile and a desk
  phone. The pickup itself still has to come from a phone registered here: an IMS line dialling the code
  is refused by the block's gate, like any caller that is not one of the system's registered phones.
  Migration 0062 is **contracting**: the release before it cannot list an organisation's feature codes
  once one of them is a pickup, so rolling back past it is a restore.

- **An organisation's own backend can ask the PBX to place a call** that one of its voice bots or extensions
  takes on answer: `POST /api/v1/calls` with an API token carrying the new `calls:originate` scope, and a body
  of `{"to": "<number>", "destination": {"voice_bot": "<id>", "instructions": "..."} | {"extension": "<number>"}}`.
  Answered `202` with the id the call's record is written under; `GET /api/v1/calls/{id}` with the same token
  answers `in_progress` and then the record, for calls that token placed and no other. The PBX places the call
  itself on its own control-plane connection, so a bot gets no control-plane access of its own. The number is
  routed by the organisation's published outbound flow, exactly as a phone's call out is: its trunks, number
  form and caller ID, with no `from` in the request (one is refused). A voice bot is dialled by the media
  engine on the answer, through each trunk in turn on the same causes a phone's call out moves on for (408,
  including a ring that runs out, and 500, 502, 503, 504), and speaks first; its brief carries the request's instructions and, for a bot set to be told, `direction: outbound`.
  An extension's phones ring first and the number is dialled onto the one that answers. Every outcome is in
  the call history, with `origin: "api"`, the token and the trunk: answered, busy or refused with its code,
  unanswered (408), refused by the outbound flow, a bot that could not be reached or failed. The emergency
  services cannot be called this way whatever the flow allows. Each organisation may have 5 such calls up and
  ask for 20 a minute (`SIPHON_PBX_ORIGINATE_CONCURRENT_CALLS`, `SIPHON_PBX_ORIGINATE_CALLS_PER_MINUTE`), and
  is refused `429` past either. Each call is audited as `call.originated` with the token in the entry's
  `token` field, under the administrator who issued it, as an operator token's changes are. The token needs
  no `X-Requested-With` when it is sent with no cookie and no `Origin`, the rule operator tokens follow. A
  call placed this way that siphon-sip hands back after a reconnect carries on; one placed before siphon-pbx
  restarted is hung up, as no state for it survives the restart. No webhook reports the outcome yet.
  Migration 0061 is **contracting**: the release before it cannot list any of an organisation's API tokens
  once one carries `calls:originate`, so rolling back past it is a restore.
- **Operator API tokens**, so a program can provision organisations at the operator address without a
  browser session. Issued on the console's API tokens page or with
  `siphon-pbx operator-token issue --as <operator email> --scope <scope> [--scope ...] [--expires <days>]
  [--name <name>] --out <file>` and the compose stack's `operator-token` one-shot, which writes the token to a
  file made new with mode 0600, refuses to overwrite one, and never prints it. A token starts `spbx_op_`, is
  kept only as its SHA-256 and last four characters, expires (1 to 365 days, 90 by default), can be revoked,
  and acts as the operator who issued it: sent as `Authorization: Bearer`, it gets the same answers the
  console does. Scopes: `organisations:read`, `organisations:write` (creating organisations and everything
  the operator sets on one, IMS included, and the first administrator's invite) and `voice-bot:write` (the
  deployment's voice bot). No token may enter an organisation, reach its calls, recordings, transcripts,
  voicemail or secrets, manage operators, sessions or tokens, set the mail server or the brand, or reach the
  System view, the audit log or the captures; on an organisation's own hostname a token is nobody. Which
  route needs which scope is one table, and a route missing from it is closed to tokens. A missing scope is
  403 `missing_scope`, a route no token may use 403 `session_only`, an unknown, revoked or expired token 401
  `invalid_token`. Every change made with a token is in the audit log under the operator and the token's name
  (a new `token` field on each entry), and every refusal of a known token is recorded as
  `operator_token.refused`. A token request with no cookie and no `Origin` needs no `X-Requested-With`; with
  either, it is treated as a browser's. Migration 0059 is expanding.
- **Calls through Microsoft Teams, both ways.** A call from Microsoft's signalling networks to an
  organisation's derived trunk (`<label>.<base>` as the Request-URI host) is that organisation's, placed by
  the extension bound to the Teams user it asserts (`P-Asserted-Identity`, else `From`), and is read the way
  a desk phone's call is: a feature code, a number a flow claims, an extension, then the outbound flow. An
  unknown label or an unbound number is refused `404` and never sent out; the same INVITE from anywhere else
  is routed as any stranger's. Every Contact the Teams caller is shown names the derived trunk
  (`contact_host` / `caller_contact_host`, siphon-sip 1.15.0), and a call out from Teams is answered back in
  SRTP (`teams_to_trunk`). Ringing an extension bound to a Teams user rings Teams and nothing else:
  `sip:+E164@<proxy>;user=phone` over TLS through the first configured proxy only, one target per Teams
  user, with the derived trunk in the Contact and the `teams` or `phone_to_teams` profile; a divert to such
  an extension, and a queue's offer to such an agent, do the same. There is no hunt down `sip2` and `sip3`:
  siphon-sip's sequential `dial` would ring a Teams user again after they did not answer or were busy, and
  `sip.pstnhub.microsoft.com` does its own regional failover. Failover beyond that waits on siphon-sip
  (a `dial` target `reroute_after_progress`, asked for upstream); all three proxies are still probed. A
  queue counts a Teams-bound agent as reachable although no phone of theirs is registered. **A ring, or a
  ring-all queue tier, that reaches a Teams user and a phone at once is refused at publish**
  (`mixed_teams_ring`, `mixed_teams_queue`): a dial names one media profile for every leg, and siphon-sip
  has no per-target profile yet. A flow published before a binding or a queue change refuses it on the call
  instead, with an error naming why: a ring takes its unavailable port, a queue's caller keeps waiting until
  the queue's failover. A transfer asked for on a Teams leg is declined `603` at once; transfers through
  Teams come later, and so does pickup from a Teams leg: a Teams user dialling the pickup code takes the
  block's `failed` port, while a call ringing a Teams user can be picked up from a desk phone as any ring
  can. Known limits: an Extension status block reads a Teams-bound extension as unavailable,
  an IMS call does not ring Teams, a divert to Teams carries no diversion headers, and a call placed
  through the API to a Teams-bound extension rings its registered phones, not Teams. The new
  `deploy/e2e/teams.sh` proves it against a fake Microsoft with real SRTP.
- **Microsoft Teams in the console.** The operator's organisation page has a Microsoft Teams card to give
  the organisation its subdomain, showing its derived trunk `<label>.<base>`, the DNS record to create, the
  two names the SBC certificate must carry (`<base>` and `*.<base>`) and the one carrier-trunk command. An
  organisation's administrator has a Microsoft Teams page to bind extensions to Teams users' numbers, with
  the Microsoft 365 steps for their own tenant filled in, and the Extensions page marks a bound extension.
  API: `GET /api/v1/operator/teams`, `PUT`/`DELETE /api/v1/operator/organisations/{id}/teams-label`,
  `GET /api/v1/teams`, `PUT`/`DELETE /api/v1/teams/lines/{extension}`; an organisation's record gains
  `teams_label`. The two operator routes take an operator token's `organisations:read` and
  `organisations:write` scopes, as the IMS ones do. A label on a deployment that is no Teams SBC, and a binding before the organisation has a
  label, are refused rather than stored.
- **A deployment can be configured as a Microsoft Teams Direct Routing SBC, and an extension bound to a
  Teams user.** With the new
  `docker-compose.teams.yml` layer and `SIPHON_PBX_TEAMS_SBC_FQDN` and `SIPHON_PBX_TEAMS_CERTIFICATE_DIR`
  set, siphon-sip gets a second TLS listener on `SIPHON_PBX_TEAMS_PORT` (default 5068) advertising the SBC
  FQDN and taking no PROXY header, the SBC certificate for the FQDN and every subdomain of it (also as its
  default, so a client sending no server name gets it, and as its client certificate), Microsoft's signalling ranges exempt from the abuse controls
  (`SIPHON_PBX_TEAMS_SIGNALLING_NETWORKS`), and Microsoft's three proxies as a `teams` gateway group probed
  with OPTIONS from the SBC FQDN. An operator gives an organisation a subdomain label, unique across the
  deployment, which makes it the derived trunk `<label>.<base>`; an organisation's administrator binds an
  extension to a Teams user's E.164 number, unique within the organisation. Without the layer nothing
  changes, and the proxied TLS listener phones reach is unchanged with it. Migration 0066 is expanding.
- **New organisations can start with a flow that hands every call to the operator's voice bot.** An operator
  setting, off by default: `default_flow_for_new_organisations` on the console's Voice bot page, in the
  operator API's voice-bot body, and as an optional key in `voice-bot.yaml` (left out keeps the value).
  While it is on, an organisation created from then on starts with one published flow, "Every call to the
  voice bot", claiming its catch-all: a voice block naming no bot, both of whose ports hang up. It is an
  ordinary flow, made through the normal insert and publish and editable like any other, and it is created
  in the organisation's own transaction, so neither exists without the other. Organisations that already
  exist are never touched. The setting lives on the bot's row, so it cannot be on without a bot and
  removing the bot removes it; the flow then takes its unavailable port and hangs up. The catch-all's limits
  apply: it answers only for a call from an address exactly one organisation has a trunk at. Migration 0056
  is expanding.
- **A voice bot can be told whose call it is serving.** Each bot has a `context` setting, `none` (the default,
  and byte for byte the brief from before), `organisation` or `full`, and its brief then carries a versioned
  `context` object: the organisation's id, name, time zone, language and external reference, and with `full`
  the number called, the caller's number and name, the call's direction and the trunk it came over. A
  caller who withheld their identity (`Privacy: id`/`user`/`header`, or an anonymous From) is sent only as
  withheld, whatever the setting. An organisation's administrator sets it on its own bots, the operator on
  the deployment's bot (the console, the API, or `context:` in `voice-bot.yaml`); an operator acting as an
  organisation cannot change it (`disclosure_in_a_view`). What each setting sends is served by the server
  (`/api/v1/voice-bot-contexts`, and `context_sends` on every bot) and printed as it stands by both consoles.
  The shape is documented in `docs/architecture.md` and pinned by `deploy/e2e/voice-brief.fixture.json`.
- **An operator's own identifier for an organisation**: `external_ref`, set on the console's
  organisation page or at `PUT /api/v1/operator/organisations/{id}/external-ref`, printable ASCII up to 128
  characters, unique across the deployment and audited. **Set once:** an organisation without one takes one,
  the same value again is a 200 that changes nothing, and changing or clearing one already set is a 409, so the
  console shows a set reference read-only. This changes the behaviour this entry first described, which let
  a reference be changed or cleared with `null`; that was never released. Migration 0057 is expanding: a
  nullable column on organisations and a `context` defaulting to `none` on both kinds of bot.
- **Organisations provisioned by external reference, in one request.**
  `PUT /api/v1/operator/organisations/by-ref/{external_ref}` creates the organisation unless one already has
  that reference: 201 the first time, 200 with the existing organisation, unchanged, every time after,
  whatever the body says (it never updates one). Two requests racing with one reference make one
  organisation. `GET /api/v1/operator/organisations?external_ref=` answers that one organisation or an empty
  list. The create body, here and on `POST /api/v1/operator/organisations`, may carry `hostname`,
  `sip_domain`, `ims_domain` and `invite: {email, locale}`, all applied in one transaction with the checks
  their own routes make: if any part fails, nothing is created. The invite's one-time link is in the 201
  answer (`invitation`) and nowhere else, never logged, never in a 200 replay, which issues no second invite.
  An invite's `locale` (also on `POST …/{id}/invite`) is the administrator's own language once they accept
  it. Migration 0060 is expanding. Disabling and deleting organisations through the API are not here yet.
- **A voice bot the operator provides for every organisation.** One bot for the whole deployment, set at the
  operator address (`/api/v1/operator/voice-bot`, the console's Voice bot page) or with
  `siphon-pbx voice-bot apply <dir> --as <operator email> [--check]` and the compose stack's
  `voice-bot-apply` one-shot. A voice block that names no bot, in an organisation with no bot of its own,
  reaches it; an organisation's own bots always come first, a block naming none among several of its own is
  still refused, and a block cannot name the operator's bot. With neither, nothing changes: the block takes
  its unavailable port and publishing warns as before. It is reached at an endpoint with a secret, required
  the first time and sealed under the master key; a hosted bot is not offered, since it would name one
  organisation's own providers. Its sessions open only with its own secret, and an organisation bot's
  secret only its own. An organisation sees its name and nothing else (`/api/v1/provided-voice-bot`, and
  read-only on the Voice bots page). `voice-bot apply` reads `voice-bot.yaml` and the secret from a file it
  names, never from the YAML or an argument, goes through the console's checks, writes in one transaction
  under an existing operator, and prints `voice-bot: unchanged` or `voice-bot: changed (...)`, writing
  and recording nothing when unchanged. Migration 0055 is expanding: it adds a table of its own, so no query
  of an organisation's bots can see it.
- **A brand's default theme.** `default_theme` (`system`, `light` or `dark`) on the operator's Branding
  page, the branding API and `brand.yaml`: what pages open in for a reader who has not chosen a theme, so a
  brand designed for a light background shows light on a dark system too. The server writes it onto
  `<html>` as `data-theme`, so the first paint is already in it. A reader's own choice still wins, and
  picking System in their menu is now stored as itself, so it keeps following their system whatever the
  brand's default; a reader who picked System before this release has nothing stored and gets the brand's
  default until they pick again. At `system`, the stock value, the page is unchanged. Migration 0054 is
  expanding.
- **The IMS registration state of an IMS line's phones.** An S-CSCF's third-party REGISTER (TS 24.229
  5.4.1.7) from an address in `isc.trusted_sources` is answered without a digest and recorded per device:
  the mobile and the desk phone, told apart by the private identity in the enclosed REGISTER, with the
  access type of its `P-Access-Network-Info` and its expiry. `Expires: 0` deregisters every device of the
  line, and a registration nobody refreshes expires on time. The Extensions page shows it, and so does
  `GET /api/v1/operator/organisations/{id}/ims-registrations` (read-only); from any other source the
  REGISTER is refused `403`. Migration 0058 is expanding.
- **siphon-pbx as an application server in an IMS core.** A call an S-CSCF hands over on ISC, from an
  address in `isc.trusted_sources` (`SIPHON_PBX_ISC_TRUSTED_SOURCES`), runs the flow of the organisation
  whose extension the `P-Served-User` is: a terminating call enters the flow for the user's own number or
  rings the extension, and an originating one is read as a desk phone's dialling (a colleague's extension,
  a feature code, the outbound flow). Every leg goes back through the S-CSCF with its Route and original
  dialog identifier, asserting the caller (or the company number on a call out) and keeping the charging
  vector. An operator binds an extension to an IMS public identity and gives the organisation an IMS
  domain (`/api/v1/operator/organisations/{id}/ims-lines`, `/ims-domain`, and the organisation page).
  A served user nobody has bound is refused `404`, or sent back unchanged with
  `isc.unknown_served_user: continue`. An IMS phone's message-waiting subscription is served through the
  S-CSCF. A desk phone of an IMS line is provisioned as an IMS subscriber: the user's public identity, its
  own private identity and the organisation's internet P-CSCF over TLS, with no credential from the PBX.
  Needs siphon-sip 1.14.0, which the compose stack now pins: a control-plane `dial` and `route` target
  carries its route set, and a call handed over with no controller connected is answered. Migration 0053
  is expanding.
- **`siphon-pbx brand apply <dir> --as <operator email> [--check]`**, and the compose stack's `brand-apply`
  one-shot, which `up` never starts: the brand set from `brand.yaml` and the files beside it, for
  configuration management. A key left out keeps its value and `null` clears one that may be empty. Every
  setting and file goes through the console's own checks before anything is written, and then all of it is
  written in one transaction under an operator who already exists. Applying the same directory again writes
  nothing. The last line says `brand: unchanged` or `brand: changed (...)`, and a line before it says when the
  SIP product changed, since only then must siphon-sip be rendered again and restarted.
- **A brand's logos, favicons, fonts, corners and links.** An operator uploads a full logo (with an optional
  dark-theme one) that replaces the tile and wordmark, a favicon (ICO, PNG or SVG, with an optional one for
  a dark system) that comes before the mark in the browser tab, and a body and a display font (WOFF2, a
  variable one recommended; the operator answers for its licence). Each type is read from the file's own
  bytes and each kind takes only its own types. The page now links the tab icon with its true type rather
  than always claiming an SVG, `/favicon.ico` is served, and a PNG icon is also the home screen icon. A
  corner preset (sharp, default, round) and support and documentation links (`https:`, or `mailto:` for
  support) are set with the brand, and the links show in an organisation's sidebar and the flow editor's
  account menu. The browser tab now names the page before the product. The mark moves into the new
  `brand_assets` table with the other files; its old columns are left in place, so after a rollback the
  mark shows as it was at this upgrade. Migration 0051 is expanding.

- **A dark theme.** Everyone picks System, Light or Dark from the account menu; the choice is kept in the
  browser and applied before the page paints. A brand may give its own dark-theme accent, refused unless
  dark text reads on it and it reads on the dark surfaces; without one, the dark accent is the light one
  lightened, which is readable for every accent the server takes. Every text and ground pair in both themes
  is checked for WCAG AA in the tests, which moved a few light-theme shades a step darker to pass (table
  headers, setup step numbers, the idle pill, the start family's label, an invalid time). Migration 0050 is expanding.

- **The groundwork for a Dutch interface.** Every user and operator can choose English or Dutch from the
  account menu, and an organisation's administrator sets the language its people see until they choose
  (Settings). Without a choice the app follows the organisation, then the browser, then English. Dates,
  numbers, relative times and the page's `lang` follow the language; the rest of the text is still
  English until it is translated area by area. Migration 0052 is expanding.

- **A deployment's brand.** An operator sets the product name, accent, gradient, mark and SIP product
  string at runtime (`/api/v1/operator/branding`), with no rebuild. The status carries the brand on the
  operator address and organisations' hostnames (never on a host that is no site), the page title and
  colours come from it on first paint, and the mark is served sandboxed with its type read from its own
  bytes. An unreadable accent, a SIP product off RFC 3261's grammar or carrying a scanner signature, and
  anything that is not a PNG, WebP or SVG are refused. Unbranded deployments look exactly as before.
  Migration 0049 is expanding.

- **The brand in the web app, and a Branding page to set it.** Every wordmark and logo tile now shows
  the deployment's product name and mark, the colour tokens and the browser title follow the brand, and a
  saved brand reaches the open app without a reload. The operator console gains a Branding page with a
  live preview of the sidebar, sign-in card and primary button. An organisation's pages no longer name
  the software's own components, show the release only when the brand allows it, and a host that is no
  site shows no product name or logo at all.

- **The server's own words carry the brand.** An operator's authenticator app and passkey list the
  account under the brand's product name, as do the test e-mail, the MCP server's name and its bearer
  realm. A passkey's relying party id is still the hostname, so existing passkeys keep working; an app
  enrolled earlier keeps the name it was enrolled under. Unbranded, these now read `SIPhon PBX` instead
  of `siphon-pbx`. A host that is no site, the internal routes' challenge and a binary without the UI
  name no product at all, and the TLS proxy no longer sends its own `Server` header. A changing request
  without `X-Requested-With` is refused with "changing requests must carry the X-Requested-With header";
  the header's value is still `siphon-pbx`.

- **The brand's SIP product is what siphon-sip calls itself on the wire**, in `Server` and
  `User-Agent`, from the next telephony render and restart (any deploy): siphon-sip reads it at start
  only and has no verb to be told it later. A stored value is checked again at render; one that fails
  (a scanner signature above all, which peers would drop every request on) is reported on stderr and the
  stock product is rendered instead. An unbranded deployment renders a byte-identical `server:` block.

- **A desk phone's transfer is carried out.** Pressing transfer on a phone has always reached
  siphon-pbx as a pending `REFER`; until now every one of them was declined. A **blind** transfer is
  now placed: to an extension of the referrer's own organisation, by ringing the address-of-record the
  registrar keyed that phone under — the only form that reaches a phone registered over TLS through the
  proxy — and to a number outside the organisation by **routing it through that organisation's own
  outbound flow**, so the trunk the call leaves by, the number it shows and whether the destination may
  be called at all are decided where they are decided for a call a phone dials itself. The leg is built
  by the same code a Dial out block's is. A transfer is not a second dial plan, and one the outbound
  flow places no call for is refused rather than sent out another way.

  Both parties of a call may ask. The transfer an office actually makes — a phone handing on a call it
  **answered** — arrives on the caller's channel naming the leg it came from, which siphon-sip 1.13.0
  made possible; before it, such a REFER reached no controller at all and got an immediate `603`.

  Entitlement is unchanged in kind and never reads anything the asking party wrote: the call's own
  caller is authorised by the registrar, and a party the call dialled by what it was dialled at. A
  carrier, a phone of another organisation, and a carrier leg of a call out are each refused `403`, each
  with its own cause in the log. A target that cannot be rung — a colleague's phone that is switched
  off, a trunk that has gone — is answered `480` at once rather than left to the decision deadline, and
  the call carries on untouched either way.

  **Known limit: a transferred call's record does not name where it went.** The leg the transfer rang
  is placed by siphon-sip on the REFER rather than by a dial, so no `DialBranch` names it and it is not
  one of the call's legs; the record holds the call up to the transfer — the flow it ran, the phone that
  answered, and that answer as its outcome. siphon-sip does report the move, on the surviving channel
  (`PeerReplaced`, carrying the new leg's Call-ID and `origin: "refer"`), and reading that event is
  ours and unbuilt. Until it is, "who transferred this call, and to whom" is answered by the log line
  for the transfer, which carries the `Refer-To` and the referring extension.

  **An attended transfer (one carrying a `Replaces`) is still refused, upstream.** It asks for the party
  staying on this call to be joined to the party staying on the consultation call, and the only control
  verb that joins two live dialogs addresses a channel that an ordinary two-leg consultation call does
  not have. It is declined `603` with siphon-pbx's own reason phrase — never approximated by re-dialling
  somebody who is already on the line — and `b2bua.accept_replaces` stays off, because turning it on
  without the takeover built would stop the refusal and let the transferee's INVITE arrive as an
  ordinary unrelated call.

### Changed

- **The default brand is the SIPhon kit.** Without a deployment brand the console shows the kit's mark and "SIPhon /pbx"
  lockup (light and reversed), its favicon and home screen icon, ink and orange `#e8541e` on a `#f3f4f6` ground (the
  accent is a fill, with ink text on it and a deeper shade for accent text; the dark theme lifts it, keeping its hue),
  and Space Grotesk for headings, bundled with its licence. The old blue-indigo gradient is gone. A deployment brand
  overrides all of it as before; one without a display font now gets Space Grotesk where it got the body face.
- **Over WebSocket only a registered browser or a web-call token reaches a flow-claimed number.** A browser that
  has neither used to enter the flow of any number it dialled, like a carrier; it is now dropped as a stranger,
  with no answer. Carriers over UDP, TCP and TLS are unchanged.
- **The telephony stack runs siphon-sip 1.17.0** (was 1.16.0), pinned by digest. It adds `srs.backend: none`, which
  the rendered configuration uses so SIPREC recordings are stored by siphon-pbx alone.
- **Every table now lives in its own Postgres schema, `siphon_pbx`, so the database can be shared.** Migration
  106 moves every table, the `sip_credentials` view, the capture partitions and the migration bookkeeping out of
  `public` (metadata only, no row is rewritten); a database made from scratch is created in the schema from the
  first migration and nothing is ever created in `public`. Each connection sets `search_path = siphon_pbx`,
  `init-database` sets it on the runtime role too where the server allows it, and no longer grants the runtime
  role anything in `public`. siphon-sip's credential query now reads `siphon_pbx.sip_credentials`, and
  `siphon_sip_auth` is given `USAGE` on the schema. Contracting: **stop the older nodes before upgrading**, as the
  runner insists. Where a release from before the move is started against an upgraded database anyway it refuses
  (a view `public.schema_migrations` over the moved bookkeeping makes it see the newer schema) instead of building
  an empty database beside the real one. Anything that queried the tables by hand as the database owner needs
  `siphon_pbx.` in front of the name, or the role's search path.


- **The telephony stack runs siphon-sip 1.16.0 and siphon-rtp 0.23.0** (were 1.15.5 and 0.19.1), both pinned by
  digest. Nothing in the rendered configuration changes. The new releases carry the SIPREC recording-server
  primitives siphon-pbx builds on next, and siphon-rtp 0.21.0 or later is what writes a two-stream recording
  session as one stereo file.

- **Each way to sign in is its own switch.** The identity provider setting `methods` was one of three fixed
  choices; it is now `{password, passkey, oidc}` booleans (checkboxes in Settings), so a passkey and the provider
  with no password is possible. At least one stays on, and the provider switch counts only where a provider is
  configured. A save that would leave the administrator making it with no way to sign in (password off with no
  passkey and no linked provider account, say) is refused with a 409 saying so. The password routes follow `password`,
  the passkey routes `passkey` and the provider `oidc`, each answering 403 `sign_in_method_not_allowed` when off;
  the operator's way back switches the password and passkey on where both are off. Migration 100 reads the old
  choice into the three booleans and drops `methods` (contracting, `compatible_from` 100).

- **BREAKING for announcement endpoints: the request is signed, and the bearer token is gone.** A remote
  announcement's POST now carries `X-Siphon-Timestamp` (Unix seconds) and `X-Siphon-Signature`, the lowercase
  hex HMAC-SHA256 of the timestamp, a dot and the exact body, keyed by the endpoint's signing secret: the
  scheme a recording upload uses. A receiver must verify the signature; there is no `Authorization` header any
  more and an endpoint's `bearer_token` setting is refused (`422`). The PBX makes the secret: `POST
  /api/v1/announcement-endpoints` answers with it once as `signing_secret`, and `POST
  /api/v1/announcement-endpoints/{id}/signing-secret` makes a new one (the old one stops verifying); every
  other answer says only `has_signing_secret`. The console shows it once after adding an endpoint or making a
  new secret. An endpoint that exists today has no secret and is not asked: its block takes `unavailable`,
  with an error in the log, and its test says so, until a secret is made for it and given to the receiver.
  Migration 90 drops the stored token, so it cannot be rolled back below it without a dump restore.

- **The account menu is in the top bar on every page**, where the flow editor already had it, in both the
  organisation console and the operator console. The sidebar no longer has an account block, and Settings no
  longer repeats the password, two-step and passkey buttons: they are in the menu and on the You page.

- **A recorded call is now stereo Ogg Opus, caller on the left and the other side (the bot, or the party the
  call was joined to) on the right**, about 240 KB a minute where the mono WAV of the caller alone was
  960 KB. The store measures a part from the file (last granule position less the pre-skip) and counts its
  channels from `OpusHead`; a stream the engine has not closed (no end-of-stream page) is not imported.
  Recordings already stored stay WAV and play as before. `GET /calls/{id}/recording` now says each part's
  `format` and `channels`, and the console names a download for the format it is. Voicemail messages are
  unchanged: mono WAV. The telephony e2e needs `ffmpeg` to decode a recorded part.

### Fixed

- **A web call's token is released even when the first release fails, and by process rather than by node id.** The
  release at the end of a call is retried (three attempts over four seconds), and every process reconciles its own
  `used` tokens each minute against its live calls, releasing as lost any no call answers to once 60 s have passed
  since the token was spent (`siphon_pbx_web_calls_reconciled_total`). Before, a failed release held an
  organisation's concurrent web-call slot until the node restarted. A spent token now records the process that
  spent it (migration 0124), and startup and the leader's sweep release only the tokens of processes that have
  stopped, so the new release of an upgrade in place no longer releases the old release's live web calls when
  they share a node id. Two processes sharing a node id for more than 15 minutes are reported with a warning and
  `siphon_pbx_processes_sharing_node_id`.

- **A Transcribe step after a Record step no longer starts a second recording.** The step asked the media engine
  for every attachment the call had, the recording included, so a flow that recorded and then transcribed wrote the
  same audio to two files, kept one part under the wrong position and logged `call_recordings_pkey`, losing the
  other. Each step now starts only its own attachment; a replaced session still asks for all of them.
- **A restarted or rebooted TLS proxy was refused by siphon-sip.** siphon-sip trusts the proxy's own address, which
  init-telephony resolves only on `compose up`, and Docker gives a container a new address each time it starts, so
  after a Caddy restart every phone over TLS and every browser over WSS was dropped ("not in proxy_protocol.from")
  until the next `compose up`. The TLS layer now fixes the proxy's address on a network with a subnet of its own
  (`SIPHON_PBX_TLS_PROXY_ADDRESS` in `SIPHON_PBX_NETWORK_SUBNET`, Docker's other allocations from
  `SIPHON_PBX_NETWORK_IP_RANGE`), so it never moves, and the gateway is still not trusted. Upgrading an existing stack
  needs `docker compose down --remove-orphans` (volumes stay) and then `docker compose up -d`: Docker cannot change
  an existing network's subnet, and a plain `up` leaves init-proxy and init-telephony unable to reach the database
  or resolve the proxy, so the proxy and siphon-sip do not start. Calls in progress drop once. Move the three variables together if
  `172.29.250.0/24` overlaps a network the machine already uses. The `host` layer is unchanged.
- **A node whose siphon-pbx stops no longer takes a trunk back from the node that took it over.** `/internal/registrants`
  serves each trunk with a `hold_secs`: the time left on the node's lease on it (for a trunk being handed to the node,
  the time left before the handoff is given up, at most a lease) less a 5-second margin, never below zero, by the database's clock. A
  siphon-sip that can no longer read its trunks stops registering one once that has passed since its last good read,
  sends nothing for it and logs that it stood down, so its refresh cannot replace the binding another node holds at a
  carrier that keeps one per AoR. The cluster e2e kills the owning node's siphon-pbx and checks that its siphon-sip
  sends the carrier nothing for a whole refresh interval while the node that holds the trunk keeps refreshing it.
- **The telephony stack runs siphon-sip 1.21.0 (was 1.20.1), pinned by digest, and siphon-control-client 0.16.0.**
  Nothing else in the lockfile moved.
- **A forward from an IMS line to an outside number leaves through the S-CSCF, not a trunk.** On a call an S-CSCF handed
  over, a divert to a number (the extension's forward always, busy or no answer, the feature codes that set them, or a
  flow's Divert block) was refused when the organisation had no trunk, and otherwise left through one. It is now an IMS
  leg: the number in the IMS domain with `user=phone`, the S-CSCF's Route, the asserted caller and the charging vector,
  with `History-Info` and `Diversion` naming the served user as the diverting party (TS 24.604). A colleague's extension
  with no IMS line still leaves by its trunk.
- **A call to an IMS organisation's conference factory is continued unchanged instead of being run through its
  outbound flow.** A handset merging a three-way call INVITEs the network's conference factory URI, and with an outbound
  flow published the PBX rewrote its Request-URI into a dialled number, so the REFERs that followed to the focus were
  refused. The organisation now has a conference factory URI (`PUT /operator/organisations/{id}/conference-factory-uri`,
  the IMS card in the console, migration 0117), and an originating ISC INVITE to it goes back to the S-CSCF exactly as
  a call with no outbound flow does. It matches on scheme, user and host, ignoring URI parameters, headers and the
  port. With none set, nothing changes.
- **Only an organisation's own registered phones and its own trunks can ring an extension directly.** A call to
  `sip:<extension>@<organisation SIP domain>` from any other source used to ring the extension as an outside caller,
  and siphon-pbx never challenges an INVITE, so anyone on the internet could make a desk phone ring with any From. Such
  a call now resolves as an unidentified caller's does: a stranger is dropped, a configured peer is refused, and a
  source whose trunk ownership cannot be settled (an unresolved DNS-named host, or an address two organisations'
  trunks share) is refused too. Numbers a flow claims, Teams, ISC and the hops between cluster nodes are unchanged.
- **siphon-sip trusts the TLS proxy's own address, not the Docker bridge's subnet.** The subnet contains the gateway,
  so docker-proxy and host-local traffic skipped siphon-sip's rate limit, scanner block and auto-ban, and a process on
  the host could open the unpublished internal TLS/WebSocket listener and send a PROXY header naming a registered
  phone. `security.trusted_cidrs` and each listener's `proxy_protocol.from` now hold the proxy's `/32` (`/128`),
  resolved from the TLS layer's `caddy` service on every `compose up` (the layer marks the stack through `init`, so an
  upgrade needs no action), or pinned in `SIPHON_PBX_SIP_TLS_PROXY_CIDR`.
  A subnet, a gateway, an unresolvable proxy or an empty list stops init-telephony instead of rendering a wider list.
  The TLS layer's Caddy no longer waits for siphon-pbx, and init-telephony waits for Caddy's address.
- **A node that stops, or hands a trunk to another node, no longer clears the binding the owning node holds.** The
  telephony stack runs siphon-sip 1.20.1 (was 1.19.2), pinned by digest: every trunk de-REGISTER, on a graceful stop
  and on a lease move as on a restart, first fetches the carrier's bindings and sends Expires 0 only when they list
  the node's own Contact. The cluster e2e checks the fetch before a lease move's de-REGISTER, and a graceful stop
  against a carrier keeping several bindings (Expires 0 sent) and one keeping one per AoR (none sent, the owner's
  binding still held).


- **A caller who asked for privacy is no longer shown to the phone their call rings.** A call an S-CSCF hands over on
  ISC can carry `Privacy: id` (or an anonymous From, the line's OIR), and the legs the PBX placed itself still put the
  caller's own identity in From. Every leg for such a call now carries `"Anonymous" <sip:anonymous@anonymous.invalid>`
  and `Privacy: id` (RFC 3323, RFC 3325, TS 24.607) with the identity kept in `P-Asserted-Identity` inside the trust
  domain: an IMS line's ring, a call out and a divert, whatever caller ID the flow presents. A phone registered here
  that is rung for a caller who withheld is shown the same anonymous caller, and a call out that would present the
  caller presents none and asks the carrier for privacy. A Microsoft Teams leg is anonymous in From with `Privacy: id` and keeps the real number in
  `P-Asserted-Identity`, as Direct Routing takes an anonymous call.

- **A busy extension with no mailbox is answered 486, not 480.** The flow drawn for a directly-dialled extension, and for
  an IMS line's terminating call, hung up when the phone was busy and no mailbox could take a message, so the caller
  (the S-CSCF on ISC) was told 480 and the core's busy services (forward on busy, completion of calls to a busy
  subscriber) never saw busy. Busy now ends the call 486 Busy Here. An extension with a mailbox still goes to it, and a
  phone that does not answer or cannot be reached still ends 480.
- **A restarted node no longer clears the trunk binding another node holds.** The telephony stack runs siphon-sip
  1.19.2 (was 1.19.1), pinned by digest. At a carrier that keeps one binding per AoR, a node restarting after a
  crash used to send `Expires: 0` for the binding it had left, which cleared the binding the node now owning the
  trunk had made, and the trunk took no calls until that node's next refresh. siphon-sip now fetches the bindings
  first and de-registers only when the carrier lists the node's own Contact. The cluster run covers both kinds of
  carrier, and its test registrar now lists every binding in a 200 and answers a fetch.
- **A node bound to the wildcard clears its own trunk bindings after a crash.** The telephony stack runs siphon-sip
  1.19.1 (was 1.18.0), pinned by digest. A trunk REGISTER now carries the advertised address in its Via and Contact
  instead of `0.0.0.0`, and every trunk Contact carries an `rnode` parameter: a token derived from the node id and
  the AoR, so a restarted node de-registers only the bindings that are its own. The Contact changes once on upgrade,
  so each registering trunk leaves one stale binding at its carrier until it expires. The cluster run checks both
  nodes' tokens, a carrier's call to the tokened Contact on the owning node and across a hop, and the clean-up from
  a wildcard-bound node advertising an address on no interface.
- **A number is claimed once, whichever way it is spelled.** Routing has always matched a DID with or without
  its leading `+`, but the claim index kept the two spellings apart, so within one organisation two flows could
  claim `15550123` and `+15550123`, and across organisations two could claim a number the organisation's list
  cannot hold (a short one, one with a leading zero). A claim is now stored, compared and looked up as the
  digits without the `+`, and the second flow gets the usual conflict. Migration 0105 rewrites existing claims
  and refuses, naming each number with its flows and organisations, if two flows already hold one. The flow
  document and every list of a flow's numbers (flow list, flow detail, claimed-numbers API) keep the spelling the
  administrator typed.

- **A flow's direction comes from what it answers, not from a stray block.** An inbound flow whose draft held an
  unconnected Outbound block, left over from dragging blocks onto the canvas, was listed as outbound: the Go to flow
  picker hid it and the outbound pickers offered it. The direction is now the entry block of the live version, or of
  the draft while nothing is published (an Inbound block wins), read by one expression for the flow list and the
  directory, and the designer takes the edited flow's direction from the server's summary.
- **The extension page says which flow is the organisation's outbound flow, and the Flows page says what its switch
  means.** An extension's outbound flow picker names the flow its default runs ("The organisation's: <name>"), says
  when none is chosen and that calls from an extension with no flow of its own are then refused. The flow list carries
  `default_outbound`, so anybody who may read flows sees which flow it is (a "Default out" pill, also in the
  `/directory` flow choices) without the settings section; the picker and the Flows page read it from there. The Flows
  page's column is now Default: the switch (settings holders only) is the organisation's default for calls out, which
  an extension can override, with a count of the extensions using another outbound flow, and the inbound flow taking
  unclaimed numbers is marked Default in.

- **Permission groups are no longer hidden from administrators.** The group editor lists every person; an
  administrator's box is disabled with a hint that they hold every section and groups take effect when the role
  is member.
- **The flow editor shows the Copilot tab only where it can answer.** An organisation with no copilot model set
  up used to get the tab and a form that could not be used. The editor now asks `/flows/copilot` (open to
  anybody who may edit flows, so a member holding only that section is told too) and leaves the tab out until
  the server says a model is set up. Drafting with none set up is still refused in words.
- **The mail client is lettre 0.11.24**, which fixes the SMTP advisories reported against 0.11.23 (among them
  RUSTSEC-2026-0565). Voicemail-to-email and invitation mail are otherwise unchanged.

- **Hanging up a recorded voice-bot call no longer stalls every other call.** When a bot stopped reading its
  WebSocket, the media engine's delete for that call waited forever, and because the engine served one command
  at a time, every other call's commands timed out until it was restarted. The stack now pins siphon-rtp
  0.19.1, which bounds that wait and runs a call's teardown in its own lane.

- **A carrier published only through SRV is recognised by its targets' addresses.** The sweep that learns
  which addresses a trunk named by DNS is at now asks for the SRV records of a trunk with no port (by its
  transport: `_sip._udp`, `_sip._tcp`, `_sips._tcp`), looks up every target, and counts all of those
  addresses as the trunk's. Before, such a host was unresolved, so its traffic was recognised as nobody's and
  the stranger-drop was off for the whole box. A trunk with a port is resolved by its host's address records
  alone, as before. Adds the `hickory-resolver` crate (SRV queries only); see `docs/supply-chain.md`.
- **A trunk with no port is found by DNS SRV.** A trunk's port is now optional. Left blank, the trunk's
  URIs carry no port (`sip:host;transport=udp`), so siphon-sip resolves SRV records first and falls back to
  the transport's default port (RFC 3263 section 4.2); an explicit port turns SRV off, as before. A carrier
  that publishes only SRV records can now be dialled. The API stores an absent port as absent instead of
  filling in 5060/5061, and the trunk form shows a stored port whenever there is one, so editing a trunk
  never switches it to SRV. Existing trunks keep their port. Migration 85 is contracting: the previous
  release cannot read a trunk without a port, so rolling back below it needs a database restore.
- **A phone rung after a prompt or menu is offered the call's media up front.** A ring after the flow has
  answered the caller (and a queue's offer to an agent) sent the phone an INVITE without SDP, so the phone was
  first answered alone in its own preferred codec and then re-INVITEd onto the caller's. A desk phone preferring
  G722 kept sending it until the re-INVITE landed, those packets reached a carrier that had agreed to PCMA only,
  and the caller heard nothing from the phone for the rest of the call. The phone's INVITE now carries an offer
  built from the caller's media (`offer: "early"`, as Teams legs already had), so it is set up once and never
  re-INVITEd.
- **A voice bot's brief reads the caller's number the way it reads the number called.** A carrier that
  delivers the caller as international digits without the `+` had it sent to the bot raw, with no national
  form, so a bot read the caller's number out as country code and digits. `caller.number` is now E.164 where it
  reads as one, with `caller.national` beside it at home; an extension caller is still sent as delivered, a
  withheld caller is still sent only as withheld, and the stored call record is unchanged.
- **siphon-rtp 0.15.3: a voice bot on a line with no echo no longer hears itself.** The engine's echo
  canceller, on a leg that returns no echo (a carrier line bridged to a bot), used to lock on a noise
  peak and add a filtered copy of the bot's own audio to what the bot hears, so a bot with its own
  voice detection interrupted itself 1 to 2 s into every sentence. 0.15.3 passes such a leg through
  untouched until it finds a real echo, which makes the `engine_turns` and `bot_turns` presets usable
  again on those lines. It also takes the webpki, webpki-roots and tokio advisory fixes on the
  engine's own TLS paths.
- **A caller's own emergency number always goes out through its organisation's outbound flow.** A number a
  flow claims is matched for every organisation's callers before their extensions and outbound flow, so a
  flow claiming 112 took every organisation's emergency calls. A registered phone, an IMS line or a Teams user
  dialling one of its own organisation's plan's emergency numbers now reaches that organisation's outbound
  flow first, whatever claims the number, including a claim already live. Publishing also refuses a flow
  claiming 112, 911 or one of the organisation's own emergency numbers (`emergency_number_claimed`).
- **rustls-webpki is 0.103.16**, which fixes RUSTSEC-2026-0382 (distrusted intermediates); it matters now
  that a database certificate is verified. A lockfile-only patch bump.
- **siphon-sip no longer warns at start that the internal TLS certificate lacks the address it
  advertises.** init-sip-tls now gives that certificate `SIPHON_PBX_SIP_ADDRESS` as a subjectAltName, and
  replaces an existing one that does not cover the current address; with the Teams layer the warning is
  checked against the SBC certificate instead, so it can still appear there.
- `docs/configuration.md` lists `SIPHON_PBX_CLUSTER_ADDRESS`, which its drift test found missing.
- **A deploy no longer restarts siphon-sip twice.** `deploy/deploy-remote.sh` and the README ran the
  readiness probe with `docker compose run --rm telephony-ready`, which starts the probe's dependencies
  again under a configuration hash of its own and so recreates siphon-sip after `up` already had, dropping
  every phone's registration once more. Both now pass `--no-deps`. The architecture doc also says what a
  release with a contracting migration waits for when another node still runs the older one.
- **An extension can no longer be numbered like one of the organisation's emergency numbers.** A phone
  dialling a number its organisation has as an extension rings that extension before the outbound flow (and
  its `emergency` port) is consulted, so an extension 112 would have taken emergency calls. Creating such an
  extension, or a setup range that runs over one, is refused with a 422 naming the field; a dialling plan
  whose emergency numbers include an existing extension is refused naming that extension.
- **A divert or dial out no longer fails every call in an organisation with no dialling plan.** Without
  a plan, the number was never written at all, whatever form the trunk asked for, so a Divert to an
  outside number ended every call as a flow error and a Dial out always took `no_route`. Now only the
  forms that need the organisation's country are refused: "as dialled", "digits" and E.164 for a number
  written with its `+` are sent without one. When a plan is what is missing, the error says so and points
  at Settings, instead of blaming the trunk's number format. The editor warns (`no_dialling_plan`) on a
  Divert or Dial out that would need a plan the organisation lacks, and refuses a Divert whose number has
  no form like the one it is sent in.
- **A diverted call no longer hands on the network it came through.** A call that arrived already
  diverted carried its `History-Info` and `Diversion` entries onward byte for byte, so a divert out
  through another carrier told that carrier the first one's switch addresses, ports and URI parameters.
  As a B2BUA hides topology, every carried entry now names the organisation's own SIP domain (the
  carrier's host where none is set, as our own entries already do). The number, display name,
  `user=phone`, the `Reason` and `Privacy` in the URI, and each entry's index, reason and counter are
  kept, so the chain still reads the same to a far end counting hops or greeting a caller. Anything
  else in a carried URI, including a header smuggled into it, is dropped.
- **A changed SIP password works at once.** A phone given a reset password, or a number deleted and
  created again, was refused for up to five minutes, each attempt counting toward the failed-login ban:
  siphon-sip cached the old hash and has no way to drop one. The cache is now off, so every digest is
  checked against the database (one indexed lookup, about 0.13 ms). It also ends two other faults of
  that cache: two organisations with the same extension number refusing each other's phones, and a
  deleted extension's old password still registering until its entry ran out.

- **A phone no longer shows offline while it is registered.** siphon-sip's script pushes every
  registration change as its own HTTP request, so two could land out of order, and a stale "no
  bindings" landing after a newer "registered" wiped it. Each push now carries its place in siphon-sip's
  order of events, in a `siphon-pbx-sequence` header, and siphon-pbx keeps only the newest per extension
  and per trunk, decided in the same statement that writes it so two pushes at once cannot both win. The
  order outlives an extension's bindings, so a stale "registered" cannot bring back a phone that has
  deregistered either.

  siphon-sip hands the script no order of its own, so the script draws one: the larger of the clock in
  nanoseconds and one past the last it handed out. That only goes up within a process, and a restarted
  siphon-sip starts past anything the old one sent, so a late push from before a restart is refused too.
  A clock stepped back across a restart delays the new process's pushes by the size of the step, never
  longer. A push without the header (an older script during an upgrade) is stored as it arrives, as
  before. It is a header rather than a body field so an older siphon-pbx put back behind this script
  ignores it instead of refusing every push. Migration 0065 is expanding.

- **A handset can merge a call that runs through the PBX on ISC into a conference.** Every leg the PBX
  sends back into the IMS now has the party's own identity in its From (the asserted caller, the served
  user, or the company number; a `tel:` identity written in the IMS domain; a withheld caller anonymous),
  where siphon-sip put this server's `pbx.<realm>` host, which a handset showed and named in the REFER
  that merges it, and nobody answers there. And an IMS application server renders
  `b2bua.accept_replaces: true`, so the conference focus's INVITE with `Replaces`, which the S-CSCF hands
  over for the leg the handset named, takes that leg over (RFC 3891) instead of being declined. Needs
  siphon-sip with siphon-sip#693, which runs that takeover on the script-free `control.inbound` path.

- **A call out and a forward to a number tell the carrier the number they were sent to in `To`, not the
  one the caller dialled.** A carrier leg kept the caller's `To` user and took only the trunk's host, so
  with the trunk set to send numbers as international a national `0…` reached the carrier as `0…` in
  `To` beside a `+…` Request-URI, and a forward still named the number the call came in on. A carrier
  that routes on `To` routed the wrong number. Each branch now names its own `To` (siphon-sip 1.13.0's
  per-target `to`). A desk-phone transfer to an outside number is not covered: siphon-sip's
  `accept_refer` takes no `to`.
- **Deleting a cable in the flow editor deletes that cable.** A clicked cable never became selected,
  because the cables were drawn from the document with no selection and React Flow's change to them was
  not handled, while the block selected before it stayed selected, since letting go of a block was
  ignored. Delete then removed that block and its cables, or nothing. The editor now follows which block
  or cable is selected, one or the other, and marks a cable selected when it is.
- **A flow is offered one entry block.** The palette listed Inbound number and Outbound call even when
  the flow already started at one, so an inbound flow could gain an outbound block, which publishing
  then refused. Once a flow has an entry block both are left out of the palette, and adding or dropping
  one is refused.
- **Emergency numbers and premium prefixes keep a typed comma or space.** Each keystroke read the list
  into numbers and wrote them back into the field, which took away a separator before the next number
  could be typed after it. The field now holds the text as typed, and the plan is read from it.
- **The host-namespace compose layer loads without the voice layer.** `docker-compose.host.yml` named the
  voice runtime to put it on the host's network, which defined a service with no image whenever
  `docker-compose.voice.yml` was not also named, so Compose refused the whole project. That override now
  lives in its own layer, `docker-compose.voice-host.yml`, named after both when both are used.
  **A host-namespace deployment that runs voice bots must add it to `COMPOSE_FILE`**, or its runtime is
  left where the media engine cannot dial it; `deploy-remote.sh` refuses to deploy that combination
  without it. Every documented combination of layers is now loaded in CI by
  `deploy/e2e/test_compose_layers.py`.
- **`brand-apply` reaches the database on the host-namespace layout.** It stayed on the project's bridge,
  where the database's name resolves to nothing once the database is on the host's network, so the
  command could only fail with `cannot reach the database`. It now runs on the host's network with the
  same name mapping init-telephony has, and the telephony end-to-end run checks it in both shapes.
- **`docker compose up` restarts siphon-sip only when its configuration changed.** siphon-sip depended on
  init-telephony with `restart: true`, so Compose restarted it whenever that one-shot was recreated, which
  is every deploy, since a new image recreates it. Every such restart dropped the registrations siphon-sip
  holds in memory and every call in progress, even when the rendered `siphon.yaml` was byte for byte the
  same. A new one-shot, `apply-telephony` (`siphon-pbx apply-telephony <dir>`), now compares the file's
  last write with the running siphon-sip's start: a siphon-sip that started afterwards has read it and is
  left alone, and one that started before is sent SIGTERM (what `docker stop` sends: it de-registers,
  drains and exits) and brought back on the new file by its restart policy. `telephony-ready` waits for it.
  To see and signal siphon-sip without a container runtime's socket, siphon-sip and apply-telephony share
  the pause container's process namespace, and apply-telephony runs with no network, a read-only view of
  the file and every capability dropped but `CAP_KILL`. A brand's new SIP product now reaches the wire
  with a plain `docker compose up -d`. The first deploy of this change restarts siphon-sip once more,
  because its own definition changed.
- **An IMS application server's responses keep the IMS headers.** Every leg ran under
  `sip-trunk-edge@2026`, which strips each `P-*` from a response, so an answer relayed back to the S-CSCF
  lost the answering party (`P-Asserted-Identity`, for TIP/COLP), the terminating IOI
  (`P-Charging-Vector`), `P-Charging-Function-Addresses`, `P-Early-Media` (which gates PSTN ringback at
  the P-CSCF) and `P-Access-Network-Info`. With `SIPHON_PBX_ISC_TRUSTED_SOURCES` set, init-telephony now
  renders `ims-application-server@1`, the same preset with exactly those five passed on responses, as
  siphon-sip's default policy; requests are stripped as before. Being the default, it also passes them to
  a phone registered directly at the PBX from a carrier's responses. Without S-CSCF sources the rendered
  file is unchanged.

- **A call an S-CSCF hands over with only its own Route is served.** The way back into the IMS was
  everything below the topmost Route entry, which assumed the S-CSCF had put the AS on top. One that
  reaches the AS by next hop sends its own entry alone, so that entry was dropped and every such call was
  refused `500`. The way back is now every entry after the PBX's own leading ones, an entry being the PBX's
  when its host is `isc.sip_address` (`SIPHON_PBX_SIP_ADDRESS`, compared without case, port or
  parameters), and a list whose top entry is somebody else's is kept whole. With `isc.trusted_sources`
  set, the address is required and siphon-pbx refuses to start without it; the compose stack passes it.

- **An IMS line that dials a colleague's number rings the colleague.** On a call an S-CSCF handed over,
  dialling another of the organisation's IMS lines by its number (as a mobile dials from its contacts)
  was read as an outside number: it ran the outbound flow, and the colleague was shown the company number
  instead of the caller. That number now rings the colleague's extension exactly as the short dial does,
  in E.164 or written through the organisation's dialling plan. Another organisation's number still goes
  out.

- **A custom accent now reaches every accent shade.** An active button's and a chosen card's outline, a
  focused field's border, an information notice's text, a selected or hovered table row and a node on the
  simulated path in the flow editor were written as the stock indigo, so they stayed indigo under any
  other accent. They are now mixed from the accent; with the stock accent they look as before. Every other
  colour and corner in the stylesheets now comes from a named token too, with no visible change (corners
  move by at most a pixel onto four radius steps), which is internal groundwork for further theming.

- **A rung phone is shown the caller at the organisation's own SIP domain.** A ring, a ring group and a
  divert to an extension now name who is calling on every branch: the caller's number at the
  organisation's domain, with the caller's display name. Left unnamed, siphon-sip presents the caller
  at its own advertised address, which is all it can do, so a desk phone showed and kept in its call
  log a number at an IP address. A caller whose number cannot be written into a URI as it stands is
  still left to siphon-sip. An agent's phone rung by a queue is shown the caller the same way. Every
  end-to-end step that rings a phone now reads that phone's own verdict, on both ways a ring is placed.

- **A phone rung after a greeting is no longer shown the caller's carrier.** siphon-sip 1.13.0 ->
  **1.13.1**. A ring that follows a prompt or a menu is placed as a call of its own and bridged to the
  caller, and on that path siphon-sip presented the caller's `From` whole, host included: the phone's
  display and call log named the caller at the address of whoever delivered the call, and calling back
  from that entry failed. The same ring with nothing before it showed siphon-sip's own address. Both
  now do. An end-to-end caller sends a From host of its own and the rung phone asserts it never sees it.

- **A Transcribe step at the top of a flow transcribes the call, and "not transcribed" means it.** A
  step that ran before anything had answered the call asked the media engine to copy audio the call did
  not have yet. The engine refused, the flow took the step's failed port, and the request it left behind
  was made again when the caller was put through — so the call was transcribed after the flow had been
  told it was not, and whatever an author hung off that port ran on a transcribed call. Found on a real
  call, whose path read "the call is not being transcribed" above a transcript of it.

  A step on a call with no audio yet now takes its next port and the copy starts the moment the call is
  answered, before the greeting plays. A copy the engine really refuses is not asked for again.

- **`deploy/deploy-remote.sh` ships the voice runtime to a host that runs it.** The stack is started
  without building, and the script built and copied the application image alone, so a host whose
  `COMPOSE_FILE` names the voice layer kept whatever runtime image had last been loaded onto it by
  hand: a change to the runtime never arrived, and a host enabling the layer for the first time had
  no image to start. The script now reads the server's own `COMPOSE_FILE`; when the voice layer is
  named it builds the runtime from the same clean checkout (with the local models if the server's
  `SIPHON_PBX_VOICE_LOCAL_MODELS` asks for them), copies it only when the host does not already hold
  those layers, checks the loaded layers against the build and keeps the previous runtime tagged for
  a rollback. A host that does not name the layer is deployed exactly as before.

- **A model for the flow copilot can be set up in the console.** The copilot takes only a model set up
  for drafting call flows, and the AI providers page offered a recogniser or a language model and
  nothing else, so the Copilot tab said no model was set up beside a provider listed as able to serve
  one. Drafting is now a third choice there, under its own name and with its own sentence about what
  it sends. A model set up only for drafting no longer raises the notice about call content leaving the
  machine, because it sends none: that is now read from the server's description of the capability
  rather than assumed from the model not being a voice.

- **The Transcription page is laid out like the rest of the console.** It was written against class
  names the stylesheet never defined, so its buttons, inputs and the choice of who transcribes were the
  browser's own. It is one card now, with what a transcribed call sends stated once above the fields
  rather than in three banners above the form. A new transcriber starts on **This PBX** wherever the
  deployment can run one, so sending a call's audio elsewhere is something an administrator chooses;
  where it cannot, the page says what is missing instead of greying the option out with no reason.

- **A caller that offers video keeps its audio.** siphon-rtp 0.12.1 -> **0.12.2**. The engine used to
  copy a media section it does not carry into an answer **verbatim**, which is right when it relays an
  SDP between two parties and wrong when it is the answerer: the copy named the **caller's own** port
  as the port to send to, and mirrored the caller's own direction back at it, so a `recvonly` offer was
  answered `recvonly` where RFC 3264 §6.1 allows only `sendonly` or `inactive`. 0.12.2 declines every
  stream the engine did not answer with port 0, keeping the m-line in its place.

  **What it cost, and why it hid.** A softphone with video enabled lost its audio on any call that was
  answered and then bridged — a greeting or a menu followed by ringing a desk phone, which is the
  commonest inbound call a business takes. A desk phone offering audio only was never affected. The
  fault needs an **active** stream: a phone that offers `m=video 0` gets a verbatim copy that is
  accidentally the correct answer, which is why turning video off was a complete workaround and why
  nothing here caught it — every caller in the end-to-end suite offered audio alone.

  A SIPp scenario now offers an active video stream and asserts, on the wire, that the answer declines
  it **and** answers the audio on a real port. The second half is the positive control: an answer with
  no media at all would satisfy the first.


### Changed

- **siphon-sip 1.15.5 and control SDK 0.11.0.** Per-call `media_flags` (1.15.4), which a voice bot's own audio
  settings ride on. Also a free-threaded interpreter deadlock under garbage collection, a failed NOTIFY now
  ending its subscription, and a `profile` that is not a string refused rather than read as none (siphon-pbx
  always names one by string). No rendered setting changes.
- **A flow's `caller.number` is the caller's number in E.164.** It is read into `+<country code>…` against the
  organisation's dialling plan by the same function a voice bot's brief uses, so a Match case written
  `+99…` matches a carrier that leaves the `+` off. An extension caller, a number nothing places in a country
  (a national number with no plan) and a withheld caller keep the number as delivered. Two variables join it:
  `caller.delivered`, the number exactly as the call delivered it, and `caller.national`, its national form
  for a caller in the organisation's own country. The simulator reads the caller it is given the same way.
  The call record keeps the delivered number. **A published flow that compares `caller.number` with the raw
  digits (`starts with 995`, `equals 0555…`) stops matching those callers:** switch the case to
  `caller.delivered` to keep the raw comparison, or write it in E.164. The editor now warns about such a case
  (`caller_number_without_plus`); published versions are not changed.
- **The operator console's Security page uses the window's width.** Addresses sits beside countries and
  networks and the certificate, and the page scrolls at the window's edge instead of in the middle of the
  screen.
- **The operator console's organisation page uses both columns.** SIP domain, dialling plan, IMS, Teams and
  access rules sit in the wide column beside hostnames and the administrator; the narrow column keeps acting
  as the organisation, its name and time zone, the external reference and service. Every card used to be
  stacked in the narrow column.
- **The TLS proxy runs caddy-siphon 0.3.0** (Caddy 2.11.4), which adds the PostgreSQL certificate storage,
  the route53 and cloudflare DNS providers and a rate limiter. Nothing in the default configuration uses
  them, and the default render is unchanged.

- **Four dependency advisories fixed.** `rustls-webpki` 0.103.16 closes RUSTSEC-2026-0382 (certificate
  verification could accept distrusted intermediates), `webpki-roots` 1.0.10 closes RUSTSEC-2026-0381 (the
  bundled roots trusted distrusted emSign intermediates), `ctutils` 0.4.5 closes RUSTSEC-2026-0385
  (non-constant-time comparisons, reached through the Postgres client's HMAC) and `tokio` 1.53.3 closes
  RUSTSEC-2026-0386 (unsound `AsyncFd` constructors). Patch versions only, no new crates.
- **An organisation's dialling plan can no longer be removed.** `PUT /api/v1/organisation/dialling-plan` with
  a null (or missing) `plan` is refused with a 422 naming `plan`, and the stored plan stays; sending another
  plan still replaces it, and an organisation created before plans were required can still be given one. The
  Remove button is gone from the Dialling panel in Settings. A plan that could be cleared after creation would
  bring back the outbound failures that requiring it at creation fixed.
- **siphon-sip 1.15.3.** Trunk registrations now wait out a provisional answer to a REGISTER rather than
  failing on it, and a re-registration is reported as `refreshed` (read as registered, as before). A trunk
  whose outbound registration reports the `awaiting_address` state added in 1.15.2 reads as not
  registered rather than keeping what it showed before, and a state this release does not know is logged
  instead of passing unnoticed. No trunk siphon-pbx renders asks for an address of its own, so neither is
  a path in use today.
- **An organisation is created with its dialling plan, which is now required.** An organisation created
  without one could not tell a number at home from one abroad, so a Divert or a call out to an E.164 number
  failed every call until somebody found the setting. `POST /api/v1/operator/organisations` and
  `PUT /api/v1/operator/organisations/by-ref/{external_ref}` take a `dialling_plan` (the shape
  `PUT /api/v1/organisation/dialling-plan` takes) and refuse a body without one, or with one the plan check
  refuses, with a 422 naming `dialling_plan`; nothing is created. The plan is stored in the same transaction
  and recorded in the organisation's audit log as `organisation.dialling_plan_updated` beside
  `organisation.created`. **A provisioning client that creates organisations must now send a plan.** The
  operator's view of an organisation carries `dialling_plan`, `null` for one created before this change.
- **A built-in table of common countries' dialling conventions** (the EU and EEA, the UK, Switzerland, the
  United States and Canada, Australia, New Zealand and Japan): calling code, national and international
  prefix and emergency numbers, checked against the ITU-T E.164 assignments and the national numbering plans,
  with premium prefixes deliberately left empty. Read through `GET /api/v1/operator/dialling-plans` (the
  `organisations:read` scope for a token) and `GET /api/v1/organisation/dialling-plans`. The console's
  create-organisation form has a required country picker beside the time zone: it suggests the country of the
  zone until the operator picks one, fills in the plan, and leaves every field editable, with "another
  country" for one the table lacks. The settings page's Dialling panel has the same picker.
- **An organisation with no dialling plan says so.** Its console shows a warning on every page with a link to
  Settings, and the operator's organisation list and page mark it. No migration guesses a country for it.
- **Phone and trunk registration state comes over siphon-sip's control plane, and every registration,
  call and leg records its node.** The control app subscribes to `registration` and
  `outbound_registration`; on every connection siphon-pbx reads the whole state (`registrations`,
  `outbound_registrations`) and replaces its node's copy, then applies each change in siphon-sip's own
  order (`instance_epoch` and `seq`), leaving an older one out and reading the whole state again on a
  skipped number or a siphon-sip restart, and every five minutes as a backstop. The REGISTER script no
  longer pushes anything: its `@registrar.on_change` and `@registration.on_change` handlers,
  `/internal/registrations`, `/internal/trunk-registrations` and the `siphon-pbx-sequence` order header
  are gone. The script stays for the REGISTER digest itself (siphon-sip 1.15.1 answers a REGISTER with no
  script handler `405`), for SUBSCRIBE and for third-party REGISTERs from an S-CSCF. A binding is keyed by
  node and AoR and a trunk's state by trunk and node, so two nodes on one database never overwrite each
  other; listing, ringing and tying an outbound call to the phone that placed it count every live node's
  rows and nothing else. The registrations and trunk-registrations APIs name the node of each binding and
  each trunk state, and the Trunks page shows a failure on any node first. Migration 0067,
  **contracting**: it deletes the registration rows an older release wrote (each node re-reads its own on
  connecting, so phones read as offline only until then) and drops 0065's order table and column, and a
  release before it cannot write either table any more, so rolling back below it is a dump restore.

- **Teams is offered early, fails over without ringing anyone twice, and rings beside desk phones**
  (siphon-sip 1.15.1). A bridging dial (a ring after a prompt, a queue's offer, a divert after one) sends
  every Teams target `offer: "early"`, because Direct Routing takes no INVITE without SDP; a connecting dial
  and the desk phones keep the delayed default. A Teams user rung alone is hunted down `sip`, `sip2` and
  `sip3` in order with `reroute_after_progress: false`, so a proxy that never rang them moves on and one that
  did ends the ring on a busy or a ring timeout; a Teams user in a ring of several people is rung through the
  first proxy only, because a parallel dial cannot nest a hunt. Each Teams target names its own media profile,
  so `mixed_teams_ring` and `mixed_teams_queue` are gone with their refusals on the call: a ring group, or a
  ring-all queue tier, of Teams users and phones rings both in one dial. A caller siphon-sip cannot offer early
  (its media relays to another party since an earlier bridge) is a ring that failed, logged as an error. **New
  `SIPHON_PBX_TEAMS_SERVER_CA`**: a PEM bundle of the authorities Microsoft's certificates chain to; set, every
  Teams leg and probe is verified (`verify_server`, the proxy's host matched exactly, RFC 5922). It is not on by
  default: today Microsoft's proxies chain to `DigiCert Global Root CA`, which siphon-sip's bundled roots no
  longer carry, so verifying against those would refuse every call. A Teams SBC without it says so once at start.
- **A new brand or abuse-control setting reaches siphon-sip without a restart.** When siphon-sip's
  configuration changed, `apply-telephony` now asks siphon-sip to reload it (`POST /admin/config/reload`,
  siphon-sip 1.15.0) before anything else, and leaves it running when every change was applied: the SIP
  product (Server and User-Agent), the trunk networks the abuse controls exempt, and a changed APIBAN key, so
  registrations and calls in progress are kept. It still restarts siphon-sip when the reload names a field
  applied only on a restart (the advertised address, a listener, the header policy, turning APIBAN on or
  off), answers anything but a
  report, or cannot be reached, and its last line names the fields or the reason. A file siphon-sip refuses
  as invalid now fails `apply-telephony` and leaves siphon-sip running on what it had, instead of restarting
  it onto a file it would not start on. To reach the admin API, which listens on loopback in siphon-sip's
  network namespace, `apply-telephony` now shares that namespace (the host's, under
  `docker-compose.host.yml`) instead of having no network; it reads the address and token from the file it
  already mounts and keeps `CAP_KILL` as its only capability. `brand apply` and the console's Branding page
  say a reload rather than a restart.
- **siphon-sip 1.15.0 -> 1.15.1 and siphon-control-client 0.9.0 -> 0.10.0** (and siphon-control-proto
  with it). siphon-rtp stays 0.15.2. The digest credential cache is keyed by realm, so two organisations
  with the same extension number no longer share one entry (this deployment renders no cache, so it was
  never exposed, and still renders none: a deleted extension's old password would keep matching a cached
  hash). A `6xx` from a phone now ends the whole dial: in a ring group, one phone pressing decline stops
  the others ringing and the call takes the group's unavailable port (`600` takes busy), where before the
  others rang on. Registration state no longer stops reaching siphon-pbx after a burst of registrations:
  siphon-sip re-reports every phone and trunk as a `snapshot`, which replaces the stored bindings, and a
  trunk's snapshot is stored as the state it reports (registered, failed or deregistered). siphon-sip's
  own 18x and 2xx now carry `Allow`, and a TLS leg to a hostname presents it as SNI. A listener without its
  own `advertise` no longer borrows another's; this deployment sets none, so what each listener presents
  is unchanged. None of the new 1.15.1 features is used yet.
- **siphon-sip 1.14.0 -> 1.15.0 and siphon-rtp 0.15.0 -> 0.15.2** in the telephony stack, by digest.
  siphon-sip 1.15.0 lets `originate` carry a route set, answers a Replaces takeover on the control
  path, sends a 2xx ACK over the flow its INVITE took, and reloads its security and APIBAN settings
  without a restart. siphon-rtp 0.15.2 drops a stale latch when a re-answer moves the far peer, so
  audio no longer goes one way after a 183 and a 200 from different addresses.

- **siphon-control-client 0.8.0 -> 0.9.0** (and siphon-control-proto with it). A call this PBX places
  with `originate` now hears its own ringing, answer, rejection and hangup, where 0.8.0 dropped every
  event for a channel it had not learned from a `StasisStart`. The event enum is byte-identical between
  the two releases, so nothing the flow already acts on moves. No behaviour change on its own.
- **siphon-rtp 0.12.2 -> 0.15.0**, the engine siphon-sip 1.14.0 is built against (`siphon-rtp-proto 0.15`).
  A transcription keeps streaming when a call is put on hold, resumed or re-negotiated, where the tee used
  to fall silent at the first re-offer with no `ws_tee_ended`. A carrier offering a codec the engine relays
  but cannot decode ahead of one it can is answered with the one it can, instead of failing at answer. AMR
  and AMR-WB legs use the payload format they negotiated. A WebSocket endpoint that accepts and never
  answers (a stuck voice bot or transcriber) now fails that one command after 3 s instead of stalling the
  engine's whole control connection. rustls 0.23.46 (RUSTSEC-2026-0346 to 0349). Recordings stay WAV:
  the engine's Ogg Opus output is opt-in and not used yet.
- **YAML is read and written with serde-saphyr instead of serde_yaml_ng**, whose libyaml port
  (unsafe-libyaml, RUSTSEC-2024-0449) is unmaintained. `siphon-pbx.yaml` and `brand.yaml` read as before:
  only `true` and `false` are booleans, and a merge key (`<<`), a repeated key or a second document is
  refused. A parse error names the key (`database.pool_size`) as before, and now also the line and column
  with the offending line beneath it. A few inputs
  that were refused are now taken: a string setting written as an unquoted number or boolean
  (`product_name: 123` is `"123"`), a quoted number or boolean where one is wanted (`"14"`), `1_000`,
  and a file or section that is only `~`, which reads as empty. The rendered `siphon.yaml` reads back to
  the same values with either parser; strings YAML 1.1 would retype, such as `dtls: "off"`, are now quoted.

- **siphon-sip 1.12.0 -> 1.13.0, and the control SDK 0.7.0 -> 0.8.0.** The media engine stays at
  siphon-rtp 0.12.1, which is what 1.13.0's own real-engine jobs run against. Nothing in this PBX
  changed behaviour: no source change was needed for the SDK bump, and the lockfile moves two version
  numbers and their checksums with **no package added or removed**.

  **Two faults this deployment hit are fixed upstream by it.** A bridged party's media ingress is now
  pinned by **its own** profile rather than the profile of the party it was joined to, which is what
  made a call silent in both directions when a greeting or a menu was followed by ringing a desk phone
  behind NAT. And a re-INVITE or UPDATE relayed between the two legs now pins each party by its own
  policy whoever re-offered, which is what made a call out lose the carrier's audio after that carrier
  re-INVITEd from a host its media does not come from.

  **Three features this PBX has refused are no longer refused upstream**, and the refusals that remain
  are now ours rather than siphon-sip's. The docs that said otherwise are corrected in the same change,
  because this release is what makes them untrue: `cancel_dial` is the one verb a live queue was
  waiting on; `accept_refer` and `replace_peer` take an address-of-record target and the identity
  arguments a dial takes, and `accept_refer {mode: "controller"}` with `complete_refer` lets a transfer
  go out through the organisation's own outbound flow rather than around it; and `play` repeats until
  stopped, which is what music on hold needs. **None of them is wired in this change** — a verb that is
  available is not a feature, and each lands with the live proof its own SIPp scenario gives it.

  **The queue refusal is gone rather than reworded.** It said the stopping of a ring was not wired up,
  which was the truth of that release; this one wires it, so the refusal and its issue code are deleted
  and a flow with a queue in it publishes. See the entry below.

### Added

- **Call queues run on live calls.** A caller waits in a line with hold music, the queue rings the agents
  it chose, and the agent who answers is bridged onto the caller. A flow with a queue block in it
  publishes: `IssueCode::QueueIsSimulatorOnly` and the refusal that carried it are deleted, and so is the
  adapter arm that ended such a call as a flow error at the queue block.

  **The queue engine is unchanged, and so is the simulator.** All four strategies, wrap-up, the agent
  retry pause, priority tiers, dynamic members, position announcements and hold music were finished and
  tested on a logical clock; what was missing was a host for them on a real one. One test definition, two
  backends — the simulator's 179 tests pass untouched, and the four SIPp steps run the same engine against
  the real stack.

  **A queue is the one piece of flow state that is not one call's own**, so it is driven beside the calls
  rather than inside one: a task per organisation-and-queue owning that queue's engine, started when the
  first caller joins and retired once its line has been empty for two minutes. It sends no control verb
  and holds no call. Each caller's own actor is the single owner of its call, issues the verbs the queue
  asks for, and reports back what became of them — so an offer the queue made is answered by the one place
  that knows what happened on the wire.

  **What makes this safe is `cancel_dial`, and it is the whole reason a queue was refused until now.** A
  caller's maximum wait can run out at any instant, and the breakout key can be pressed at any instant —
  both routinely while an agent's phone is ringing. There was no way to stop that ring without ending the
  caller too, so the agent who picked up a moment later was bridged onto a caller who had already gone to
  voicemail or onto a prompt. siphon-sip 1.13.0's `cancel_dial` CANCELs every phone still ringing and
  leaves the caller answered, anchored and free to be dialled for again, and it holds its reply until the
  dial has reported its end — so an accepted cancel means no answer from that ring can still arrive, which
  is what lets the caller be taken out of the line.

  **The race that `cancel_dial` cannot close is arbitrated rather than ignored.** siphon-sip refuses the
  cancel once a phone has answered and its bridge is in motion, which is a caller being connected rather
  than a cancel that failed. A failover is therefore **held** until the ring in flight has settled: an
  agent who answered wins and the caller is connected to them, and a ring that failed releases the
  failover. The hold is bounded by the ring's own timeout plus five seconds, because a caller with a
  failover nothing released would be a caller with nothing driving them.

  **A stopped ring's legs are written out as cancelled rather than as still ringing.** siphon-sip reports
  each CANCELled phone as a branch that failed `cancelled`, and that report loses a race it was never
  going to win: it arrives behind the queue's own "this caller now leaves by the failover route", and a
  flow whose failover hangs up ends the call before the actor reads that far. The call log then showed a
  leg alerting on a call that was over. An accepted `cancel_dial` is knowledge rather than a guess —
  siphon-sip holds its reply until the dial has ended — so every leg still open is closed off from it, and
  a report that does arrive in time still wins.

  **Hold music loops, and the reply is read to prove it did.** `play {repeat: "inf"}` is what siphon-sip
  1.13.0 constructs; before it the token was dropped and the verb still answered `ok`, so a caller heard
  the music once and then silence for the rest of the wait. siphon-sip answers a `play` with the engine's
  duration whenever the engine reported one and an endless prompt reports none, so a duration coming back
  is logged as an error against the call rather than trusted. A queue's ring asks for **no** ringback
  (`ringback: false`), because siphon-sip plays its default on any bridging dial that does not say
  otherwise and a ringback over the hold music supersedes it.

  **An extension's state in the directory is now its registration**, which a queue cannot work without:
  the engine offers a caller only to a member the directory calls available, and every extension read as
  unavailable — so a live queue would have played hold music and rung nobody at all. A member already on
  another call is not told apart here: they are offered the caller, their phone answers busy, and the queue
  rests them and tries the next, which is a wasted ring rather than a wrong one.

- **An Extension status block answers from the registrations on a live call**, which is a second thing
  that fell out of the change above and is worth its own line because it changes a published flow's
  routing. The block takes its `all available` / `some available` / `none available` port from how many of
  the extensions it names are available — and on a live call that was **every time `none available`**,
  because nothing told the directory who was registered. It was the same shape as the queue: a block that
  answers, with an answer that means nothing. A flow with one in it now routes the way its own simulation
  always said it would, which for some flows is a different branch from yesterday.

  **One part of a queue's announcements is not carried out, and it is said rather than quietly dropped.**
  The announcement's own prompt plays to the waiting caller on the interval the queue asks for; the
  caller's *place in the line* is not read out, because speaking a number needs number audio and this
  release has none — prompts are recordings, and nothing composes one from a digit at call time. The place
  is recorded against the call instead, the queue editor says so beside the setting, and the validator
  warns about it at publish time on the queue's own block (`IssueCode::QueuePositionIsNotSpoken`, a
  warning, so it never blocks a publish).

  **A dynamic member still takes no live call**, for the same honest reason and with nothing pretending
  otherwise: a member marked dynamic takes calls only while logged in to the queue, and there is no way to
  log in to a queue in this release — no store, no API and no feature code for it. A queue whose members
  are all dynamic therefore rings nobody live, exactly as it always has, while the simulator's scenarios
  go on saying who is logged in.

- **A transcriber this PBX runs itself, beside one somebody else runs.** The transcription page asked for a
  `wss://` address somebody else operates, which made transcription something only a deployment with a
  second service could have. Transcription now has the two-kind shape a voice bot has had since migration
  0042: an `endpoint` transcriber is what every one was — a WebSocket somebody else serves, reached at its
  address, proving itself with its secret — and a `hosted` one is run by this deployment, in the voice
  runtime that already runs a hosted bot, with no address and no secret of its own.

  **Neither kind is the real one, and the endpoint kind loses nothing** — not a column, not a check, not a
  default. A flow's Transcribe step cannot tell them apart, because it names no transcriber at all; nor can
  anything on the path that starts a transcription, which asks where to dial and is handed one answer or the
  other. A `PUT` that names no kind is an endpoint transcriber, which is the body every client sent before
  this.

  **A hosted transcriber holds no credential, and that is the point of the shape.** It names one of the
  organisation's own recognisers — a row in `ai_models`, which already holds one sealed key per provider —
  and the key is opened per call, in the process, and handed to the runtime over loopback for that call
  alone. Nothing is copied and there is nothing new to rotate. Its `secret` is null, enforced by a database
  CHECK, because a transcriber secret exists to tell one stranger's posts from another's and the runtime is
  not a stranger: it authenticates with the deployment's own runtime token. **Turning an endpoint
  transcriber into a hosted one therefore discards the secret it held**, and the console warns before the
  save; turning it back needs a new one.

  **A language model is optional, and only a summary reaches one.** An organisation that wants transcripts
  and no summaries names none, and then nothing is ever sent to one — a flow step that asks for a summary
  gets the transcript without it, and the runtime says so. Making it required would have meant every
  organisation configuring a provider it may never use.

  **It needs the voice overlay** (`docker-compose.voice.yml`), exactly as a hosted bot does: without it the
  hosted kind cannot be created, the console offers it greyed rather than letting a save be refused, and one
  restored from a dump fails its step by name instead of quietly transcribing nothing. An endpoint
  transcriber is unaffected either way, and an air-gapped install that configures no provider never reaches
  any of this. **Adding the overlay to a running stack restarts siphon-sip**, because `telephony-net` owns
  the namespace and recreating it recreates every joiner — every registration drops until each phone
  refreshes, so announce it.

  Recognition goes through the dialect the organisation's model names: an OpenAI-compatible endpoint, or
  Deepgram, which are exactly the two kinds the PBX can hold a recogniser on. A recogniser the runtime loads
  into its own process is also configurable, and is **shipped and not proven** — the image is built without
  the local models by default, and what is proven is that a brief asking for one on an image that has none is
  refused by name. The Deepgram leg is written against this project's own recorded facts (its `/v1/listen`
  path and its `Token` authorization scheme, both of which already have tests) and is likewise unproven
  against the real service; the OpenAI-compatible leg is what the live harness exercises.

  **What a transcribed call sends is said per kind, and the two sentences are deliberately different.** An
  endpoint transcriber takes both parties' audio off this machine. A hosted one takes it to the deployment's
  own runtime over loopback — so nothing leaves on that hop — and then on to whichever recogniser was named,
  which may be a provider across the internet or may be a model inside this machine. The console prints both
  halves before anything is chosen, and a test holds every kind's, role's and capability's wording apart so
  none of them can come to describe something it is not about.
- **The flow copilot: describe what the calls should do, and get a flow back with one call showing it
  working.** A new Copilot tab in the flow editor takes a few sentences ("calls to the main number hear the
  greeting, then ring reception, and go to voicemail if nobody answers; outside office hours play the closed
  message") and answers with a draft on the canvas, the checker's verdict beside it, and a simulated call
  through it. It needs a model set up for drafting under AI providers; with none it is absent and says so,
  and nothing else changes.

  **The validator is the grading function, and that is the feature rather than the generation.** The model's
  answer is parsed and run through the same `validate()` the editor draws issues from, the simulator honours
  and the publish route enforces. An answer with errors in it goes back to the model with those errors
  quoted — the validator's own codes and messages, not a paraphrase — at most three times in all. A draft
  that does not check out is never offered as though it did: its issues travel with it, and the console
  reads publishability from them and from nothing else. There is no copilot-specific schema, no simplified
  intermediate form and no second validator.

  **And it is shown working, not just produced.** The model proposes the call that demonstrates what the
  description asked for, and that call is run through the same simulator the Simulate panel uses, so the
  answer is a path through the flow rather than a promise about one. A draft with errors is deliberately not
  simulated — a path through a flow nobody can publish is not evidence of anything — and the panel says
  which rather than showing an empty pane.

  **Nothing is published and nothing is saved behind anybody's back.** The draft replaces what is on the
  canvas, joins the undo history, and is stored by the same autosave a hand-drawn edit uses; publishing
  stays the button it already was, with the same revision check and the same immutability. There is no
  "draft and publish".

- **A model can now be set up for drafting call flows**, beside the existing recognisers and language
  models, served by the `v1/chat/completions` and `v1/messages` dialects — so a self-hosted endpoint
  configures exactly as a hosted one does.

  **It is a capability of its own although it calls the same route as a language model, and the reason is
  the disclosure.** A capability here means "what leaves this machine", and these two send entirely
  different things: a language model is sent what was said on a call, while the copilot is sent what an
  administrator typed *plus the organisation's own directory* — its extension numbers and names, trunk
  names, prompt names, voicemail boxes, schedules, toggles and queues. One word for both would have printed
  a false sentence for one of them. Keeping them apart also keeps consent per capability: an organisation
  that set a language model up to summarise its transcripts has not thereby agreed to send its directory
  anywhere.

  **What leaves is said plainly, in Rust, and travels with the thing.** The sentence comes from
  `Capability::sends` beside the code that builds the request, so the console cannot show the copilot — or
  the offer to configure it — without it, and it cannot drift into the prompt generator's much narrower
  claim. The copilot sends no caller's audio, no recording, no transcript and no call detail: it does not
  read calls, and a test holds its wording apart from all three other capabilities.

  **A narrower choice is offered beside it.** Asked to work from the flow language alone, the copilot is
  sent the description and nothing of the organisation at all, and the draft comes back naming placeholders
  to replace in the editor. It is not free — the draft needs work — so it is a choice rather than the
  default, and the copilot stops rather than spending its attempts asking a model to invent names it was
  deliberately never given.

- **A phone that presses transfer is answered at once instead of failing silently.** A desk phone transfers a
  call by sending a `REFER`, which siphon-sip holds un-answered while it waits to be told what to do with it.
  siphon-pbx answered neither way, so the request sat for the three-second decision deadline and was then
  declined on our behalf — three seconds of nothing on the phone, and no trace in siphon-pbx's own log that a
  transfer had been asked for at all. Now the request is read, the asking party is authorised, the target is
  resolved, and the `REFER` is answered in milliseconds with a line saying what was wanted and why it was
  refused.

  **Who may ask is settled exactly as it is for a call out: by the connection the signalling arrived on.** A
  transfer target may be a chargeable destination, so a transfer is an outbound call somebody pays for and is
  gated the same way rather than through a second set of rules. Nothing the asking party writes is read —
  not the `From`, not the Request-URI host, not the `Referred-By` — because all three are the sender's to
  choose. A party with no live registration behind its source is refused `403`, and so is a registered phone
  belonging to a *different* organisation on the same deployment: that phone is a registered phone to the
  media relay and a stranger to this organisation's extensions, and the two are told apart by extension
  rather than by registration alone. The decision reads no database, so a `REFER` is not a way to make the
  process do a query, and it cannot run out of deadline.

  **No transfer is carried out yet, and the refusal says so with its own status.** Every shape of it is
  blocked in siphon-sip 1.12.0 — a `REFER` on the leg of a call the phone *answered* is declined before a
  controller is told about it; the transfer verbs take a target URI with no address-of-record form, so they
  cannot reach a phone registered over a stream transport, which is every phone here; the leg a transfer
  dials presents the referring extension rather than the trunk's identity, and goes round the organisation's
  outbound flow; and an attended transfer's `Replaces` is never resolved against the dialog siphon-sip is
  itself hosting. All four are specced upstream. A party that is entitled to transfer is refused `603`
  against the `403` above, so the two are distinguishable on the wire — which is also what keeps a test of
  the refusal from passing against a release that answers nothing. The reason phrase is deliberately not
  siphon-sip's own `Decline`, so a capture says which of the two answered.

  Declining leaves the call exactly as it was; the two parties keep talking and the flow is untouched.

- **A busy lamp: a phone can watch another extension and see it ringing, in a call, or idle.** The
  `dialog` event package of RFC 4235, which desk phones have been asking this deployment for all along
  and getting `489 Bad Event` for — about a fifth of all the SIP it was handling, since a refused phone
  retries for ever. Serving it both lights the lamp keys and retires that traffic.

  **Who may watch whom is the security decision here, and it is not message-waiting's rule.** A mailbox
  light serves only a phone's own mailbox; a busy lamp exists to watch somebody else, so "the subscriber
  is the target" cannot be the rule. What replaces it: the subscriber and the extension it asks for must
  **both** be extensions of the one organisation the digest realm resolves to. That is the boundary
  between two organisations sharing a deployment, and crossing it in either direction is refused.
  Within an organisation any extension may watch any other, because a lamp key is provisioned per phone
  and the phone already decides what it shows — an explicit watch list would be a second place to
  configure the same thing.

  **The states come from the control plane, never from this side's guess at its own calls.** siphon-pbx
  sees one outcome for a whole forked dial, so it cannot say which member of a ring group is ringing,
  which answered and which was cancelled — which is exactly what a lamp shows. siphon-sip watches each
  leg's own dialog and reports it. A state or a direction this release does not recognise leaves the
  lamp as it is rather than being read as idle, because a lamp guessing is worse than a lamp late.

  **Two things to know before deploying it.** Subscribing to that event class makes siphon-sip add its
  own Record-Route to a relayed or forked INVITE involving a registered address-of-record — that is how
  the BYE comes back to it, it is what RFC 3261 section 16.6 step 4 is for, and it is a change to what
  leaves the box. And the index of who watches what is held **in memory**, with no migration: everything
  in it is derived from subscribe dialogs siphon-sip itself loses on restart, so a table would persist an
  index to state that cannot. The cost is paid where it falls — a dialog subscription is granted five
  minutes rather than message-waiting's hour, because that window is how long a siphon-pbx restart
  leaves a lamp stale.

  **A lamp shows calls coming in, not calls going out, and that is measured rather than designed.** A
  call to an extension is attributed to it by the dial's own `{aor}` target, which is always right. A
  call it places is attributed by siphon-sip matching the INVITE against a live binding of the address
  in its From, and that match compares a whole socket address — the source port included — so it holds
  only while a phone reuses one port for its REGISTER and its INVITEs. With no script challenging an
  INVITE, as this deployment has none, that is the only arm of the match left. End to end the incoming
  direction reports `trying`, `early`, `confirmed` and `terminated` while the outgoing direction reports
  nothing at all, and nothing logs. The suite pins that the other way round, so the day it starts working
  a named step fails and says to remove the limitation. Deriving the outgoing direction from this side's
  own call state was rejected: it has one outcome for a whole forked dial, so it could not tell a ring
  group's members apart, which is the case a lamp exists for.

  **The body is validated by two decoders that are not ours, and one of them is not enough.** An
  unclosed element is byte-identical to a sound document in Wireshark's output — same tags, same
  attributes, no complaint — while libxml2 and expat reject it, and tshark does not resolve entity
  references at all, so it cannot say that `&amp;` means `&`. So an XML parser checks well-formedness and
  what the escaping means, and tshark checks the SIP-level facts an XML parser cannot see: that the body
  is framed correctly in a real NOTIFY and that Wireshark's own parser reads back the entity, the
  direction, the state and the tags intended. Wireshark does not know `application/dialog-info+xml`, so
  the test ships the Lua that registers it. Each malformed body a plausible encoder would emit is
  asserted to be refused, so a green run means the checks can tell sound from broken.

- **A phone can dial a code to flip an override, without anybody opening the console.** A feature code is
  a dialled string that is a feature rather than a destination: claim `*72` on the new Feature codes page,
  point it at one of the organisation's overrides, and dialling it from a desk phone puts the office into
  night service. A code can turn an override on, turn it off, or flip it, and can play a prompt of the
  organisation's own to say that it worked.

  **A code belongs to its organisation, and only its own phones can reach one.** Every organisation can
  claim `*72` and each one's reaches its own override — which is the reason a code is not stored the way a
  DID is, since a number leads to one flow on the whole system and a code could then have belonged to
  exactly one organisation on the deployment. The organisation a dialled code is read against is the one
  whose registered phone placed the call, taken from the registrar and never from the host in the
  Request-URI, which anybody on the internet can put what they like in. A code dialled from an
  unregistered source, or from a phone of another organisation, reaches nothing and is answered exactly as
  an unknown number is today.

  **A code can never shadow an extension or a number.** It has to start with `*` or `#`, which puts it
  outside all three of the namespaces that route a call: a flow's claimed number is digits with an
  optional `+`, an extension is 2 to 6 digits, and a block of numbers is 7 to 15. So there is no
  precedence to get wrong — no dialled string can match a code and anything else — and a test holds the
  four rules together across the crate boundary rather than leaving them to agree by habit.

  **A new Set override block comes with it**, and is the half the flow model has always promised: the
  Override block reads a switch and branches, and this one sets it. It is what a feature code runs, and it
  is worth having on its own account — an IVR option that closes the office early wants the same effect.
  It waits for the write and has a `failed` port, so a switch that could not be moved sends the call
  somewhere the author chose instead of carrying on as though it had. Nothing is played on that port: the
  one thing worse than silence is being told the office is closed when it is not.

  An override cannot be deleted while a feature code flips it, and the refusal names the code.

- **A call is transcribed, including the conversation and not only the part before it.** A flow's transcribe
  step streams a copy of the call's audio to a transcription service the organisation configures, which
  posts the finished transcript back when the call is over. Both parties, as two interleaved channels, so
  which of them said something comes from the channel the samples arrived on rather than from a model's
  guess.

  **The part that was missing was the conversation, and it is worth saying why.** A copy taken when the step
  runs carries the caller alone — the media engine has no second party to interleave yet, so it degrades a
  request for both legs to caller-only — and siphon-sip's own bridge plan detaches that copy when a second
  party is joined to the caller. So a transcript made from it is a transcript of the greeting, and it reads
  as a complete transcript of the call: the verb was accepted, the socket carried audio, the row landed.
  The copy is now started again the moment the two parties are joined, which is the only point at which a
  conversation exists to copy. Proven against a real stack on the engine dialling the service twice for one
  call, the second stream carrying audio on both channels — not on a transcript having arrived, which the
  half that already worked would satisfy.

  **The step is the consent and the only consent.** Nothing is transcribed unless a flow the call ran
  through has a transcribe step in it; configuring a transcriber transcribes nothing by itself, and there is
  no organisation-wide setting that turns it on. An organisation that has configured none is the ordinary
  state: the step takes its `failed` port and the call carries on exactly as it would with the step removed,
  with the reason in the call's own trace.

  **The console says what leaves the machine, in the words the code uses.** Transcribing sends both parties'
  voices as audio, continuously, for as long as the call lasts — a materially bigger thing to agree to than
  writing a prompt, which sends one sentence somebody typed, once — and asking for a summary sends the
  finished transcript on to a language model, which is a second decision and is per flow. Those sentences
  come from the server beside the code that sends them rather than from the browser, so they cannot drift
  into the gentler wording.

  A caller's voice may cross the network only over `wss://`, or to a loopback address written out; the
  transcriber's secret is sealed under the master key, goes in and never comes back out, and a transcriber
  with none stored has every transcript it posts refused, because nothing could then tell its posts from a
  stranger's. What a transcript carries is bounded and sorted on the way in, and nothing branches on it: a
  transcript is displayed and stored, never acted on.
- **A call can be recorded, and its audio is kept against the call.** A new **Record** step in a flow
  starts recording from that point on. It is the only switch: there is no organisation-wide setting, no
  per-extension setting and no per-trunk setting that turns recording on, so the answer to "was this call
  recorded, and why" is the flow the call took — which is versioned, immutable once published, and pinned
  per call. A switch kept anywhere else would answer that question from state nobody can reconstruct
  afterwards.

  The step offers a **notice played to both parties before the recording starts**, because telling people
  is a legal requirement in a great many places. It is offered and not forced: where the obligation falls,
  and whom it binds, differ by jurisdiction and by who is calling whom, and a PBX that imposed an
  announcement on a call that does not need one would be making a legal judgement it is not in a position
  to make. The notice plays before the recording opens, so the recording holds the conversation and not the
  notice about itself; a notice that could not be played takes the step's **not recorded** port rather than
  recording anyway.

  A recording is read back on the call in the call log, with a player, a download and a delete. An operator
  acting as an organisation from the console sees that a call was recorded, in how many parts and of what
  length, and **gets no player, no download and no delete** — the same line already drawn around voicemail
  audio and transcripts. A member hears the recording of a call they placed, one their own phone answered,
  or one that ended in a mailbox of theirs, and nothing else.

  **The step answers the call**, because a recording is written from the media engine's own session for it
  and an unanswered caller has none. A flow that records before it rings therefore rings by bridging a
  phone onto that answer, so the caller hears this PBX's ringback rather than the phone's own, and is
  billed from the Record step.

  **A recorded call's audio arrives in parts, and that is the media engine's doing rather than a choice.**
  A recording is attached to the engine's session for a call; joining a second party to an answered caller
  replaces that session, which closes the recording. There is no verb that moves one and no append, so the
  recording is asked for again against the new session and carries on as a new part. The parts are numbered
  and play back to back, with a gap of about a second where the two were being connected — the console says
  how many there are for exactly that reason. They are not stitched into one file: the parts can
  legitimately differ in sample rate, so stitching would mean a resampler in the storage path, which is a
  place for audio to be quietly ruined.

  **A recording and a transcript can be on one call together; a recording and a voice bot cannot.** The
  media engine refuses to hand a leg to a bot while something is reading that leg's audio, so a flow that
  can reach a voice block with a recording already running is **refused at publish** rather than failing on
  a live call. A bot on the Record step's **not recorded** port is allowed, because nothing is recording
  that call. A bot followed by a recording is allowed too: the flow takes the audio back on the way in.

  **A limit this shipped with has since been lifted upstream, and the engine bump below is what lifts
  it:** the media engine could not record a call whose two parties were both encrypted and shared a codec,
  because it relayed their packets without ever decoding them. Phones here negotiate SRTP when they are
  offered TLS, which is the arrangement to want, so for such a call the part before the second party
  joined was recorded and the conversation was not. It was said plainly — an `error` naming the reason,
  and a call whose parts stop before it did — rather than leaving a call that read as recorded and was
  not, and the call itself was never affected. Forcing the decoded pipeline from here was considered and
  refused as the way round it: a configuration flag used for a side effect it does not name, a full
  transcode on every recorded call, and paying for it on every prompt and menu leg to reach the one that
  needs it. Waiting for the engine was the right call and the engine now does it properly.

  **Retention is not optional and belongs to the deployment.** `SIPHON_PBX_RECORDING_RETENTION_DAYS`
  defaults to 30 days and may not exceed 366. Recorded audio is roughly 960 KB a minute, so a hundred
  recorded three-minute calls a day is about 280 MB a day; a sweep every six hours deletes what is past the
  window and logs what is still held, so what recording costs a disk is visible rather than discovered. The
  same sweep removes engine recordings on the shared volume that no import ever came back for — those are
  audio that was captured and lost, so each one is reported at `error` level rather than quietly cleaned up.

- **What a carrier is offered for its media now comes from its own trunk, not from who is calling.** A call
  out is anchored at the media relay under one profile that describes both parties, and until now that whole
  profile was chosen by caller origin alone: one for a caller that is one of the organisation's own phones
  and another for anything else. The carrier's own leg was shaped by that same choice, so the transport a
  carrier was offered fell out of the caller's NAT situation. Those are two unrelated questions. The
  caller's half still follows the caller — a phone behind NAT needs its leg gated on the address its
  signalling came from, or the relay refuses everything it sends — and the carrier's half now follows the
  trunk.

  A trunk's **Media** setting takes it from the signalling transport by default: SRTP for a carrier reached
  over TLS, plain RTP over UDP or TCP. It can also be named outright, because TLS is hop-by-hop and mandates
  nothing about the streams its SDP describes, and a carrier that signals over TLS and takes plain RTP is a
  real thing that would otherwise be unreachable. Neither carrier profile opens its gate or hints the
  carrier's own leg: a carrier signals an address its media really leaves, and `symmetric` is read from the
  half that governs both legs, so there is no way to loosen a caller's gate here without loosening a public
  carrier's.

  **No trunk carrying calls today changes what it is offered.** A UDP or TCP trunk resolves to the plain RTP
  it already had, and a TLS trunk that predates this release is pinned to plain by the migration rather than
  moved to SRTP on a deploy — one-way audio with a clean SIP ladder is not a thing to risk for a default. The
  inference applies to trunks created from here on, and an existing TLS trunk moves only when an operator
  asks it to.

  **This does not fix the mid-call fault where a carrier's re-INVITE loses its audio.** That one is upstream:
  a re-offer is shaped by the profile's `offer` half whichever party re-offered, so the source hint written
  for the caller is applied to the carrier. The profile is per-dial with two halves and a per-trunk choice
  cannot reach that path.

- **An invite's one-time link is emailed to the invited address when a mail server is set up.** All three
  kinds: somebody an administrator invites to the organisation (through the organisation's own mail server,
  or the instance default when it has none), another operator, and an organisation's first administrator
  (both through the instance default, since they are the operator's mail). The email is plain text: who
  invited them, to which organisation and as what, the link on a line of its own, when it expires on the
  organisation's clock, and that it works once.

  **The invite never depends on the email.** It is made first, and its link is still shown once to whoever
  issued it, exactly as before. The answer now says what became of the email in `emailed`: `sent`,
  `not_configured`, or `failed` with the mail server's own words in `email_error`, and the page says the
  same in plain words above the link. A server that has stopped answering holds the request for at most
  15 seconds. Nothing is retried and nothing is queued: only a hash of the token is stored, so the link
  cannot be written again later, and a queue would have to keep it in clear. Sending it again is inviting
  the address again, which makes a new link, voids the old one and emails the new one. The link and its
  token are in neither the audit log nor the server's log. No migration.

- **The PBX runs voice bots itself, on its own providers, and a bot at somebody else's endpoint stays exactly
  what it was.** A voice bot is now one of two kinds, and neither is a fallback for the other: an *endpoint*
  bot is a WebSocket somebody else serves, with an address and a secret, running its own recognition, model
  and voice; a *hosted* bot is one this deployment runs, with no address of its own, naming which of the
  organisation's existing AI providers hear the caller, decide what to say and speak. A flow's voice block
  names a bot and cannot tell the two apart, so every flow, every simulator case and every SIPp scenario
  written for a bot works for either.

  **A hosted bot holds no credential, and nothing new is stored anywhere.** It names rows in `ai_providers`
  and `ai_voices` that already exist, each with the one sealed key an organisation already rotates. Those
  keys are opened per call, in the request that serves that call's brief, handed to the runtime over
  loopback, and dropped when the response is written. The session store has never held a credential and does
  not now, so a bot reading its brief twice costs two unsealings rather than one key held for a whole call.
  A hosted bot has no secret of its own at all: the database refuses to store one, and it authenticates as
  the deployment's own voice runtime, whose token is a file in the secrets volume.

  **Which credential opens a brief is decided by the kind of bot, exclusively.** An endpoint bot's session is
  opened by that bot's own secret and by nothing else, as before. A hosted bot's session is opened by the
  runtime's token and by nothing else. So the runtime's token is not a master key over other people's bots,
  and a bot secret — which an operator typed and may have written down — cannot reach a brief carrying this
  organisation's provider keys.

- **The runtime itself, as an opt-in compose layer.** `deploy/docker-compose.voice.yml` adds one container
  built from `deploy/voice-runtime/`: a pipecat pipeline speaking siphon-rtp's own media wire, stateless, one
  pipeline per call, nothing about a tenant configured in it and nothing written to disk. It joins the
  telephony namespace, so the engine dials it on loopback and it reads a brief on loopback. Without the layer
  the stack is exactly what it was: no hosted bot can be created, the refusal names what to set, and one
  restored from a dump takes its flow's unavailable port with a line saying why.

- **What a bot sends is said where a bot is configured, and it reads differently from a prompt's
  disclosure.** Generating a prompt sends the words an administrator typed, once. A bot sends the caller's
  voice as audio, continuously, from the moment it answers until the call ends, and what they said as text on
  every turn of the conversation. The console prints a sentence per job that the server wrote, and names the
  hosts those jobs will reach, so no claim about what leaves the machine exists twice.

- **Models that run inside the runtime's own process are shipped and configurable, and have not been proven.**
  Building the image with `SIPHON_PBX_VOICE_LOCAL_MODELS=1` adds whisper and kokoro, which brings torch and
  onnxruntime and takes it from a few hundred megabytes into the gigabytes. The code that loads them is real
  and the identifier an administrator gives reaches the model, but no call on any host this project has has
  ever run through one: they cannot run in CI and they will not run on a small instance. What *is* proven, on
  a live call, is the refusal: a runtime built without them refuses such a brief by name, the flow takes its
  unavailable port, and the provider is never reached at all. The console labels the option "not yet proven"
  rather than offering it as a choice like any other.

- **Two limits of the `openai-compatible` voice, both recorded where they bite.** That dialect's synthesiser
  checks the voice identifier against the hosted vendor's own list and refuses anything else, so a
  self-hosted endpoint serving a voice of its own cannot be reached through it; and the hosted endpoint's PCM
  rate is fixed whatever rate is asked for, while the frames are labelled with the rate asked for, so against
  that one endpoint the voice plays slow and low. Cartesia, Deepgram and a self-hosted endpoint honouring the
  requested rate are the three that are right today.

### Changed

- **siphon-rtp 0.12.1, and a recorded call between two encrypted parties is recorded all the way
  through.** Every phone here negotiates SRTP when it is offered TLS, so a phone-to-anything call joins
  two encrypted parties, and the engine relayed that pair without ever decoding it. There was nothing for
  a recording to read, so it was refused the moment the two could hear each other and a recorded call kept
  only the part before the bridge. The engine now taps the plaintext it already holds at each side of such
  a bridge, so the recording carries on as a second part exactly as it does for a plain-RTP carrier. This
  is the commonest shape on a live deployment, so it is the half of recording that was missing rather than
  an edge of it.

  **Nothing here changed to make it work, and that is worth stating.** A recording never did survive a
  bridge in the engine: the bridged call is a new call and the anchored one is torn down with its
  recording, so the second part has always been siphon-pbx asking again against the new session. What was
  refused was that asking. The e2e step that pinned the old behaviour at one part now asserts two, and
  asserts the engine's own `decoded recording started on a crypto bridge` beside it — that line is logged
  on the plaintext-tap path and on no other, so the step cannot pass by a call quietly negotiating plain
  RTP, which would store two parts and satisfy every other assertion while proving nothing. Measured
  across the bridge: 1600 ms in the first part and 2960 ms in the second, both decoding to non-silent PCM.
  The step says out loud what it does not prove — SIPp cannot encrypt, so that phone sends no media and
  the second part is the caller mixed against its silence; the callee's own direction stays proven by the
  plain-RTP step, where the fake carrier streams a real capture.

  **A hazard this release was going to wake was fixed in the same release.** A bridged call is tapped at
  its plaintext, and the endpoint used to hold a single tap that every attach replaced and every detach
  cleared, so a recording and a transcript on one bridged call would have silenced each other — harmless
  only because recording such a call was refused outright. The engine now keys taps by consumer, so the
  two coexist and each is removed by its own tag. A flow may ask for both, and could already, so this
  would have been a live fault the day the refusal lifted.

  **One upstream change to know about even though nothing here trips on it:** a leg offered plain `RTP/AVP`
  that answers `RTP/SAVP` with its own key is now refused at the answer rather than relayed as plain. The
  old behaviour forwarded one party's ciphertext to a party that had negotiated plain RTP and handed that
  party the other's key. Every media profile here that expects an encrypted answer already offers SRTP, so
  the whole ring, prompt, transfer and recording suite passes unchanged against the new engine; the
  refusal would only bite a profile that offered a phone plain RTP and relied on its SRTP answer working
  anyway.

- **The control-plane client is on 0.7.0, and the four dial events are read as the typed ones they have
  become.** The bump is what makes an application-level event reachable at all: an event about the
  deployment rather than about a call carries no channel, and 0.5.0's event router dropped exactly those —
  silently, with no log, in the arm that routes everything it has no typed variant for. 0.7.0 routes a
  channel-less frame to an application-event handler instead. Nothing in this release subscribes to one
  yet; the busy-lamp work that does is separate, because subscribing has a wire side-effect of its own.

  **The bump is not source-neutral, and the part that matters is invisible to the compiler.** 0.7.0 gives
  `DialBranch`, `DialBranchFailed`, `DialAnswered` and `DialFailed` typed variants. All four were reached
  for here as opaque event *names*, which is how they used to arrive, so after the bump those arms matched
  nothing: the events still arrived and were logged as needing no action. A ring would never have reported
  answered, and a dial's failure would never have reached the busy, unreachable or no-answer port — a call
  left with nothing driving it. It compiles cleanly either way, and no test built on the control-plane fake
  can see it, because those script a call's inputs directly and never come through the event mapping.

  What caught it was an existing test that pins both directions of this exact mistake, written after a
  voice-bot event was reached for the other way round. Its control line asserted that `DialFailed` really
  was an opaque name — true until 0.7.0 — so the bump turned that line red. The control is now
  `RecordingFinished`, which this release still reads as a name, so pinning it stays load-bearing.

  The event mapping is now a function of its own rather than a match inside the forwarding loop, so it can
  be driven with frames built from upstream's own payload shape. Two tests cover it: a dial that answers and
  a dial that fails both reach the flow, and the engine's `MediaStarted` and `MediaSummary` — two channel
  events this release has no use for — mean nothing to it, neither an end nor a failure. `MediaSummary` is
  the sharper of those, since it can arrive up to 30 seconds after the call has already ended.

- **A flow with a queue block in it is refused at publish, rather than failing the first caller that reaches
  one.** Queues have always been simulator-only, and until now that was discovered on the line: an operator
  could build a queue, publish the flow, and every caller reaching it got a flow error. The refusal names
  what is missing, on the queue's own block, where the person who can do something about it reads it.

  **Nothing about designing or testing a queue changes.** The simulator asks the validator nothing, which is
  why this is tolerable: a queue is still drawn on the canvas, still simulated with its strategies, wrap-up,
  hold music, announcements, retry pause and dynamic members, and still asserted on in every one of those
  tests. What it cannot do is take a live call.

  **Why it is not working instead, since the engine is finished.** Ringing an agent for a queued caller is a
  bridging dial on the caller the queue already answered, and that part works — the phone that answers is
  joined to the caller and the losers are cancelled. There is no way to *stop* such a dial: every verb that
  could is the caller's own end, a merely-ringing branch has no channel to address, and a second dial on the
  same caller is refused rather than superseding the first. A queue has to take an offer back, because the
  caller leaves the line while a phone is still ringing all the time — a maximum wait running out, the
  breakout key, the last agent going away. Without that, the agent who picks up a second later is bridged
  onto a caller the flow has already sent to its failover route, landing in a voicemail recording or on a
  prompt. A queue that misconnects calls is worse than one that says it is not ready, so this says so.
  Specced upstream; the refusal comes out the day it lands.

- **Removing an AI model or voice a hosted bot uses is refused, naming the bots.** The composite references
  would refuse it anyway; what changed is that the refusal is a sentence rather than a constraint name, so an
  administrator is told which bots would go quiet. The same for the provider they sit on, which would take
  them with it.


- **siphon-sip 1.12.0 and siphon-rtp 0.11.0, and a bot reached behind a greeting now hears the call exactly
  as one that answered it does.** The two versions go together: 1.12.0 speaks the 0.11 engine protocol.

  **A voice bot the flow attaches to a call it already answered used to run on the engine's bare defaults.**
  A takeover negotiated in the `200` is configured by the media profile the answer names, but a runtime
  attach carried no profile at all — so a bot behind a greeting got the line's own narrowband rate with noise
  suppression, echo cancellation, voice-activity detection and **barge-in** all off, while the same bot named
  at answer time got every one of them. Barge-in and the detector are how a bot knows the caller has stopped
  talking and how it stops when the caller starts, so this was a measurably worse conversation and not a
  detail. It was measured rather than inferred: 8 kHz on the attach path against 16 kHz on the answering one.

  `stream_start {mode: "bridge"}` takes a media profile now, and siphon-pbx names the same one it names when
  a bot answers, chosen by the same rule from where the caller is. siphon-sip resolves it to that profile's
  **answer half** — the flags the answering path hands the engine — and the engine reads the bridge's wire
  rate and uplink processing off it through the same function either way. The live end-to-end test asserts
  the attached bot's media **equals what the answering path reported**, rather than checking each against a
  number of its own, so the two drifting apart together cannot pass.

  One difference remains, and it belongs to the leg rather than to the bot: a call that was already answered
  keeps the ingress source gate its anchor profile set, since the leg was built before the bot was named.
  That is the gate the greeting was already heard through.

- **The warning about a bot behind a greeting is deleted, not reworded.** Every clause of it was about the
  missing profile, so it is now false rather than merely pessimistic. Such a flow validates clean and
  publishes with nothing said about it. `bot_behind_an_answer` no longer appears in a flow's validation.

- **The voice block's own description in the editor was a lie on two counts and has been rewritten.** It said
  nothing could be played to the caller before the bot and nothing needing the audio back could follow it.
  Both stopped being true with siphon-rtp 0.10.0, which let the engine hand a leg to a bot and take it back.
  It now says what an author actually has to know: the call is answered from here on, a greeting may precede
  the bot, and a prompt, a recording or ringing somebody may follow it.

- **The System view's siphon-sip log holds the ordinary lines of a call, not only its warnings.** That ring
  was WARN-and-above with no way to widen it and no query parameters, so a call that went perfectly left
  nothing behind at all and an empty pane could not be told from a node that had logged nothing. siphon-pbx
  now configures a second ring down to `info`, siphon-sip reports **which level it retained** beside the
  records, and the pane says so — so an empty list reads as the absence of anything at that level rather than
  as an absence of information. Both logs on that page share one level filter, and siphon-sip's half of it is
  passed to siphon-sip, so a page of warnings is the newest warnings rather than the newest of everything
  with the warnings filtered out of it.

  **The reader stays bounded, deliberately:** the retained set upstream is nine times what an unparameterised
  read could return, so the request now carries a `limit` and the same ceiling is applied again to what
  arrives. The byte ceiling, the record cap and the per-field caps are unchanged.

- **siphon-sip's list of blocked sources now says when it is not watching at all.** `GET /admin/bans`
  answered an empty list both when nothing was banned and when the ban store was not configured, and nothing
  on the read side of that API told the two apart. It answers 404 for the second case now, which siphon-pbx
  reads as "not watching" — not as a failure and not as a missing endpoint. An empty list therefore means
  what the console has always drawn it as, and now means it as a fact rather than as an inference from
  siphon-pbx having rendered the store itself.

- **An unusable admin listen address now stops siphon-sip rather than quietly costing it a listener**, so the
  rendering guard that refuses one is load-bearing for calls and not only for the console. Nothing about the
  rendered value changed; what changed is the cost of getting it wrong, and that is written where the guard
  is.

### Added

- **Several voice bots per organisation, each with a name, and a flow says which one it wants.** There was
  one bot per organisation, on the reasoning that a bot is a service beside the PBX and so there is one of
  it the way there is one dialling plan. That is what has changed: a bot is a record now, not a setting. An
  organisation can run a receptionist and an out-of-hours assistant and one per language, and the voice and
  spoken-menu blocks each name the bot they hand the caller to. They live on a Voice bots page of their own
  beside AI providers, because a list to choose from is not a setting.

  A flow names a bot by its **id**, never by its name, so renaming one leaves every published flow pointing
  at the same bot.

  **A version published before a flow could say which bot keeps working, and the rule is written down
  rather than incidental:** a voice block that names no bot resolves to the organisation's bot while it has
  **exactly one**, and resolves to nothing once there are several. The validator and the executor ask one
  function for that, so a flow the editor accepts is a flow the executor runs the same way. Two things
  follow, both refusals rather than surprises: adding a **second** bot is refused while a live flow version
  leaves a voice block unnamed, naming the flows to publish first — otherwise every call reaching that block
  would start taking its unavailable port with nobody watching; and **deleting a bot a flow names is
  refused**, naming the flow, because a published version is immutable and could never be pointed somewhere
  else. A block that names no bot holds no such reference, so removing an organisation's last bot still
  leaves those blocks taking the unavailable port, which is what having no bot has always meant.

  **A session belongs to one bot, not to an organisation.** The per-call brief a bot reads, and the report
  it makes, are authenticated against the secret of the bot the session was minted for — so one bot's
  secret opens neither a sibling's session nor another organisation's, and both are refused exactly as an
  unknown token is. Secrets stay write-only and sealed, now bound to the bot's own row.

  `list_directory` on `/mcp` gained the organisation's bots, as id and name only: a document that names a
  bot is unwritable without them, and where a bot is reached is no part of writing a flow.

  Migration 41 gives the bots an id and a name and is **contracting**: a release that knows nothing of
  several bots writes one with `ON CONFLICT (tenant_id)`, which no longer matches a constraint, so every
  running instance must be on this release before it is applied. The one bot an organisation already had is
  carried over as a named bot, keeping an id equal to the organisation's — which is what its sealed secret
  is bound to, so it opens afterwards with nothing to re-enter.

- **A trunk change applies the moment it is saved.** siphon-sip re-read the trunks it registers to and the
  carriers a call goes out through on a poll, so saving a trunk meant watching the Trunks page say nothing
  for most of an interval before the change took. siphon-pbx now asks siphon-sip to re-read both the moment
  a trunk is created, changed or deleted, and the change is live in about the time one request takes.

  **The poll has become the backstop rather than the mechanism**, so its interval is a minute where it was
  fifteen seconds. That is what it is now for: a refresh that did not arrive because the admin API is not
  configured, because siphon-sip refused the token, or because it happened to be restarting. A deployment
  in any of those states still applies a trunk change on its own, a little later, with nothing to restart.

  **A trunk write never waits on siphon-sip and never fails because of it.** Saving raises a nudge, which
  cannot block and cannot fail; a task of its own does the asking and the handler never learns the outcome,
  so there is no path by which an unreachable siphon-sip becomes a refused save. Several changes saved
  together collapse into one re-read, because the answer is the whole desired state rather than a delta.

  A refused admin token is said once, loudly, and then not presented again until siphon-pbx restarts:
  siphon-sip scores every refusal toward an auto-ban of the address it came from, so retrying a stale token
  on every save would work siphon-pbx steadily toward banning itself.

- **`deploy/deploy-remote.sh`: build here, deploy there.** A Rust release build is more than a small
  server usually has, so the image is built locally from a clean checkout of a committed ref and shipped
  as a tarball. It backs the database up first and verifies the dump, compares the loaded image's
  filesystem layers against what was built rather than its id (which docker recomputes on load), leaves
  the server's own `.env` untouched, waits for telephony to come up, and prints how to roll back. It
  refuses an arm64 host up front, because the media engine publishes amd64 images only.

### Fixed

- **A phone is challenged only with digest algorithms its credential can be checked against.** A 401
  offered MD5, SHA-256 and SHA-512-256, and the credential view holds a hash for the first two only, so a
  phone that answered the strongest challenge was refused with the right password. It also cost a client
  that does not implement SHA-512-256 and gives up on the whole 401 rather than skipping that one header:
  it stayed unregistered until its own retry timer fired, most of a minute later, and a call to it in that
  window went to voicemail. The challenge now offers MD5 and SHA-256, in that order.

- The README named siphon-sip 1.11.1 and siphon-rtp 0.9.1 while the stack had moved to 1.11.3 and
  0.10.0.

### Changed

- **A host-namespace stack can say which addresses it binds, so two of them fit on one machine.**
  `init-telephony` reads `SIPHON_PBX_SIP_BIND` for siphon-sip's SIP and Prometheus listeners and
  `SIPHON_PBX_TELEPHONY_ADDRESS` for everything internal to the stack — the control plane, the admin API,
  the media engine's control listener, the HEP collector and the siphon-pbx it polls carriers and trunks
  from. Both default to the addresses this stack has always used (`0.0.0.0` and `127.0.0.1`), so a
  deployment that sets neither renders exactly the file it rendered before, and a test asserts that rather
  than leaving it to review. `deploy/docker-compose.host.yml` derives every bind in that shape from the
  two, because there the namespace is the machine and a second stack on it used to take the same real
  ports as the first. The end-to-end run for that shape now gives itself a /24 of `127.0.0.0/8` and derives
  everything from it, so several run side by side and the CI job for it no longer needs a concurrency
  group that cancelled whoever was queued. Note what it does not buy: a wildcard bind anywhere on the
  machine still blocks every address for that port.

- **siphon-sip 1.11.1 to 1.11.3.** Exported RTCP is now filed under each leg's own SIP Call-ID instead of
  the media engine's call id, so a call's quality reports join its signalling in the capture list rather
  than standing alone as an unattributed `media only` exchange. siphon-sip stamps the id itself on every
  offer, answer, re-offer and local answer, so nothing is rendered and no profile field is involved; the
  engine has accepted it since 0.10.0, which this deployment already runs. The release also brings
  `MediaStarted` and `MediaSummary` onto the control rail, offers each bridged leg the media its own
  profile describes (so ringing a phone after a greeting no longer ends in a `488`), pins a bridged leg's
  ingress the way every other answer is pinned, and expands `{call_id}` in a WebSocket URI on every path
  while refusing a misspelt placeholder rather than sending it.

### Added

- **A voice bot can sit anywhere in a flow.** A bot had to be the block that answered the call: the media
  engine refused to hand a leg it had already answered to a bot, and refused to hand a bot's leg back at
  all. So a greeting in front of an assistant could not be drawn, and nothing but another bot or the end of
  the call could follow one. On siphon-rtp 0.10.0 both are lifted, and the flow now gives the bot a leg the
  engine already holds and takes it back on the way into the next block that needs it. A prompt, a menu, a
  mailbox, a ring, a ring group, a call out, a divert and a transcript all work after a bot; a bot handing
  the caller to another bot still re-points the bridge in place, which keeps its wire rate, source gate and
  keying rather than rebuilding it.

  **A bot behind a greeting is warned about, because it is not as good.** That hand-over carries no media
  profile, so the bot hears the call at the line's own sample rate with no noise suppression, echo
  cancellation, voice-activity detection or barge-in — and barge-in is how a bot stops when the caller
  starts. The editor says so on the block, and says the one thing to do about it: let the bot speak the
  greeting itself. Letting a flow publish with a warning is the change here; it used to be refused outright.

  **A transcript already running still refuses the bot**, for a reason that is now a live state rather than
  a pipeline choice: the engine will not take a leg away from its own pipeline while it is copying that
  leg's audio. The other order works, since the flow takes the audio back before the tee is asked for.

- **Voicemail to email.** A mailbox's form has "Email new messages": Off (the default), Notify only, or
  Attach the recording, which says plainly that the recording then leaves the PBX by email. A new message
  goes to whoever holds the extension of a mailbox of its own, or to the members of a shared one, each
  once, and the form names them and warns when there is nobody or no mail server set up. The email says who
  called, when on the organisation's clock, how long, and links to the Voicemail page; a recording over
  10 MB is linked instead of attached. Sending happens in the background from a queue in the database, so a
  slow or unreachable mail server never delays a call, and a restart does not lose a message still to be
  emailed. A server that refuses for a while is retried with backoff for about two hours, without sending
  anybody a second copy; with no mail server set up the message is not retried. `email_delivery` on
  `/api/v1/mailboxes`. Migration 40 is expanding.

- **Members see their own calls and the shared mailboxes they are given.** A member's app gains a Calls
  page: the calls an extension they hold placed, the calls that rang one of their extensions, and the calls
  that ended in a mailbox they read. A call that rang them while a colleague answered is marked missed, and
  what was said on it (transcript and summary) is not shown to them; it is shown for a call they placed or
  answered, or that ended in their mailbox. An administrator gives a shared mailbox to members on the
  mailbox's own form (`PUT /api/v1/mailboxes/{id}/members`); a mailbox of an extension's own is read by
  whoever holds the extension and takes no members. Calls now record which of the organisation's own
  extensions placed them (`caller_extension` in the call log), from the connection the call arrived on;
  calls recorded before this, and calls from anywhere else, have none. A member sees only the legs that
  rang their own phones. Migration 39 is expanding.

- **Outbound email through a configured SMTP server.** The operator console has a Mail page for the
  instance's default server, and an organisation's Settings has an Email card for its own, which overrides
  the default for that organisation and says plainly which server its mail leaves through. Each takes a
  host, port, protection (STARTTLS, required, or TLS from the start; none only to a loopback relay), an
  optional user name and password, and the sender address and name, and each has a "send a test" action
  that reports the server's own reply when it refuses. The password is sealed under the master key and
  never returned. To an operator acting as an organisation a server holding a password is read-only, like
  every other record holding a secret, and sending a test is refused.
  Voicemail to email (above) is the first thing that sends through it; invites by email follow. Adds the `lettre`
  crate. Migration 38 adds the table and is expanding.

- **A trunk that registers with a carrier now takes effect on its own.** Adding, editing, disabling or
  deleting a registering trunk saved the change and then did nothing: an operator had to re-render
  siphon-sip's configuration by hand and restart the SIP service, which drops every phone's registration
  and interrupts every organisation on the machine. A trunk change is now followed while everything keeps
  running.

  siphon-sip reads the trunks it registers to from siphon-pbx over an internal route on the loopback hop
  the two share, the same way it already read the carriers a call goes out through, and reconciles what it
  holds against the answer. A trunk that changed is refreshed in place, keeping its registration identity
  so the carrier sees a refresh and not an unrelated new registration; one that stopped registering, or was
  deleted, is cleared on the carrier with `Expires: 0` rather than left to age out. The answer is the
  complete list, never a delta, and a siphon-pbx that cannot read its trunks refuses the request instead of
  answering with none — an empty answer would mean "de-register everything", which is not what a database
  hiccup should do.

  **The route carries trunk passwords in the clear**, which is what it is for: a registration needs a
  recoverable password, and this is the shape that keeps the sealing to siphon-pbx. It is an internal route
  on the loopback address siphon-sip already reaches siphon-pbx on, it needs the shared token, it refuses
  any request carrying a browser `Origin`, its answer is never cached, and neither the answer nor any
  password in it is ever logged. The two structures that hold a password redact it in their own `Debug`, so
  a log line added later cannot print one by accident.

  **The passwords no longer reach siphon-sip's configuration file at all**, and nothing is written into its
  static registrant list any more. That is not tidiness: siphon-sip's reconcile owns only the entries it
  created, so an address of record still named in the file would be left alone with a warning and the
  polled trunk would never pick up a change. The renderer therefore writes the source and no entries, and
  a test fails if an entry ever appears beside it. The one-shot that renders the file no longer needs the
  master key either.

- **Several users per organisation, as administrators or members.** An organisation had exactly one
  account, which could do everything. A new Users page lets an administrator invite somebody as an
  administrator or a member by a one-time link to the organisation's own hostname (shown once, working
  once for seven days), change a user's role, withdraw an invite and remove a user, which signs them out
  everywhere at once. The Extensions page says who holds each extension. A member signs in to their
  voicemail: the mailboxes of the extensions they hold, where they play and delete messages, and their own
  account page, and nothing else. Every other route answers a member 403 `admin_only`, including any route
  added later unless it is opted in; a mailbox that is not theirs is not found. The organisation always
  keeps an administrator, even when two demote each other at once. Existing accounts become
  administrators. Migration 37 adds roles, the invites and who holds an extension, and is **contracting**:
  a release that knows nothing of roles would treat a member as an administrator, so every running
  instance must be on this release before it is applied.

- **Several operators.** A siphon-pbx could have exactly one operator. The console now has an Operators
  page: invite someone by e-mail address, which makes a one-time link to the operator address that is
  shown once and works for 48 hours, and remove an operator, which signs them out everywhere at once. All
  operators are equal. Nobody removes their own account, which is also what keeps the last operator; two
  operators removing each other at the same moment leave one of them. Invites, joins and removals are in
  the operator's audit log. Migration 36 adds the invites and is expanding.

- **An operator can enter an organisation from the operator console and act as it.** Diagnosing what an
  organisation had actually configured meant reading its rows in the database or asking its administrator
  to share a screen. The console now makes a one-time link into an organisation, which opens on that
  organisation's own hostname and becomes a session there: the organisation's own app, with the operator's
  own name on every change they make.

  **Every change is written into that organisation's audit log as the operator**, with the operator's own
  account id and name beside the organisation's own entries. So the organisation can tell a change it did
  not make from one it did, and so can the operator months later. A change is never recorded against one
  of the organisation's users.

  **Three things are refused even so, each with its own error code so the console can show the affected
  control as unavailable rather than let it fail when it is pressed:**

  - *Deleting anything* (`destructive_in_a_view`). An operator may change an organisation's configuration
    and not throw any of it away, because a deletion is the one thing nobody can undo for them afterwards.
  - *Issuing, rotating or revoking a credential or a secret* (`secret_in_a_view`): a phone's SIP password,
    a provisioning link, an API token, a trunk's password, an AI provider's key, the voice bot's secret.
    These are exactly the ones that would let an operator act as the organisation **after** the session
    ended, outside all of this. A trunk, provider or voice bot that holds such a secret cannot be changed
    at all, since it decides where the secret is sent; one holding none may still be changed.
  - *Opening what a caller said* (`call_content_in_a_view`): a voicemail recording, a transcript, a
    summary. Which messages a mailbox holds, who left them and when, and which calls there were, are all
    read; the audio and the words are not. Recorded human speech is a different category from
    configuration.

  A fourth answer, `no_account_in_a_view`, covers the signed-in account's own way in (its password, its
  second factor, its passkeys): an operator acting as an organisation has no account in it, which is a
  different thing from being refused.

  **The session is time-boxed and visible.** The link lasts five minutes and works once; the session it
  becomes lasts 30 minutes, is held in a cookie of its own so it can neither overwrite nor be mistaken for
  a real session in the same browser, and ends when the operator signs out of the console, when that
  operator session expires or is reset away, or when they leave. A banner on every screen names whose organisation it
  is, counts the time down and carries the way out.

  **The organisation is not notified**, by decision, and entering leaves no audit entry: one server-side
  line records who entered which organisation and when.

- **A flow can claim a block of numbers, and one flow can take every other number an organisation has.**
  Getting a block of numbers from a carrier meant a row per number, and until each one was claimed by hand
  the carrier was answered `404` for numbers the organisation genuinely owned. An inbound block now takes
  ranges of consecutive numbers as well as numbers one by one, and one flow per organisation can be marked
  as taking every other number.

  **A call takes the most specific claim that matches it**: a number named outright, then a block holding
  it, then the catch-all. A number named outright inside somebody's block is allowed and wins, because
  "the block goes to sales except this one desk" is the ordinary thing to want. The first two are ordered
  in the query itself rather than left to whichever row is found first, since a call that quietly reaches
  the wrong department is the failure nobody notices.

  **Two blocks may not hold the same number anywhere on the system**, the same rule a single number has
  always kept. The overlap is refused when the second one is published, naming the flow that already holds
  it, rather than resolved when a call arrives: which of two plausible claims should win is a question only
  the person writing the second can answer. An exclusion constraint holds where two publishes race.

  A block is over E.164 numbers: both ends the same length, at least seven digits and not starting with
  `0`. The length floor is above the longest extension number, so a block can never shadow the internal
  ring an extension resolves to, and refusing a leading zero is what makes a number's value name exactly
  one number — which is why both spellings of a number, with the `+` and without it, land in the same
  block.

  **The catch-all widens nothing.** It has no number to be keyed on, so the organisation is settled first,
  and only the trunk the call arrived over settles it. A call from a source no trunk names is still owed
  nothing and is still dropped in silence; a carrier address two organisations share settles nothing and
  the call is refused as before, rather than being handed to whichever of them sorts first.

- **The operator console shows what the running stack is doing, and can act on three things.** Diagnosing a
  live PBX meant `docker logs` and `docker exec` on the machine. A System view now reads each of the three
  processes where it genuinely has a surface, and says so where it does not.

  **siphon-sip is read through its admin HTTP API, which nothing exposed before.** Its dialogs, B2BUA calls,
  transactions, connections by transport, requests by method, registrations, live calls and security counters
  are none of them on the Prometheus scrape. siphon-pbx now renders that API onto a loopback listener with a
  bearer token of its own (`admin_token`, a sixth secret `init-secrets` creates) and `auth.protect_reads` on,
  because without that field a token gates only the mutating routes and every read — the registration list
  included — stays open to anything that can reach the port. The same token is what *enables* siphon-sip's
  log tail, which it refuses to serve unauthenticated at all.

  **Live calls carry their branches**, each with its target, its status and the code it failed with. That is
  the per-branch outcome a ring group needs and the one thing `dial` never reports: a controller is told the
  dial failed and never which phone answered.

  **Three actions, and only three:** drop a registration, lift a blocked source, end a live call. siphon-sip's
  admin API also drains the node, reloads its script and marks a carrier up or down; none of those is
  reachable from the console, and a test walks the client's whole route list to keep it that way. **Each of
  the three is written into the operator audit log** under the operator's own name, filed against no
  organisation: siphon-sip holds one registrar, one call store and one ban store for every organisation, so
  there is nothing to narrow it to and filing it under a guess would put one organisation's log in front of
  an act that touched all of them.

  **Rates come from the Prometheus the stack already scrapes**, because every number the three components
  expose is a gauge or a counter and a counter is not a rate. The graphs ask for one of six named series, and
  a gap in the data is drawn as a gap rather than as a measured zero.

  **A number nothing measured shows an em dash, never a zero.** siphon-sip writes null for a subsystem this
  deployment does not run, and the media engine withholds its CPU gauge until it has a sample, both
  deliberately — so a zero there would erase the difference between idle and absent. Each panel has three
  states and not two: not configured, unreadable with the reason, or a value.

- **Logs, where each component actually has one.** siphon-sip's own retained warnings, labelled as what they
  are: a fixed-size ring of warnings and errors, no `info`, no search, not scrollback. siphon-pbx keeps the
  last 500 lines of its own log in a bounded ring in memory, filtered by level on the way out. **The media
  engine has no log surface at all** — it writes to its own output and serves only metrics and health — so the
  view says that instead of showing an empty pane.

  A shared log volume, which would have been the obvious arrangement, is not implementable: docker's
  `json-file` driver chooses the path itself under a root-owned directory and `log_opt` takes no path, so
  reading those files means bind-mounting the daemon's container directory as root — close enough to the
  docker socket to be the same decision.

### Changed

- **The media engine is siphon-rtp 0.10.0** (was 0.9.1). Beyond the takeover work above it fixes an
  anchored leg ignoring the source gate the profile asked for, counts dropped datagrams on every userspace
  path instead of only the SDES bridge, writes a recording under a temporary name and renames it into place
  so a half-written file can never be picked up, and refuses a second local answer on a call that already
  has a far leg instead of quietly replacing it.

- **Every container's log is bounded.** Nothing bounded them before: a `json-file` log grows without limit,
  on a disk that also holds Postgres and the capture. Each service is now held to 10 MiB across 3 files.

### Fixed

- **An operator acting as an organisation can no longer redirect a stored secret.** The carve-out stopped
  an operator reading or replacing a trunk's password, an AI provider's key or the voice bot's secret, but
  left everything else about those records theirs to change. So an operator could keep the password and
  move the trunk's host, port or transport, or keep the key and move the provider's base URL or kind, and
  the next registration or generation would send the organisation's secret to a host the operator chose.
  A trunk, provider or voice bot that holds a stored secret is now read-only to an operator as a whole and
  answers `secret_in_a_view`; the whole record rather than a list of fields, so a field added later cannot
  reopen it. The check runs inside the write against the row it has locked. A record holding no secret
  stays an operator's to change, and the console says why a form holding one cannot be saved.

- **The Trunks page no longer claims that a trunk change needs an operator, or that calling out is
  unimplemented.** Both halves of its warning were wrong. Registration changes now apply on their own, and
  outbound calling through trunks has worked for some time, so the banner said a feature people were using
  did not exist. It is gone.

- **A trunk saved or deleted now reaches the flow editor without a page reload.** The Trunks page kept its
  own list, so it always looked right, while the shared directory the flow editor reads is loaded once when
  the app starts. A new trunk was therefore missing from every Dial out and Divert picker for the rest of
  the session — the pickers went on saying "No trunks yet" after the first one was made — and a deleted
  trunk went on being offered, so a flow could be published naming a trunk that no longer exists.

  Signing out also left the previous organisation's trunks in that directory, because the list of what to
  forget was written out by hand and had missed them. It is now derived from the kinds the directory can
  hold, so a kind added later is forgotten without anyone remembering to.

- **A prompt written from text is no longer refused as "the WAV file is cut short".** Every prompt
  generated by a voice failed on the way into the library, although the speech endpoint had answered with
  complete audio and the whole of it had arrived.

  A provider synthesises as it speaks and sends the WAV header before it knows how much audio will follow,
  and a writer that streams cannot seek back to patch a length it has not finished producing, so it leaves
  a placeholder in the header instead: usually `0xFFFFFFFF`, sometimes merely a length that overshoots.
  The parser read that as a promise and refused the file for being shorter than its header claimed. The
  audio chunk is now taken as the bytes that are actually there, which is what every established WAV
  reader does; a declared length can only exceed the file when that chunk is the last thing in it, so
  there is nothing for the clamp to swallow.

  **The format chunk is deliberately not treated the same way.** It is fixed-length metadata a writer
  holds in full before it emits a byte, so one that runs past the end of the file is corruption rather
  than a stream in progress, and a guessed sample rate would mis-decode every sample after it. That stays
  a refusal. An uploaded file cut short in transit is now accepted for the audio it carries rather than
  refused outright, which is the same rule applied to the other way a prompt arrives.

  Audio a voice generated that still will not parse now writes its header and its chunk lengths to the log
  at `warn`, so the next one of these is diagnosable from the log rather than from a reproduction. The head
  only, never the samples.

- **A flow that plays something before it rings can ring somebody.** A greeting, then a menu, then the
  department is the commonest shape a PBX flow has, and until now no call that took it ever reached a
  phone: the announcement answers the caller, the signalling side refuses to ring a B-leg for a caller
  that has been answered, and the ring took its unreachable port without an INVITE going out. Every such
  call landed in voicemail with the phone sitting idle and nothing in the log to say a phone had not been
  tried.

  **The ring now bridges rather than connects when the caller has already been answered.** Each phone is
  placed as a call of its own, the caller hears a ringback while they alert, and the phone that picks up
  first is joined to the caller's existing call; the others ring on until that join succeeds, so a join
  that fails falls back to the next phone to answer rather than dropping the call. A caller that is
  *still waiting* is connected exactly as before, which stays the better path where a flow has the
  choice: nothing is answered before the far end picks up, and the caller hears the callee's own
  ringback. Ring, ring group, Divert and the dial-out block all take it, so forwarding and calling out
  after a prompt work for the same reason ringing does.

  **A flow with a Divert after a prompt is publishable again.** It was refused at publishing time, because
  every call that reached it would have failed; it no longer would, so the refusal is gone.

  Needs siphon-sip 1.11.1, which the telephony stack now pins.

### Added

- **A Divert block: forward a call to an extension or to a number outside, and tell the far end it was
  forwarded.** Forwarding is its own thing rather than a dial-out with a destination typed in, and what
  makes it its own block is the signalling. A diverted leg carries `History-Info` (RFC 7044, the
  standards-track header) and `Diversion` (RFC 5806, informational and deprecated on paper, and what most
  carriers actually parse), naming which of our parties forwarded the call and why — unconditional, busy,
  no answer or unavailable, each as its RFC 4458 cause code (302, 486, 408, 503) and its RFC 5806 reason
  token. That is what lets the far end's own mailbox greet the caller as the person who did not answer,
  and what a carrier reads before forwarding the call on again.

  **The chain is appended to, never replaced.** A call that arrives already diverted goes out carrying
  every hop it has taken with the indexes those hops had, and the new hop on the end; the reason lands on
  the party that has just given up, where RFC 7044 section 10.2 puts it, not on the party being tried
  next. Both headers go out as one comma-separated value each, which is the only shape the control plane
  can carry and which both RFCs allow. A chain a peer wrote is stripped of anything that could end a
  header line before it is passed on, and cut to twenty hops.

  **Which headers a trunk sends is the trunk's own setting** (`diversion_headers`, on the trunk page):
  both by default, either one alone, or neither. A carrier that chokes on one of them is a real failure
  mode and working round it must not need a release. A divert to one of the organisation's own extensions
  sends both, since no trunk is involved and a desk phone reads whichever it understands.

  **The identity work is not undone.** A forwarded call presents whoever is calling, but a carrier rejects
  a number it did not assign, so the trunk's existing "the carrier recognises us by" setting still decides
  the `From` user and the original caller is asserted in `P-Asserted-Identity` beside it.

  **A divert reached before anything answers forwards a caller who is still waiting**, which is the better
  shape: no billing before anybody picks up, and the callee's own ringback reaches the caller. A divert
  *after* an announcement, an IVR menu or a queue is served too — see the ring-after-a-prompt entry above —
  and a divert that is refused at run time anyway ends the call as a flow error naming the verb and the
  refusal rather than reporting a destination that was never reached.
- **A transcribed call keeps its transcript, and the call log shows what was said.** One row per call,
  written after the call is over — the recognising happens on the copy of the audio the media engine
  streamed out while the two parties talked, so there is a transcript only once there is a whole call to
  transcribe. It is a table of its own rather than columns on the call record, because that record is
  written the moment a call ends and must not wait for anything.

  Each stretch of speech carries **who said it**, and that comes from which channel of the stereo tee the
  audio arrived on — channel 0 is the caller, channel 1 the callee — rather than from a model's guess at
  who was speaking. Attribution is therefore structural and cannot be got wrong; it is also why the tee is
  taken as two channels instead of being mixed down to one, which would have thrown the distinction away
  and left diarisation to recover it. The two parties arrive as two separate recognitions and are merged by
  their timestamps, which are on one clock because both channels start at the same instant of the call.

  **A transcript is treated as untrusted input, because that is what it is:** it comes from a service, which
  got it from a provider, which got it from whatever a caller chose to say into a telephone. So there is a
  ceiling on the number of stretches, on each one's text, on the whole transcript and on the summary; what
  is over a ceiling is cut and the transcript **records that it was cut**, because a prefix of a call that
  reads as the whole of it is the kind of wrong nobody notices. Whole stretches go from the end, never a
  sentence cut in half and attributed to whoever spoke it. A stretch that claims to end before it starts is
  widened rather than losing the transcript. And the text is only ever stored and displayed: nothing
  branches on it, no flow port depends on it and no verb is issued because of it, which is what stops a
  caller talking the PBX into something by talking to it.

  In the call log a transcribed call gains a **What was said** panel under its path, with the summary above
  it where one was made. It is read when a call is opened rather than with the list, since a transcript is
  the largest thing a call has and a hundred of them would be megabytes for a column nobody looked at. A
  call with no transcript shows nothing at all — most calls are not transcribed, and a panel saying so on
  every one of them would be noise.

  A transcript belongs to its call and to one organisation: it is keyed on the call, scoped by organisation
  in every read and write, deleted with the call, and a second post for the same call replaces it rather
  than doubling it, so a service that retried cannot produce two.

- **A Transcribe step, so a flow can have its calls transcribed and optionally summarised.** It starts the
  transcription and the call carries straight on: it does not hold the caller while anything is
  recognised, does not answer the call to do it, and costs the conversation nothing. A copy of the audio
  is streamed out while the two parties talk, and the transcript is made when the call ends, which is the
  only moment there is a whole call to transcribe. The block is in the designer in its own **Voice AI**
  family, which exists because what these blocks have in common is not what they do to the call but what
  they send off the machine — the thing an operator most needs to see at a glance on a canvas.

  **The step is the consent, and it is per flow.** Nothing transcribes a call unless a flow it ran through
  has one of these in it. There is no organisation-wide setting that turns it on, and a call whose flow
  does not reach the step sends nothing anywhere. That is also why the block's only option is the
  *summary* and not whether to transcribe: a Transcribe step that did not transcribe would be a setting
  pretending to be a step. The summary is off by default and is a second decision, because it sends the
  finished transcript to a second provider.

  **Two output ports, and `failed` is required rather than optional.** Transcription failing must not fail
  the call, so something has to happen on that path, and an author saying what it is beats the block
  guessing: an office that wants a record of its calls wires `failed` to the same place as `next`, and one
  that may not proceed untranscribed does not. Nothing configured, a media engine that refuses, and
  nothing answering within the step's own two-second deadline all take that port, each with its reason in
  the call's trace — because "not transcribed" is not enough for whoever reads the call afterwards. The
  deadline exists precisely so that a backend which has gone quiet costs the caller two seconds rather
  than the call.

  On the canvas the block says **"call audio leaves"**, or "call audio and transcript leave" with a summary
  on, so somebody reading a flow they did not draw can see what it does without opening it. The form says
  it in full before anything is saved.

  **Not yet live: the adapter half is not connected, and the step says so rather than pretending.** The
  media tee, the per-call session the transcriber reads its configuration from and the endpoint it posts a
  transcript back to are still to come, and that session contract is shared with the voice-bot work rather
  than duplicated. Until then a live call through a flow with this step in it is answered, takes the
  step's `failed` port with a reason naming what is missing, carries on and is recorded — exactly as it
  would be with the step removed. Nothing reports success for work that did not happen.

- **A provider is now a kind *and* a capability, so an organisation can configure a recogniser and a
  language model beside its voices.** Until now every provider was a synthesiser: the kind said which
  dialect to speak and the path was always the one that turns text into audio. It is now the pair that
  decides where a call goes — one account, one base URL and one sealed key can speak text on one path and
  recognise it on another — and `anthropic` joins the kinds, serving a language model and nothing else.
  Recognisers and language models are set up as **models** beside the existing voices, on the same
  providers, with the same credential handling: sealed under the master key, write-only through the API,
  never in a URL, and only ever sent over HTTPS or to a loopback address written out, enforced in Rust and
  in a database CHECK. A recogniser may carry the language it should expect; a language model may not,
  because it takes a transcript in whatever language that already is.

  **What leaves the machine is no longer one sentence, and the console no longer pretends it is.** Speaking
  a prompt sends the text an administrator typed. Recognising speech sends **the recorded audio of a call —
  the callers' own voices**. A language model sends what was said on the call. Those are three different
  things to agree to, so each is stated separately, per provider, with the address it goes to, both in the
  providers table and again on the form before anything is set up. The sentences come from the server rather
  than the browser: a claim about what leaves the machine that lives in the UI drifts from the code that
  builds the request, and this is the one claim in the product that must not. The page's old notice said "No
  call audio and no caller information is sent anywhere", which was true of synthesis and is not true of a
  recogniser, so it was removed rather than qualified — a disclosure that is nearly right is worse than
  none — and a test now asserts that sentence cannot come back.

  **Nothing here turns anything on.** A recogniser and a language model are used only by a call whose flow
  has a Transcribe step in it; putting that step in a flow is the opt-in, for that flow and no other. There
  is no setting here or anywhere else that transcribes calls generally, and the page says so whether or not
  anything is configured. An organisation with no provider remains the normal state.

  **A self-hosted endpoint configures exactly like a hosted one**, which is the point of reaching a provider
  by base URL: the OpenAI-compatible kind serves all three capabilities, so one endpoint on an
  organisation's own hardware can stand in for a hosted service, and a stock build of the usual self-hosted
  server serves recognition and a language model but no synthesis — which is precisely why a capability is
  configured per model rather than inferred from the kind.

  A step names no model: an organisation configures one recogniser and uses it everywhere. None configured
  says so plainly, and more than one is reported as ambiguous rather than resolved by picking the first by
  name, which would send a call's audio somewhere nobody chose.

- **A call's detail shows every leg, not just the one it arrived on.** Each leg a call placed now sits
  beside the caller's own with who was rung, what became of it, its own on-the-wire view and its own pcap —
  so a ring group that went to voicemail finally says which phone declined, which rang out and which was
  cancelled because another answered. The legs themselves are what the entry below records; this is where an
  operator reads them.

- **A call keeps every leg it placed, not just the one it arrived on.** siphon-sip is a back-to-back user
  agent, so each phone or carrier a call rings is its own SIP dialog under a Call-ID siphon-sip generated,
  and nothing on the wire ties it to the call that placed it. Those legs were already in the capture and
  there was no way to find them: diagnosing a ring group meant reading them out of the capture database by
  hand, matching on timestamps. The control plane's per-branch dial events are the join, so each leg is now
  recorded with the call — what was rung, the phone it was rung for, and what became of it — and served
  with it on the call log.

  **Which phone did what, on a ring group.** Four phones ringing and a call that went to voicemail used to
  read as one outcome. Each branch now carries its own: answered, refused by the far end, rang out, or
  cancelled — and that last one matters most, because siphon-sip stopping a phone because another answered
  is nothing like the phone declining, and both used to look the same. A member nobody has registered
  yields no branch and so gets no row: there was nothing on the wire to show.

  **Which phone answered.** An answered call is recorded against the phone that actually picked up. It used
  to be recorded against the first extension of the group, because the control plane did not say; it does,
  from siphon-sip 1.11.0, and that is also what makes an answered call record its outcome precisely at all.

  A leg's captured traffic is claimed for the organisation as the branch is created rather than at the end
  of the call: a claim reaches only a minute back, so claiming at the end would leave a long call's leg with
  its own INVITE outside the window and nothing able to open it. The table it lives in arrives as an
  expanding migration, so a release that knows nothing of it keeps running.

- **Two voice-AI blocks: a voice bot, and a spoken menu the PBX polices.** A flow can hand the caller's
  audio to a bot the organisation runs beside the PBX. The media engine dials the bot's WebSocket,
  decodes the leg to linear PCM on the way up and encodes the bot's speech back into RTP on the way down,
  so the bot never touches RTP, a codec or a jitter buffer — and never touches the call. siphon-pbx owns
  the call from the first packet to the last; what the bot sends back is a fact for the flow to act on,
  not an instruction it carries out.

  **The option set belongs to the flow, and that is the whole of the feature.** A spoken menu declares
  its options, one output port each. The bot is told what they are as a courtesy; when it answers, the
  answer is checked against the ports the block draws and anything else takes `no_match`. So a model that
  invents an option, mishears the question, or is talked by a caller into naming a department it was never
  offered cannot send a call anywhere the flow was not drawn to send it. The check is in the executor
  rather than in the prompt, because a prompt is advice and a port list is not. Matching ignores
  surrounding space and ASCII case — a model asked for `sales` answers `Sales` often enough that treating
  that as a hallucination would protect nothing — and nothing beyond that.

  **What leaves the machine, precisely:** the caller's audio, the block's instructions, and the option
  names and descriptions. No caller number, no name, no organisation detail, and no credentials — the bot
  runs recognition, the model and synthesis itself and holds its own keys for them, so none of ours are
  copied out per call. A bot is configured as one endpoint per organisation, `wss://` or a written-out
  loopback `ws://` and nothing else, because a caller's voice crossing a network in clear text would be
  worse than no feature at all. Its secret is sealed under the master key, write-only through the API, and
  travels in an `Authorization` header — never in a URL. What does travel in the address the engine dials
  is the call's own session token, which is not a credential: it names one live call, grants nothing
  beyond it, and dies when the call leaves the block.

  **What a bot-held call can be routed to today is short, and the designer says so.** Handing the caller
  to a bot makes the bot the caller's media far side, and the media engine will not hand it back — a
  takeover negotiated on the answer *is* the call's media path, so there is no relay to return it to. While
  it is in place the engine refuses every verb that needs the audio itself: playing a prompt, collecting
  keypresses, recording. So a voice block's port may lead to a hang-up, a refusal, a decision block, or
  another bot (which re-points the takeover without renegotiating) — and the validator refuses a flow that
  sends one at an announcement, a voicemail box, a ring or a dial-out, naming what cannot be done rather
  than letting the call fail live. For the same reason a voice block has to be the block that answers the
  call: one placed after a prompt cannot be served, and is refused on the canvas — while a bot *after* a
  ring nobody answered is fine and stays fine, because a ring never answers the caller. Both limits are
  upstream's to lift, and both are written up; when they are, one classification in the validator changes
  and nothing else does — what counts as answering the caller is not restated there, it is read off the
  block kind, the same one definition a divert is checked against.

  **A transcript and a bot cannot share a call, in either order.** A transcript is a copy taken off the
  relay; a bot takeover replaces the relay with the bot. The media engine refuses each in the presence of
  the other, by name and both ways round, so the designer refuses it too rather than letting an operator
  find out live. The rule reads the *port*, not the block: a bot on the transcribe step's `failed` port is
  allowed and stays allowed, because a transcript that could not start attached nothing — that is the
  arrangement worth having, and a rule written at block level would have taken it away while looking right.

  **A phone behind NAT is heard.** A desk phone signals its LAN address and sends from its NAT's public
  binding, so a bot leg's ingress gate is opened rather than pinned to the address the caller advertised,
  and the address its signalling arrived from is what the relay aims at until the phone's first packet
  latches the path. The live test sends the caller's audio from an address its own SDP never names, which
  is the only shape that can tell an open gate from a closed one: a test whose caller sends from the
  address it advertised passes either way, and a closed gate hands the bot silence while the socket, the
  bridge and the bot all report healthy.

- **An INVITE from a source nothing here knows is dropped, not refused.** A SIP port reachable from the
  internet is swept for numbers to defraud, and every probe used to get a `404` — which is the one bit
  the sweep is after, since it separates a number that does not exist from one that is filtered, and it
  costs us a response for every one of theirs. Such a call is now ended without being answered at all
  (siphon-sip 1.11.0's `drop`): no final response, no CANCEL, while the state siphon-sip held for it is
  released all the same, so nothing is left retransmitting. **One packet still precedes it and cannot be
  stopped from this side:** siphon-sip answers every INVITE with an automatic `100 Trying` on its way to
  creating the call (RFC 3261 section 8.2.6.1), before a controller sees it. It says only that something
  is listening, which the sender knew by sending, and nothing about the number dialled — which is the
  bit a sweep is placing the call for. Suppressing it needs an upstream change and is written up as one.

  **Only strangers get silence.** A trunk an organisation configured still gets its `404` when it offers
  a number we do not host, because a carrier that gets silence retries and eventually marks us down, and
  one of our own registered phones dialling a wrong number still gets a final response, because its user
  otherwise hears nothing and is told nothing. The decision is made from the address the call came from
  and nothing else: a domain in the Request-URI is the sender's to write, and a real carrier sends the
  same bare-address Request-URI a scanner does. A trunk is recognised by the address its SIP is already
  sent to or by a source network an operator declared for it — the same two facts the peer exemption
  siphon-sip is given is built from — or, for a host that is a DNS name, by the addresses that name was
  last resolved to (see Fixed, below).

  **A dropped call is still visible.** It is counted on
  `siphon_pbx_calls_ended_total{outcome="dropped"}`, its INVITE stays in the operator's capture the way
  any call no flow took does, and siphon-sip logs and CDRs the drop with its reason. It writes no call
  record: at the tens of thousands of probes a day a swept port takes, a row per probe would be the
  denial of service the drop avoids.
  The warning about a call nothing can route is now rate-limited per source — the first logs at once, and
  the next one past a minute carries the count that went unlogged — so we no longer shout about traffic
  we have decided to ignore.

### Changed

- **A leg with no quality figures no longer says no RTCP was captured**, because that is not what happened.
  The phones and carriers do send receiver reports and the media engine does export them, but it files them
  under the media session's own identifier rather than under the Call-ID of either leg sharing it — so for a
  relayed call no report is ever found under a leg, however many arrived. The console says that instead of
  implying the line was silent. Reading them needs a change in the engine or the signalling, which is
  written up upstream; nothing here can join what nothing names.

- The telephony stack runs siphon-sip 1.11.0, and **an inbound call the caller abandons stops ringing**.
  A `CANCEL` for a call driven over the control plane used to be answered "no such transaction" and
  cancel nothing, so the phones rang on and the flow went to voicemail, recorded the silence, and filed a
  call record claiming it was answered. The caller giving up now ends the call, as it always read as
  doing: the flow hears the hangup at whatever step it had reached, and the record says the caller hung
  up. Nothing on this side compensated for it, so nothing had to be taken out — the hangup path was
  already there and simply never fired.

  **A phone is also told its mailbox changed in the right order.** The `200` accepting a subscription
  used to leave after the first `NOTIFY` that followed it, which a phone has to tolerate and most do;
  now it goes first (RFC 6665 section 4.1.2.3). The end-to-end scenario asserted neither order and still
  does not, because a subscriber must not depend on one.

  **The address of the hop that carries a message-waiting light is set once.** siphon-sip expands
  `${...}` in the http extension's own config from this release, so the port is no longer written out in
  `deploy/siphon-sip/http.yaml` and kept in step by hand with the URL siphon-pbx pushes to; both now come
  from `SIPHON_PBX_SIP_HTTP_LISTEN`. Changing it on one side only is no longer possible, and a listener
  that cannot bind stops siphon-sip at startup instead of leaving the route quietly unreachable.

  **A call out presents the identity this side already asked for.** Each branch names a whole URI, and
  until now only its user part survived: the host was rewritten to the address this machine advertises,
  and the calling extension's display name was left beside it, so a carrier was shown
  `"203" <sip:account@<advertised address>>` where `<sip:account@<the carrier's own host>>` was meant.
  The host is honoured from this release, the display name is dropped unless one is named, and the
  number asserted beside it goes out bracketed as RFC 3325 section 9.1 writes it rather than bare.
  Nothing changed here to get that; the branch was always built this way. **The end-to-end carrier
  answers the call and carries its audio but asserts nothing about these two headers, so what a real
  carrier makes of them is still a live test** — the same gap that a SIPp carrier checking the `From`
  user would close.

  The release refuses at load any transport it cannot register or dial over — a mistake that used to
  parse and then carry a carrier's traffic in the clear over UDP. Nothing here renders one: a trunk
  offers exactly `udp`, `tcp` and `tls`, the carriers served to siphon-sip name the same three, and the
  URIs they are named by carry no `;transport=` parameter at all.

### Fixed

- **A caller from one of the organisation's own phones is heard by the mailbox it reaches, and hears its
  greeting.** An internal call nobody answered fell through to voicemail with no greeting, no beep, and a
  stored message holding no audio at all. A leg the media engine answers itself — a voicemail greeting, an
  announcement, an IVR menu — is gated on one address, and that address was the one the phone put in its
  SDP: a desk phone behind NAT signals its LAN address and then sends its media from its NAT's public
  binding, so the relay refused every packet it sent and played toward an address nobody was at. Such a
  leg is now gated and aimed at the address the phone's signalling arrived from, which is the same fix a
  call out from a phone was given, on the anchored path rather than the bridged one.

  **The gate is narrowed for the party that needs it, not widened for everybody.** A carrier delivering or
  diverting a call keeps the gate its signalled address earns, because a carrier's media really does leave
  the address it signals, and gating it on where its signalling came from would be a guess where the
  signalled address is a fact. Which of the two a call is comes from the registrar and nothing else: the
  source the caller's binding was registered from.

  It was invisible in everything but the audio. The call answered, the SDP was correct on the one leg, the
  ladder was correct, the recording was created and stored, and the media engine's own per-leg counters
  read healthy — the only figure that showed it was the engine reporting it had written zero milliseconds
  of a recording it had held open for the whole call.

- **A carrier whose host is a DNS name is recognised as the configured peer it is**, so a number it
  offers that no flow claims gets its `404` again instead of silence. Such a trunk names no address
  anywhere in the database, and with nothing else to go by it read as a source with no relationship to
  anybody. The addresses each name is at are now resolved by a task of its own — every five minutes, and
  at once whenever a trunk is created, changed or deleted — and a call reads the answer from memory.
  **Nothing is ever resolved while a call is being decided:** the calls that reach this decision are the
  enumeration sweep itself, so a lookup per probe would be a denial of service we inflict on ourselves,
  triggered by a stranger at will. A and AAAA records both count, and a name may be at several addresses.

  **It fails open.** While a name's addresses are unknown — nothing resolved yet, a sweep that could not
  resolve every host, or an answer too old to go by — no source is ruled a stranger at all, so every call
  nothing can route is refused with its `404` as before. Refusing a scanner costs one response; silencing
  a carrier costs inbound calling, because a carrier that gets silence retries and then marks us down.

  What this deliberately does **not** change is the peer exemption rendered into siphon-sip's
  configuration, which is still derived from declared networks and literal addresses only: that is written
  into a file that outlives the lookup, so an address a carrier has since given up would stay exempt from
  the abuse controls for whoever holds it next. A carrier known only by a name therefore still needs its
  source networks declared to be exempt from the auth-failure ban. Whether that should change is its own
  decision.

- An address for phones and trunks that siphon-sip would refuse to start with is refused where the
  configuration is rendered, instead of becoming a stack that does not come up. From siphon-sip 1.11.0 a
  port on the advertised address is a startup error, because one port cannot be right for both the
  plaintext and the TLS listener; before it, the same value was taken for part of the host and emitted as
  `host:port:port` in every header that tells a peer where to reach this machine. Either way the fix is
  the same — name the host alone and let the listener's own port be advertised — so it is now said at the
  point the value is read, with the reason.

- The captured-SIP list no longer offers a **Keepalives** filter. A keepalive is now dropped before it
  is stored, so that filter could only ever answer "nothing captured" — and its empty state pointed the
  reader at their HEP settings, which reads as a misconfiguration over traffic that is working exactly
  as intended. The kind itself stays, because a row captured by an older release still reads back as
  one; it is simply not something to go looking for.

### Added

- **An organisation can configure its own AI providers, and write a prompt instead of recording one.**
  Type what the prompt should say, pick a voice, and the audio joins the announcement library as an
  ordinary prompt: the same row, the same conversion to 16-bit PCM, the same content-addressed store the
  media engine plays from. There is no second path — once written, a prompt is indistinguishable from a
  recorded one to everything downstream, so **playing it needs no network at all** and a PBX whose
  prompts exist runs air-gapped as before.

  **Local and hosted are the same kind of thing.** A provider is a kind (which interface the endpoint
  speaks), a base URL and a key, so an OpenAI-compatible endpoint on the organisation's own hardware is
  configured exactly as a hosted service is, with an address of its own. Three interfaces are
  implemented, each read from its published documentation rather than guessed from another's shape: they
  differ in where the model and the output format go, in the word in front of the key in
  `Authorization`, and in whether a dated version header is required.

  **Nothing here is required, and the console says so.** No provider configured is the normal state.
  Where a provider is configured, the page and the editor say what leaves the machine and name the host
  it goes to: for writing a prompt that is **the text and nothing else** — no call audio, no caller
  information. The wording is scoped to writing prompts deliberately, because the features this is a
  foundation for would send a caller's *voice* off the machine, which is a different thing to agree to
  and will need its own wording.

  **A key is write-only and sealed** under the master key with the table, the column and the provider's
  row bound to it, like a trunk's password: it goes in a body and never comes back out in one, and a
  provider as read back says only whether it has one. Two rules are enforced rather than advised — plain
  HTTP only to an endpoint declared local, and a key only over `https` or to a loopback address written
  out, since a key in clear text would be worse than no feature.

  **A failed generation leaves nothing behind**, and not because anything is cleaned up: the endpoint is
  called and its answer checked to be a WAV file before a prompt row exists, so there is no row, no file
  and no half-written audio to undo. The editor shows the provider's own reason, read out of its answer,
  with the key scrubbed from it in case the endpoint echoed the header back. Every outbound call carries
  one deadline covering resolution, handshake, request and response, and a ceiling on the response, since
  a prompt is seconds of audio and an endpoint is not trusted to agree.

  Out of scope, and not built: speech recognition, language models in a call, voice bots, smart IVR,
  transcripts and summaries.
### Fixed

- **A call out from a phone behind NAT now carries the caller's voice.** The called party heard silence
  for the whole call while the caller heard them normally: the SDP was right on both legs, the call
  answered, the codecs matched, and the call record read clean. The relay was refusing every packet the
  caller sent.

  A dial anchors **both** legs of the call under the one media profile it names, and the profile named for
  a call out described the carrier twice and the caller not at all. The caller's leg was therefore gated on
  the private address the phone puts in its `c=` line, while its media arrives from its NAT's public
  binding — an address that matches the gate never. A call out placed by one of the organisation's own
  phones now names a profile whose caller-facing half carries the address its signalling arrived from, so
  the relay gates and aims that leg where the phone really is. A call out a flow diverts from a carrier
  keeps the old profile, because a carrier signals an address its media genuinely leaves and gating it on
  its signalling address would be a guess.

  The gate is *narrowed*, not opened: the carrier-facing leg keeps the strict address gate either way.
  Widening it would have meant `symmetric`, which siphon-rtp reads from one half of the profile and applies
  to both legs, so it cannot open the caller's gate without taking the defence off a public plain-RTP leg.

  This was misattributed twice before, to the media engine both times, because the counter that would have
  shown it read zero until siphon-rtp 0.9.1 began counting what its bridge refuses. The regression test is
  a SIPp call whose media arrives from an address its own SDP does not name, asserted on the engine's
  per-leg counters — the property every existing scenario was missing.

- **A caller hears the start of what is played to them, and a mailbox beep no longer treads on the
  greeting.** Audio sent the instant a call is answered goes into a media path that is not carrying
  anything yet: the far end has not started sending, the jitter buffer is empty, and on a leg behind NAT
  the relay has nowhere to send until the peer's own packets arrive and it latches onto where they came
  from. What the caller loses is the front of it, so the first word of a greeting goes missing, and a
  beep, being shorter than the window, can be lost whole. A caller who never hears the beep says
  nothing, which is the empty recording this has already produced for other reasons.

  Two pauses, both on the flow executor's injected clock rather than a sleep in the live adapter, so the
  simulator and a real call take the same path and the same tests cover both. **A second and a half
  after answering, before the first audio the caller hears**, for an announcement, an IVR menu prompt
  and a mailbox greeting alike, because the cause is identical in all three and a clipped menu is as bad
  as a clipped mailbox. It is owed once per call: a later prompt, an invalid-key retry or a second
  block's audio plays down a path that is already carrying sound, and waiting again there would be dead
  air for nothing. **Two seconds between a mailbox greeting ending and the beep**, which is a different
  problem and so a separate number: the beep is the cue to start speaking, and it only reads as a cue
  when it arrives apart from the sentence that announced it, instead of on its tail where it is either
  missed or talked over.

  Neither pause takes anything off the caller. Recording starts when the beep has finished playing and
  never before it, so the beep is not the first sound in the message, and the mailbox's length limit
  runs from there rather than from when the call entered the block. A key pressed during the settling
  pause is held and acted on the moment the prompt begins, so dialling straight through a menu you
  already know still works.

- **A caller who leaves no message is no longer a flow error, and a recording that lost one now says
  so.** A voicemail recording can come back with nothing in it, and the two reasons for that could not
  be told apart: both ended the call as `the voicemail message could not be saved`, left the engine's
  file on the recordings volume, and put a red row in the call log. One of them is a caller who heard
  the beep and hung up, which is ordinary; the other is a message the caller believes they left and
  which is gone. Reading both as a storage failure was wrong twice over, since nothing had failed to
  store and there had been nothing to store.

  A recording that was open for less than three seconds and holds nothing is now the `no_message_left`
  outcome: the call completed, no message was stored, and the engine's file is removed. Deliberately
  not a message of zero length, which would claim one and light a message-waiting lamp for silence.
  Three seconds or more and it stays an error, because a recording open that long with not one packet
  written is not a quiet caller — at the 20 ms packetisation a SIP call uses, three seconds is a
  hundred and fifty packets. The error names the symptom (`the media engine recorded no audio in
  N ms`) rather than the storage, which is where the old wording sent whoever read it. A file is kept
  for recovery only where there was audio and storing it failed, which is what that was always for.

  **Where the line falls is a judgement, because the fact that would settle it is not available.**
  Whether the caller's media reached the engine is in the engine's own end-of-call summary, which goes
  to its CDR sink rather than to a control application, so a controller cannot ask. Three seconds is
  set from both sides: long enough that a caller changing their mind is not accused of anything, short
  enough that a hundred and fifty missing packets are not explained away.

- **A `dial` to an extension whose phone is not registered no longer reports that the call is gone.**
  siphon-sip answers both with the same `NotFound`, so the two were one error, and the one message they
  shared was the wrong one for the common case: the ring says the caller has already hung up, on a call
  that goes on to answer voicemail and last another twelve seconds, and whoever reads the log goes
  hunting for a hangup that never happened. The two are now separate, the log line says which, and a
  missing target no longer stops a command batch on a caller who is still holding the line.

### Changed

- **OPTIONS keepalives are no longer captured, and captured traffic is kept for a configured number of
  days rather than a number of months.** A keepalive is a trunk or a phone asking the other end whether
  it is alive, two packets every refresh interval, for as long as the deployment runs. A successful one
  records that a peer answered, which is a liveness fact rather than a packet worth reading: liveness is
  already reported by the registration state each trunk pushes, which is what the Trunks page shows.
  Measured on a two-trunk, two-phone deployment, OPTIONS transactions were **38%** of every SIP packet
  stored.

  They are dropped at ingest, so nothing accumulates and nothing reaches the queue either, and
  **requests and responses go together**: a response says which transaction it belongs to only in
  `CSeq`, and half of that 38% was the `200 OK` and `401 Unauthorized` answers, which name no method on
  their first line. `siphon_pbx_capture_filtered_total` counts what is left out, apart from the packets
  that could not be filed at all.

  **There is no carve-out for a failed keepalive.** It was considered, since a peer refusing one is the
  only thing a keepalive says that nothing else reports, and rejected on the numbers: 17,295 of the
  OPTIONS responses captured in eleven days on that deployment were `401`, because a peer challenging a
  keepalive — and an unauthenticated probe from the internet being challenged — are both routine. An
  unanswered one is not kept either, and deliberately: noticing that would mean holding per-transaction
  state for the one method whose traffic is not wanted. **REGISTER is untouched**, since a registration
  that will not complete is diagnosed from it, and it is attributed to the extension or trunk that sent
  it.

  `SIPHON_PBX_CAPTURE_RETENTION_DAYS` now defaults to **7 days** (366 at most) and is honoured, which it
  was not: partitions were a month each, and a month is droppable only once the whole month is past the
  window, so a setting of seven days kept up to five weeks. A partition is now a day. The window is
  rounded up to whole days, never down, so seven days keeps seven to eight and nothing goes early. The
  sweep runs at start and every six hours under an advisory lock keyed to the database, so sweeps cannot
  queue up behind each other and two instances starting together cannot drop the same partition twice.
  Deleting rows on a schedule was the alternative and was rejected: it leaves a live partition full of
  dead tuples for autovacuum, where dropping a table leaves no bloat.

  **On upgrade, migration 27 converts the months into days**, carrying over the traffic of the last seven
  days and leaving its keepalives behind — a deployment configured for longer loses the excess once,
  because the grain it was stored at cannot be split, and capture is a rolling trace rather than a record
  anything is owed. It is the migration that takes longest so far (roughly eighty thousand rows on that
  deployment), so the first start after the upgrade is slower than usual.

- **Captured SIP that is not a call is no longer presented as one, and is attributed to the organisation
  it concerns.** A REGISTER and an OPTIONS keepalive were listed as calls with a length of `0.0 s` and an
  organisation column reading "no flow took it" — a call's answer to a question that is not about a call.
  Nothing else reaches a flow to be claimed by one, so they read as belonging to nobody, which they are
  not: a message addressed to an organisation's SIP domain names that organisation, and one to or from a
  trunk's address names that trunk. No `calls` row was ever written for either; the list is the captured
  packets grouped by Call-ID, and it is the presentation that was wrong.

  Every exchange now says what it is — call, registration, keepalive, subscription, other, or media alone
  — derived from the first request method when the list is read, so traffic captured before this reads
  correctly too, and a length is shown only where one means something. The list can be narrowed to one
  kind (`GET /captures?kind=registration`) and the operator's page opens on calls, because a public SIP
  port collects tens of thousands of keepalives a day and an unfiltered page of the newest two hundred
  exchanges was nothing else.

  **Three rules keep the attribution honest, since everything a message says is written by whoever sent
  it.** An organisation is named by where a message was sent (the request URI and `To`, which are what
  the PBX routes on) and never by `From`, so a stranger claiming to be an extension is not that
  extension's traffic; a peer must be one the organisation configured, so the scanners that reach a
  public port name nothing and stay with the operator; and **a message naming two organisations is
  attributed to neither** rather than picked between. Attribution is written per packet rather than per
  Call-ID, because a Call-ID is attacker-chosen: a grant keyed by one could be claimed in a message of
  the stranger's own and would then hand over every packet sharing it, an organisation's real call
  included.

  Traffic already captured keeps no attribution — the message it would be read from is stored, but
  nothing re-reads a month of packets — so a peer's trace fills in from its next registration or call.
  With a retention of seven days the unattributed backlog ages out on its own.

- The media engine moves to siphon-rtp 0.9.1, for the SRTP work in it. Upstream's fix is for a peer
  whose `a=crypto` carries a master key identifier, which the parser dropped, so the receiving context
  authenticated over the wrong bytes and refused every packet from that peer — one direction of a
  bridged call arriving and none of it being forwarded, on the side whose own key the relay decrypts
  with. **A one-way call out from a secure phone here does not carry an MKI**, so whether this closes it
  is a question for the next call rather than a settled one; it is taken for the SRTP changes around it
  and for two things that make the next failure legible either way. Datagrams the bridge refuses — a
  failed decrypt, a source the gate will not admit, a rejected latch — are now counted in
  `packets_dropped` instead of being dropped at `debug`, which is exactly why a leg reporting packets
  in, none out and none dropped explained nothing. And `call created` now carries `offerer_secure`
  beside `secure`, which only ever described the far leg and so read `false` for a secure offerer.
- The media engine previously moved to siphon-rtp 0.8.1, which fixes the SDES answer naming the first offered
  crypto tag rather than the accepted one. A phone offering several suites encrypted under a context
  the relay could not decrypt, so a call out carried the caller's audio no further than the relay:
  every packet in, none forwarded. Reported as R3.

### Fixed

- **A prompt of any real length plays.** Prompts reached the media engine inline, carried per call over
  the control connection, and a prompt over roughly 318 KB of WAV could never be played: siphon-sip
  re-encodes an inline blob for the engine as a JSON array of decimal numbers — about 3.3 characters per
  byte — against a hard 1 MiB frame ceiling, so the verb was refused and the call ended as a flow error.
  318 KB is under four seconds at 44.1 kHz, the rate a prompt recorded on a desktop comes out at, and the
  ceiling moves with the byte values, so the same prompt re-recorded can cross it. Live, an IVR menu
  failed every call while an announcement on the same flow worked, and the whole difference between them
  was 36 KB of audio.

  A prompt is now written once onto a volume the engine reads, named by the SHA-256 of its audio, and
  played by path. There is no ceiling on that, the engine's own prompt cache can keep it decoded, and a
  second play of a prompt already there reads one small row and no audio at all. What the store must hold
  is a question with one answer at any moment, so it is swept once before the controller takes calls:
  audio no prompt hashes to any more goes, which is what replacing or deleting a prompt leaves behind.
  Replaced audio gets a new file rather than overwriting one a call may be playing. The encoding defect
  is filed upstream as siphon-rtp R4 — no controller without a shared filesystem can work around it.
- **A failed control verb says which verb and what the control plane said about it.** The reason recorded
  against the call was "a control verb failed", with the verb name and the error left in the container
  log — so the call log and the path trace, which is what an operator actually reads, carried nothing to
  act on. The flow error now names the verb and quotes the refusal, and the log line beside it adds the
  verb's arguments (the prompt, the extensions, the number, the timeout). siphon-sip logging nothing at
  all for a verb it refuses, and answering `Unavailable` with a message about JSON frame lengths, is
  filed upstream as siphon-sip P26.
- **Deleting a match case and putting another in its place no longer sends those calls somewhere
  nobody wired them.** Removing a case took away its output port but left the cable plugged into it in
  the document, and the case added next was numbered from how many cases were left, so it came up under
  the name the removed one had and adopted its cable. The new case, with an empty value and no cable
  anyone had drawn, routed its calls to whatever the deleted case used to lead to, and the validator had
  nothing to complain about because the port and the cable agreed. A menu's options had the same defect,
  one port per option; a ring group did not, because its ports do not come from its member list. Every
  change to a block now goes through one place that unplugs the cables of the ports the block no longer
  has, at the moment those ports go, so nothing can be inherited later. An output renamed in place keeps
  its cable instead of losing it, and a new case or option takes the first port name (and the first menu
  key) the block has free rather than counting the ones it already has.
- The port the TLS proxy re-encrypts onto is configurable, and a stack on the host's own network
  namespace moves it, because there the proxy holds the port a phone dials and siphon-sip would win it
  — answering phones with the internal self-signed certificate instead of the organisation's, so none
  could register. On the compose network it stays on that same port, deliberately: siphon-sip writes the
  port it *bound* into the Contact and Record-Route it hands a phone, so a hop with a port of its own
  names one the proxy does not serve, and the phone can then reach it only by reusing the connection its
  ring arrived on. Separate namespaces make the number free on both sides, so nothing has to be traded
  there; only the host shape pays that cost, and both ends are overridden together.
- The TLS end-to-end test proves a proxied phone can **end** the call it answered, not just receive it.
  It sends its own BYE up the connection the ring arrived on and requires siphon-sip to answer it, which
  is the half a ring cannot show: a phone that can answer but never hang up leaves the leg up with
  nothing driving it. The test phone also answers the media it is actually offered, SRTP included —
  answering an anchored ring's SAVP offer with plain RTP made the relay reject the answer and the call
  conclude 500, which is the relay being right and the test phone being wrong.

### Added

- **An extension and a trunk each trace their own recent SIP**, on the page they already have.
  `GET /captures/extension?number=202` and `GET /captures/trunk?id=…` answer the registrations an
  extension's address-of-record was named in, the subscriptions its phone holds and the calls addressed
  to it; for a trunk, its own registration, the keepalives either end sends and the calls that crossed
  it — each with the pcap of that exchange. Which registration this PBX turned down, and whether the
  carrier's keepalives are still arriving, without reading a list of everything and without asking the
  operator. A carrier known only by a DNS name is recognised by the source networks declared for it, so
  declaring them is what fills its trace in for traffic coming the other way.

- **The community blocklist can be turned on**, with the key read from `SIPHON_PBX_APIBAN_KEY` in the
  deployment's environment. Set, siphon-sip polls the feed and refuses the sources on it before their SIP
  is parsed, which is the one guard that answers a scanner arriving for the first time: a rate limit and an
  auth-failure ban both have to watch a source misbehave before they score it, and this one already knows.
  Unset, which is the normal case, nothing is rendered and the guards are exactly what they were —
  siphon-sip takes no default for the key, so a block written without one is a file it refuses to load, and
  an unset variable arrives as an empty string, which is treated as no key rather than an empty one.

  It works without `CAP_NET_ADMIN`, which this container does not have: the kernel set is an optimisation
  and the userspace ACL is what enforces the refusal, so a listed address is still dropped, on accept,
  rather than not dropped. Not having the capability also costs nothing we want — the kernel drop is
  port-agnostic, so it would take more than SIP from an address wrongly listed. A configured carrier can
  never be caught by the feed at all: every trunk network is already in `security.trusted_cidrs`, and that
  list is applied inside the poller as the feed is ingested, so a trusted address enters neither set. It is
  one key for the whole machine, which is why it is an environment variable and not a setting in the UI:
  siphon-sip has a single `security:` block, and no one organisation may aim a box-wide blocklist.

- **Every extension has a mailbox of its own**, and a flow can send a caller to "the mailbox of the
  extension this call was ringing" instead of one mailbox chosen when the flow was drawn. A ring group
  of four people could only fall back to one shared box before, which is not what a mailbox is for. The
  extension a mailbox belongs to is recorded on the mailbox, so there is a single answer to whether an
  extension has one and every mailbox feature (greeting, length limit, the inbox, naming it in a flow)
  works on a personal one with no second code path: taking one away is deleting it, and an extension
  that wants none is created with `"voicemail": false`. The extensions an organisation already has are
  given one by the migration. A call dialled straight to an extension now falls through to that
  extension's own mailbox instead of hanging up.

  Which extension was ringing is one definition shared by the executor and the validator, so a flow is
  refused rather than guessed at: the mailbox is the one phone that was ringing when the call gave up,
  which in a group rung one at a time is its last member, and a path where nothing rang, a group rung
  all at once, or a queue that rang its agents leaves no single extension to name.

- **A message-waiting light on a desk phone** (RFC 3842, over RFC 6665's `message-summary` package). A
  phone subscribes to its own address-of-record and is told how many messages the mailbox it owns holds:
  at once, and again the moment the count changes — a message left, a message deleted, a message listened
  to. The light follows ownership and nothing else, because the summary a phone is sent names its own
  account: the mailbox that extension owns is the only one whose counts can go in it truthfully. The
  change is pushed, not polled: siphon-pbx renders the new summary and hands it to a route siphon-sip's
  script serves on loopback, which performs the NOTIFY. Playing a message back or downloading it is what
  marks it heard, so the light goes out when someone actually hears the message rather than when they open
  the page. SUBSCRIBE used to be answered `405`, which is why no phone had a light. The split is the one
  the architecture already uses: siphon-sip holds the dialog and the digest, siphon-pbx decides who may
  watch what, renders the body and keeps the index from an extension to the dialogs watching it, and the
  script keeps nothing of its own. A phone may watch its own extension and nothing else — another
  extension's mailbox is `403`, an extension whose mailbox was taken away is `404`, a package that is not
  served is `489` naming the one that is, and a body type that cannot be taken is `406`. A busy-lamp field
  is deliberately not part of this: the control plane does not report which rung phone answered, so an
  extension's dialog state cannot be told truthfully, and a guessed lamp is worse than none.

- **Each trunk says what its carrier recognises us by**, and that is what the `From` user part of a
  call out carries: the number the trunk presents (what every trunk does today, and the default), or
  the account the trunk authenticates as. Neither suits both kinds of carrier. One looks its account
  up by that user and refuses an account name there, because an account name is not a number; another
  names its endpoint after the account and matches nothing else, so it challenges the INVITE for ever
  however correct the digest is. Which one a carrier needs belongs to that carrier, so it is a setting
  of the trunk rather than a default anything could pick for everyone. `P-Asserted-Identity` carries
  the number to present either way, so a carrier reading it still shows the right caller ID when the
  `From` user has to be the account. Only a trunk with digest authentication has an account, so a trunk
  known by its addresses cannot be recognised by one and is refused rather than quietly sending
  nothing.

- **The security-relevant half of siphon-sip's configuration is now rendered.** Nothing bounded a call:
  with no `session_timer:` block siphon-sip negotiates no session timer on any dialog, so a carrier leg
  that went silent without a BYE held its call, its media anchor and its RTP ports until the process
  restarted. Both are set now, the RFC 4028 timer (30 min, floor 90 s) plus a four-hour ceiling on an
  answered call that a dispatcher sweep enforces whether or not the far end honours the extension — the
  second is what caps a hijacked extension left off-hook. Every outbound leg is now built under the
  `sip-trunk-edge@2026` header policy, so a phone's own make, firmware and asserted `P-*` no longer
  cross to the carrier; the number a call out presents is unaffected, since it is injected after the
  policy runs. The registrar gained the four bounds its defaults leave off for the benefit of IMS and
  single-device deployments: a phone can no longer bind a contact under another extension's address, ask
  for a one-second registration, accumulate bindings without limit, or stay advertised as reachable
  after the connection it registered on has closed. Known scanner `User-Agent`s are dropped on sight.
  siphon-sip now carries a stable identity to the media engine instead of the container id, which is
  what lets it recognise its own calls after a restart and release the media a restart abandoned —
  before this, a restart taken to apply a listener change left the relay holding ports for calls that
  no longer existed.

  **A source that floods the box or keeps failing authentication is now rate-limited and then banned**,
  which is what answers the enumeration a SIP port on the public internet attracts within minutes. Both
  guards key on the request's source, so neither could be set while every phone's SIP arrived from the
  address of the proxy that terminated its TLS: the score would have been the whole estate's on one
  address, and a handful of bad digests from anywhere would have taken every phone offline at once. Now
  that the proxy passes each phone's own address through, a ban lands on the one handset that earned it.
  The ceilings sit an order of magnitude above real traffic (ten requests a second from one address,
  against about six per call) because being over a rate limit is a capacity verdict and not evidence of
  intent, and both bans are shorter than siphon-sip suggests, because a wrong verdict here lands on a
  handset somebody is holding or on a trunk carrying every inbound call. Two things this does not reach,
  stated so nobody assumes otherwise: a malformed datagram is refused by the parser before any of it
  runs, and a scanner on plain UDP has each probe dropped but earns no ban, since a forgeable source
  address must never let one datagram get somebody else's blocked.

  **A configured carrier is never scored by any of it**, because it is the one peer that cannot clear its
  own score: a successful digest is what resets a source, and a trunk never presents one — authenticated
  by address it has no credentials, and a registering trunk authenticates to us rather than the other way
  round. Left scorable, any signal that ever reached a trunk would accumulate with nothing to reset it,
  every inbound call shares that one address, and the ban would show up as "the carrier stopped sending
  us calls". The exemption is read from the trunks already stored — the source networks declared for a
  trunk, and its host where that host is an address — so there is no second list to keep in step, and a
  carrier known only by a DNS name is exempt once its source networks are filled in, since resolving here
  would freeze one lookup into a file that outlives it. A carrier is exempt from the abuse controls and
  is still not allowed to say which phone a request came from: that stays the fronting proxy's alone.

- **A host-network deployment shape**, `deploy/docker-compose.host.yml` (with
  `deploy/docker-compose.tls-host.yml` for the proxy), where every service binds the
  machine's own namespace instead of publishing ports into it. A published port costs a `docker-proxy`
  process each, which is what kept the media window at 64 ports — measured at ~140 MB of real memory —
  so bound directly the window costs nothing and defaults to 1000 ports, 250 relayed calls. Media also
  reaches the engine with no address translation in front of it. Only what a phone, a carrier or a
  browser must reach binds a public address; the console, the control plane, the metrics and the
  database all bind loopback. Docker's DNS does not exist on the host network, so the three names the
  stack resolves are mapped to loopback with `extra_hosts` — which keeps siphon-sip's rendered
  configuration, the Caddyfile and the Prometheus scrape config identical in both shapes instead of
  forking each of them. Because it takes the machine's real ports, one stack fits per machine, and the
  end-to-end test grows a `HOST_NETWORK=1` mode plus a CI job that runs alone to prove that shape rather
  than only the published one. That job covers the telephony suite; **the proxy's path in this shape is
  not covered yet**, because two host-mode stacks in one job take the same real ports and the second
  cannot start, so each run needs a loopback address of its own first.

### Changed

- **siphon-sip sees each phone's own address again, instead of the TLS proxy's.** The proxy terminates a
  phone's SIP over TLS and opens its own connection to siphon-sip, so one address was the source of every
  subscriber's signalling: `failed_auth_ban` could only ban the proxy or nobody, NAT return-routing wrote
  the proxy into `received=`/`rport=`, a media source hint would have named it, and the capture and the
  call records showed it for every call. The hop now opens with a PROXY protocol v2 header naming the
  phone (`proxy_protocol v2 before_tls`, needing caddy-siphon 0.2.0, which writes it to the raw connection
  ahead of its own ClientHello — written inside the TLS session it is unreadable by design, since
  siphon-sip reads the header before the handshake, as HAProxy and nginx send it). siphon-sip accepts it
  on its own `listen.tls` from the proxy's networks alone, and refuses a connection from anywhere else, or
  one arriving without a header — so that listener now answers the proxy and nothing else, which is all it
  was ever for. Needs siphon-sip 1.10.0, which the stack already pins. The end-to-end test asserts the
  address siphon-sip recorded for a proxied phone's REGISTER, and fails if it is the proxy's.

- **The abuse controls exempt the TLS proxy's own network, not the private address space.** They used to
  exempt all of `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`, because the proxy's container address
  was somewhere in there. The exemption is now exactly the networks the proxy reaches siphon-sip from,
  read off the routing table of the container that renders the configuration, since Docker is what picks
  that subnet; `SIPHON_PBX_SIP_TLS_PROXY_CIDR` names them instead where the shape is known (the
  host-network layer sets loopback), or narrows them to one `/32` where the proxy's address is pinned.
  What the proxy still needs it for is narrower than before: a flood of bad digests through it now scores
  against the phone that sent it, but the always-on per-source connection ceilings are checked once
  against the connecting address, and the proxy holds a slot on every phone's connection until its header
  has been read. A CIDR siphon-sip would drop unparsed, or one covering a whole address family, is refused
  at render rather than exempting nobody or everybody in silence.

- **A leg toward one of the organisation's own phones is aimed at where that phone's signalling came
  from.** With the phone's real address arriving, the relay's opening destination is
  `(that address, the signalled port)` instead of the LAN address in the phone's `c=`, which was
  unroutable — so the other party's audio went nowhere until the latch moved it, about 400 ms into the
  call at 20 ms ptime. The ingress gate stays as it was, `symmetric`: the same hint would tighten it to
  that one address, and a phone whose media leaves a different public address than its signalling would go
  silent with every counter reading healthy, which no loopback test can rule out and one live call can.
  A carrier leg carries no hint — a carrier's media plane often is a different address.

- A dial out may leave its failure ports unconnected, and one left so tells the caller what the far
  end said. A carrier's answer is final — there is nowhere else for the call to go and nothing left
  for the flow to decide — so requiring all four to be wired only made an author send them to a
  single refusal, which is how a carrier's "unknown number" reached the caller as "forbidden".
  Wiring a port still wins: that is how a flow says it has something better to do with that case.
  Left unconnected, a refusal relays the carrier's own code, and busy, no answer and no route answer
  486, 408 and 503.

### Fixed

- A REGISTER the registrar refuses is logged as refused, where the log used to say accepted whatever
  happened. The registrar answers such a REGISTER itself — a Contact registered under another
  extension's address-of-record, an expiry below the shortest registration, more contacts than an
  extension may hold — and says so by what it returns, which was thrown away. That log line is the only
  place a rejected REGISTER is visible in this deployment, so it claimed success for a phone that had
  just been turned away, and whoever was debugging the phone looked everywhere else. The wire is
  unchanged: the registrar's own response was always correct.

- A call out presents the number the flow chose, in `From`, where it used to present the trunk's
  account. A carrier looks its source up by that user and an account name is not a number: one
  answered `404 No network found for src number` to a `From` carrying the account, so a call that
  authenticated and reached the carrier still got nowhere. The account is what the digest identifies
  us by, which is a separate header, so presenting a number there costs nothing — except at a carrier
  that identifies an endpoint by the `From` user rather than by address, which has to identify us the
  other way instead. A flow asking for the trunk's own identity, or naming no number, still falls back
  to the account. The number is named in the organisation's own SIP domain rather than the carrier's
  host, for the asserted identity too: it is our identity, not theirs.

### Fixed

- A call out a trunk says it comes from the trunk's own account, so a carrier that looks its account up
  by the `From` user recognises it. A B-leg's `From` is the framework's to manage, and left alone it
  carries the caller — on a call out, the internal extension. A carrier keyed on that user matched no
  account and challenged the INVITE for ever, however correct the digest was, and asserting the caller
  ID did not help because that is not the header such a carrier reads. The identity is set per branch,
  because the number a carrier accepts belongs to that carrier: a hunt down a list of trunks presents
  each one's own. The caller ID the flow chose is asserted beside it, for the called party. A withheld
  caller keeps asking through a `Privacy` header rather than the control plane's typed `privacy`,
  whose `restricted` anonymises `From` — which would take the account off the one header that has to
  carry it. A trunk that authenticates by source address has no account to present and names nothing.

### Changed

- The telephony stack runs siphon-sip 1.10.0 and siphon-rtp 0.8.0. 1.10.0 makes every scripting API
  that waits on the network awaitable, so the REGISTER handler is `async def` and awaits the digest
  check. That `await` is load-bearing rather than cosmetic: an un-awaited call returns a coroutine,
  which is truthy, so `if not ...` would never be taken and every REGISTER would be treated as
  authenticated. The end-to-end test that refuses a wrong password is what holds it.

### Fixed

- Every ring is anchored at the media relay, so both ends of a call can hear each other whatever they
  are. Two of the organisation's own phones were passed through to each other, and a ring group was
  passed through as well, because the relay refused a pair of SDES-SRTP parties and refused a dial
  that both named a media profile and forked. Passing through works only while both phones can reach
  each other directly: two phones at different sites were handed each other's private address, so an
  internal call set up perfectly and was silent in both directions. Both refusals are gone upstream,
  so the executor no longer has a shape of ring it treats differently, and the conditional that chose
  between them is gone with them.

- A phone behind NAT can be heard, and can hear, on a call the relay carries. It answers with its LAN
  address in `c=` and then sends its media from its NAT's public binding, and under the relay's
  default source gate those two never match: the phone's audio was dropped instead of forwarded, and
  the other party's was sent to the private address, where it went nowhere. Both directions silent,
  on a call that looked healthy. The leg toward one of the organisation's own phones now latches onto
  wherever its media actually arrives from. That is the weakest of the relay's gates, so it is set on
  that leg alone — a carrier signals a routable address and keeps the strict one. The tighter fix
  gates the leg to the source the proxy saw the SIP arrive from, and waits on the proxy passing the
  phone's real address through rather than its own.

- A relayed call carries audio. The stack publishes a bounded UDP media window and the engine is told
  to allocate from exactly that window, where before it took whatever ephemeral port the OS gave it
  and nothing published that, so a relayed call had no media in either direction. A call the PBX
  answers itself was never affected, because playing a prompt transmits first and opens the return
  path on its way out — which is why announcements, menus and voicemail worked while a call between
  two parties was silent both ways. The window is 30000-30063 by default and moves with
  `SIPHON_PBX_MEDIA_PORT_MIN` / `SIPHON_PBX_MEDIA_PORT_MAX`; it has to be open in the host firewall
  too.

- Opening a flow, and going back from one, no longer blanks the console. The shell decides between the
  full-screen editor and a page with an early return, and one piece of its own state was left below
  that return, so React saw the component's hooks appear and disappear as flows were opened and closed
  and stopped rendering altogether.

- A call placed out through a trunk is anchored at the media relay, so the carrier is offered plain RTP
  at an address it can route to. Without it the phone's own SDP went out untouched: its crypto lines to
  a carrier that does not take SRTP, and its private connection address.

- Ringing a phone puts the relay in the middle only where that is the one thing that can carry the
  call. A phone answers SRTP from an address on its own LAN, so a carrier on the other leg needs the
  relay; two of the organisation's own phones do not, and must not have it, because the relay refuses
  to sit between two SDES-SRTP parties and refuses at the moment the callee picks up — the call rang,
  connected and died as a 500. A ring group is not anchored either: the relay takes one target per
  call, and an anchored group call was refused before a single phone rang.

- Dialling an extension reaches it whatever address the phone puts in the Request-URI. A softphone
  configured with the server's address rather than the organisation's SIP domain dialled an extension
  and got "user not found"; the caller's own organisation now decides what is internal, which is also
  what stops an internal number ever being sent to a carrier.

- Live-call status describes announcement, keypad-menu, extension-ringing and voicemail support.
  Queue notices identify the remaining PBX implementation gap, and trunk settings explain
  that applying registration changes requires configuration regeneration as well as a SIP restart.
  An unavailable connection-status response no longer labels live calls as disabled.

- An inbound call reaches its flow whether or not the carrier delivers the number with a leading `+`. A DID
  claimed in E.164 with the `+` is now also matched when the call arrives without one (and the reverse), so
  a trunk that delivers E.164 without the `+` no longer 404s. A short internal number (an extension) is
  never given a spurious `+` form. National-prefix normalisation is a separate, dial-plan-aware step.

- Ringing a registered extension dials the exact address-of-record its phone registered under, port
  included, instead of a rebuilt `sip:<number>@<domain>`. A phone that registers over TLS keys its AoR with
  the transport port (`…:5061`), which the rebuilt portless form did not match, so the call could not be
  placed; the registrar's own AoR is now stored and dialled.

### Added

- siphon-sip reads the carriers a call may go out through from siphon-pbx over HTTP, refreshed every
  few seconds, so adding or changing a trunk applies without restarting the signalling. A carrier that
  challenges a call is answered with its own credential, taken from the trunk's outbound registration
  where it has one, so the secret is defined once. The Flows page marks which flow outbound calls run
  with a switch, shown only on flows that are for calls going out.

- siphon-sip presents this product in its `Server` and `User-Agent` headers rather than the SIP stack's
  own name.

- **Outbound calls go out.** A phone dials an external number, the organisation's outbound flow runs,
  and a Dial out block places the leg through a trunk. Choose which flow on the Flows page. The stack
  moves to siphon-sip 1.9.1, which answers a carrier's digest challenge on a call siphon originated.

  The call is only placed for a caller tied to a live registration: the connection the INVITE arrived
  on must be the one a phone registered under. A spoofed From or Request-URI reaches nothing, because
  neither is what is matched, and a lapsed registration stops being able to call out. Until an
  organisation chooses an outbound flow it places no outbound calls at all.

- An outbound flow places the call. The new Dial out block names the trunks to try in order, the form
  the number goes out in, what the far end is told the call is from, and how long to ring, and it
  branches on what happened: busy, no answer, refused, or no trunk would take it. A call that is
  answered ends the flow, and the call log records what was dialled. Drawn and simulated only in this
  release: the leg itself is not placed yet, and a flow that reaches the block says so plainly rather
  than answering as if it had.

- Outbound calling has its own flows. A new flow is for calls coming in or for calls going out, and an
  outbound one starts at an Outbound block instead of a number. A Destination block reads what was
  dialled against the organisation's dialling plan and branches on where it goes: the emergency
  services, an extension, a number at home, one abroad, a premium number, or anything else. What it
  read is left in `dialled.destination` and `dialled.e164` for the rest of the call. Placing the call
  is the next step; an outbound flow can be drawn, validated and simulated now.

- An organisation says how its people dial: the country it is in, the prefix that takes a call to a
  number at home, the one that takes it abroad, the emergency numbers that stay reachable whatever else
  a caller may dial, and the prefixes that charge a premium. Settings holds it, and a dialled number is
  read against it, so what a flow branches on is where a number goes rather than which digits it starts
  with. Nothing routes on it yet; it is what outbound calling is built on.

- A flow can refuse a call and say why, instead of hanging up on it without a reason. The new Reject
  block answers the caller 486 when nobody is free, 403 when they may not reach that destination and
  404 when nothing answers on the number, and the call log shows the refusal with its reason. A call
  already answered when the flow refuses it is hung up, as any other ending is.

- Voicemail flows play a greeting and beep, record the caller, and save messages to the mailbox.
  Open a mailbox to listen, download or delete messages. Recording finishes on `#`, caller hangup
  or the mailbox's length limit. Messages and their audio are accessible only within their organisation.

- Set a softphone up by scanning a code instead of typing a server, a transport, a username and a
  password into it. An extension's SIP details now offer a provisioning link: a URL on the
  organisation's own hostname that returns the phone's configuration as a remote-provisioning
  document, shown as a QR code to scan and as a link to send or to open on the phone itself. What it
  carries is the MD5 digest the PBX already stores, never a password, so a phone can be set up long
  after its password was shown once and thrown away. The link is a credential in its own right and is
  treated as one: it works once, expires in fifteen minutes, is stored only as a hash, is refused to
  anything that presents a browser Origin, and issuing a new one voids the last. Handing one out is in
  the organisation's audit log.

- Dial an extension and it rings, with no flow to build. When a number no stored flow claims is an
  extension of the organisation the call was placed to, the resolver synthesises an internal-ring flow
  (ring the extension, hang up if unanswered) and runs it through the same executor, so an internal call
  needs no flow-builder work. A stored flow for a number still takes precedence. These calls record with
  no flow, and the call log shows "Direct to extension".

- Click an extension or a trunk to see its SIP layer. An extension opens its address-of-record, realm and
  password state, and, when its phone is registered, each contact with where it came from and when it
  expires. A trunk opens how it connects (carrier, transport), how it authenticates (digest username and
  realm, or by source address), and, for a registering trunk, its live outbound-registration state, when
  it renews, and the last failure.

- siphon-pbx sees which phones are registered, and whether each registering trunk's outbound
  registration to its carrier is up. siphon-sip's REGISTER script pushes every registration change to
  siphon-pbx over the http extension, authenticated with a shared token on internal routes that carry
  no session (the organisation is worked out from the address-of-record). The state is live: an
  extension counts as registered only while a binding has not lapsed, and the store drains as bindings
  expire or deregister. The Extensions and Trunks pages show it as a live status (registered, offline
  or, for a trunk, failed), refreshed while the page is open. This is the interim path until the
  control plane surfaces registrations to a control app.

- The console works on a phone. Below 820px the sidebar collapses to a menu opened with a button and
  closed by tapping away or picking an entry, and a table too wide for the screen scrolls sideways inside
  its own card instead of pushing the page out, so extension, trunk and every other table stays reachable.

- Extensions register over TLS. The TLS proxy (now Caddy with the layer4 app,
  `ghcr.io/siphon-project/caddy-siphon`) terminates SIP over TLS on 5061 and forwards it to siphon-sip,
  presenting a per-domain certificate it issues on demand — including for an organisation's SIP domain,
  which the certificate gate now allows alongside its web hostnames. The Extensions provisioning shows
  TLS on 5061. Media (SRTP) is negotiated end to end and never passes through the proxy. Until siphon-sip
  can take the PROXY protocol before TLS, the proxy-to-siphon-sip hop is plain on the internal network
  and siphon-sip sees the proxy as the client's address; preserving the real address is that upstream
  change. Meanwhile siphon-sip trusts the internal network (`security.trusted_cidrs`), so a flood of
  bad-credential attempts arriving through the proxy cannot get the proxy itself auto-banned and take
  every phone offline; authentication is unchanged, and this narrows once the real client address flows.
- siphon-sip's configuration gains an `ivr_anchor` media profile, so a prompt leg (an announcement, an
  IVR menu, a voicemail greeting) can be anchored at siphon-rtp for playback, DTMF and recording without
  the WebSocket/AI-DSP flags of the built-in bridge, and without overriding the transport so an SRTP leg
  is not downgraded to plaintext.
- A flow answers a call with its media anchored at siphon-rtp and plays prompts to the caller: an
  announcement answers, plays its prompt and hangs up. The adapter reads the keys the caller presses, so
  an IVR menu branches on a keypress. Ringing a phone, recording and queues are still refused honestly —
  they need control verbs the connected siphon-sip does not offer yet — and end the call as a flow error
  rather than a 200 with nothing behind it.
- The REGISTER handler logs every registration: each REGISTER with its extension, its organisation (the
  realm), where it came from and whether it carried credentials; a rejected one as a warning (a wrong
  password or a misconfigured authentication name, such as an empty one); and every registration change
  (registered / refreshed / deregistered / expired). So a phone that fails to register is visible in the
  logs, per organisation, while siphon-pbx cannot yet see registrations over the control plane.
- Trunks that register are configured into siphon-sip. When siphon-pbx writes siphon-sip's configuration
  it renders each registering trunk as a `registrant.entries` entry, opening the trunk's sealed password
  under the master key, so siphon-sip registers to the trunk and the inbound calls it delivers reach the
  dialled number's flow. A trunk added or changed takes effect when siphon-sip next restarts. Reading the
  trunks is best-effort: a database that is unreachable, or has no trunks table yet, renders no trunk
  rather than stopping the rest of the configuration.
- Call-flow model, validator, sans-IO executor, queue engine and deterministic simulator
  (`siphon-pbx-flow`).
- The server: Postgres storage with embedded migrations, first-run setup behind a one-time code,
  sessions, and a JSON API for extensions, prompts, mailboxes, schedules, overrides, queues and flows
  (`siphon-pbx-core`, `siphon-pbx-api`, `siphon-pbx`).
- Flows are edited as drafts with a revision (so two tabs cannot overwrite each other), published as
  immutable versions, and rolled back by making an earlier version live again. A published version's
  inbound numbers claim those numbers system-wide.
- The web UI: setup wizard, flow editor on a canvas with validation and the simulator, and pages for
  extensions, schedules, overrides, queues, voicemail boxes and prompts.
- Rolling upgrades: migrations declare the oldest release that can still run against them, a release
  refuses to start against a schema it cannot serve, and a migration that would break a running older
  release waits for it to stop. Running instances are listed in the UI.
- Continuous capture: a HEP collector for the SIP and RTCP that siphon-sip and siphon-rtp send,
  stored per call in a month-partitioned table, with a Calls page showing the SIP ladder, the quality
  the RTCP reports (loss, jitter, round trip, an E-model score) and a pcap of the whole call.
- Prometheus metrics on their own listener, and a compose stack with Prometheus scraping siphon-pbx,
  ready for siphon-sip and siphon-rtp when they join it.
- A compose stack that generates its own secrets on first start.
- A bill of materials on every CI run: the crate graph as SPDX and CycloneDX, and the web packages as
  CycloneDX, because the UI is built into the binary. See `docs/supply-chain.md`.
- Inter and JetBrains Mono are bundled with the UI (SIL Open Font License 1.1, unmodified release
  files with their checksums recorded), so it keeps its type on a closed network.
- Live calls from siphon-sip's control plane (`siphon-pbx-control`): the dialled number of a
  handed-over call picks the live version of its flow, the flow runs, and the call is kept in a call
  history with its path (`GET /api/v1/calls`). A step the connected siphon-sip cannot carry out ends
  the call as a traced flow error (500) instead of leaving it hanging; a flow that hangs up before
  answering sends 480, an unknown number 404. Set with `SIPHON_PBX_CONTROL_URL`,
  `SIPHON_PBX_CONTROL_APP` and `SIPHON_PBX_CONTROL_TOKEN_FILE`; the connection and what became of each
  call show on `/metrics` and the Settings page.
- A telephony compose stack (`deploy/docker-compose.telephony.yml`) with siphon-sip 1.9.0 and
  siphon-rtp 0.7.2, pinned by digest, with their open-file limits raised to 65536. siphon-pbx writes
  siphon-sip's configuration (`siphon-pbx init-telephony`), the three share a network namespace held
  by a pause container (so any of them can restart alone), `siphon-pbx probe` waits until all three
  answer, and `deploy/e2e/telephony.sh` places SIPp calls against the running stack. On 1.9.0 calls
  reach siphon-pbx with no routing script (`control.inbound` hands every INVITE to it); the temporary
  handover script is gone. On a NAT'd host (AWS) siphon-sip advertises the public address and
  siphon-rtp advertises it in SDP, so media reaches the relay.
- Phones register. siphon-sip authenticates each REGISTER against the `sip_credentials` view
  (`auth.backend: database`), with the address-of-record's own SIP domain as the digest realm, so every
  organisation's phones register under their own domain. It reads the view as a least-privilege login
  role (`siphon_sip`, a member of `siphon_sip_auth`, which siphon-pbx provisions at start), never as a
  privileged one. REGISTER is the one thing siphon-sip cannot do from config, so the stack carries a
  minimal script that handles it and nothing else.
- References between rows never cross organisations: a number, a flow version, a mailbox greeting, a
  session and a call record can only name rows of their own organisation, enforced by the database,
  so a bug that mixed two organisations fails instead of linking their data. First step towards
  several organisations on one siphon-pbx.
- Storage for several organisations on one siphon-pbx: operator accounts that run the system (the
  first created exactly once), the hostnames each organisation answers on (one organisation per
  hostname, never an IP address or the operator's own address), and one-time invites that bring in
  an organisation's first administrator, expiring after seven days. Not reachable from the API yet.
- An organisation's Calls page and pcaps show only the calls its own flows took: a call claims its
  captured traffic by Call-ID as it enters a flow (the first claim wins), and traffic no flow took
  stays out of every organisation's view. Before this, any signed-in user could read all captured
  traffic.
- `SIPHON_PBX_PUBLIC_URL` is checked when siphon-pbx starts: `http://` or `https://`, a host and at
  most a port, since siphon-pbx answers at the root of its address. Without one, a server that
  listens on every address (`0.0.0.0`) writes its setup link with `localhost` instead of an address
  nobody can open.
- Several organisations on one siphon-pbx, each on its own hostnames. The address in
  `SIPHON_PBX_PUBLIC_URL` is the operator's: on first start siphon-pbx logs a one-time link there to
  create the first operator, who creates organisations, gives each its hostnames and invites its first
  administrator; the invite link sets the organisation up on its own hostname. This replaces the one
  setup of the whole system. A session works only on its own organisation's hostnames, an operator's
  only at the operator address, and any other host is served nothing but its status. The API tells
  them apart by the Host header, so a reverse proxy in front of siphon-pbx must pass it on unchanged.
- The web UI for several organisations. At the operator address it creates the first operator with
  the setup code, then opens the operator console: every organisation with its state, and for each
  one its hostnames, its name and time zone, and the invite for its first administrator, whose link
  is shown once. On an organisation's hostname the invite link opens setup with the address fixed to
  the invite's, and sign-in works for that organisation only. Any other address says nothing is set
  up there. The setup code and invite token are taken out of the address bar as soon as they are
  read.
- One e-mail address can have an account in each organisation that invites it, each with its own
  password; within an organisation an address is still one account. The migration that allows it
  (schema 7) waits until instances of older releases have stopped. Over HTTPS the session cookies
  carry the `__Host-` prefix, so a browser keeps each to the exact host that set it and no other
  hostname under the same domain can plant one; on such an instance, sessions started before the
  upgrade end and their users sign in again.
- The operator reads every captured call, including traffic no organisation's flow took, with the
  organisation that claimed each (`/api/v1/operator/captures`, a call's packets and its pcap), and
  sees the running instances and the state of live calls (`/api/v1/operator/system`).
- The operator console has the Calls page too, with the organisation that took each call, and a
  System page with the running instances; an organisation's `/api/v1/system` and its Settings page no
  longer show them, only the release and whether calls go live.
- SIP credentials for extensions, in storage: an organisation's SIP domain (set by the operator, one
  organisation per domain) is the realm, and a phone's credential is a generated 24-character password
  kept only as its MD5 and SHA-256 digests. siphon-sip reads them through the `sip_credentials` view,
  `SELECT ha1_md5, ha1_sha256 FROM sip_credentials WHERE username = $1 AND realm = $2`, as the
  `siphon_sip_auth` role, which can read nothing else. A digest made for an earlier SIP domain is no
  longer served. Not reachable from the API yet, and phones cannot register until siphon-sip reads
  credentials from a database.
- Phone passwords in the UI and the API. The operator gives an organisation its SIP domain
  (`PUT /api/v1/operator/organisations/{id}/sip-domain`, asking first when phones already use one);
  on the Extensions page an administrator sets, replaces or revokes an extension's password
  (`POST`/`DELETE /api/v1/extensions/{number}/credential`), sees it once with what the phone needs,
  and sees which phones need a new password after the SIP domain changed (`GET /api/v1/credentials`).
  The password is sent once, marked not to be cached, and never shown again.
- A block catalogue and a JSON Schema of the flow document (`siphon_pbx_flow::catalogue`,
  `siphon_pbx_flow::schema`), for tools that build flows without the editor: what each block is, its
  output ports, its settings, and the limits the validator holds them to. Tests keep both to the model,
  and the editor's catalogue to the Rust one.
- An audit log of who changed what. It records the operator's changes (an organisation created or
  renamed, a hostname added or removed, an invite issued, a SIP domain set or cleared, the first
  operator created) and an organisation's own (its invite accepted, the organisation renamed, and
  every extension, phone password, prompt, voicemail box, schedule, schedule override, toggle and
  queue created, changed or removed), each under the name of whoever made it. What was deleted is
  named in its entry, not only numbered. An entry is written in the same transaction as its change, so
  a refused change leaves none. `GET /api/v1/audit` lists an organisation's changes and
  `GET /api/v1/operator/audit` every change, newest first, a page at a time with `before`. A flow is
  logged when it is created, published (with the version), made live again or deleted. Saving a draft
  is not: the editor saves every edit as it goes, and a draft reaches no call until it is published.
- HTTPS in front of siphon-pbx (`deploy/docker-compose.tls.yml`): Caddy on ports 80 and 443, pinned
  by digest, with a certificate from Let's Encrypt issued the first time a name is opened, and only
  for a name siphon-pbx serves. Caddy asks siphon-pbx's internal listener (`/tls/allowed`) before
  every issuance, so a hostname given to an organisation in the console needs nothing else, and a
  name pointed at the machine by anyone else gets no certificate. `SIPHON_PBX_CERTIFICATE_ISSUER=internal`
  issues from Caddy's own authority on a closed network. `deploy/e2e/tls.sh` runs the overlay on the
  telephony stack.
- API tokens for an organisation (`GET`/`POST /api/v1/tokens`, `DELETE /api/v1/tokens/{id}`): an
  administrator names a token, gives it scopes and a lifetime of 1 to 365 days (90 unless set), and
  sees it once, in an answer marked not to be cached. Only its SHA-256 is kept, with its last four
  characters to tell tokens apart, and issuing or revoking one is in the audit log. The only scope so
  far is `flows:read`.
- An MCP endpoint (`POST /mcp`) on an organisation's hostnames, for programs such as an assistant that
  works on the organisation's call flows. It takes the organisation's API tokens as bearer tokens and
  nothing else: a session cookie does not count, and a request carrying an `Origin`, as a browser page
  sends, is refused. It speaks revision 2026-07-28 of the protocol, where every request stands on its
  own and mirrors its version, method and name in headers that must match the body, and revisions
  2025-11-25 and 2025-06-18, which begin with `initialize`, without keeping a session for them. For now
  it serves the flow document's JSON Schema and the block catalogue as resources, and a token with `flows:read` can read the organisation's flows through
  tools: `list_flows`, `get_flow` (with what the validator says about its draft), `get_flow_version`,
  `get_flow_schema`, `list_directory`, `validate_flow` and `simulate_flow`. A mistake the caller can
  put right, such as a missing argument or a flow that does not exist, comes back as a tool error it
  can read.
- Simulations run within a limit on each instance, one per CPU core, shared by the simulate endpoint
  and the MCP `simulate_flow` tool. When every slot is in use the endpoint answers 503 `busy` and the
  tool says so, rather than queueing the work. A simulation that stalls, which is a bug, now answers
  500 instead of 422.
- An API token may send 120 requests a minute to `/mcp` on each instance. Past that its requests are
  answered 429 with `Retry-After` until its minute is over, other tokens carry on, and each refusal
  counts in `siphon_pbx_mcp_rate_limited_total`.
- In the flow editor, a cable dragged from a block's port and let go of over empty canvas opens a list
  of the blocks it can lead to, searchable like the palette. The block picked is placed where the cable
  ended with the cable plugged into it, and is selected; one undo takes both back. A port that already
  had a cable is rewired. Escape or a click outside closes the list and changes nothing.
- A prompt's audio can be replaced in place (`PUT /api/v1/prompts/{id}/audio`, or Replace audio on
  the Prompts page). The new file is checked and converted like an upload, and the prompt keeps its
  id and name, so every flow, queue and voicemail box that plays it plays the new audio without being
  edited. The replacement is in the audit log. Prompt audio is now served with an `ETag` of its
  content and `Cache-Control: private, no-cache`, so a browser asks before playing a copy it kept
  instead of keeping the old audio for a day.
- Prompts can be uploaded from any audio the browser can play, not only WAV. A WAV file is sent as it
  is and converted on the server as before; anything else (MP3, OGG, AAC and so on) is decoded in the
  browser, mixed down to mono and sent as 16 kHz 16-bit WAV, so the server still parses nothing but
  WAV. Replace audio takes the same files. A failed upload leaves the upload dialog open with the
  reason in it, and another file can be chosen there without cancelling and starting over.
- A call log. An organisation's Calls page lists the calls its flows took, from the call history
  rather than the captured traffic: when each started, who called which number, the flow (under the
  name it has now) and the version it entered, how it ended, the final response and how long it
  lasted. A call opens on its path through the flow, block by block, with when it entered each, the
  port it left by and why, what the flow noted along the way and how it ended, and on its legs: today
  the caller's one inbound leg, with its SIP ladder, what the RTCP said about how it sounded and a
  pcap, for as long as its capture is kept. `GET /api/v1/calls` lists the calls of the last `hours`
  (1 to 744, 24 by default), newest first, at most `limit` of them (1 to 500, 100 by default); with
  `call_id` it reads one call as before. The operator console keeps its list of all captured traffic.
- A signed-in user or operator changes their own password, from Settings or beside Sign out in the
  sidebar (`PUT /api/v1/session/password` on an organisation's hostname,
  `PUT /api/v1/operator/session/password` at the operator address). The current password is checked
  first and the new one is held to the same rule as at setup. Every other session of the account
  ends, while the one that made the change goes on. A wrong current password answers 403 rather than
  401, so the page stays signed in. The change is in the audit log, with no password in its entry.
- Sealing for secrets siphon-pbx has to read back, such as trunk passwords and authenticator-app
  secrets (`siphon_pbx_core::seal`): AES-256-GCM under a master key, with the table, the column and the
  row a value is stored in bound to it, so an altered value or one copied elsewhere does not open, and
  a value sealed under another key says so. `init-secrets` creates the key once as `master_key`,
  readable only by the user siphon-pbx runs as (uid 10001 in the image, `--key-owner` for another), and
  siphon-pbx reads it from `SIPHON_PBX_MASTER_KEY_FILE`, refusing to start on a key file it cannot read
  or parse; without one it starts and warns that such secrets cannot be stored. The compose stack sets
  it. Back the key up with the database: without it, what was sealed cannot be recovered.
  Authenticator apps' secrets and trunk passwords are sealed under it.
- Trunks in storage: an organisation's trunks, each inbound, outbound or both, with a host (a DNS
  name or an IP address), a port (5060 unless given, 5061 over TLS), UDP, TCP or TLS, and
  authentication either by the addresses the trunk sends from or by digest, with a username, an
  optional realm and a password. siphon-pbx can register with a digest trunk every 60 to 86400
  seconds (3600 unless given). The password is write-only: it is sealed under the master key to its
  own row, an update without one keeps it, and switching to authentication by address clears it.
  Without a master key a digest trunk is refused, and so is a username, realm or password holding
  `${`, which siphon-sip's configuration would expand. The source networks a trunk's calls come from
  decide which organisation a call belongs to, so no two overlap anywhere on the system and none is
  wider than a /16 for IPv4 or a /32 for IPv6, since a wider one would keep every other
  organisation out of it. One with bits set after its prefix is refused rather than rounded down. A
  clash within the organisation names the trunk that has the network; a clash with another
  organisation's says nothing about it. Every change is in the audit log. Trunks do not reach
  siphon-sip until its configuration is rendered from them.
- Trunks in the API (`GET`/`POST /api/v1/trunks`, `GET`/`PUT`/`DELETE /api/v1/trunks/{id}`) and on a
  Trunks page under System: a table of the organisation's trunks, and a form to add or change one with
  its host, port and transport, its authentication, whether siphon-pbx registers with it, and its
  source networks one per line. The password is write-only: no answer carries it, only whether one is
  set, a change that leaves it empty keeps the stored one, and every answer is marked not to be
  cached. A digest trunk on a siphon-pbx without a master key answers 409 and says so, as does a
  source network that overlaps another trunk's, naming that trunk only when it is the organisation's
  own. The page says plainly that siphon-sip does not use trunks yet.
- A second sign-in factor from an authenticator app, in storage, for an organisation's users and
  operators alike (`siphon_pbx_core::second_factor`, with the codes in `siphon_pbx_core::totp`, checked
  against the test values of RFC 4226, RFC 6238 and RFC 4648). Turning it on makes a 20-byte secret,
  sealed under the master key for its row and shown once, as base32 and as an `otpauth://` link. A
  code from the app confirms it, makes ten recovery codes kept only as SHA-256 and shown once, and ends
  the account's other sessions. From then on a right password starts a pending sign-in instead of a
  session, which a six-digit code (30-second steps, one step either way, never a step already used)
  or an unused recovery code completes within five minutes and five wrong codes. Ten wrong codes in a
  row, over however many pending sign-ins, lock the factor for fifteen minutes, during which no code is
  checked; a right code starts the count over. Turning it off and making new recovery codes take the
  password. Without a master key nothing is enrolled, and an account with a factor on cannot finish
  signing in. Turning it on or off, a lock, new recovery codes and every recovery code used are in the
  audit log, with no code in it. A release before this one would sign such an account in with its
  password alone, so the migration waits until instances of older releases have stopped, and an older
  release refuses to start against it. Not reachable from the API yet.
- Two-step sign-in with an authenticator app, for an organisation's users and operators alike. Signing
  in to an account without it answers as before. For an account with it on, `POST /api/v1/session`
  sets no cookie and answers with a pending sign-in (`{"second_factor": {"pending", "expires_at"}}`,
  not cached), and `POST /api/v1/session/second-factor` with a code or a recovery code completes it
  and signs in. A wrong code answers 403 (`second_factor`), and an expired pending sign-in or one with
  five wrong codes 403 (`sign_in_again`). Once ten wrong codes in a row have locked an account's second
  factor, every second step answers 429 (`second_factor_locked`) with `Retry-After` in seconds until
  the lock ends, and the sign-in page says in how many minutes to try again. The signed-in account turns it on and off under
  `/api/v1/session/second-factor` (`enrolment`, `enrolment/confirm`, `recovery-codes`, `DELETE` with
  the password), and an operator the same under `/api/v1/operator/session/second-factor`. The sign-in
  page asks for the code after the password, with a recovery code as the other way in, and Settings
  and the sidebar open a Two-step sign-in dialog: the secret key in groups of four and an otpauth link
  for the app, the recovery codes once after confirming, new codes, and turning it off. siphon-pbx now
  hands the master key to the API; without one, turning it on and finishing a second step answer 503
  (`master_key`). The dialog shows the secret as a QR code as well, its encoder checked against the values
  ISO/IEC 18004 gives and against an independent decoder.
- Passkeys, in storage, for an organisation's users and operators alike (`siphon_pbx_core::passkeys`).
  WebAuthn is checked by siphon-pbx itself (`siphon_pbx_core::webauthn`, with a bounded CBOR reader in
  `cbor` and COSE keys in `cose`), held to the test vectors of the W3C Web Authentication Level 3
  recommendation and to RFC 8949 appendix A. A passkey signs with ES256, EdDSA on Ed25519, or RS256 with
  a key of at least 2048 bits, is added only without an attestation statement, and is always used with
  the user present and verified, so it counts as both factors and signs in without the authenticator
  app's code. Adding one takes the account's password, both before the browser is asked to make it and
  when it is stored, so a session alone cannot add one. Adding one and signing in are ceremonies of five
  minutes whose challenges are kept only as SHA-256 and work once, and a refused answer uses its ceremony
  up. At most 1000 sign-ins wait at once on an organisation's hostnames, and 1000 at the operator
  address; past that, starting one is refused without writing anything until one expires. A passkey
  works only on the hostname it was added on: an organisation's on its own hostnames, an operator's at
  the operator address. Signing in names no account; the passkey's credential id finds it, the user
  handle has to match it, and a signature counter that does not go up refuses the sign-in and is
  recorded as a possibly copied authenticator. Renaming takes nothing more, deleting takes the password.
  Adding, renaming, deleting, signing in and a possible copy are in the audit log under the passkey's
  name. Not reachable from the API yet.
- Signing in with a passkey, for an organisation's users and operators alike. Where the browser can use
  passkeys, the sign-in page offers "Sign in with a passkey" beside the password form, and a passkey signs
  in on its own, with no code from an authenticator app. `POST /api/v1/session/passkey/options` gives the
  options and `POST /api/v1/session/passkey` with the browser's answer signs in, answered like a sign-in
  with a password. Settings and the sidebar open a Passkeys dialog to add one under a name with the
  account's password, rename one, and delete one with the password (`GET`/`POST /api/v1/session/passkeys`,
  `POST .../registration`, `PUT`/`DELETE .../{id}`); an operator has the same under
  `/api/v1/operator/session`. The password goes with both the request for the options and the new
  passkey, and a wrong one answers 403 (`password`) and stores nothing. The options follow WebAuthn's
  JSON form, and no ceremony's answer is cached. A refused passkey answers 403 (`passkey`), an answer to a
  ceremony that expired or was already answered 403 (`passkey_expired`), and an answer that is no
  credential at all 422. Once 1000 sign-ins wait on an organisation, or at the operator address, asking
  for sign-in options there answers 429 (`too_many_passkey_sign_ins`) with `Retry-After` set to the five
  minutes a ceremony lasts. The origin a browser has to report is the hostname with the scheme and port of
  `SIPHON_PBX_PUBLIC_URL`, so every hostname has to be reached the way the public URL says; `SECURITY.md`
  says why. Passkeys need a secure page (HTTPS, or localhost), and the dialog says so anywhere else. Tested
  end to end with a software authenticator, not yet with a real one.
- Schedules, queues and prompts are made without leaving the flow editor. Under a time schedule block's
  schedule, a queue block's queue and an announcement's or IVR menu's prompts, the block inspector opens
  a drawer over itself to make a new one, which the block picks as soon as it is saved, or to change the
  one picked, which the block keeps. The drawer holds the same forms as the Schedules, Queues and Prompts
  pages: a new prompt is an upload, converted in the browser first when it is not WAV, and changing a
  prompt renames it or replaces its audio in place. Escape or the close button closes it, and whatever
  was not saved is dropped.
- `siphon-pbx reset-password`, for a forgotten password: `--operator <email>` for an operator, and
  `--organisation <hostname> <email>` for a user of the organisation on that hostname. It runs where
  siphon-pbx runs, with the server's configuration (in the compose stack, `docker compose run --rm
  --no-deps siphon-pbx reset-password ...`), and prints a new 24-character password once. Every session
  of the account ends, with its pending sign-ins and any passkey it was part way through adding, while
  its two-step sign-in and its passkeys stay. The reset is in the audit log as `password.reset` under
  the account itself. It never migrates: against a database at another schema than its release's, it
  says so and changes nothing.
- An API tokens page, under System: an administrator issues a token with a name and a lifetime of 30,
  90 or 365 days and copies it from a dialog that shows it once, with the organisation's MCP
  endpoint. The list shows who issued each token, when it was last used and when it expires, and
  revokes a token after asking.

### Changed

- The call's own variables (`caller.number`, `caller.name`, `dialled.number`) are in the block
  catalogue with what each holds (`siphon_pbx_flow::catalogue::CALL_VARIABLES`), and a test fails when
  the model declares one the catalogue does not list. The block inspector picks variables from lists
  instead of free text: a set variable block copies a system variable or one another block in the flow
  sets, and a match variable block branches on one the flow sets or a system one. A name that is in
  neither list stays chosen and is marked as not known, so opening a block never changes it. A match
  case now reads as what it matches, then the port it leaves by, named as that port is on the canvas.
  The Block tab no longer repeats the validator's issues; they stay in the Flow tab and as the badge
  on the block.
- Overrides are made and flipped in the flow editor. Adding an override block makes its own override,
  off and named "Override" (or "Override 2", "Override 3" and on, the first free name), and the block
  inspector renames it, flips it between normal and override, or points the block at another override
  so several flows share one, such as night service. The Overrides page is the quick view: it flips
  each override, links the flows it is used in (marking where only the draft or only the live version
  uses it), and deletes one only while no flow uses it; it no longer makes or renames them. An
  override's state reads "normal" in green or "override" in red wherever it shows, the block on the
  canvas included. Every override the API answers with lists those flows in `used_in`, found in one
  pass over the organisation's flows however many overrides there are.
- Opening hours end on the day they start: a rule's end has to be after its start, `24:00` is the
  end of the day, and a night shift is two rules, the second from `00:00`. A rule whose end was at or
  before its start used to run past midnight. The migration to schema 11 rewrites each one as two
  (Fri 22:00 to 06:00 becomes Fri 22:00 to 24:00 and Sat 00:00 to 06:00; one ending at 00:00 just
  ends at 24:00), so stored schedules say what they said before, and it waits until instances of
  older releases have stopped, since those could still save such a rule. The API refuses one with
  422, and the schedule editor marks its end and keeps Save off.
- A holiday covers a range of days, from its first to its last, and either the whole of each day or
  only the hours set for it, so an afternoon off leaves the morning to the opening hours. An annual
  holiday repeats by month and day and may run across New Year (24 December to 2 January). A holiday
  used to be one whole date. The migration to schema 12 turns each stored holiday into a range of that
  one day, so stored schedules say what they said before, and it waits until instances of older
  releases have stopped, since those still read and save a holiday as one date. The API refuses a last
  day before the first, hours that do not end after they start, a one-off holiday of more than 366
  days and an annual one covering the whole year with 422, and the schedule editor marks them and
  keeps Save off.
- Prompts are no longer limited to 16-bit PCM. A WAV file in 8, 16, 24 or 32-bit PCM, 32 or 64-bit
  floating point, A-law or µ-law, at any rate from 8 to 192 kHz and with up to eight channels, is
  converted on upload and stored as 16-bit PCM at its own rate and channels, so the Prompts page can
  play every prompt back, which browsers cannot do with G.711 WAV. 8-bit and G.711 files double in
  size on the way, and one that would come to more than 20 MB is refused. Compressed WAV (ADPCM,
  GSM 6.10, MP3 and others) is still refused, naming what it holds.
- A prompt keeps the SHA-256 of its audio beside it, so when a browser asks whether the copy of a
  prompt it kept is still current, siphon-pbx reads the stored hash instead of reading and hashing the
  whole audio, and a 304 does not load the audio at all. The migration to schema 16 adds the hash to
  every stored prompt. Postgres computes it from the audio whenever the audio is written, so instances
  of older releases can keep running next to it. The entity tag is the same SHA-256 as before, so
  browsers keep the copies they have.
- An organisation's passkeys work on all of its hostnames. Each is made for the organisation's first
  hostname (the one added first, which an invite opens setup on) whichever hostname it is added on, and the
  options for adding one or signing in name that hostname on every one of them, while an answer is still
  only taken from the origin of the hostname it is sent to. A ceremony finishes only on the hostname it was
  started on: an answer sent to another, even of the same organisation, is refused as one to an expired
  ceremony is (403 `passkey_expired`). The first hostname serves `GET /.well-known/webauthn`, the related
  origins document of WebAuthn Level 3 with the origin of every hostname of the organisation, which a
  browser checks before it uses such a passkey on another hostname;
  no other hostname and not the operator address serves one. Where a browser without related origins
  support refuses, the sign-in page and the Passkeys dialog say the passkey works at the first hostname, or
  to use the password. Removing the first hostname is refused with 409, naming the passkeys, while any is
  made for it, and the operator console says so beside the hostnames. A passkey added on another hostname
  before this is listed as no longer signing in, and can still be deleted. The console and the API list an
  organisation's hostnames in the order they were added, so the first comes first. Operators' passkeys are
  unchanged, and no migration is needed.

### Fixed

- Dragging a block in the flow editor no longer makes the blocks and their cables blink out, which in
  Firefox left the block to be dragged blind. The editor keeps the size each block was measured at,
  so a block that moves, or is selected or lit by the simulator, stays drawn instead of waiting to be
  measured again. A block whose ports change is still measured again, so its cables follow.
- On the Schedules page, New opens an unsaved schedule (weekday office hours in the organisation's
  time zone) instead of creating one named Office hours straight away, which made a second New fail
  on the name and let a rename land on the schedule that was open before. Save creates or saves the
  schedule and closes the panel, Cancel drops the edits, and nothing is open until a schedule or New
  is picked. Opening hours are typed and shown on a 24-hour clock in every browser language (`930`
  becomes `09:30`), a time that cannot be read is marked and keeps Save off, and the time the hours
  next change reads 24-hour too. Forcing a schedule by hand can last until the hours next change or
  until it is set back.
- On the Queues page, New opens an unsaved queue (the usual timings, no agents) instead of creating
  one named Sales straight away, which made a second New fail on the name and let a rename land on
  the queue that was open before. Save creates or saves the queue and closes the panel, Cancel drops
  the edits, and nothing is open until a queue or New is picked. The retry pause reads "Retry an
  agent after" and says what it does: an agent who lets an offered call ring out, or is busy or
  unreachable, gets no call from that queue for that long. Deleting a queue no longer claims a flow
  that sends callers into it keeps it: a queue a flow still uses cannot be deleted.
- Sign out is in the sidebar on every page, next to who is signed in, in an organisation's app and
  the operator console alike. It used to be only on the Settings page.
- The flow editor, which has no sidebar, has the same in its top bar: a button with the signed-in
  name opens a menu with the address, Change password, Two-step sign-in, Passkeys and Sign out.
  Signing out there first saves a change the editor has not saved as a draft yet, the way publishing
  does, so it does not go with the session. Signing out used to mean leaving the editor first.
- A holiday every year has to be shorter than a year. One from 20 December to 5 January of the year
  after next was saved without a word, though repeating it every year means nothing. The API now
  refuses it with 422, and the schedule editor marks its last day and keeps Save off. A year after
  29 February ends on 28 February, so a holiday every year from 29 February 2028 can last until
  27 February 2029 at most.
- A schedule forced until the hours next change no longer shows as forced once they have. The
  override stopped deciding calls at that change but was kept, so the API still answered with it and
  the Schedules page still marked the schedule forced. The first read after the change now clears it
  (the schedule read through the API or a page, a flow validated or simulated, or a call entering a
  flow), unless someone has forced the schedule again in the meantime. The audit log records nothing
  for it, since nobody changed anything. An override kept until it is set back is unchanged.
- The flow editor no longer loses a change made while its draft was saving. When that save finished,
  the editor read as saved although the newer change was never sent, and a save slower than the
  editor's short wait could send the next change alongside it, which the server refused as if another
  tab had saved. Saves now go one at a time, each based on the revision the one before made, and the
  editor reads as saved only once the server has the last change. A change made just before leaving
  is saved first: Back waits for it and, if the save fails, stays in the editor and asks whether to
  leave without the change; leaving any other way inside the app sends it on the way out and says so
  if it fails. Closing or reloading the tab asks first while a change is unsaved or still saving.
