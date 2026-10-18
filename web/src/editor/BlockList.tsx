// The blocks there are to add, grouped by family and narrowed by a search. The editor's palette lists
// them, and so does the picker that opens where a cable is let go of over empty canvas.

import { useEffect, useRef, useState } from "react";
import { Icon } from "../components/Icon";
import { type BlockInfo, CATALOGUE, FAMILY_NAMES, type Family, newBlock } from "../flow/catalogue";
import { type BlockType, type Flow, hasInput } from "../flow/model";

/// The picker's size. Matches .block-picker in editor.css.
const PICKER_WIDTH = 240;
const PICKER_HEIGHT = 340;
/// How far the picker keeps from the edges of the canvas.
const PICKER_MARGIN = 8;

/** Whether a block of this type is where calls start, which nothing may lead to. */
function isEntry(type: BlockType): boolean {
  return !hasInput(newBlock(type, {}));
}

/** Whether the flow already has the block its calls start at. */
export function hasEntry(flow: Flow): boolean {
  return flow.nodes.some((node) => !hasInput(node.block));
}

/**
 * Whether a block of this type may be added to the flow. A flow starts at exactly one entry block, so
 * once it has one, inbound or outbound, a second is refused rather than left for publishing to find.
 */
export function mayAdd(flow: Flow, type: BlockType): boolean {
  return !(isEntry(type) && hasEntry(flow));
}

/**
 * The catalogue's blocks whose name holds `search`, under their families in catalogue order. With
 * `withInput`, only the blocks a cable may lead to; with `withoutEntry`, none of the entry blocks.
 */
export function blockGroups(
  search: string,
  options: { withInput?: boolean; withoutEntry?: boolean } = {},
): [Family, BlockInfo[]][] {
  const wanted = search.toLowerCase();
  const groups = new Map<Family, BlockInfo[]>();
  for (const entry of CATALOGUE) {
    if (wanted && !entry.name.toLowerCase().includes(wanted)) continue;
    if ((options.withInput || options.withoutEntry) && isEntry(entry.type)) continue;
    groups.set(entry.family, [...(groups.get(entry.family) ?? []), entry]);
  }
  return [...groups.entries()];
}

/** A search field over the blocks; picking one hands its type to `onPick`. */
export function BlockList({
  onPick,
  withInput = false,
  withoutEntry = false,
  draggable = false,
  autoFocus = false,
}: {
  onPick: (type: BlockType) => void;
  /** Only the blocks a cable may lead to. */
  withInput?: boolean;
  /** None of the entry blocks, for a flow that already has one. */
  withoutEntry?: boolean;
  /** Whether a block can be dragged onto the canvas. */
  draggable?: boolean;
  autoFocus?: boolean;
}) {
  const [search, setSearch] = useState("");
  return (
    <>
      <div className="palette-search">
        <span className="faint">
          <Icon name="search" size={14} />
        </span>
        <input
          className="input"
          placeholder="Search blocks"
          value={search}
          autoFocus={autoFocus}
          onChange={(event) => setSearch(event.target.value)}
        />
      </div>
      <div className="palette-list">
        {blockGroups(search, { withInput, withoutEntry }).map(([family, entries]) => (
          <div key={family}>
            <div className="palette-group">{FAMILY_NAMES[family]}</div>
            {entries.map((entry) => (
              <button
                key={entry.type}
                type="button"
                className="palette-item"
                title={entry.description}
                draggable={draggable}
                onDragStart={
                  draggable ? (event) => event.dataTransfer.setData("application/siphon-pbx-block", entry.type) : undefined
                }
                onClick={() => onPick(entry.type)}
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
    </>
  );
}

/**
 * The blocks a cable let go of over empty canvas can lead to, in a box at `at`, the point within the
 * canvas where it was let go of, moved in from the canvas's edges so it shows whole. Escape or a click
 * outside closes it.
 */
export function BlockPicker({
  at,
  within,
  onPick,
  onClose,
}: {
  at: { x: number; y: number };
  within: { width: number; height: number };
  onPick: (type: BlockType) => void;
  onClose: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    const onPointer = (event: PointerEvent) => {
      if (!(event.target instanceof Node && box.current?.contains(event.target))) onClose();
    };
    window.addEventListener("keydown", onKey);
    // Capturing, so a press the canvas stops on its way still closes the picker.
    window.addEventListener("pointerdown", onPointer, true);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointerdown", onPointer, true);
    };
  }, [onClose]);
  const left = Math.max(PICKER_MARGIN, Math.min(at.x, within.width - PICKER_WIDTH - PICKER_MARGIN));
  const top = Math.max(PICKER_MARGIN, Math.min(at.y, within.height - PICKER_HEIGHT - PICKER_MARGIN));
  return (
    <div ref={box} className="float block-picker" role="dialog" aria-label="Next block" style={{ left, top }}>
      <BlockList withInput autoFocus onPick={onPick} />
    </div>
  );
}
