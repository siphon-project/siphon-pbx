// The system itself, for the operator: what each of the three processes is doing right now, the logs each
// one genuinely has, and the three things an operator may change.
//
// Read this before adding a tile. The three components do not expose the same things, and the view says so
// rather than drawing the same set for each:
//
//   * siphon-sip has an admin API — registrations, live calls with per-branch outcomes, bans, dialogs,
//     connections, traffic and security counters — and bounded rings of its own recent log.
//   * siphon-rtp has `/metrics`, `/healthz` and `/readyz` and nothing else. No packet counters, no media
//     port-window gauge, and no log surface at all. Those three absences are shown as absences.
//   * siphon-pbx is this process, so its own numbers and its own log need nothing configured.
//
// Rates come from the Prometheus the stack already scrapes, because every number above is a gauge or a
// counter and a counter is not a rate.

import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type {
  Ban,
  Binding,
  Clustered,
  LiveCall,
  LogRecord,
  MediaSystem,
  NodeResult,
  OperatorTrunkRegistration,
  PbxLog,
  PbxLogDetail,
  PbxSystem,
  Range,
  Reading,
  SeriesName,
  SipLog,
  SipLogDetail,
  SipSystem,
} from "../api/types";
import { Icon, type IconName } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { nodeNames, gapNotice, restartedNotice, unreachableNotice } from "../clusterLog";
import { ago, until } from "../format";
import { intlTag } from "../i18n";
import {
  actionSummary,
  bansByAddress,
  branchTone,
  callTone,
  count,
  levelTone,
  logTime,
  metricAt,
  metricsAreUninitialised,
  permille,
  remaining,
  trunkStateTone,
  uptime,
  valueAt,
} from "../system";
import { type ClusterLogState, useClusterLog } from "./useClusterLog";
import { ByLabel, ClusterReads, Line, Metric, Metrics, NodeChip, Reads, State } from "./SystemParts";

/** How often every panel is read again. The same interval the sidebar's live-call light uses, for the same
 *  reason: often enough to be live, rare enough that a page left open is not a load on siphon-sip. */
const REFRESH_MS = 30_000;

/** The graphs the overview draws, in order. */
const GRAPHS: { series: SeriesName; label: string }[] = [
  { series: "calls_started", label: "Calls a flow took" },
  { series: "flow_errors", label: "Calls that ended as a flow error" },
  { series: "sip_requests", label: "SIP requests siphon-sip received" },
  { series: "media_sessions", label: "Media sessions the engine holds" },
];

const WINDOWS: { hours: number; label: string }[] = [
  { hours: 1, label: "Last hour" },
  { hours: 24, label: "Last day" },
  { hours: 24 * 7, label: "Last week" },
];

type Section = "overview" | "registrations" | "calls" | "bans" | "logs";

const SECTIONS: { id: Section; label: string; icon: IconName }[] = [
  { id: "overview", label: "Overview", icon: "pulse" },
  { id: "registrations", label: "Registrations", icon: "people" },
  { id: "calls", label: "Live calls", icon: "hangup" },
  { id: "bans", label: "Blocked sources", icon: "shield" },
  { id: "logs", label: "Logs", icon: "braces" },
];

export function SystemPage() {
  const [section, setSection] = useState<Section>("overview");
  const [hours, setHours] = useState(1);
  const [sip, setSip] = useState<SipSystem | null>(null);
  const [media, setMedia] = useState<MediaSystem | null>(null);
  const [pbx, setPbx] = useState<PbxSystem | null>(null);
  const [graphs, setGraphs] = useState<Record<string, Reading<Range>>>({});
  const [registrations, setRegistrations] = useState<Clustered<Binding> | null>(null);
  const [trunkRegistrations, setTrunkRegistrations] =
    useState<Reading<OperatorTrunkRegistration[]> | null>(null);
  const [calls, setCalls] = useState<Clustered<LiveCall> | null>(null);
  const [bans, setBans] = useState<Clustered<Ban> | null>(null);
  const [confirming, setConfirming] = useState<{
    title: string;
    message: string;
    confirm: string;
    act: () => Promise<void>;
  } | null>(null);

  // One flag for every request this page ever has in flight, rather than one per poll: the interval below
  // calls `load` again and again, and a per-call flag would leave each tick's requests writing state after
  // the page had gone.
  const mounted = useRef(true);
  useEffect(() => () => {
    mounted.current = false;
  }, []);

  // Each panel is loaded on its own so that a siphon-sip which is struggling shows as one panel saying so
  // instead of delaying the page. A failed load leaves the previous answer on screen rather than blanking
  // it, so a single slow poll does not make a healthy stack flicker.
  const load = useCallback(() => {
    const keep = <T,>(set: (value: T) => void) => (value: T) => {
      if (mounted.current) set(value);
    };
    api.operator.system.sip().then(keep(setSip), () => {});
    api.operator.system.media().then(keep(setMedia), () => {});
    api.operator.system.pbx().then(keep(setPbx), () => {});
    api.operator.system.registrations().then(keep(setRegistrations), () => {});
    api.operator.system.trunkRegistrations().then(keep(setTrunkRegistrations), () => {});
    api.operator.system.calls().then(keep(setCalls), () => {});
    api.operator.system.bans().then(keep(setBans), () => {});
    for (const graph of GRAPHS) {
      api.operator.system.series(graph.series, hours).then(
        (range) => {
          if (mounted.current) setGraphs((all) => ({ ...all, [graph.series]: range }));
        },
        () => {},
      );
    }
  }, [hours]);

  useEffect(() => {
    load();
    const timer = window.setInterval(load, REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  /** Carry one action out, say what each node did, and read everything again so the row it acted on is gone.
   *
   *  An action that some node did not take is shown as an error even when another did, because "done" is
   *  not true of the node that could not be reached. */
  const act = (what: string, run: () => Promise<{ nodes: NodeResult[] }>) => async () => {
    try {
      const done = await run();
      const refused = done.nodes.some((node) =>
        ["failed", "node_unreachable", "not_configured"].includes(node.outcome),
      );
      toast(actionSummary(what, done.nodes), { error: refused });
      load();
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar
        title="System"
        note={pbx ? `siphon-pbx ${pbx.release}, schema ${pbx.schema_version}` : undefined}
        actions={
          <button className="btn" type="button" onClick={load}>
            <Icon name="undo" size={14} strokeWidth={1.8} />
            Read again
          </button>
        }
      />
      <div className="page">
        <div className="seg" style={{ maxWidth: 620, marginBottom: 16 }}>
          {SECTIONS.map((entry) => (
            <button
              key={entry.id}
              type="button"
              className={section === entry.id ? "on" : ""}
              onClick={() => setSection(entry.id)}
            >
              <Icon name={entry.icon} size={14} strokeWidth={1.7} />
              {entry.label}
            </button>
          ))}
        </div>

        {section === "overview" ? (
          <div className="stack">
            <div className="split">
              <SipPanel sip={sip} />
              <MediaPanel media={media} />
            </div>
            <PbxPanel pbx={pbx} />
            <div className="card panel stack">
              <div className="panel-head">
                <h2>Over time</h2>
                <div className="seg" style={{ width: 300, marginLeft: "auto" }}>
                  {WINDOWS.map((window) => (
                    <button
                      key={window.hours}
                      type="button"
                      className={hours === window.hours ? "on" : ""}
                      onClick={() => setHours(window.hours)}
                    >
                      {window.label}
                    </button>
                  ))}
                </div>
              </div>
              <div className="graphs">
                {GRAPHS.map((graph) => {
                  const reading = graphs[graph.series];
                  if (!reading) return null;
                  return (
                    <Reads
                      key={graph.series}
                      reading={reading}
                      notConfigured="No Prometheus is configured, so there are no rates to draw. Every number above is a gauge or a counter, and a counter is not a rate."
                    >
                      {(range) => (
                        <Line
                          points={range.points}
                          unit={range.unit}
                          label={
                            range.truncated ? `${graph.label} (shortened)` : graph.label
                          }
                        />
                      )}
                    </Reads>
                  );
                })}
              </div>
            </div>
          </div>
        ) : null}

        {section === "registrations" ? (
          <div className="stack">
            <div className="card panel stack">
              <div className="panel-head">
                <h2>Phones registered here</h2>
                <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
                  every node's siphon-sip, one row per contact, so a phone registered twice appears twice
                </span>
              </div>
              <ClusterReads
                reading={registrations ?? { configured: false, unavailable: null, value: null, nodes: [], unreachable: [] }}
                notConfigured="siphon-sip's admin API is not configured, so its registrations cannot be read."
              >
                {(bindings) =>
                  bindings.length === 0 ? (
                    <Empty title="No phone is registered">
                      No phone currently holds a binding with siphon-sip on the nodes that could be read.
                      Trunks that register out to a carrier are listed below.
                    </Empty>
                  ) : (
                    <div className="stack-tight">
                      {bindings.map((binding, index) => (
                        <div key={`${binding.node}-${binding.aor}-${index}`} className="list-row">
                          <Icon name="people" size={15} />
                          <span className="mono">{binding.aor}</span>
                          <NodeChip node={binding.node} />
                          {binding.transport ? <State tone="idle">{binding.transport}</State> : null}
                          {binding.nated ? <State tone="warn">behind NAT</State> : null}
                          {/* The contact is where siphon-sip will send the INVITE, and the source is where
                              the REGISTER came from. Showing both is the whole NAT diagnosis: a phone whose
                              contact names an address its REGISTER did not come from cannot be rung there. */}
                          <span className="faint mono">{binding.uri}</span>
                          <span className="faint mono">from {binding.source_addr ?? "an unknown source"}</span>
                          <span className="faint" style={{ marginLeft: "auto" }}>
                            {binding.expires_remaining > 0
                              ? `${binding.expires_remaining}s to refresh`
                              : "expiring"}
                          </span>
                          <button
                            className="btn small"
                            type="button"
                            onClick={() =>
                              setConfirming({
                                title: "Drop this registration?",
                                message: `Every contact of ${binding.aor} is removed from siphon-sip on node ${binding.node}, which holds it. Nothing is sent to the phone: it finds out at its next REGISTER, and until then calls to it will not be delivered.`,
                                confirm: "Drop it",
                                act: act(
                                  "the registration was dropped",
                                  () => api.operator.system.dropRegistration(binding.aor, binding.node),
                                ),
                              })
                            }
                          >
                            <Icon name="trash" size={13} strokeWidth={1.8} />
                            Drop
                          </button>
                        </div>
                      ))}
                    </div>
                  )
                }
              </ClusterReads>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>Trunks registered out</h2>
                <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
                  every organisation's trunks that register to a carrier, as each live node last reported them
                </span>
              </div>
              <Reads
                reading={trunkRegistrations ?? { configured: false, unavailable: null, value: null }}
                notConfigured={null}
              >
                {(rows) =>
                  rows.length === 0 ? (
                    <Empty title="No trunk is registering out">
                      No live node has reported an outbound registration. A trunk that registers to a carrier
                      appears here once the node that owns it has reported on it.
                    </Empty>
                  ) : (
                    <div className="stack-tight">
                      {rows.map((row) => (
                        <div key={`${row.trunk_id}-${row.node}`} className="list-row">
                          <Icon name="outbound" size={15} />
                          <b>{row.trunk_name}</b>
                          <span className="faint">{row.organisation}</span>
                          <State tone={trunkStateTone(row.state)}>{row.state}</State>
                          <span className="faint">
                            owner <NodeChip node={row.owner_node ?? "none"} />
                          </span>
                          {row.node !== row.owner_node ? (
                            <span className="faint">
                              reported by <NodeChip node={row.node} />
                            </span>
                          ) : null}
                          <span className="faint" style={{ marginLeft: "auto" }}>
                            {row.expires_at ? `expires ${until(row.expires_at)}` : "no expiry"}
                          </span>
                          <span className="faint">refreshed {ago(row.updated_at)}</span>
                          <span className="faint mono">
                            {row.status_code !== null ? `last response ${row.status_code}` : "no failure"}
                          </span>
                          <span className="faint mono">
                            {row.failure_count} {row.failure_count === 1 ? "failure" : "failures"}
                          </span>
                        </div>
                      ))}
                    </div>
                  )
                }
              </Reads>
            </div>
          </div>
        ) : null}

        {section === "calls" ? (
          <div className="card panel stack">
            <div className="panel-head">
              <h2>Calls siphon-sip is carrying</h2>
              <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
                every node's siphon-sip; ending a call goes to the node that carries it
              </span>
            </div>
            <ClusterReads
              reading={calls ?? { configured: false, unavailable: null, value: null, nodes: [], unreachable: [] }}
              notConfigured="siphon-sip's admin API is not configured, so its live calls cannot be read."
            >
              {(live) =>
                live.length === 0 ? (
                  <Empty title="No call is up">
                    Nothing is being carried right now on the nodes that could be read. Calls that have
                    finished are in the call log.
                  </Empty>
                ) : (
                  <div className="stack">
                    {live.map((call) => (
                      <div key={`${call.node}-${call.call_id}`} className="stack-tight">
                        <div className="list-row">
                          <State tone={callTone(call.state)}>{call.state}</State>
                          <NodeChip node={call.node} />
                          <span className="mono">{call.a_party ?? "caller unknown"}</span>
                          <Icon name="chevron" size={13} />
                          <span className="mono">{call.b_party ?? "not answered"}</span>
                          <span className="faint">
                            {call.talk_secs === null
                              ? `ringing ${call.ringing_secs}s`
                              : `talking ${call.talk_secs}s`}
                          </span>
                          <button
                            className="btn small"
                            type="button"
                            style={{ marginLeft: "auto" }}
                            onClick={() =>
                              setConfirming({
                                title: "End this call?",
                                message: `Node ${call.node}, which carries it, tears the call down at once, choosing BYE, CANCEL or a decline from its state. Whoever is on it will be cut off.`,
                                confirm: "End the call",
                                act: act("the call was ended", () =>
                                  api.operator.system.hangUp(call.call_id, call.node),
                                ),
                              })
                            }
                          >
                            <Icon name="hangup" size={13} strokeWidth={1.8} />
                            End
                          </button>
                        </div>
                        <div className="faint mono" style={{ fontSize: 11.5 }}>
                          {call.call_id}
                          {call.a_remote_addr ? ` from ${call.a_remote_addr}` : ""}
                          {call.a_transport ? ` over ${call.a_transport}` : ""}
                          {call.originated ? " — placed by this PBX" : ""}
                          {call.b_legs > 1 ? ` — ${call.b_legs} legs rung` : ""}
                        </div>
                        {call.branches.length > 0 ? (
                          <div className="branches">
                            {call.branches.map((branch, index) => (
                              <span key={index} className="chip">
                                <State tone={branchTone(branch.status)}>{branch.status}</State>
                                <span className="mono">{branch.target ?? "no target"}</span>
                                {/* Non-null only on a branch that failed: it is not a code that is
                                    missing, it is a branch that has not ended. */}
                                {branch.code !== null ? <b className="mono">{branch.code}</b> : null}
                                {branch.winner ? <span className="faint">took the call</span> : null}
                              </span>
                            ))}
                          </div>
                        ) : null}
                      </div>
                    ))}
                  </div>
                )
              }
            </ClusterReads>
          </div>
        ) : null}

        {section === "bans" ? (
          <div className="card panel stack">
            <div className="panel-head">
              <h2>Sources siphon-sip is blocking</h2>
              <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
                each node blocks what it saw fail; lifting a block lifts it on every node
              </span>
            </div>
            <ClusterReads
              reading={bans ?? { configured: false, unavailable: null, value: null, nodes: [], unreachable: [] }}
              notConfigured="siphon-sip's admin API is not configured, so its blocked sources cannot be read."
            >
              {(held) =>
                held.length === 0 ? (
                  <Empty title="Nothing is blocked">
                    No source has failed authentication often enough to be blocked on the nodes that could
                    be read. siphon-sip is watching: it says so for itself, and a siphon-sip with no ban
                    store at all reads as unavailable here rather than as an empty list.
                  </Empty>
                ) : (
                  <div className="stack-tight">
                    {bansByAddress(held).map((ban) => (
                      <div key={ban.ip} className="list-row">
                        <Icon name="shield" size={15} />
                        <span className="mono">{ban.ip}</span>
                        {ban.holders.map((holder) => (
                          <span key={holder.node} className="faint">
                            <NodeChip node={holder.node} /> {remaining(holder.expires_remaining)}
                          </span>
                        ))}
                        <button
                          className="btn small"
                          type="button"
                          style={{ marginLeft: "auto" }}
                          onClick={() =>
                            setConfirming({
                              title: "Let this address through again?",
                              message: `${ban.ip} can reach siphon-sip again at once, on every node. It was blocked for failing authentication repeatedly, so lift it only if you know whose it is.`,
                              confirm: "Lift the block",
                              act: act("the block was lifted", () =>
                                api.operator.system.unban(ban.ip),
                              ),
                            })
                          }
                        >
                          Lift
                        </button>
                      </div>
                    ))}
                  </div>
                )
              }
            </ClusterReads>
          </div>
        ) : null}

        {section === "logs" ? <Logs /> : null}
      </div>
      {confirming ? (
        <Confirm
          title={confirming.title}
          message={confirming.message}
          confirm={confirming.confirm}
          onConfirm={() => {
            void confirming.act();
          }}
          onClose={() => setConfirming(null)}
        />
      ) : null}
    </>
  );
}

/** The logs of every node: siphon-pbx's own and siphon-sip's, each merged across the cluster. */
function Logs() {
  // One level, one node and one live switch for both logs, because the two panes sit above one another and
  // reading a call means reading them together. siphon-sip retains info as well as its warnings, so without
  // the level a busy node's warnings sit under its ordinary lines.
  const [level, setLevel] = useState("");
  const [node, setNode] = useState("");
  const [live, setLive] = useState(false);
  const filters = { level, node };
  const pbxLog = useClusterLog<PbxLogDetail, PbxLog>((query) => api.operator.system.pbxLog(query), filters, live);
  const sipLog = useClusterLog<SipLogDetail, SipLog>((query) => api.operator.system.sipLog(query), filters, live);
  // The siphon-sip page's own note and capacity ride on every answer; the first one is enough to show them.
  const [sipNote, setSipNote] = useState<{ note: string; capacity: number } | null>(null);
  useEffect(() => {
    api.operator.system.sipLog({}).then(
      (page) => setSipNote({ note: page.note, capacity: page.capacity }),
      () => {},
    );
  }, []);
  // Offered every node either log knows of, so a node that did not answer can still be chosen and shown as
  // unreachable rather than vanishing from the list.
  const names = [...new Set([...nodeNames(pbxLog.view), ...nodeNames(sipLog.view), ...(node ? [node] : [])])].sort();
  return (
    <div className="stack">
      <div className="panel-head">
        <h2>Logs</h2>
        <div className="row" style={{ marginLeft: "auto", gap: 12, alignItems: "center" }}>
          {names.length > 1 || node ? (
            <label className="row" style={{ gap: 6, alignItems: "center", fontSize: 12.5 }}>
              <span className="muted">Node</span>
              <select value={node} onChange={(event) => setNode(event.target.value)}>
                <option value="">All nodes</option>
                {names.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
          ) : null}
          <label className="row" style={{ gap: 6, alignItems: "center", fontSize: 12.5 }}>
            <input type="checkbox" checked={live} onChange={(event) => setLive(event.target.checked)} />
            <span>Follow live</span>
          </label>
          <div className="seg" style={{ width: 260 }}>
            {[
              { value: "", label: "Everything" },
              { value: "warn", label: "Warnings" },
              { value: "error", label: "Errors" },
            ].map((choice) => (
              <button
                key={choice.value}
                type="button"
                className={level === choice.value ? "on" : ""}
                onClick={() => setLevel(choice.value)}
              >
                {choice.label}
              </button>
            ))}
          </div>
        </div>
      </div>
      <div className="card panel stack">
        <div className="panel-head">
          <h2>siphon-pbx</h2>
        </div>
        {pbxLog.view ? (
          <>
            <p className="muted" style={{ margin: 0, fontSize: 12.5 }}>
              The last {pbxLog.view.nodes[0]?.reading.value?.capacity ?? ""} lines each node's process
              logged, held in its memory. A restart empties it, and it holds whatever the process's own log
              level admits.
            </p>
            <LogNotices state={pbxLog} />
            <Log records={pbxLog.view.records} />
            <LoadOlder state={pbxLog} />
          </>
        ) : (
          <div className="loading">{pbxLog.failed ? "Could not read the log." : "Loading…"}</div>
        )}
      </div>
      <div className="card panel stack">
        <div className="panel-head">
          <h2>siphon-sip</h2>
        </div>
        {sipLog.view ? (
          <>
            {sipNote ? (
              <p className="muted" style={{ margin: 0, fontSize: 12.5 }}>
                {sipNote.note}
              </p>
            ) : null}
            <LogNotices state={sipLog} />
            {/* One line per node: **the level siphon-sip actually retained, not the one asked for.** An
                empty pane says nothing on its own; with this beside it, it says there is nothing at that
                level rather than that nothing happened. A node whose siphon-sip could not be read says so
                here, in its own words. */}
            {sipLog.view.nodes.map((entry) => (
              <span key={entry.node} className="faint" style={{ fontSize: 11.5 }}>
                <b className="mono">{entry.node}</b>:{" "}
                {entry.reading.configured
                  ? entry.reading.unavailable !== null
                    ? `siphon-sip could not be read (${entry.reading.unavailable}).`
                    : entry.reading.value
                      ? `keeping ${entry.reading.value.retained_level} and above${
                          sipNote ? `, up to ${sipNote.capacity} lines` : ""
                        }; holds ${entry.reading.value.retained.toLocaleString(intlTag())} now.${
                          entry.reading.value.streams > 0
                            ? ` ${entry.reading.value.streams} live tail${entry.reading.value.streams === 1 ? "" : "s"} attached.`
                            : ""
                        }`
                      : ""
                  : "siphon-sip's admin API is not configured, so its log cannot be read."}
              </span>
            ))}
            <Log records={sipLog.view.records} />
            <LoadOlder state={sipLog} />
          </>
        ) : (
          <div className="loading">{sipLog.failed ? "Could not read the log." : "Loading…"}</div>
        )}
      </div>
      <div className="card panel stack">
        <div className="panel-head">
          <h2>siphon-rtp</h2>
        </div>
        {/* Stated rather than shown as an empty pane. The media engine writes to stdout and serves no log
            over HTTP at all, so there is nothing to read and no setting that would change it. */}
        <div className="notice info">
          <Icon name="warning" />
          <span>
            The media engine has no log siphon-pbx can read. It writes to its own output and serves only
            metrics and health over HTTP, so its log is wherever the container's output goes. Reading it here
            would need a logging driver that ships it off the machine, which is an operator's decision and not
            something siphon-pbx arranges.
          </span>
        </div>
      </div>
    </div>
  );
}

/** What a log has to say about the nodes it covers: who did not answer, who restarted, who may have missed
 *  lines. A node that did not answer is named here, never left as a silent gap in the list. */
function LogNotices<Detail>({ state }: { state: ClusterLogState<Detail> }) {
  const view = state.view;
  if (!view) return null;
  const restarted = restartedNotice(view.restarted);
  const gaps = gapNotice(view.gaps);
  return (
    <>
      {view.unreachable.map((entry) => (
        <div key={entry.node} className="notice warn">
          <Icon name="warning" />
          <span>{unreachableNotice(entry)}</span>
        </div>
      ))}
      {restarted ? (
        <div className="notice info">
          <Icon name="warning" />
          <span>{restarted}</span>
        </div>
      ) : null}
      {gaps ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{gaps}</span>
        </div>
      ) : null}
      {state.failed ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>The latest read failed, so what is shown may be behind.</span>
        </div>
      ) : null}
    </>
  );
}

/** The button for the page before the oldest line held, when some node has more. */
function LoadOlder<Detail>({ state }: { state: ClusterLogState<Detail> }) {
  if (!state.view || state.view.older === null) return null;
  return (
    <button type="button" className="btn" disabled={state.loadingOlder} onClick={state.loadOlder}>
      {state.loadingOlder ? "Loading…" : "Load older lines"}
    </button>
  );
}

/** What siphon-sip says about itself. */
function SipPanel({ sip }: { sip: SipSystem | null }) {
  if (!sip) return <div className="card panel stack"><div className="loading">Loading…</div></div>;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>siphon-sip</h2>
        <Reads reading={sip.draining} notConfigured={null}>
          {(draining) => (
            <span style={{ marginLeft: "auto" }}>
              {draining ? <State tone="warn">draining</State> : <State tone="ok">taking calls</State>}
            </span>
          )}
        </Reads>
      </div>
      <Reads
        reading={sip.health}
        notConfigured="siphon-sip's admin API is not configured for this siphon-pbx, so nothing about siphon-sip can be read. Its state, its registrations, its live calls and its recent log all come from that API."
      >
        {(health) => (
          <Metrics>
            <Metric label="Uptime" value={uptime(health.uptime_seconds)} />
            <Metric
              label="Release"
              value={String(valueAt(sip.metrics.value, "version") ?? "—")}
              note="from siphon-sip itself"
            />
          </Metrics>
        )}
      </Reads>
      <Reads reading={sip.metrics} notConfigured={null}>
        {(metrics) =>
          metricsAreUninitialised(metrics) ? (
            // siphon-sip's degraded snapshot: it has no counter registry yet. Said as itself, because
            // every tile below would otherwise be an em dash with no explanation.
            <div className="notice info">
              <Icon name="clock" />
              <span>
                siphon-sip has not built its counters yet, so it is reporting only its version and its
                registration count. This clears itself once it has served some traffic.
              </span>
            </div>
          ) : (
            <>
              <Metrics>
                <Metric label="Dialogs" value={count(metricAt(metrics, "sip.dialogs_active"))} />
                <Metric label="B2BUA calls" value={count(metricAt(metrics, "sip.b2bua_calls_active"))} />
                <Metric
                  label="Transactions"
                  value={count(metricAt(metrics, "sip.transactions_active"))}
                />
                <Metric
                  label="Registrations"
                  value={count(metricAt(metrics, "registrations_active"))}
                />
              </Metrics>
              <dl className="review">
                <dt>Connections</dt>
                <dd>
                  <ByLabel value={valueAt(metrics, "sip.connections")} empty="none open" />
                </dd>
                <dt>Requests received</dt>
                <dd>
                  <ByLabel value={valueAt(metrics, "traffic.requests_in")} empty="none yet" />
                </dd>
                <dt>Blocked sources</dt>
                <dd className="mono">{count(metricAt(metrics, "security.banned_ips"))}</dd>
                <dt>Handshakes refused</dt>
                <dd className="mono">{count(metricAt(metrics, "security.handshake_failures"))}</dd>
              </dl>
            </>
          )
        }
      </Reads>
    </div>
  );
}

/** What the media engine says about itself, and the two things it cannot say. */
function MediaPanel({ media }: { media: MediaSystem | null }) {
  if (!media) return <div className="card panel stack"><div className="loading">Loading…</div></div>;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>siphon-rtp</h2>
        <Reads reading={media.state} notConfigured={null}>
          {(state) => (
            <span style={{ marginLeft: "auto" }}>
              {state.draining ? (
                <State tone="warn">draining</State>
              ) : state.ready ? (
                <State tone="ok">ready</State>
              ) : (
                <State tone="crit">not ready</State>
              )}
            </span>
          )}
        </Reads>
      </div>
      <Reads
        reading={media.state}
        notConfigured="The media engine's metrics address is not configured for this siphon-pbx, so nothing about the engine can be read."
      >
        {(state) => (
          <Metrics>
            {media.shown.map((series) => {
              const value = state.series[series.name];
              const absent = value === undefined;
              return (
                <Metric
                  key={series.name}
                  label={series.label}
                  value={
                    absent
                      ? "—"
                      : series.name.endsWith("_permille")
                        ? permille(value)
                        : count(value)
                  }
                  // An absent series is absent, not zero: the engine withholds its CPU gauge until it has
                  // a sample, deliberately, so that it never reports a misleading zero.
                  note={absent ? "the engine does not report this" : undefined}
                />
              );
            })}
          </Metrics>
        )}
      </Reads>
      {media.no_packet_counters ? (
        <div className="notice info">
          <Icon name="warning" />
          <span>
            The engine reports no packet counts and no media port usage. What it relayed for one call is in
            that call's own record, and there is no number here to show for the machine.
          </span>
        </div>
      ) : null}
    </div>
  );
}

/** What siphon-pbx says about itself, read from this process rather than over a socket. */
function PbxPanel({ pbx }: { pbx: PbxSystem | null }) {
  if (!pbx) return <div className="card panel stack"><div className="loading">Loading…</div></div>;
  const ended = pbx.live_calls.ended.filter(([, amount]) => amount > 0);
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>siphon-pbx</h2>
        <span style={{ marginLeft: "auto" }}>
          {!pbx.live_calls.configured ? (
            <State tone="idle">takes no calls</State>
          ) : pbx.live_calls.connected ? (
            <State tone="ok">connected to siphon-sip</State>
          ) : (
            <State tone="crit">siphon-sip not answering</State>
          )}
        </span>
      </div>
      <Metrics>
        <Metric label="Calls now" value={count(pbx.live_calls.in_progress)} />
        <Metric label="Calls taken" value={count(pbx.live_calls.started)} note="since this start" />
        <Metric
          label="Failed connects"
          value={count(pbx.live_calls.connect_failures)}
          note="to siphon-sip's control plane"
        />
      </Metrics>
      <Reads reading={pbx.database} notConfigured={null}>
        {(server) => (
          <div className="list-row">
            <Icon name="server" size={15} />
            <span className="metric-label">Database</span>
            <span className="mono" title="The server this process writes to, as it sees itself">
              {server.address ? `${server.address}:${server.port ?? ""}` : "local socket"}
            </span>
            {server.in_recovery ? (
              <State tone="crit">a standby: writes are refused</State>
            ) : (
              <State tone="ok">primary</State>
            )}
            <span className="faint" style={{ marginLeft: "auto" }}>
              {count(pbx.database_retries)} retried on a fresh connection since this start
            </span>
          </div>
        )}
      </Reads>
      <div className="split">
        <div className="stack-tight">
          <span className="metric-label">How calls ended</span>
          {ended.length === 0 ? (
            <span className="faint">No call has ended since this process started.</span>
          ) : (
            <span className="by-label">
              {ended.map(([outcome, amount]) => (
                <span key={outcome} className="chip">
                  {outcome.replace(/_/g, " ")}
                  <b className="mono">{count(amount)}</b>
                </span>
              ))}
            </span>
          )}
        </div>
        <Reads
          reading={pbx.instances}
          notConfigured={null}
        >
          {(instances) => (
            <div className="stack-tight">
              <span className="metric-label">Nodes</span>
              {instances.map((instance) => (
                <div key={instance.id} className="list-row">
                  <Icon name="server" size={15} />
                  <span className="mono">{instance.node_id}</span>
                  {instance.leader ? <span className="chip">leader</span> : null}
                  {instance.cluster_address ? (
                    <span className="mono faint" title="The address the other nodes reach it at">
                      {instance.cluster_address}
                    </span>
                  ) : null}
                  <span className="mono faint">{instance.release}</span>
                  <span className="faint">schema {instance.schema_version}</span>
                  <span className="faint" style={{ marginLeft: "auto" }}>
                    started {ago(instance.started_at)}
                  </span>
                </div>
              ))}
              {instances.length > 0 && !instances.some((instance) => instance.leader) ? (
                <span className="faint">
                  No node holds the leader lease yet, so recordings and captures past their window are
                  not being removed. A node takes it within a heartbeat of the last leader's lease running
                  out.
                </span>
              ) : null}
              {instances.length > 1 ? (
                <span className="faint">
                  More than one is running: an upgrade is in progress, or siphon-pbx runs as several
                  nodes on one database.
                </span>
              ) : null}
            </div>
          )}
        </Reads>
      </div>
      <Reads reading={pbx.counts} notConfigured={null}>
        {(counts) => (
          <dl className="review">
            <dt>Extensions</dt>
            <dd className="mono">{count(counts.extensions)}</dd>
            <dt>Flows</dt>
            <dd className="mono">
              {count(counts.flows_live)} live of {count(counts.flows)}
            </dd>
            <dt>Numbers</dt>
            <dd className="mono">{count(counts.flow_numbers)}</dd>
            <dt>Mailboxes</dt>
            <dd className="mono">{count(counts.mailboxes)}</dd>
            <dt>Sign-ins</dt>
            <dd className="mono">{count(counts.sessions)}</dd>
          </dl>
        )}
      </Reads>
    </div>
  );
}

/** A list of log lines, from either component's log: they are the same shape on purpose. */
function Log({ records }: { records: LogRecord[] }) {
  if (records.length === 0) {
    return <Empty title="Nothing logged">There is nothing in this log right now.</Empty>;
  }
  // Newest first, which is what a reader wants; both sources hand them over oldest first.
  const newest = [...records].reverse();
  return (
    <div className="log">
      {newest.map((record, index) => (
        <div key={index} className="log-line">
          <span className="faint mono">{logTime(record.timestamp_ms)}</span>
          <State tone={levelTone(record.level)}>{record.level}</State>
          <span className="chip mono">{record.node}</span>
          <span className="log-message">{record.message}</span>
          {record.call_id ? <span className="chip mono">{record.call_id}</span> : null}
          {(record.fields ?? []).map(([name, value], at) => (
            <span key={at} className="faint mono" style={{ fontSize: 11.5 }}>
              {name}={value}
            </span>
          ))}
          <span className="faint mono" style={{ fontSize: 11, marginLeft: "auto" }}>
            {record.target}
          </span>
        </div>
      ))}
    </div>
  );
}
