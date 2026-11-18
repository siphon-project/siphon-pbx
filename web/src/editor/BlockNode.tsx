// A block on the canvas: a card with the family's tint, its settings in mono, and one jack per
// output port on the right. Cables plug into the jack, not the card.

import { Handle, Position, useUpdateNodeInternals } from "@xyflow/react";
import { memo, useEffect } from "react";
import type { Issue } from "../api/types";
import { Icon } from "../components/Icon";
import { OverrideState } from "../components/OverrideState";
import { type FlowNode, hasInput, portLabel, ports } from "../flow/model";
import type { NodeSummary } from "./summary";

export interface BlockNodeData extends Record<string, unknown> {
  node: FlowNode;
  summary: NodeSummary;
  issues: Issue[];
  /** Where this block came in the simulated call, if it was on the path. */
  step?: number;
  /** Ports the simulated call left through. */
  takenPorts: string[];
  /** The flow the simulated call carried on in from this block, by name, when it was handed over here. */
  handedTo?: string;
  connected: string[];
}

export const BlockNode = memo(function BlockNode({
  id,
  data,
  selected,
}: {
  id: string;
  data: BlockNodeData;
  selected?: boolean;
}) {
  const { node, summary, issues, step, takenPorts, handedTo, connected } = data;
  const list = ports(node.block);
  // The canvas hands React Flow the size it measured (see canvas.ts), so React Flow only looks for
  // the jacks again when the card changes size. A port renamed leaves the size alone; tell React
  // Flow, or a cable into the renamed port has no jack to draw to.
  const jacks = list.join(" ");
  const updateNodeInternals = useUpdateNodeInternals();
  useEffect(() => {
    updateNodeInternals(id);
  }, [id, jacks, updateNodeInternals]);
  const errors = issues.filter((issue) => issue.severity === "error");
  const classes = ["block-node", `family-${summary.family}`];
  if (selected) classes.push("selected");
  if (errors.length) classes.push("has-errors");
  if (step !== undefined) classes.push("on-path");

  return (
    <div className={classes.join(" ")}>
      {hasInput(node.block) ? <Handle type="target" position={Position.Left} className="jack jack-in" /> : null}
      <div className="block-head">
        <span className={`tile t-${summary.family}`}>
          <Icon name={summary.icon} size={14} />
        </span>
        <span className="block-name">
          <span className={`block-kind c-${summary.family}`}>{summary.kind}</span>
          <span className="block-title" title={summary.title}>
            {summary.title}
          </span>
        </span>
      </div>
      {summary.params.length || summary.overrideOn !== undefined ? (
        <div className="block-params mono">
          {summary.overrideOn !== undefined ? (
            <div>
              <OverrideState on={summary.overrideOn} />
            </div>
          ) : null}
          {summary.params.map((line) => (
            <div key={line}>{line}</div>
          ))}
        </div>
      ) : null}
      {handedTo !== undefined ? (
        <div className="block-handover" title={`The call carried on in ${handedTo}`}>
          continued in {handedTo}
        </div>
      ) : null}
      {list.length ? (
        <div className="block-ports">
          {list.map((port) => {
            const taken = takenPorts.includes(port);
            const wired = connected.includes(port);
            return (
              <div key={port} className={`block-port${taken ? " taken" : ""}${wired ? "" : " loose"}`}>
                <span>{portLabel(node.block, port)}</span>
                <Handle
                  type="source"
                  position={Position.Right}
                  id={port}
                  className={`jack${taken ? " taken" : ""}${wired ? " wired" : ""}`}
                />
              </div>
            );
          })}
        </div>
      ) : null}
      {errors.length ? (
        <span className="block-badge error" title={errors.map((issue) => issue.message).join("\n")}>
          <Icon name="warning" size={11} strokeWidth={2} />
        </span>
      ) : null}
      {step !== undefined ? <span className="block-badge step">{step}</span> : null}
    </div>
  );
});
