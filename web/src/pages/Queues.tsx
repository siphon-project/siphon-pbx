import { useState } from "react";
import { EditorPanel } from "../components/EditorPanel";
import { Icon } from "../components/Icon";
import { Empty, Topbar } from "../components/Page";
import { useDirectory } from "../directory";
import { duration } from "../format";
import { agentSummary } from "../queueAgents";
import { QueueEditor, STRATEGIES } from "../resources/QueueEditor";

/** What the panel beside the list shows: nothing, a new queue not saved yet, or a saved one. */
type Opened = null | "new" | { id: string };

export function Queues() {
  const directory = useDirectory();
  const [opened, setOpened] = useState<Opened>(null);

  const openedId = opened !== null && opened !== "new" ? opened.id : null;
  const record = directory.queues.find((queue) => queue.id === openedId) ?? null;
  const close = () => setOpened(null);
  return (
    <>
      <Topbar
        title="Queues"
        note={directory.loaded ? `${directory.queues.length} queues` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setOpened("new")}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New queue
          </button>
        }
      />
      <div className="page stack">
        {/* What a queue does on a live call, and the two parts of it that do not. Kept as a notice
            rather than dropped with the release refusal it used to carry: a dynamic member taking no
            live call, and a caller's place not being read out, are both settings an administrator can
            turn on here and would otherwise find out about from a caller. */}
        <div className="notice info">
          <Icon name="queue" />
          <span>
            A queue holds callers in line with hold music, rings the agents you list and connects the one who answers.
            Two things on this page do not reach a live call yet: a <strong>dynamic</strong> member takes calls only
            while logged in to the queue, and there is no way to log in to one, so a queue of dynamic members rings
            nobody. And telling callers their <strong>place in the line</strong> records it against the call without
            reading it out — speaking a number needs number audio this release does not have. Both work in the
            simulator.
          </span>
        </div>
        {!directory.loaded ? (
          <div className="loading">Loading…</div>
        ) : directory.queues.length === 0 && opened !== "new" ? (
          <div className="card">
            <Empty title="No queues yet">
              <span>A queue holds callers in line and offers them to the agents you list, by the rule you pick.</span>
              <button className="btn primary" type="button" onClick={() => setOpened("new")}>
                New queue
              </button>
            </Empty>
          </div>
        ) : (
          <div className="split">
            <div className="stack-tight">
              {directory.queues.length === 0 ? (
                <div className="card">
                  <Empty title="No queues yet">
                    <span>A queue holds callers in line and offers them to the agents you list, by the rule you pick.</span>
                  </Empty>
                </div>
              ) : null}
              {directory.queues.map((queue) => (
                <button
                  key={queue.id}
                  type="button"
                  className={queue.id === openedId ? "card panel card-choice selected" : "card panel card-choice"}
                  onClick={() => setOpened({ id: queue.id })}
                >
                  <div className="row">
                    <span className="tile t-people">
                      <Icon name="queue" size={14} />
                    </span>
                    <span style={{ fontWeight: 600 }}>{queue.name}</span>
                  </div>
                  <div className="faint mono" style={{ fontSize: 11.5, marginTop: 8 }}>
                    {STRATEGIES.find((entry) => entry.value === queue.strategy)?.label.toLowerCase()} · {agentSummary(queue.members)} · max wait{" "}
                    {duration(queue.max_wait_secs * 1000)}
                  </div>
                </button>
              ))}
            </div>
            {opened === "new" ? (
              <QueueEditor key="new" record={null} frame={EditorPanel} onClose={close} />
            ) : record ? (
              <QueueEditor key={record.id} record={record} frame={EditorPanel} onClose={close} />
            ) : (
              <div className="card panel hint">Pick a queue to see or change it, or make a new one.</div>
            )}
          </div>
        )}
      </div>
    </>
  );
}
