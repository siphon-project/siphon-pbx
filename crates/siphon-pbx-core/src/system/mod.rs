//! What the operator console's System view reads the running stack through.
//!
//! Three processes, three different surfaces, and they are genuinely not equivalent. Saying so is the
//! point of this module: a view that drew the same set of tiles for each would have to invent numbers for
//! two of them.
//!
//! | component | what it exposes | logs |
//! |---|---|---|
//! | siphon-sip | an admin HTTP API: registrations, live calls with per-branch outcomes, bans, dialogs, connections, traffic and security counters ([`sip_admin`]) | its own WARN-and-above ring, and a live tail, both over that API |
//! | siphon-rtp | `GET /metrics`, `/healthz`, `/readyz` and nothing else — label-free numbers, no per-call listing, **no packet counters** ([`engine`]) | **none at all**: stdout, and no surface to read it from |
//! | siphon-pbx | its own Prometheus exporter, its instance registry and its control-plane state, all already in-process | a bounded ring inside the process ([`logs`]) |
//!
//! Rates come from the Prometheus the stack already runs ([`prometheus`]), because every number the three
//! expose is a gauge or a counter and a counter is not a rate.
//!
//! **siphon-rtp having no log surface is a gap and is reported as one.** The view says logs are
//! unavailable for the media engine rather than showing an empty pane, and the only way to change that
//! without a docker socket is a logging driver shipping off the box, which is a decision for the operator
//! and not something to arrange behind their back.

pub mod credential_cache;
pub mod engine;
pub mod logs;
pub mod prometheus;
pub mod refresh;
pub mod sip_admin;
