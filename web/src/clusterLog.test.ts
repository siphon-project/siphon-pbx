import { describe, expect, it } from "vitest";
import fixture from "./api/cluster-log.fixture.json";
import type { ClusterLog, LogRecord, PbxLogDetail } from "./api/types";
import {
  MAX_KEPT_LINES,
  followed,
  gapNotice,
  nodeNames,
  restartedNotice,
  startView,
  unreachableNotice,
  withOlder,
} from "./clusterLog";

// What the server really sent, written by the API's own test (`the_cluster_log_is_the_shape_the_web_app_reads`).
const sent = fixture as ClusterLog<PbxLogDetail>;

function at<T>(items: T[], index: number): T {
  const found = items[index];
  if (found === undefined) throw new Error(`no item at ${index}`);
  return found;
}

function line(node: string, seq: number, timestamp_ms: number): LogRecord {
  return { node, seq, timestamp_ms, level: "INFO", target: "t", message: `${node} ${seq}` };
}

function page(records: LogRecord[], extra: Partial<ClusterLog<PbxLogDetail>> = {}): ClusterLog<PbxLogDetail> {
  return { ...sent, records, unreachable: [], restarted: [], gaps: [], older: null, newest: "", ...extra };
}

describe("the cluster log the server sends", () => {
  it("labels every line with its node and orders them by time across nodes", () => {
    expect(sent.records.map((record) => `${record.node}: ${record.message}`)).toEqual([
      "node-a: a registered a phone",
      "node-b: b could not reach a carrier",
    ]);
  });

  it("names a member that did not answer, with the reason, rather than leaving a gap", () => {
    expect(sent.unreachable.map((entry) => entry.node)).toEqual(["node-c"]);
    expect(unreachableNotice(at(sent.unreachable, 0))).toMatch(/^Node node-c is unreachable, so its lines are not shown \(/);
    // The positive control: a page whose nodes all answered has nothing to say.
    expect(page([]).unreachable).toEqual([]);
  });

  it("offers the node filter every node, those that answered and those that did not", () => {
    expect(nodeNames(startView(sent))).toEqual(["node-a", "node-b", "node-c"]);
    expect(nodeNames(null)).toEqual([]);
  });

  it("hands out the cursor a follow read starts from, one position per node", () => {
    expect(startView(sent).newest).toBe("node-a:1759000000000:0,node-b:1759000050000:0");
  });
});

describe("following", () => {
  it("adds only the lines it has not got and keeps them in time order", () => {
    const first = startView(sent);
    const next = followed(
      first,
      page([at(sent.records, 1), line("node-a", 1, 1_759_000_000_150), line("node-b", 1, 1_759_000_000_300)], {
        newest: "node-a:1759000000000:1,node-b:1759000050000:1",
      }),
    );
    expect(next.records.map((record) => record.message)).toEqual([
      "a registered a phone",
      "node-a 1",
      "b could not reach a carrier",
      "node-b 1",
    ]);
    expect(next.newest).toBe("node-a:1759000000000:1,node-b:1759000050000:1");
  });

  it("keeps a node's old lines and its new ones after it restarts, though their numbers repeat", () => {
    const first = startView(sent);
    const next = followed(
      first,
      page([line("node-b", 0, 1_759_000_090_000)], { restarted: ["node-b"], newest: "node-b:1759000080000:0" }),
    );
    expect(next.records).toHaveLength(3);
    expect(next.restarted).toEqual(["node-b"]);
    expect(restartedNotice(next.restarted)).toContain("Node node-b has restarted");
    // The notice stays through a later quiet read.
    expect(followed(next, page([])).restarted).toEqual(["node-b"]);
    expect(restartedNotice([])).toBe("");
  });

  it("stops saying a node is down once it answers again", () => {
    const down = followed(startView(sent), page([], { unreachable: [{ node: "node-b", reason: "timed out" }] }));
    expect(down.unreachable.map((entry) => entry.node)).toEqual(["node-b"]);
    expect(followed(down, page([])).unreachable).toEqual([]);
  });

  it("says when a node logged more than one read holds", () => {
    const next = followed(startView(sent), page([], { gaps: ["node-a"] }));
    expect(gapNotice(next.gaps)).toContain("Node node-a logged more than one read holds");
    expect(gapNotice([])).toBe("");
  });

  it("holds a bounded number of lines however long it follows", () => {
    const many = Array.from({ length: MAX_KEPT_LINES + 10 }, (_, index) => line("node-a", index, 1_000 + index));
    const next = followed(startView(page([])), page(many));
    expect(next.records).toHaveLength(MAX_KEPT_LINES);
    expect(at(next.records, next.records.length - 1).seq).toBe(MAX_KEPT_LINES + 9);
  });
});

describe("paging back", () => {
  it("puts the older lines above and leaves the follow cursor alone", () => {
    const view = startView(sent);
    const next = withOlder(
      view,
      page([line("node-a", 0, 1_759_000_000_001)], { newest: null, older: "node-a:1759000000000:0" }),
    );
    expect(at(next.records, 0).message).toBe("node-a 0");
    expect(next.records).toHaveLength(3);
    expect(next.newest).toBe(view.newest);
    expect(next.older).toBe("node-a:1759000000000:0");
  });
});
