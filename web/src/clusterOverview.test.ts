// What the cluster panel and the header say, against JSON the server really sent.
//
// `api/cluster-overview.fixture.json` is written by the API's own test
// (`the_cluster_overview_is_the_shape_the_web_app_reads`), so this is held to what the Rust side emits and not
// to a shape written here to agree with it. It has four nodes: the one that answered, one on another release
// that answered, one that is live and did not, and one that went quiet.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "./api/cluster-overview.fixture.json";
import type { ClusterOverview, PbxSystem, Reading } from "./api/types";
import {
  headerNote,
  heartbeatAge,
  mediaState,
  mismatchSummary,
  nodeUptime,
  sipState,
  sipVersion,
  statusTone,
  statusWord,
  troubled,
} from "./clusterOverview";
import { ClusterPanel } from "./operator/ClusterPanel";

const reading = fixture as unknown as Reading<ClusterOverview>;
const cluster = reading.value as ClusterOverview;

function node(id: string) {
  const found = cluster.nodes.find((entry) => entry.node_id === id);
  if (!found) throw new Error(`the fixture has no ${id}`);
  return found;
}

/** The same cluster with every node on one build and answering, for the controls beside each warning. */
function healthy(): ClusterOverview {
  const answered = node("node-a");
  return {
    ...cluster,
    mismatch: null,
    nodes: [
      answered,
      { ...node("node-b"), release: "1.0.15" },
    ],
    totals: { ...cluster.totals, nodes: 2, live: 2, unreachable: 0, down: 0, partial: false },
  };
}

describe("the cluster overview the server sends", () => {
  it("has a row per node with the facts the page needs", () => {
    expect(cluster.nodes.map((entry) => [entry.node_id, entry.status])).toEqual([
      ["node-a", "live"],
      ["node-b", "live"],
      ["node-c", "unreachable"],
      ["node-d", "down"],
    ]);
    expect(node("node-a").serving).toBe(true);
    expect(node("node-b").here?.calls.in_progress).toBe(2);
    expect(node("node-c").here).toBeNull();
    expect(node("node-d").here).toBeNull();
  });
});

describe("the header", () => {
  it("names the mismatch and the node that answered, not one node's release as the cluster's", () => {
    const note = headerNote(reading, null) ?? "";
    expect(note).toContain("different builds");
    expect(note).toContain("releases 1.0.14 and 1.0.15");
    expect(note).toContain("answered by node-a");
    expect(note).not.toContain("siphon-pbx 1.0.15, schema");
  });

  it("states the cluster's one release when the nodes agree (the positive control)", () => {
    const note = headerNote({ ...reading, value: healthy() }, null) ?? "";
    expect(note).toContain("2 nodes on siphon-pbx 1.0.15, schema");
    expect(note).toContain("answered by node-a");
    expect(note).not.toContain("different builds");
  });

  it("reads as it always did for a single node, plus its own name", () => {
    const single: ClusterOverview = {
      ...healthy(),
      clustered: false,
      nodes: [node("node-a")],
    };
    expect(headerNote({ ...reading, value: single }, null)).toBe(
      `siphon-pbx 1.0.15, schema ${single.schema_version}, answered by node-a`,
    );
  });

  it("says it is one node only when the cluster could not be read", () => {
    const pbx = { release: "1.0.15", schema_version: 130 } as PbxSystem;
    const unreadable: Reading<ClusterOverview> = {
      configured: true,
      unavailable: "the node registry could not be read",
      value: null,
    };
    expect(headerNote(unreadable, pbx)).toBe("siphon-pbx 1.0.15, schema 130, this node only");
    expect(headerNote(null, null)).toBeUndefined();
  });

  it("summarises only the dimension that differs", () => {
    expect(mismatchSummary(cluster)).toBe("releases 1.0.14 and 1.0.15");
    expect(
      mismatchSummary({ ...cluster, mismatch: { releases: ["1.0.15"], schema_versions: [129, 130] } }),
    ).toBe("schemas 129 and 130");
    expect(mismatchSummary(healthy())).toBe("");
  });
});

describe("a node that is down or did not answer", () => {
  it("is drawn in a tone that is neither healthy nor the accent, with its own word", () => {
    expect([statusTone(node("node-a")), statusWord(node("node-a"))]).toEqual(["ok", "up"]);
    expect([statusTone(node("node-c")), statusWord(node("node-c"))]).toEqual(["warn", "not answering"]);
    expect([statusTone(node("node-d")), statusWord(node("node-d"))]).toEqual(["crit", "down"]);
  });

  it("is listed as a problem, down first, and a healthy cluster lists none", () => {
    expect(troubled(cluster).map((entry) => entry.node_id)).toEqual(["node-d", "node-c"]);
    expect(troubled(healthy())).toEqual([]);
  });

  it("has an uptime only while it runs, and a heartbeat age measured to the server's reading", () => {
    expect(nodeUptime(node("node-a"), cluster.read_at)).toBe("1h 0m");
    expect(nodeUptime(node("node-d"), cluster.read_at)).toBe("—");
    expect(heartbeatAge(node("node-a"), cluster.read_at)).toBe("5s ago");
    expect(heartbeatAge(node("node-d"), cluster.read_at)).toBe("10m 0s ago");
  });
});

describe("what a node says about its own siphon-sip and siphon-rtp", () => {
  it("reads the versions and the states a node reported", () => {
    expect(sipVersion(node("node-b").here)).toBe("1.23.3");
    expect(sipState(node("node-b").here)).toEqual({ word: "ready", tone: "ok" });
    expect(mediaState(node("node-b").here)).toEqual({ word: "ready", tone: "ok" });
  });

  it("says nothing about a node that did not report, rather than inventing a state", () => {
    expect(sipState(null)).toBeNull();
    expect(mediaState(null)).toBeNull();
    expect(sipVersion(null)).toBe("—");
  });

  it("shows a draining siphon-sip and a siphon-rtp that is down", () => {
    const here = JSON.parse(JSON.stringify(node("node-b").here));
    here.sip.draining.value = true;
    here.media.value.alive = false;
    expect(sipState(here)).toEqual({ word: "draining", tone: "warn" });
    expect(mediaState(here)).toEqual({ word: "down", tone: "crit" });
    here.sip.health = { configured: true, unavailable: "refused its token", value: null };
    expect(sipState(here)).toEqual({ word: "not answering", tone: "crit" });
  });

  it("does not turn a component nobody configured into a fault", () => {
    const here = JSON.parse(JSON.stringify(node("node-b").here));
    here.media = { configured: false, unavailable: null, value: null };
    expect(mediaState(here)).toEqual({ word: "not configured", tone: "idle" });
  });
});

describe("the panel", () => {
  const markup = renderToStaticMarkup(createElement(ClusterPanel, { cluster }));

  it("shows the mismatch banner, and no banner for matching nodes", () => {
    expect(markup).toContain("not running the same build");
    expect(markup).toContain("releases 1.0.14 and 1.0.15");
    const matching = renderToStaticMarkup(createElement(ClusterPanel, { cluster: healthy() }));
    expect(matching).not.toContain("not running the same build");
    expect(matching).not.toContain("notice crit");
  });

  it("names a down node and an unreachable one, loudly, with the reason", () => {
    expect(markup).toContain("node-d is down");
    expect(markup).toContain("node-c is running but did not answer");
    expect(markup).toContain("connection refused");
    expect(markup).toContain("notice crit");
  });

  it("has a row for each node, saying which answered and which leads", () => {
    for (const id of ["node-a", "node-b", "node-c", "node-d"]) {
      expect(markup).toContain(`data-node="${id}"`);
    }
    expect(markup).toContain("answering");
    expect(markup).toContain("calls unknown");
  });

  it("says the total is a floor while a live node is silent", () => {
    expect(markup).toContain("a floor, not the whole");
    const whole = renderToStaticMarkup(createElement(ClusterPanel, { cluster: healthy() }));
    expect(whole).not.toContain("a floor, not the whole");
  });
});
