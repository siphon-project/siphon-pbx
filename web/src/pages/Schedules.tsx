import { useState } from "react";
import { EditorPanel } from "../components/EditorPanel";
import { Icon } from "../components/Icon";
import { Empty, Topbar } from "../components/Page";
import { useDirectory } from "../directory";
import { ScheduleEditor, useOrganisationZone } from "../resources/ScheduleEditor";

/** What the panel beside the list shows: nothing, a new schedule not saved yet, or a saved one. */
type Opened = null | "new" | { id: string };

export function Schedules() {
  const directory = useDirectory();
  const [opened, setOpened] = useState<Opened>(null);
  const organisationZone = useOrganisationZone() ?? "UTC";

  const openedId = opened !== null && opened !== "new" ? opened.id : null;
  const record = directory.schedules.find((schedule) => schedule.id === openedId) ?? null;
  const close = () => setOpened(null);
  return (
    <>
      <Topbar
        title="Schedules"
        note={directory.loaded ? `${directory.schedules.length} schedules` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setOpened("new")}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New schedule
          </button>
        }
      />
      <div className="page">
        {!directory.loaded ? (
          <div className="loading">Loading…</div>
        ) : directory.schedules.length === 0 && opened !== "new" ? (
          <div className="card">
            <Empty title="No schedules yet">
              <span>A schedule holds opening hours and holidays in one time zone. A time schedule block branches on it.</span>
              <button className="btn primary" type="button" onClick={() => setOpened("new")}>
                New schedule
              </button>
            </Empty>
          </div>
        ) : (
          <div className="split">
            <div className="stack-tight">
              {directory.schedules.length === 0 ? (
                <div className="card">
                  <Empty title="No schedules yet">
                    <span>A schedule holds opening hours and holidays in one time zone. A time schedule block branches on it.</span>
                  </Empty>
                </div>
              ) : null}
              {directory.schedules.map((schedule) => (
                <button
                  key={schedule.id}
                  type="button"
                  className={schedule.id === openedId ? "card panel card-choice selected" : "card panel card-choice"}
                  onClick={() => setOpened({ id: schedule.id })}
                >
                  <div className="row">
                    <span className="tile t-route">
                      <Icon name="clock" size={14} />
                    </span>
                    <span style={{ fontWeight: 600 }}>{schedule.name}</span>
                    {schedule.override ? <span className="pill warn">forced</span> : null}
                  </div>
                  <div className="faint mono" style={{ fontSize: 11.5, marginTop: 8 }}>
                    {schedule.summary.length ? schedule.summary.join(" · ") : "no opening hours yet"}
                  </div>
                  <div className="faint" style={{ fontSize: 12, marginTop: 4 }}>
                    {schedule.time_zone} · {schedule.holidays.length} holidays
                  </div>
                </button>
              ))}
            </div>
            {opened === "new" ? (
              <ScheduleEditor key="new" record={null} organisationZone={organisationZone} frame={EditorPanel} onClose={close} />
            ) : record ? (
              <ScheduleEditor key={record.id} record={record} organisationZone={organisationZone} frame={EditorPanel} onClose={close} />
            ) : (
              <div className="card panel hint">Pick a schedule to see or change it, or make a new one.</div>
            )}
          </div>
        )}
      </div>
    </>
  );
}
