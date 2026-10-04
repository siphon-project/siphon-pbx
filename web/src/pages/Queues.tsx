import { useState } from "react";
import { EditorPanel } from "../components/EditorPanel";
import { Icon } from "../components/Icon";
import { Empty, Topbar } from "../components/Page";
import { useDirectory } from "../directory";
import { duration } from "../format";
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
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            You can configure queues and test them in simulated flows. Live queue handling is not implemented in this
            PBX release, so a flow with a queue block in it cannot be published. Ringing an agent for a queued caller
            works; stopping that agent&rsquo;s phone ringing when the caller leaves the line first does not, and an
            agent answering a moment too late would be joined to a caller already gone. Send live calls to a ring
            group meanwhile.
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
                    {STRATEGIES.find((entry) => entry.value === queue.strategy)?.label.toLowerCase()} · {queue.members.length} agents · max wait{" "}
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
