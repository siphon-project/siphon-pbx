# siphon-pbx

A PBX built on [siphon-sip](https://github.com/siphon-project/siphon-sip) and
[siphon-rtp](https://github.com/siphon-project/siphon-rtp): extensions, trunks, queues, voicemail and
visual call flows, with voice AI as a first-class building block rather than an add-on.

```
browser ──HTTPS/WSS──▶ siphon-pbx ──control plane──▶ siphon-sip ──▶ siphon-rtp
                        ├─ flow engine        versioned call flows, live or on a simulated clock
                        ├─ queue engine       callers in line, agents offered the caller at the front
                        └─ API + embedded UI  the UI uses the same public API an integration does
                                                              postgres        redis
```

siphon-pbx drives siphon-sip over its remote control plane only; siphon-sip runs from its stock release
image with no routing script.

## What it is for

- **Call flows are data, not dialplan.** You build them on a canvas from blocks (time schedule, IVR
  menu, queue, voicemail, ring group, AI agent, webhook, ...), publish a version, and every call pins
  the version it entered on. Rolling back is selecting an earlier version.
- **Every flow can be tested without a phone.** The same engine runs on a simulated clock: "what
  happens when this number calls on a public holiday at 18:05 and presses 1" is answered by running the
  flow, not by reading it.
- **Upgrades do not drop calls.** The old and the new release run side by side against one database
  until the old one has finished its calls; a migration that an older release cannot run against waits
  for it to stop rather than breaking it.
- **Voice AI is native.** AI agent blocks connect a call to a local GPU agent or a pipecat bot and exit
  back into the flow; a copilot drafts and explains flows, always as a reviewable, simulated draft.
- **Clone, `docker compose up`, finish setup in the browser.** No config files to edit to get a
  working system; secrets are generated on first start.

## Status

Pre-alpha. What runs today: setup, sign-in, extensions, prompts, schedules with holidays and manual
overrides, voicemail boxes, queues, and the flow editor with validation, versioned publishing and the
simulator.

**No call reaches a phone yet.** siphon-pbx's only interface to siphon-sip is the control plane, and the
pieces a PBX needs there (taking calls and registrations with no script, ringing a phone while the
caller stays unanswered and in the controller's hands) are still being added to siphon-sip. Nothing
here pretends otherwise: the UI says so, and there is no routing script standing in for it.

## Running it

```sh
cd deploy
docker compose up -d --build
docker compose logs siphon-pbx | grep setup    # the one-time setup link
```

Open the link. It carries a code that works once, so a freshly started box on a public address cannot
be claimed by whoever reaches it first. Set `SIPHON_PBX_PUBLIC_URL` to the address people will use
(`https://` also marks the session cookie secure) and `SIPHON_PBX_PORT` to publish another port.

From source, against a Postgres of your own:

```sh
(cd web && npm ci && npm run build)     # the UI is embedded in the binary
cargo run --release -- --config siphon-pbx.yaml
```

Configuration is a small YAML file, or environment variables on top of it: `SIPHON_PBX_LISTEN`,
`SIPHON_PBX_PUBLIC_URL`, `SIPHON_PBX_DATABASE_URL`, `SIPHON_PBX_DATABASE_PASSWORD_FILE`,
`SIPHON_PBX_METRICS_LISTEN`. Everything about the PBX itself lives in the database and is edited in
the UI.

### Capture

siphon-pbx is also the capture collector: siphon-sip and siphon-rtp send every SIP message and RTCP
report to it over HEP, continuously, so nothing has to be turned on before a call goes wrong. The
Calls page shows a call's SIP ladder, what the RTCP says about how it sounded (loss, jitter, round
trip and an E-model score), and offers the whole call as a pcap. Packets are kept for
`SIPHON_PBX_CAPTURE_RETENTION_DAYS` days (30 by default) in a table partitioned by month, so
retention costs a `DROP TABLE` rather than a delete.

Point the senders at it:

```yaml
# siphon-sip's siphon.yaml
capture:
  hep:
    address: "siphon-pbx:9060"
```

```sh
# siphon-rtp
siphon-rtp --hep-addr siphon-pbx:9060
```

### Graphs

The stack includes Prometheus, on <http://localhost:9090> by default. It scrapes siphon-pbx's
`/metrics` (its own listener, reachable on the compose network and published nowhere), and
`deploy/prometheus.yml` carries the jobs for siphon-sip and siphon-rtp, which export their own
metrics, ready for when they join the stack.

## Layout

| Path | What |
|---|---|
| `crates/siphon-pbx-flow` | Call-flow model, validator, executor, queue engine and simulator. No I/O. |
| `crates/siphon-pbx-core` | Configuration, Postgres storage, migrations, domain. |
| `crates/siphon-pbx-api` | HTTP API, sessions, the embedded UI. |
| `crates/siphon-pbx` | The binary: start-up, migrations, setup mode, serving. |
| `web/` | The UI: React, Vite, TypeScript, `@xyflow/react` for the canvas. |
| `deploy/` | The compose stack. |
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

## License

MIT. See [LICENSE](LICENSE).
