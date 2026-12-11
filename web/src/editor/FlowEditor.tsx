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
  type EdgeChange,
  type FinalConnectionState,
  type Node as RfNode,
  type NodeChange,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
} from "@xyflow/react";
import {
  type DragEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { ApiError, api } from "../api/client";
import type { FlowRecord, FlowVersion, Issue, Simulation, Validation } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { usePageTitle } from "../components/Page";
import { type Account, AccountMenu } from "../components/SignedIn";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { newBlock } from "../flow/catalogue";
import { type BlockType, claimed, type Flow, type Position, ports } from "../flow/model";
import { ago } from "../format";
import { makeOverride } from "../overrides";
import { currentAccess, holds } from "../sections";
import { Link, navigate } from "../router";
import { createAutosave, leave, warnWhileUnsaved } from "./autosave";
import { BlockForm } from "./BlockForm";
import { CopilotPanel } from "./CopilotPanel";
import { EditorNotices } from "./EditorNotices";
import { type InspectorTab, inspectorTabs } from "./inspectorTabs";
import { BlockList, BlockPicker, hasEntry, mayAdd } from "./BlockList";
import { BlockNode, type BlockNodeData } from "./BlockNode";
import { type CableEnd, looseCable, placeBlock, replaceBlock, wire } from "./cables";
import { canvasEdges, canvasNodes, INPUT_JACK_TOP, rememberSizes, type Size } from "./canvas";
import { pickResource } from "./drawer";
import { tidy } from "./layout";
import { afterBlockChanges, afterCableChanges, type CanvasSelection, NOTHING_SELECTED } from "./selection";
import { pathThrough } from "./simulationPath";
import { endSessionSavingFirst } from "./signOut";
import { SimulationPanel } from "./SimulationPanel";

const nodeTypes = { block: BlockNode };

/// `account` is null and `banner` is set while an operator is acting as the organisation: they have no
/// account here, and the banner carries the way out that the account menu would otherwise hold.
export function FlowEditor({
  id,
  account,
  banner,
}: {
  id: string;
  account: Account | null;
  banner?: ReactNode;
}) {
  return (
    <ReactFlowProvider>
      <Editor id={id} account={account} banner={banner} />
    </ReactFlowProvider>
  );
}

type Tab = InspectorTab;

/** A cable let go of over empty canvas, waiting for the block picked to plug into. */
interface DroppedCable {
  from: CableEnd;
  /** Where the picked block goes on the canvas: with its input jack where the cable was let go of. */
  position: Position;
  /** Where the cable was let go of within the canvas element, and the element's size, for the picker. */
  at: { x: number; y: number };
  within: { width: number; height: number };
}

function Editor({ id, account, banner }: { id: string; account: Account | null; banner?: ReactNode }) {
  const directory = useDirectory();
  const { screenToFlowPosition, zoomIn, zoomOut, fitView } = useReactFlow();

  const [record, setRecord] = useState<FlowRecord | null>(null);
  const [flow, setFlow] = useState<Flow | null>(null);
  const [validation, setValidation] = useState<Validation>({ issues: [] });
  const [savedAt, setSavedAt] = useState<string | null>(null);
  const [autosave] = useState(() =>
    createAutosave<Flow, FlowRecord>({
      save: (revision, document) => api.flows.saveDraft(id, revision, document),
      revisionOf: (saved) => saved.revision,
      isConflict: (error) => error instanceof ApiError && error.status === 409,
      onSaved: (saved) => {
        setValidation(saved.validation);
        setRecord(saved);
        setSavedAt(saved.updated_at);
      },
      onError: toastError,
    }),
  );
  const { unsaved, saving, conflict } = useSyncExternalStore(autosave.subscribe, autosave.status);
  // Where Back was going when the change could not be saved first.
  const [leavingUnsaved, setLeavingUnsaved] = useState<string | null>(null);
  const [selection, setSelection] = useState<CanvasSelection>(NOTHING_SELECTED);
  const selected = selection.block;
  // Picking a block from anywhere but the canvas, or clicking empty canvas, lets go of any cable too.
  const setSelected = useCallback((block: string | null) => setSelection({ block, cable: null }), []);
  const [tab, setTab] = useState<Tab>("block");
  // Whether the copilot can draft, as the server says: the tab is shown only where it can.
  const [copilotAvailable, setCopilotAvailable] = useState<boolean | null>(null);
  useEffect(() => {
    api.flows.copilot().then(
      (availability) => setCopilotAvailable(availability.available),
      () => setCopilotAvailable(false),
    );
  }, []);
  const [simulating, setSimulating] = useState(false);
  const [simulation, setSimulation] = useState<Simulation | null>(null);
  const [versions, setVersions] = useState<FlowVersion[] | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [cable, setCable] = useState<DroppedCable | null>(null);
  usePageTitle(flow?.name);
  const undo = useRef<Flow[]>([]);
  const redo = useRef<Flow[]>([]);
  const canvasElement = useRef<HTMLDivElement>(null);
  // The size React Flow measured for each block, handed back on every node built so a moved block is
  // not hidden to be measured again. React Flow already draws with it, so a new size needs no render.
  const sizes = useRef(new Map<string, Size>());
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

  // The organisation's flows as they are now, for a go to flow block's picker and for naming the flow a
  // simulated call was handed to: the directory was loaded before a flow made since was.
  useEffect(() => {
    void refresh("flows");
  }, []);

  useEffect(() => {
    api.flows.get(id).then(
      (loaded) => {
        setRecord(loaded);
        setFlow(loaded.draft);
        autosave.loaded(loaded.revision);
        setValidation(loaded.validation);
        setSavedAt(loaded.updated_at);
      },
      (error) => {
        toastError(error);
        navigate("/flows");
      },
    );
  }, [id, autosave]);

  useEffect(() => {
    const stopWarning = warnWhileUnsaved(autosave, window);
    return () => {
      // Leaving other than by Back, such as the browser's back button or a link in the inspector, cannot
      // wait for the save, so it goes out on the way and closing the tab stays guarded until it lands.
      void autosave.flush().then((outcome) => {
        stopWarning();
        if (outcome.result === "failed") toast("The last change to the flow was not saved", { error: true });
      });
    };
  }, [autosave]);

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
      autosave.change(next);
      setSimulation(null);
    },
    [autosave],
  );

  const stepBack = useCallback(() => {
    const previous = undo.current.pop();
    if (!previous || !flow) return;
    redo.current = [...redo.current, flow];
    setFlow(previous);
    autosave.change(previous);
    setSimulation(null);
    setHistoryTick((tick) => tick + 1);
  }, [flow, autosave]);

  const stepForward = useCallback(() => {
    const next = redo.current.pop();
    if (!next || !flow) return;
    undo.current = [...undo.current, flow];
    setFlow(next);
    autosave.change(next);
    setSimulation(null);
    setHistoryTick((tick) => tick + 1);
  }, [flow, autosave]);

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
        void autosave.flush();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [stepBack, stepForward, autosave]);

  const issuesByNode = useMemo(() => {
    const map = new Map<string, Issue[]>();
    for (const issue of validation.issues) {
      if (!issue.node) continue;
      map.set(issue.node, [...(map.get(issue.node) ?? []), issue]);
    }
    return map;
  }, [validation]);

  // Only this flow's blocks are drawn on the path: a call handed to another flow carries on there, and its
  // block ids mean nothing on this canvas.
  const path = useMemo(() => pathThrough(simulation?.trace ?? [], id), [simulation, id]);

  // Leaves for another flow once the server has the last change, so what was typed a moment ago is there
  // when the author comes back. A save that fails keeps them here, with the change still to try again.
  const openFlow = useCallback((target: string) => void leave(autosave, () => navigate(`/flows/${target}`)), [autosave]);

  const rfNodes = useMemo(
    () =>
      flow ? canvasNodes(flow, { directory, issues: issuesByNode, selected, path, sizes: sizes.current }) : [],
    [flow, directory, issuesByNode, selected, path],
  );

  const rfEdges = useMemo(
    () => (flow ? canvasEdges(flow, { selected: selection.cable, taken: path.edges }) : []),
    [flow, selection.cable, path],
  );

  const onNodesChange = useCallback(
    (changes: NodeChange<RfNode<BlockNodeData>>[]) => {
      rememberSizes(sizes.current, changes);
      // Letting go of a block counts as much as selecting one: a block left selected after a cable is
      // clicked is the block Delete would take instead of the cable.
      setSelection((current) => afterBlockChanges(current, changes));
      if (changes.some((item) => item.type === "select" && item.selected)) setTab("block");
      if (!flow) return;
      let moved = false;
      let next = flow;
      for (const item of changes) {
        if (item.type === "position" && item.position) {
          moved = true;
          const position = item.position;
          next = { ...next, nodes: next.nodes.map((node) => (node.id === item.id ? { ...node, position } : node)) };
        } else if (item.type === "remove") {
          next = removeNode(next, item.id);
          moved = true;
        }
      }
      if (moved) change(next, { remember: false });
    },
    [flow, change],
  );

  // Only the selection is followed here; a deleted cable leaves the document through onEdgesDelete.
  const onEdgesChange = useCallback((changes: EdgeChange[]) => {
    setSelection((current) => afterCableChanges(current, changes));
  }, []);

  const onConnect = useCallback(
    (connection: Connection) => {
      if (!flow || !connection.source || !connection.target || !connection.sourceHandle) return;
      change(wire(flow, { node: connection.source, port: connection.sourceHandle }, connection.target));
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
    async (type: BlockType, at?: { x: number; y: number }, from?: CableEnd) => {
      if (!flow) return;
      // The palette offers no second entry block, but one can still be dragged in from another tab's.
      if (!mayAdd(drawn.current ?? flow, type)) {
        toast("This flow already has the block its calls start at", { error: true });
        return;
      }
      // An override block makes its own override first; if that fails, no block is added without one.
      let toggle: string | undefined;
      // Making one is the schedules section's: a member without it adds the block and picks an existing one.
      if (type === "override" && holds(currentAccess(), "schedules")) {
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
      const placed = placeBlock(current, block, at ?? { x: 160, y: 160 }, from);
      change(placed.flow);
      setSelected(placed.id);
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

  // A cable from an output port let go of over empty canvas opens the picker there. Anything else a
  // cable is let go of on is React Flow's to handle, as before.
  const onConnectEnd = useCallback(
    (event: MouseEvent | TouchEvent, connectionState: FinalConnectionState) => {
      const pointer = "changedTouches" in event ? event.changedTouches[0] : event;
      const bounds = canvasElement.current?.getBoundingClientRect();
      if (!pointer || !bounds) return;
      // A touch event names the element the touch began on, so ask what is under the point instead.
      const under = document.elementFromPoint(pointer.clientX, pointer.clientY);
      const overEmptyCanvas = Boolean(under?.closest(".react-flow__pane") && !under.closest(".react-flow__node"));
      const from = looseCable(connectionState, overEmptyCanvas);
      if (!from) return;
      const released = screenToFlowPosition({ x: pointer.clientX, y: pointer.clientY });
      setCable({
        from,
        position: { x: released.x, y: released.y - INPUT_JACK_TOP },
        at: { x: pointer.clientX - bounds.left, y: pointer.clientY - bounds.top },
        within: { width: bounds.width, height: bounds.height },
      });
    },
    [screenToFlowPosition],
  );

  const publish = async () => {
    // A failed save has said why and a conflict shows its banner; neither leaves a revision to publish.
    const saved = await autosave.flush();
    if (saved.result !== "saved") return;
    try {
      const outcome = await api.flows.publish(id, saved.revision);
      if (outcome.result === "published") {
        toast(`Version ${outcome.version} is live`);
        // Publishing leaves the draft's revision as it was, so the autosave keeps the one it has: taking
        // it from this read could adopt another tab's save and overwrite it.
        const [loaded, list] = await Promise.all([api.flows.get(id), api.flows.versions(id)]);
        setRecord(loaded);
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

  // Back saves what is pending before it leaves. If that save fails the person stays, since leaving would
  // lose the change, and is asked whether to leave without it.
  const leaveFor = (to: string) => {
    void leave(autosave, () => navigate(to)).then((outcome) => {
      if (outcome.result === "failed") setLeavingUnsaved(to);
    });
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
      // There is no draft left to save a pending change to.
      autosave.discard();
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

  return (
    <div className={simulating ? "editor simulating" : "editor"}>
      <header className="editor-head">
        <Link to="/flows" className="ghost" title="Back to flows" onFollow={leaveFor}>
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
            {claimed(record).length ? <span className="mono">{claimed(record).join(", ")}</span> : "no number live"}
          </span>
        </div>
        {record.live_version === null ? (
          <span className="pill idle">never published</span>
        ) : record.draft_changed || unsaved ? (
          <span className="pill warn">draft ahead of v{record.live_version}</span>
        ) : (
          <span className="pill ok">
            <span className="dot" style={{ background: "var(--ok)" }} />v{record.live_version} live
          </span>
        )}
        <span className="faint" style={{ fontSize: 12 }}>
          {saving ? "saving…" : unsaved ? "unsaved" : savedAt ? `saved ${ago(savedAt)}` : ""}
        </span>
        <div className="editor-actions">
          <button className={simulating ? "btn active" : "btn"} type="button" onClick={() => setSimulating(!simulating)}>
            <Icon name="play" size={12} />
            Simulate
          </button>
          <button className="btn primary" type="button" onClick={() => void publish()} disabled={errors.length > 0}>
            Publish
          </button>
          <span className="tool-divider" />
          {account ? (
            <AccountMenu
              {...account}
              signOut={() => endSessionSavingFirst(() => autosave.flush(), account.signOut)}
            />
          ) : null}
        </div>
      </header>

      <EditorNotices banner={banner} />
      {conflict ? (
        <div className="notice crit editor-banner">
          <Icon name="warning" />
          <span>
            This flow was saved somewhere else while you were editing. Reload it to continue; your unsaved changes here
            will be lost.{" "}
            <button
              className="link"
              type="button"
              onClick={() => {
                // The banner has said the change is lost, so the browser is not asked to warn about it again.
                autosave.discard();
                window.location.reload();
              }}
            >
              Reload
            </button>
          </span>
        </div>
      ) : null}

      <aside className="palette">
        <BlockList draggable withoutEntry={hasEntry(flow)} onPick={(type) => void addBlock(type)} />
      </aside>

      <div className="canvas" ref={canvasElement} onDrop={onDrop} onDragOver={(event) => event.preventDefault()}>
        <ReactFlow
          nodes={rfNodes}
          edges={rfEdges}
          nodeTypes={nodeTypes}
          onNodesChange={onNodesChange}
          onEdgesChange={onEdgesChange}
          onEdgesDelete={onEdgesDelete}
          onConnect={onConnect}
          onConnectEnd={onConnectEnd}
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
          <Background variant={BackgroundVariant.Dots} gap={20} size={1.1} color="var(--canvas-dot)" />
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

        {cable ? (
          <BlockPicker
            at={cable.at}
            within={cable.within}
            onPick={(type) => {
              void addBlock(type, cable.position, cable.from);
              setCable(null);
            }}
            onClose={() => setCable(null)}
          />
        ) : null}
      </div>

      <aside className="inspector">
        <div className="inspector-tabs">
          {inspectorTabs(copilotAvailable).map((name) => (
            <button key={name} type="button" className={tab === name ? "on" : ""} onClick={() => setTab(name)}>
              {name === "block"
                ? "Block"
                : name === "flow"
                  ? "Flow"
                  : name === "copilot"
                    ? "Copilot"
                    : "History"}
              {name === "flow" && errors.length ? <span className="tab-count">{errors.length}</span> : null}
            </button>
          ))}
        </div>
        <div className="inspector-body">
          {tab === "block" ? (
            selectedNode ? (
              <BlockForm
                // One form per block, so a drawer opened from one block closes when another is picked.
                key={selectedNode.id}
                node={selectedNode}
                flow={flow}
                flowId={id}
                directory={directory}
                onOpenFlow={openFlow}
                onChange={(updated) => {
                  // The inspector can change a block after an await (making a new override for it).
                  const current = drawn.current ?? flow;
                  // Through replaceBlock, so a port the block no longer has takes its cable with it.
                  change(replaceBlock(current, updated));
                }}
                onPick={(field, resource) => {
                  // What the drawer made arrives after an await, by when the block may have been moved or deleted.
                  const current = drawn.current ?? flow;
                  const next = pickResource(current, selectedNode.id, field, resource);
                  if (next !== current) change(next);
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
                  <dd className="mono">{claimed(record).length ? claimed(record).join(", ") : "none live"}</dd>
                </dl>
              </div>
              <div className="panel-foot">
                <button className="btn danger" type="button" onClick={() => setDeleting(true)}>
                  Delete flow
                </button>
              </div>
            </div>
          ) : null}

          {tab === "copilot" ? (
            <CopilotPanel
              onApply={(drafted) => {
                // Through `change`, so it joins the undo history and is saved as a draft by the same
                // autosave a hand-drawn edit goes through. Nothing here publishes.
                change(drafted);
                setSelected(null);
              }}
              onShowIssue={() => setTab("flow")}
            />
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
                      {claimed(version).join(", ")}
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

      {leavingUnsaved !== null ? (
        <Confirm
          title="Leave without your last change?"
          message="It could not be saved, and leaving now loses it. Cancel keeps you here to try again."
          confirm="Leave without it"
          onConfirm={() => {
            autosave.discard();
            navigate(leavingUnsaved);
          }}
          onClose={() => setLeavingUnsaved(null)}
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
