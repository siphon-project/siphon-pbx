// The flow editor: a palette, the canvas, the inspector, and the simulator underneath.
//
// The document in `flow` is the one source of truth; React Flow draws it and reports changes back
// into it. Every change saves as a draft after a moment, with the revision it started from, so two
// tabs cannot overwrite each other silently. Publishing validates against the directory as it is
// now and makes the new version live.

import {
  Background,
  BackgroundVariant,
  type Connection,
  type Edge as FlowEdge,
  type Node as RfNode,
  type NodeChange,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
} from "@xyflow/react";
import { type DragEvent, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ApiError, api } from "../api/client";
import type { FlowRecord, FlowVersion, Issue, Simulation, Validation } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { useDirectory } from "../directory";
import { CATALOGUE, FAMILY_NAMES, type Family, newBlock } from "../flow/catalogue";
import { type BlockType, type Flow, type FlowNode, newNodeId, ports } from "../flow/model";
import { ago } from "../format";
import { makeOverride } from "../overrides";
import { Link, navigate } from "../router";
import { BlockForm } from "./BlockForm";
import { BlockNode, type BlockNodeData } from "./BlockNode";
import { tidy } from "./layout";
import { SimulationPanel } from "./SimulationPanel";
import { nodeSummary } from "./summary";

const AUTOSAVE_MS = 900;
/// Matches .block-node in editor.css.
const BLOCK_WIDTH = 156;
const nodeTypes = { block: BlockNode };

export function FlowEditor({ id }: { id: string }) {
  return (
    <ReactFlowProvider>
      <Editor id={id} />
    </ReactFlowProvider>
  );
}

type Tab = "block" | "flow" | "history";

function Editor({ id }: { id: string }) {
  const directory = useDirectory();
  const { screenToFlowPosition, zoomIn, zoomOut, fitView } = useReactFlow();

  const [record, setRecord] = useState<FlowRecord | null>(null);
  const [flow, setFlow] = useState<Flow | null>(null);
  const [revision, setRevision] = useState(0);
  const [validation, setValidation] = useState<Validation>({ issues: [] });
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savedAt, setSavedAt] = useState<string | null>(null);
  const [conflict, setConflict] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [tab, setTab] = useState<Tab>("block");
  const [simulating, setSimulating] = useState(false);
  const [simulation, setSimulation] = useState<Simulation | null>(null);
  const [versions, setVersions] = useState<FlowVersion[] | null>(null);
  const [filter, setFilter] = useState("");
  const [deleting, setDeleting] = useState(false);
  const undo = useRef<Flow[]>([]);
  const redo = useRef<Flow[]>([]);
  // Undo and redo live in refs; this counter only makes the toolbar re-read how deep they are.
  const [, setHistoryTick] = useState(0);
  // The flow as last drawn. Work that finishes after an await, such as adding an override block once
  // its override exists, builds on this: the flow its callback closed over may be older by then.
  const drawn = useRef<Flow | null>(null);
  useLayoutEffect(() => {
    drawn.current = flow;
  }, [flow]);
  // Set while an override block waits for its override, so a double click makes one, not two.
  const makingOverride = useRef(false);

  useEffect(() => {
    api.flows.get(id).then(
      (loaded) => {
        setRecord(loaded);
        setFlow(loaded.draft);
        setRevision(loaded.revision);
        setValidation(loaded.validation);
        setSavedAt(loaded.updated_at);
      },
      (error) => {
        toastError(error);
        navigate("/flows");
      },
    );
  }, [id]);

  const save = useCallback(
    async (document: Flow) => {
      setSaving(true);
      try {
        const saved = await api.flows.saveDraft(id, revision, document);
        setRevision(saved.revision);
        setValidation(saved.validation);
        setRecord(saved);
        setSavedAt(saved.updated_at);
        setDirty(false);
      } catch (error) {
        if (error instanceof ApiError && error.status === 409) setConflict(true);
        else toastError(error);
      } finally {
        setSaving(false);
      }
    },
    [id, revision],
  );

  useEffect(() => {
    if (!dirty || !flow || conflict) return;
    const timer = window.setTimeout(() => void save(flow), AUTOSAVE_MS);
    return () => window.clearTimeout(timer);
  }, [dirty, flow, conflict, save]);

  const change = useCallback(
    (next: Flow, options: { remember?: boolean } = {}) => {
      setFlow((current) => {
        if (current && options.remember !== false) {
          undo.current = [...undo.current.slice(-49), current];
          redo.current = [];
          setHistoryTick((tick) => tick + 1);
        }
        return next;
      });
      setDirty(true);
      setSimulation(null);
    },
    [],
  );

  const stepBack = useCallback(() => {
    const previous = undo.current.pop();
    if (!previous || !flow) return;
    redo.current = [...redo.current, flow];
    setFlow(previous);
    setDirty(true);
    setSimulation(null);
    setHistoryTick((tick) => tick + 1);
  }, [flow]);

  const stepForward = useCallback(() => {
    const next = redo.current.pop();
    if (!next || !flow) return;
    undo.current = [...undo.current, flow];
    setFlow(next);
    setDirty(true);
    setSimulation(null);
    setHistoryTick((tick) => tick + 1);
  }, [flow]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey)) return;
      const key = event.key.toLowerCase();
      if (key === "z" && !event.shiftKey) {
        event.preventDefault();
        stepBack();
      } else if ((key === "z" && event.shiftKey) || key === "y") {
        event.preventDefault();
        stepForward();
      } else if (key === "s") {
        event.preventDefault();
        if (flow) void save(flow);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [stepBack, stepForward, save, flow]);

  const issuesByNode = useMemo(() => {
    const map = new Map<string, Issue[]>();
    for (const issue of validation.issues) {
      if (!issue.node) continue;
      map.set(issue.node, [...(map.get(issue.node) ?? []), issue]);
    }
    return map;
  }, [validation]);

  const path = useMemo(() => {
    if (!simulation) return { steps: new Map<string, number>(), edges: new Set<string>(), ports: new Map<string, string[]>() };
    const stepOf = new Map<string, number>();
    const takenPorts = new Map<string, string[]>();
    const edges = new Set<string>();
    let index = 0;
    let last: string | null = null;
    for (const entry of simulation.trace) {
      if (entry.step === "entered" && entry.node) {
        index += 1;
        if (!stepOf.has(entry.node)) stepOf.set(entry.node, index);
        last = entry.node;
      } else if (entry.step === "left" && last) {
        takenPorts.set(last, [...(takenPorts.get(last) ?? []), entry.port]);
        edges.add(`${last}:${entry.port}`);
      }
    }
    return { steps: stepOf, edges, ports: takenPorts };
  }, [simulation]);

  const rfNodes: RfNode<BlockNodeData>[] = useMemo(() => {
    if (!flow) return [];
    return flow.nodes.map((node) => ({
      id: node.id,
      type: "block",
      position: node.position,
      // The card's own width, so the minimap can draw a block before it has been measured.
      width: BLOCK_WIDTH,
      selected: node.id === selected,
      data: {
        node,
        summary: nodeSummary(node, directory),
        issues: issuesByNode.get(node.id) ?? [],
        step: path.steps.get(node.id),
        takenPorts: path.ports.get(node.id) ?? [],
        connected: flow.edges.filter((edge) => edge.from === node.id).map((edge) => edge.port),
      },
    }));
  }, [flow, directory, issuesByNode, selected, path]);

  const rfEdges: FlowEdge[] = useMemo(() => {
    if (!flow) return [];
    return flow.edges.map((edge) => {
      const key = `${edge.from}:${edge.port}`;
      return {
        id: key,
        source: edge.from,
        sourceHandle: edge.port,
        target: edge.to,
        className: path.edges.has(key) ? "cable taken" : "cable",
      };
    });
  }, [flow, path]);

  const onNodesChange = useCallback(
    (changes: NodeChange<RfNode<BlockNodeData>>[]) => {
      if (!flow) return;
      let moved = false;
      let next = flow;
      for (const item of changes) {
        if (item.type === "position" && item.position) {
          moved = true;
          const position = item.position;
          next = { ...next, nodes: next.nodes.map((node) => (node.id === item.id ? { ...node, position } : node)) };
        } else if (item.type === "select" && item.selected) {
          setSelected(item.id);
          setTab("block");
        } else if (item.type === "remove") {
          next = removeNode(next, item.id);
          if (selected === item.id) setSelected(null);
          moved = true;
        }
      }
      if (moved) change(next, { remember: false });
    },
    [flow, change, selected],
  );

  const onConnect = useCallback(
    (connection: Connection) => {
      if (!flow || !connection.source || !connection.target || !connection.sourceHandle) return;
      const others = flow.edges.filter(
        (edge) => !(edge.from === connection.source && edge.port === connection.sourceHandle),
      );
      change({
        ...flow,
        edges: [...others, { from: connection.source, port: connection.sourceHandle, to: connection.target }],
      });
    },
    [flow, change],
  );

  const onEdgesDelete = useCallback(
    (removed: FlowEdge[]) => {
      if (!flow) return;
      const gone = new Set(removed.map((edge) => edge.id));
      change({ ...flow, edges: flow.edges.filter((edge) => !gone.has(`${edge.from}:${edge.port}`)) });
    },
    [flow, change],
  );

  const addBlock = useCallback(
    async (type: BlockType, at?: { x: number; y: number }) => {
      if (!flow) return;
      // An override block makes its own override first; if that fails, no block is added without one.
      let toggle: string | undefined;
      if (type === "override") {
        if (makingOverride.current) return;
        makingOverride.current = true;
        try {
          toggle = (await makeOverride(directory.toggles)).id;
        } catch (error) {
          toastError(error);
          return;
        } finally {
          makingOverride.current = false;
        }
      }
      const current = drawn.current ?? flow;
      const block = newBlock(type, {
        schedule: directory.schedules[0]?.id,
        toggle,
        prompt: directory.prompts[0]?.id,
        extension: directory.extensions[0]?.number,
        queue: directory.queues[0]?.id,
        mailbox: directory.mailboxes[0]?.id,
      });
      const node: FlowNode = { id: newNodeId(current, type), position: at ?? { x: 160, y: 160 }, block };
      change({ ...current, nodes: [...current.nodes, node] });
      setSelected(node.id);
      setTab("block");
    },
    [flow, directory, change],
  );

  const onDrop = useCallback(
    (event: DragEvent) => {
      event.preventDefault();
      const type = event.dataTransfer.getData("application/siphon-pbx-block") as BlockType;
      if (!type) return;
      void addBlock(type, screenToFlowPosition({ x: event.clientX - 78, y: event.clientY - 30 }));
    },
    [addBlock, screenToFlowPosition],
  );

  const publish = async () => {
    if (!flow) return;
    if (dirty) await save(flow);
    try {
      const outcome = await api.flows.publish(id, dirty ? revision + 1 : revision);
      if (outcome.result === "published") {
        toast(`Version ${outcome.version} is live`);
        const [loaded, list] = await Promise.all([api.flows.get(id), api.flows.versions(id)]);
        setRecord(loaded);
        setRevision(loaded.revision);
        setValidation(loaded.validation);
        setVersions(list);
      } else {
        setValidation(outcome.validation);
        setTab("flow");
        toast("The flow has errors, so nothing was published", { error: true });
      }
    } catch (error) {
      toastError(error);
    }
  };

  const makeLive = async (version: number) => {
    try {
      const outcome = await api.flows.makeLive(id, version);
      if (outcome.result === "live") {
        toast(`Version ${version} is live`);
        const [loaded, list] = await Promise.all([api.flows.get(id), api.flows.versions(id)]);
        setRecord(loaded);
        setVersions(list);
      } else {
        setValidation(outcome.validation);
        setTab("flow");
        toast("That version no longer validates, so it was not made live", { error: true });
      }
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.flows.remove(id);
      toast("Flow deleted");
      navigate("/flows");
    } catch (error) {
      toastError(error);
    }
  };

  useEffect(() => {
    if (tab === "history" && versions === null) api.flows.versions(id).then(setVersions, toastError);
  }, [tab, versions, id]);

  if (!flow || !record) return <div className="loading">Loading…</div>;

  const errors = validation.issues.filter((issue) => issue.severity === "error");
  const warnings = validation.issues.filter((issue) => issue.severity === "warning");
  const selectedNode = flow.nodes.find((node) => node.id === selected) ?? null;
  const groups = new Map<Family, typeof CATALOGUE>();
  for (const entry of CATALOGUE) {
    if (filter && !entry.name.toLowerCase().includes(filter.toLowerCase())) continue;
    groups.set(entry.family, [...(groups.get(entry.family) ?? []), entry]);
  }

  return (
    <div className={simulating ? "editor simulating" : "editor"}>
      <header className="editor-head">
        <Link to="/flows" className="ghost" title="Back to flows">
          <Icon name="back" />
        </Link>
        <div className="editor-title">
          <input
            className="flow-name"
            value={flow.name}
            aria-label="Flow name"
            onChange={(event) => change({ ...flow, name: event.target.value })}
          />
          <span className="faint" style={{ fontSize: 12 }}>
            {record.numbers.length ? <span className="mono">{record.numbers.join(", ")}</span> : "no number live"}
          </span>
        </div>
        {record.live_version === null ? (
          <span className="pill idle">never published</span>
        ) : record.draft_changed || dirty ? (
          <span className="pill warn">draft ahead of v{record.live_version}</span>
        ) : (
          <span className="pill ok">
            <span className="dot" style={{ background: "var(--ok)" }} />v{record.live_version} live
          </span>
        )}
        <span className="faint" style={{ fontSize: 12 }}>
          {saving ? "saving…" : dirty ? "unsaved" : savedAt ? `saved ${ago(savedAt)}` : ""}
        </span>
        <div className="editor-actions">
          <button className={simulating ? "btn active" : "btn"} type="button" onClick={() => setSimulating(!simulating)}>
            <Icon name="play" size={12} />
            Simulate
          </button>
          <button className="btn primary" type="button" onClick={() => void publish()} disabled={errors.length > 0}>
            Publish
          </button>
        </div>
      </header>

      {conflict ? (
        <div className="notice crit editor-banner">
          <Icon name="warning" />
          <span>
            This flow was saved somewhere else while you were editing. Reload it to continue; your unsaved changes here
            will be lost.{" "}
            <button className="link" type="button" onClick={() => window.location.reload()}>
              Reload
            </button>
          </span>
        </div>
      ) : null}

      <aside className="palette">
        <div className="palette-search">
          <span className="faint">
            <Icon name="search" size={14} />
          </span>
          <input className="input" placeholder="Search blocks" value={filter} onChange={(event) => setFilter(event.target.value)} />
        </div>
        <div className="palette-list">
          {[...groups.entries()].map(([family, entries]) => (
            <div key={family}>
              <div className="palette-group">{FAMILY_NAMES[family]}</div>
              {entries.map((entry) => (
                <button
                  key={entry.type}
                  type="button"
                  className="palette-item"
                  title={entry.description}
                  draggable
                  onDragStart={(event) => event.dataTransfer.setData("application/siphon-pbx-block", entry.type)}
                  onClick={() => void addBlock(entry.type)}
                >
                  <span className={`tile t-${entry.family}`}>
                    <Icon name={entry.icon} size={14} />
                  </span>
                  {entry.name}
                </button>
              ))}
            </div>
          ))}
        </div>
      </aside>

      <div className="canvas" onDrop={onDrop} onDragOver={(event) => event.preventDefault()}>
        <ReactFlow
          nodes={rfNodes}
          edges={rfEdges}
          nodeTypes={nodeTypes}
          onNodesChange={onNodesChange}
          onEdgesDelete={onEdgesDelete}
          onConnect={onConnect}
          onNodeClick={(_, node) => {
            setSelected(node.id);
            setTab("block");
          }}
          onPaneClick={() => setSelected(null)}
          onNodeDragStop={() => flow && change(flow, { remember: false })}
          fitView
          fitViewOptions={{ padding: 0.25, maxZoom: 1 }}
          minZoom={0.3}
          maxZoom={1.6}
          proOptions={{ hideAttribution: true }}
          deleteKeyCode={["Backspace", "Delete"]}
        >
          <Background variant={BackgroundVariant.Dots} gap={20} size={1.1} color="rgba(15,23,42,.18)" />
        </ReactFlow>

        <div className="float canvas-tools">
          <button className="ghost" type="button" title="Undo" onClick={stepBack} disabled={undo.current.length === 0}>
            <Icon name="undo" size={15} />
          </button>
          <button className="ghost" type="button" title="Redo" onClick={stepForward} disabled={redo.current.length === 0}>
            <Icon name="redo" size={15} />
          </button>
          <span className="tool-divider" />
          <button className="ghost wide" type="button" title="Lay the blocks out" onClick={() => change(tidy(flow))}>
            <Icon name="tidy" size={15} />
            Tidy up
          </button>
          <span className="tool-divider" />
          <span className={errors.length ? "tool-status crit" : "tool-status ok"}>
            <span className="dot" style={{ background: errors.length ? "var(--crit)" : "var(--ok)" }} />
            {errors.length
              ? `${errors.length} ${errors.length === 1 ? "error" : "errors"}`
              : `valid · ${flow.nodes.length} blocks`}
            {warnings.length ? <span className="faint"> · {warnings.length} to look at</span> : null}
          </span>
        </div>

        <div className="float canvas-zoom">
          <button className="ghost" type="button" title="Zoom in" onClick={() => zoomIn()}>
            <Icon name="plus" size={14} />
          </button>
          <button className="ghost" type="button" title="Zoom out" onClick={() => zoomOut()}>
            <Icon name="minus" size={14} />
          </button>
          <button className="ghost" type="button" title="Fit the flow" onClick={() => fitView({ padding: 0.25, maxZoom: 1 })}>
            <Icon name="fit" size={14} />
          </button>
        </div>
      </div>

      <aside className="inspector">
        <div className="inspector-tabs">
          {(["block", "flow", "history"] as Tab[]).map((name) => (
            <button key={name} type="button" className={tab === name ? "on" : ""} onClick={() => setTab(name)}>
              {name === "block" ? "Block" : name === "flow" ? "Flow" : "History"}
              {name === "flow" && errors.length ? <span className="tab-count">{errors.length}</span> : null}
            </button>
          ))}
        </div>
        <div className="inspector-body">
          {tab === "block" ? (
            selectedNode ? (
              <BlockForm
                node={selectedNode}
                flow={flow}
                directory={directory}
                onChange={(updated) => {
                  // The inspector can change a block after an await (making a new override for it).
                  const current = drawn.current ?? flow;
                  change({ ...current, nodes: current.nodes.map((node) => (node.id === updated.id ? updated : node)) });
                }}
              />
            ) : (
              <div className="hint">Pick a block on the canvas, or add one from the left.</div>
            )
          ) : null}

          {tab === "flow" ? (
            <div className="stack">
              <div className="stack-tight">
                <span className="section-title">What the validator says</span>
                {validation.issues.length === 0 ? (
                  <div className="notice ok">
                    <Icon name="check" />
                    <span>Everything checks out. This flow can be published.</span>
                  </div>
                ) : (
                  validation.issues.map((issue, index) => (
                    <button
                      key={index}
                      type="button"
                      className={issue.severity === "error" ? "notice crit issue" : "notice warn issue"}
                      onClick={() => {
                        if (issue.node) {
                          setSelected(issue.node);
                          setTab("block");
                        }
                      }}
                    >
                      <Icon name="warning" />
                      <span>
                        {issue.message}
                        {issue.node ? <span className="faint mono"> · {issue.node}</span> : null}
                      </span>
                    </button>
                  ))
                )}
              </div>
              <div className="stack-tight">
                <span className="section-title">This flow</span>
                <dl className="review">
                  <dt>Blocks</dt>
                  <dd>{flow.nodes.length}</dd>
                  <dt>Cables</dt>
                  <dd>
                    {flow.edges.length} of {flow.nodes.reduce((total, node) => total + ports(node.block).length, 0)} ports
                  </dd>
                  <dt>Live version</dt>
                  <dd>{record.live_version === null ? "none yet" : `v${record.live_version}`}</dd>
                  <dt>Numbers</dt>
                  <dd className="mono">{record.numbers.length ? record.numbers.join(", ") : "none live"}</dd>
                </dl>
              </div>
              <div className="panel-foot">
                <button className="btn danger" type="button" onClick={() => setDeleting(true)}>
                  Delete flow
                </button>
              </div>
            </div>
          ) : null}

          {tab === "history" ? (
            <div className="stack-tight">
              {versions === null ? (
                <span className="faint">Loading…</span>
              ) : versions.length === 0 ? (
                <span className="hint">Nothing published yet. Publishing keeps every version, so you can always go back.</span>
              ) : (
                versions.map((version) => (
                  <div key={version.version} className={version.live ? "version live" : "version"}>
                    <span className="row" style={{ gap: 8 }}>
                      <span className="mono" style={{ fontWeight: 600 }}>
                        v{version.version}
                      </span>
                      {version.live ? <span className="pill ok">live</span> : null}
                    </span>
                    <span className="faint" style={{ fontSize: 12 }}>
                      {ago(version.published_at)}
                      {version.published_by ? ` · ${version.published_by}` : ""}
                    </span>
                    <span className="mono faint" style={{ fontSize: 11.5 }}>
                      {version.numbers.join(", ")}
                    </span>
                    {version.live ? null : (
                      <button className="btn small" type="button" onClick={() => void makeLive(version.version)}>
                        Make live
                      </button>
                    )}
                  </div>
                ))
              )}
            </div>
          ) : null}
        </div>
      </aside>

      {simulating ? (
        <SimulationPanel
          flow={flow}
          flowId={id}
          directory={directory}
          result={simulation}
          onResult={setSimulation}
          onSelectNode={(node) => {
            setSelected(node);
            setTab("block");
          }}
          onClose={() => {
            setSimulating(false);
            setSimulation(null);
          }}
        />
      ) : null}

      {deleting ? (
        <Confirm
          title={`Delete “${flow.name}”?`}
          message="Every version goes with it, and its numbers stop leading anywhere."
          confirm="Delete"
          onConfirm={() => void remove()}
          onClose={() => setDeleting(false)}
        />
      ) : null}
    </div>
  );
}

function removeNode(flow: Flow, id: string): Flow {
  return {
    ...flow,
    nodes: flow.nodes.filter((node) => node.id !== id),
    edges: flow.edges.filter((edge) => edge.from !== id && edge.to !== id),
  };
}
