// The Overview's cluster panel: one row per node, the totals, and the things that must not be missed
// (a node that is down, a node that did not answer, a half-done upgrade).

import type { ClusterOverview } from "../api/types";
import { Icon } from "../components/Icon";
import {
  heartbeatAge,
  mediaState,
  mismatchSummary,
  nodeUptime,
  sipState,
  sipVersion,
  statusTone,
  statusWord,
  troubled,
} from "../clusterOverview";
import { count } from "../system";
import { State } from "./SystemParts";

export function ClusterPanel({ cluster }: { cluster: ClusterOverview }) {
  const problems = troubled(cluster);
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>{cluster.clustered ? "Nodes" : "This node"}</h2>
        <span className="faint" style={{ marginLeft: "auto", fontSize: 12.5 }}>
          read from {cluster.serving_node}
        </span>
      </div>
      {cluster.mismatch ? (
        <div className="notice warn" role="alert">
          <Icon name="warning" />
          <span>
            The nodes are not running the same build: {mismatchSummary(cluster)}. An upgrade is half done,
            or one node was left behind. Calls and trunks keep working, but a node on another schema may
            not understand what a newer one wrote.
          </span>
        </div>
      ) : null}
      {problems.map((node) => (
        <div key={node.node_id} className="notice crit" role="alert">
          <Icon name="warning" />
          <span>
            {node.status === "down"
              ? `${node.node_id} is down: its last heartbeat was ${heartbeatAge(node, cluster.read_at)}, and it has no running process. Its trunks are taken over by the others within a lease.`
              : `${node.node_id} is running but did not answer: ${node.reason ?? "no reason was given"}. Only what the database knows of it is shown.`}
          </span>
        </div>
      ))}
      <div className="stack-tight">
        {cluster.nodes.map((node) => {
          const sip = sipState(node.here);
          const media = mediaState(node.here);
          return (
            <div key={node.node_id} className="list-row" data-node={node.node_id}>
              <Icon name="server" size={15} />
              <span className="mono">{node.node_id}</span>
              <State tone={statusTone(node)}>{statusWord(node)}</State>
              {node.serving ? <span className="chip">answering</span> : null}
              {node.leader ? <span className="chip">leader</span> : null}
              <span className="mono faint">{node.release}</span>
              <span className="faint">schema {node.schema_version}</span>
              {node.cluster_address ? (
                <span className="mono faint" title="The address the other nodes reach it at">
                  {node.cluster_address}
                </span>
              ) : null}
              {sip ? (
                <span className="faint">
                  siphon-sip <span className="mono">{sipVersion(node.here)}</span>{" "}
                  <State tone={sip.tone}>{sip.word}</State>
                </span>
              ) : null}
              {media ? (
                <span className="faint">
                  siphon-rtp <State tone={media.tone}>{media.word}</State>
                </span>
              ) : null}
              <span className="faint">up {nodeUptime(node, cluster.read_at)}</span>
              <span className="faint">heartbeat {heartbeatAge(node, cluster.read_at)}</span>
              <span className="faint">
                {count(node.trunks_owned)} trunk{node.trunks_owned === 1 ? "" : "s"}
              </span>
              <span className="faint">
                {node.here ? `${count(node.here.calls.in_progress)} calls` : "calls unknown"}
              </span>
            </div>
          );
        })}
      </div>
      <div className="faint" style={{ fontSize: 12.5 }}>
        {cluster.totals.live + cluster.totals.unreachable} running, {cluster.totals.down} down.{" "}
        {count(cluster.totals.calls_in_progress)} calls in progress
        {cluster.totals.partial ? " on the nodes that answered (a floor, not the whole)" : ""}, and{" "}
        {count(cluster.totals.trunks_owned)} trunks held across the nodes.
        {" "}siphon-rtp does not report its release over its HTTP listener, so only its state is shown.
      </div>
    </div>
  );
}
