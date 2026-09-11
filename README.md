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
  happens when this number calls on a public holiday at 18:05 and presses 1" is a test case you save
  next to the flow, and publishing refuses a change that alters an outcome you did not acknowledge.
- **Voice AI is native.** AI agent blocks connect a call to a local GPU agent or a pipecat bot and exit
  back into the flow; a copilot drafts and explains flows, always as a reviewable, simulated draft.
- **Clone, `docker compose up`, finish setup in the browser.** No config files to edit to get a
  working system; secrets are generated on first start.

## Status

Pre-alpha, under active design. Nothing here is usable yet. The first milestone is the flow designer
and simulator; live telephony follows as the control-plane additions it needs land in siphon-sip.

## Layout

| Path | What |
|---|---|
| `crates/siphon-pbx-flow` | Call-flow model, validator, executor and simulator. No I/O, no SIP stack. |
| `docs/architecture.md` | How the pieces fit and why. |

## Building and testing

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny --all-features check
```

## License

MIT. See [LICENSE](LICENSE).
