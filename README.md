<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/siphon-pbx-header-reversed.png">
    <img src="docs/assets/siphon-pbx-header.png" alt="SIPhon /pbx" width="100%">
  </picture>
</p>

A PBX built on [siphon-sip](https://github.com/siphon-project/siphon-sip) and
[siphon-rtp](https://github.com/siphon-project/siphon-rtp): extensions, trunks, queues, voicemail and
visual call flows, with voice AI as a first-class building block rather than an add-on. It runs one
office or many organisations on a single deployment, and it can sit behind an IMS core as an
application server.

<p align="center">
  <a href="https://youtu.be/TqtzLoOu5FE">
    <img src="https://img.youtube.com/vi/TqtzLoOu5FE/maxresdefault.jpg" alt="Watch the five-minute tour of siphon-pbx on YouTube" width="720">
  </a>
  <br>
  <a href="https://youtu.be/TqtzLoOu5FE">Watch the five-minute tour</a>
</p>

```
browser ──HTTPS/WSS──▶ siphon-pbx ──control plane──▶ siphon-sip ──▶ siphon-rtp
                        ├─ flow engine        versioned call flows, live or on a simulated clock
                        ├─ queue engine       callers in line, agents offered the caller at the front
                        └─ API + embedded UI  the UI uses the same public API an integration does
                                                              postgres
```

siphon-pbx drives siphon-sip over its remote control plane only; siphon-sip runs from its stock release
image with no routing script.

## Thanks to Bjorn

siphon-pbx exists because of [Bjorn (thutex)](https://github.com/thutex). He asked for a PBX on this
stack in the first place, and a lot of what is in it started as his idea: schedules and holidays, the flow
editor, prompts, queues, going to another flow, the account and permission model, and plenty more. Most of the
early issues in this repo are his, and a good part of the commits carry his name as co-author. Thank you,
Bjorn.

## What it is for

- **Call flows are data, not dialplan.** You build them on a canvas from blocks (time schedule with
  holidays, IVR menu, ring group, pick up, queue, voicemail, park, record, webhook, go to flow, AI agent,
  ...), publish a version, and every call pins the version it entered on. Rolling back is selecting an
  earlier version.
- **Every flow can be tested without a phone.** The same engine runs on a simulated clock: "what
  happens when this number calls on a public holiday at 18:05 and presses 1" is answered by running the
  flow, not by reading it.
- **Upgrades do not drop calls.** The old and the new release run side by side against one database
  until the old one has finished its calls; a migration that an older release cannot run against waits
  for it to stop rather than breaking it.
- **Voice AI is native.** AI agent blocks connect a call to a local GPU agent or a pipecat bot and exit
  back into the flow. A bot can transfer the caller (cold, warm or by REFER) and place a call back.
  Calls can be transcribed and summarised, and prompts can be written as text and spoken by a voice. A
  copilot drafts and explains flows, always as a reviewable, simulated draft.
- **Bring your own AI provider, or run it on your own GPU.** siphon-pbx ships no AI service of its own.
  Each organisation connects the providers it chooses (OpenAI, Anthropic, Deepgram, Cartesia, or anything
  that speaks the OpenAI-compatible API) for speech, transcription, summaries and the copilot. A provider
  marked as your own hardware stays on your network, so a sovereign setup is a local GPU behind an
  OpenAI-compatible endpoint. An operator can give every organisation the deployment's own voice bot and
  stop them adding their own.
- **Clone, `docker compose up`, finish setup in the browser.** No config files to edit to get a
  working system; secrets are generated on first start.

What else is in it:

- **Many organisations on one deployment.** An operator console creates organisations, each on its own
  hostnames, and can disable them, set retention and legal hold, restrict addresses and countries, and
  provision them through operator API tokens. One organisation can also be served whatever the host.
- **Telephony.** Extensions with SIP credentials and one-time provisioning links, trunks with
  registration, health and failover, outbound calling as flows, number ownership and dialling plans,
  do-not-disturb and forwarding (also by feature code from a desk phone), call pickup, voicemail with
  email delivery, and queues with ring-all tiers. Live calls can be listed and ended.
- **Recordings.** Calls are recorded by a flow step, listed and played in the console, and delivered to
  a receiver of the organisation's choice. It also takes recording sessions from another PBX over
  SIPREC (RFC 7866). Retention windows are set per kind of data.
- **Microsoft Teams Direct Routing.** The deployment can be the SBC for several organisations at once,
  and an extension can belong to a Teams user.
- **IMS application server.** On ISC, behind an S-CSCF: originating and terminating call handling,
  registration state from third-party REGISTER, communication diversion, originating identification
  restriction and anonymous call rejection, and an XCAP server for the handset's own settings. The core
  itself is not ours: siphon-pbx works with an IMS core you already have.
- **WebRTC.** A browser can register as an extension over secure WebSocket with its own WebRTC SIP
  client (JsSIP works) and call and be called, including to prompts, voicemail and trunks. A phone built
  into the console is not there yet, and some media pairings are still limited, see Status. A browser
  behind a network that allows only TCP 443 gets media through the built-in TURN relay over TLS
  (`turns:`), served on its organisation's own host on 443 beside the console: `docker-compose.turns.yml` adds it
  to the TURN layer, `docker-compose.turns-only.yml` runs it with nothing on 3478 at all. Neither needs a name or
  a certificate of its own, only 443/tcp open.
- **Several nodes on one database.** Each trunk registers from one node, a phone registered on another
  node still rings, a trunk's registration moves when its node dies, and siphon-sip's registrar can live
  in Redis or Valkey.
- **Sign-in and access.** OpenID Connect per organisation, passkeys and authenticator apps, permission
  groups, and rules for which addresses may use the web interface, place calls or register phones.
- **For integrators.** The API is documented in OpenAPI and the UI uses nothing else. An MCP server per
  organisation lets a program read and simulate flows, and the API can place calls. See
  [docs/integrator-api.md](docs/integrator-api.md).
- **Branding.** One brand per deployment (name, colours, logos, fonts, SIP product name), set in the
  console or applied from a directory, with a dark theme.
- **Capture and metrics.** Every SIP message and RTCP report goes to a built-in collector, with the SIP
  ladder, a quality score per call and a pcap download. Prometheus metrics and JSON logs for a shipper.

## Status

Released (1.0.5). siphon-pbx runs a production office PBX, and the stack described below is the one
that runs it. Flows, the simulator, extensions, trunks, queues, voicemail, recordings, multi-tenancy,
sign-in, the API and the upgrade path are what the project is held to: each has tests, and the
telephony features are checked with SIPp against the real compose stack.

Known limits:

- A browser phone calling a desk phone on encrypted media, and a browser phone talking to a voice bot,
  wait on a media-engine release (siphon-rtp). An extension with a browser and a desk phone registered
  together rings as the desk phone only.
- Behind an IMS core, transfers, conferencing and queues are in progress. Merging a three-way call is
  continued to the network's conference factory, not hosted here. Calls handed over by an S-CSCF can be
  recorded and transcribed, terminating and originating, and a voice bot can answer a terminating one. A bot's
  transfer is not wired for IMS lines.
- Transfers through Microsoft Teams are not supported.
- Voicemail is emailed with or without the recording, and calls can be transcribed, but a voicemail
  message is not transcribed yet.
- The siphon-rtp media engine publishes amd64 images only, so the telephony stack does not run on arm64.

## Running it

```sh
cd deploy
docker compose up -d
docker compose logs siphon-pbx | grep setup    # the one-time link to create the operator account
```

That pulls the published image, `ghcr.io/siphon-project/siphon-pbx:1.0.5` (linux/amd64 and linux/arm64;
`X.Y.Z`, `X.Y`, `X` and `latest` tags), and never builds. `SIPHON_PBX_IMAGE` names another one. To build the
image from your checkout instead, add the build layer, which tags the result `siphon-pbx:local`:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

Each layer below that runs the image has a build layer of its own (`docker-compose.telephony.build.yml`,
`docker-compose.tls.build.yml`): name it after the layer it builds for.

Open the link. It carries a code that works once, so a freshly started box on a public address cannot
be claimed by whoever reaches it first. It opens the operator console, at the address in
`SIPHON_PBX_PUBLIC_URL`: set that to the address you run siphon-pbx at (`https://` also makes the
session cookies secure), and `SIPHON_PBX_PORT` to publish another port.

In the console, create an organisation, give it a hostname and invite its first administrator. The
invite link opens setup on that hostname, and from then on the organisation's people sign in there and
nowhere else. A hostname is a DNS name pointing at siphon-pbx; the operator's own address and IP
addresses cannot be one, and any address that is neither shows nothing.

Behind a reverse proxy, pass the Host header through unchanged (`proxy_set_header Host $host;` in
nginx): it is how siphon-pbx tells the operator console and each organisation apart.

A forgotten password is reset where siphon-pbx runs, by whoever can run it there:

```sh
docker compose run --rm --no-deps siphon-pbx reset-password --operator operator@example.com
docker compose run --rm --no-deps siphon-pbx reset-password --organisation office.example.com admin@example.com
```

It prints a new password once and ends every session of the account. Two-step sign-in and passkeys stay.

An organisation that allows its identity provider only, while the provider is down, has no way in: it refuses
passwords. An operator undoes that from the organisation's page in the console, or where siphon-pbx runs:

```sh
docker compose run --rm --no-deps siphon-pbx reset-sign-in-methods --organisation office.example.com --as operator@example.com
```

It allows every way in again, changes nothing else of the provider's setup, and is recorded against that operator.

The deployment's brand can be set from a directory instead of the console, for configuration management:
`docker compose run --rm brand-apply` applies `brand.yaml` and its files (format in
[docs/architecture.md](docs/architecture.md), under Branding) and says whether anything changed.

From source, against a Postgres of your own:

```sh
(cd web && npm ci && npm run build)     # the UI is embedded in the binary
cargo run --release -- --config siphon-pbx.yaml
```

Configuration is a small YAML file, or environment variables on top of it.
[docs/configuration.md](docs/configuration.md) lists every variable: what it does, its default, which
compose layer passes it, who reads it, and what has to restart when it changes. Everything about the PBX
itself lives in the database and is edited in the UI.

### The master key

Some secrets siphon-pbx has to read back, such as a trunk's password or an authenticator app's secret,
so they cannot be kept as digests the way sign-in passwords, phone passwords and tokens are. They are
sealed instead, with AES-256-GCM under a master key: 32 random bytes that `init-secrets` writes to
`master_key` in the `secrets` volume on first start, readable by siphon-pbx's user alone, and never
replaces. `SIPHON_PBX_MASTER_KEY_FILE` (`master_key_file` in the YAML) names the file, and the compose
stack sets it. siphon-pbx refuses to start on a key file it cannot read or that does not hold 64
hexadecimal characters. Without a key configured it starts, warns, and stores no such secret.

**Back the key up together with the database, and store the two copies apart.** A database without
its key is a database whose sealed secrets nobody can recover; each has to be entered again. A copy
that holds both is as good as those secrets in plain text. Running `init-secrets` as another user than
root, or for a siphon-pbx that runs as a uid other than the image's 10001, takes
`--key-owner <uid>`.

### Deploying to a server

A Rust release build wants more CPU and memory than a small VPS usually has, so build the image where
you are and ship it:

```sh
./deploy/deploy-remote.sh pbx.example.com          # deploys origin/main
./deploy/deploy-remote.sh user@198.51.100.7 v1.2.3 # deploys a tag
```

It builds a clean checkout of the committed ref, copies the image and the deploy files over, backs the
database up, starts the stack and waits for telephony to come up. Nothing is built on the far end, and
your working tree is never deployed: only what is committed.

The server keeps its own `deploy/.env`, which holds its address and its settings and is never part of
what is copied, so a deploy cannot overwrite it. The script's header lists what to put in it the first
time, and refuses to run without it.

That file also decides whether the voice runtime is deployed. When its `COMPOSE_FILE` names
`docker-compose.voice.yml`, the script builds the runtime image as well and ships it whenever the server
does not already hold that build; when it does not, nothing about the runtime is built or copied.

It will tell you rather than let you find out later that the media engine publishes amd64 images only, so
an arm64 host cannot run this stack. Starting re-renders the SIP service's configuration but restarts the
SIP service only when that configuration changed (a new address, the brand's SIP product, the APIBAN key, a
trunk's networks), since a restart drops the registrations it holds and the calls in progress. A deploy
that changes only the application leaves it running.

Rolling back is retagging the previous image and starting again, which the script prints when it
finishes. A release that applied a database migration may need its dump restored as well, and the
script says so when migrations ran.

### HTTPS

`deploy/docker-compose.tls.yml` puts Caddy in front of siphon-pbx, on ports 80 and 443:

```sh
cd deploy
export SIPHON_PBX_PUBLIC_URL=https://pbx.example.com   # the operator address
export SIPHON_PBX_PORT=127.0.0.1:8080                  # plain HTTP on loopback only
docker compose -f docker-compose.yml -f docker-compose.tls.yml up -d
```

Point each name at the machine, keep ports 80 and 443 open to everyone, and a name gets its certificate
from Let's Encrypt the first time a browser opens it. Only the operator address and the hostnames
organisations have get one: Caddy asks siphon-pbx before every issuance, so a hostname added in the
console needs nothing else, and a name someone else points at the machine gets nothing. Keep
siphon-pbx's own port on loopback as above, so no password is ever typed over plain HTTP. On a closed
network, `SIPHON_PBX_CERTIFICATE_ISSUER=internal` issues from Caddy's own authority instead; its root is
`caddy/pki/authorities/local/root.crt` in the `caddy-data` volume, for the browsers that should trust
it. The overlay goes on top of the telephony stack below as well, and `deploy/e2e/tls.sh` runs the two
together.

### Taking calls

`deploy/docker-compose.telephony.yml` adds siphon-sip 1.22.2 and siphon-rtp 1.2.0, both pinned by
digest, on top of the stack above:

```sh
cd deploy
export SIPHON_PBX_SIP_ADDRESS=192.0.2.10    # the host phones and trunks reach this machine at, no port
docker compose -f docker-compose.yml -f docker-compose.telephony.yml up -d
docker compose -f docker-compose.yml -f docker-compose.telephony.yml run --rm --no-deps telephony-ready
```

Run the probe with `--no-deps` after `up`. Without it, `compose run` starts the dependencies again under
a configuration hash of its own and recreates siphon-sip, which drops every phone's registration.

siphon-sip takes SIP on port 5060 (`SIPHON_PBX_SIP_PORT` publishes another) and hands every call to
siphon-pbx, which runs the live flow of the dialled number, the Request-URI's user part. siphon-pbx
writes siphon-sip's configuration itself, so there is nothing to edit. What a call can do today
is at the top of that file, and `deploy/e2e/telephony.sh` checks it against the running stack with
SIPp.

Media takes a bounded UDP window, 30000-30063 by default and moved with `SIPHON_PBX_MEDIA_PORT_MIN` /
`SIPHON_PBX_MEDIA_PORT_MAX`. The stack publishes exactly those ports and the engine allocates from
them, so open the same window in the host firewall. Each published port costs a `docker-proxy`
process of its own unless the daemon runs with `"userland-proxy": false`, which is what a window
wider than a few dozen ports wants.

`SIPHON_PBX_APIBAN_KEY` is optional and normally unset. Set it and siphon-sip polls the APIBAN community
blocklist, refusing the sources on it before their SIP is parsed, which is the one abuse control that does
not have to watch a source misbehave first. Unset, no such block is written and the other controls are
unchanged. It needs no kernel capability, because the refusal is enforced in userspace, and it can never
catch a configured carrier: every trunk's network is exempt from the feed as well as from the guards. It is
one key for the machine rather than a per-organisation setting, and changing it rewrites siphon-sip's
configuration, so siphon-sip restarts to read it.

`SIPHON_PBX_SIP_CREDENTIALS_DATABASE` is optional and normally unset. It names where siphon-sip reads the
SIP credentials it checks a REGISTER against, as `host:port/database` (default `postgres:5432/siphon_pbx`),
so a node's siphon-sip can read a replica or another database server. The role and its password stay the
stack's own, and the connection is plaintext, because that is what siphon-sip's credential backend speaks.

`deploy/docker-compose.host.yml` is the other shape, and the one to deploy: every service binds the
machine's own network namespace instead of publishing into it. There is no `docker-proxy` and no
address translation in front of the media, so the window costs nothing and defaults to 1000 ports —
250 relayed calls at two ports a leg. Add it last:

```sh
docker compose -f docker-compose.yml -f docker-compose.telephony.yml -f docker-compose.host.yml up -d
```

With the TLS proxy, add `docker-compose.tls-host.yml` after `docker-compose.tls.yml`: Caddy's
host-mode override lives there so that a stack composed without the proxy does not inherit a Caddy
with no image behind it. The voice runtime is the same: with `docker-compose.voice.yml`, add
`docker-compose.voice-host.yml` last, or the runtime stays in a namespace the engine cannot reach.

Only what a phone, a carrier or a browser must reach binds a public address: SIP, the media window,
and 80/443/5061 from the TLS layer. Everything else — the console, the control plane, the metrics, the
database — binds loopback and says so in that file. Because it takes the machine's real ports, one
stack fits per machine: it will refuse to bind next to anything already on 5060, 8080 or 9090.

### Capture

siphon-pbx is also the capture collector: siphon-sip and siphon-rtp send every SIP message and RTCP
report to it over HEP, continuously, so nothing has to be turned on before a call goes wrong. An
organisation's Calls page shows the calls its own flows took; the operator's shows every call, traffic
no flow took included, with the organisation that took each. Both show a call's SIP ladder, what the
RTCP says about how it sounded (loss, jitter, round trip and an E-model score), and offer the whole
call as a pcap. Packets are kept for
`SIPHON_PBX_CAPTURE_RETENTION_DAYS` days (7 by default, 366 at most) in a table partitioned by day, so
retention costs a `DROP TABLE` rather than a delete. OPTIONS keepalives are not stored at all: a trunk
or phone pinging the other end says only that it answered, which the trunk's registration state on the
Trunks page already reports, and on a small deployment it was 38% of every SIP packet stored.

The telephony stack points siphon-sip and siphon-rtp at it already. Anywhere else, both take the
collector as an IP address and a port, not a name:

```yaml
# siphon-sip's siphon.yaml
tracing:
  hep:
    endpoint: "192.0.2.10:9060"
```

```sh
# siphon-rtp
SIPHON_RTP_HEP_COLLECTOR=192.0.2.10:9060 siphon-rtp --control 127.0.0.1:8081
```

### Graphs

The stack includes Prometheus, on <http://localhost:9090> by default. It scrapes siphon-pbx's
`/metrics` (its own listener, reachable on the compose network and published nowhere), and in the
telephony stack siphon-sip's and siphon-rtp's too (`deploy/prometheus.telephony.yml`).

## Layout

| Path | What |
|---|---|
| `crates/siphon-pbx-flow` | Call-flow model, validator, executor, queue engine and simulator. No I/O. |
| `crates/siphon-pbx-core` | Configuration, Postgres storage, migrations, domain. |
| `crates/siphon-pbx-api` | HTTP API, sessions, the embedded UI. |
| `crates/siphon-pbx-control` | Live calls: siphon-sip's control plane in, the flow executor behind it. |
| `crates/siphon-pbx` | The binary: start-up, migrations, setup mode, serving, the stack's one-shot steps. |
| `web/` | The UI: React, Vite, TypeScript, `@xyflow/react` for the canvas. |
| `deploy/` | The compose stack, the telephony stack on top of it, and its end-to-end test. |
| `docs/architecture.md` | How the pieces fit and why. |

## Building and testing

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --workspace                  # everything that needs no database
cargo deny --all-features check
```

The storage and API tests run against a real Postgres rather than a mock, so they are behind a feature:

```sh
export SIPHON_PBX_TEST_DATABASE_URL=postgresql://siphon_pbx:secret@127.0.0.1:5432/postgres
cargo test --workspace --all-features   # each test creates and drops its own database
```

The UI:

```sh
cd web
npm ci
npm test          # includes the port rules the editor shares with the Rust model
npm run build
npm run dev       # on its own port, with /api proxied to a siphon-pbx on 127.0.0.1:8080
```

## Partners and sponsors

<!-- sponsors:start -->
<p align="center">
  <a href="https://cellact.nl/"><img src="docs/assets/partners/cellact-arnacon.png" alt="Cellact and Arnacon, SIPhon Platform Partner" height="80"></a>
  &nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://sainer.nl/"><img src="docs/assets/partners/sainer.png" alt="Sainer, SIPhon sponsor" height="80"></a>
</p>

SIPhon's continued development, siphon-pbx included, is backed by **[Cellact](https://cellact.nl/)** and its
Web3 telecom project **[Arnacon](https://www.arnacon.com/)** as a **Platform Partner**. Arnacon is their
decentralized take on telephony: encrypted calls and messaging tied to an identity you own instead of a
carrier-issued number.

**[Sainer](https://sainer.nl/)** sponsors SIPhon. Sainer builds an AI phone agent that answers, handles and
escalates calls in a natural voice, around the clock.

Their support helps drive the SIPhon roadmap forward.
<!-- sponsors:end -->

## Commercial support

Real Time Telecom B.V. ([realtime-telecom.nl](https://realtime-telecom.nl)) offers support contracts for
siphon-pbx, hosted or managed deployments, and integration work: connecting it to your carriers, your
identity provider, your CRM or your IMS core. Get in touch through the website.

## License

MIT. See [LICENSE](LICENSE).
