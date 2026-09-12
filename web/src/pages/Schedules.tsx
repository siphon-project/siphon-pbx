import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { Day, Holiday, ScheduleOutcome, ScheduleRecord, ScheduleStatus, WeeklyRule } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { timeZones } from "../timezones";

const DAYS: { day: Day; letter: string }[] = [
  { day: "mon", letter: "M" },
  { day: "tue", letter: "T" },
  { day: "wed", letter: "W" },
  { day: "thu", letter: "T" },
  { day: "fri", letter: "F" },
  { day: "sat", letter: "S" },
  { day: "sun", letter: "S" },
];

const OUTCOMES: { value: ScheduleOutcome; label: string }[] = [
  { value: "inside", label: "Inside hours" },
  { value: "outside", label: "Outside hours" },
  { value: "holiday", label: "Holiday" },
];

function officeHours(zone: string): { name: string; time_zone: string; weekly: WeeklyRule[]; holidays: Holiday[] } {
  return {
    name: "Office hours",
    time_zone: zone,
    weekly: [{ days: ["mon", "tue", "wed", "thu", "fri"], start: "09:00", end: "17:30" }],
    holidays: [],
  };
}

export function Schedules() {
  const directory = useDirectory();
  const [selected, setSelected] = useState<string | null>(null);
  const [organisationZone, setOrganisationZone] = useState("UTC");

  useEffect(() => {
    api.organisation.get().then((organisation) => setOrganisationZone(organisation.time_zone), toastError);
  }, []);

  useEffect(() => {
    if (!selected && directory.schedules[0]) setSelected(directory.schedules[0].id);
  }, [directory.schedules, selected]);

  const create = async () => {
    try {
      const created = await api.schedules.create(officeHours(organisationZone));
      await refresh("schedules");
      setSelected(created.id);
      toast("Schedule created");
    } catch (error) {
      toastError(error);
    }
  };

  const record = directory.schedules.find((schedule) => schedule.id === selected) ?? null;
  return (
    <>
      <Topbar
        title="Schedules"
        note={directory.loaded ? `${directory.schedules.length} schedules` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => void create()}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New schedule
          </button>
        }
      />
      <div className="page">
        {!directory.loaded ? (
          <div className="loading">Loading…</div>
        ) : directory.schedules.length === 0 ? (
          <div className="card">
            <Empty title="No schedules yet">
              <span>A schedule holds opening hours and holidays in one time zone. A time schedule block branches on it.</span>
              <button className="btn primary" type="button" onClick={() => void create()}>
                Create office hours
              </button>
            </Empty>
          </div>
        ) : (
          <div className="split">
            <div className="stack-tight">
              {directory.schedules.map((schedule) => (
                <button
                  key={schedule.id}
                  type="button"
                  className={schedule.id === selected ? "card panel card-choice selected" : "card panel card-choice"}
                  onClick={() => setSelected(schedule.id)}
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
            {record ? <ScheduleEditor key={record.id} record={record} onDeleted={() => setSelected(null)} /> : null}
          </div>
        )}
      </div>
    </>
  );
}

function ScheduleEditor({ record, onDeleted }: { record: ScheduleRecord; onDeleted: () => void }) {
  const [name, setName] = useState(record.name);
  const [zone, setZone] = useState(record.time_zone);
  const [weekly, setWeekly] = useState<WeeklyRule[]>(record.weekly);
  const [holidays, setHolidays] = useState<Holiday[]>(record.holidays);
  const [status, setStatus] = useState<ScheduleStatus | null>(null);
  const [removing, setRemoving] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.schedules.status(record.id).then(setStatus, toastError);
  }, [record.id, record.updated_at]);

  const changed =
    name !== record.name ||
    zone !== record.time_zone ||
    JSON.stringify(weekly) !== JSON.stringify(record.weekly) ||
    JSON.stringify(holidays) !== JSON.stringify(record.holidays);

  const save = async () => {
    setBusy(true);
    try {
      await api.schedules.update(record.id, { name, time_zone: zone, weekly, holidays });
      await refresh("schedules");
      toast("Schedule saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const force = async (forced: ScheduleOutcome | null) => {
    try {
      if (forced) await api.schedules.force(record.id, forced, "next_change");
      else await api.schedules.clearOverride(record.id);
      await refresh("schedules");
      setStatus(await api.schedules.status(record.id));
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async () => {
    try {
      await api.schedules.remove(record.id);
      await refresh("schedules");
      onDeleted();
      toast(`“${record.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <div className="card panel stack">
      {status ? (
        <div className={status.outcome === "inside" ? "notice ok" : status.outcome === "holiday" ? "notice info" : "notice warn"}>
          <Icon name="clock" />
          <span>
            Right now: <strong>{OUTCOMES.find((entry) => entry.value === status.outcome)?.label.toLowerCase()}</strong>
            {status.forced ? " (forced)" : ""} · {status.explanation}
            {status.next_change ? (
              <>
                <br />
                The hours next change at{" "}
                <span className="mono">
                  {new Date(status.next_change).toLocaleString(undefined, { timeZone: zone, weekday: "short", hour: "2-digit", minute: "2-digit" })}
                </span>
              </>
            ) : null}
          </span>
        </div>
      ) : null}

      <div className="grid-2">
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} />
        </Field>
        <Field label="Time zone">
          <select className="select" value={zone} onChange={(event) => setZone(event.target.value)}>
            {timeZones(zone).map((candidate) => (
              <option key={candidate} value={candidate}>
                {candidate}
              </option>
            ))}
          </select>
        </Field>
      </div>

      <div className="stack-tight">
        <span className="section-title">Opening hours</span>
        {weekly.map((rule, index) => (
          <div key={index} className="rule">
            <div className="days">
              {DAYS.map(({ day, letter }, position) => (
                <button
                  key={day}
                  type="button"
                  className={rule.days.includes(day) ? "on" : ""}
                  aria-label={day}
                  title={day}
                  onClick={() =>
                    setWeekly(
                      weekly.map((candidate, other) =>
                        other === index
                          ? {
                              ...candidate,
                              days: candidate.days.includes(day)
                                ? candidate.days.filter((entry) => entry !== day)
                                : [...candidate.days, day].sort(
                                    (left, right) =>
                                      DAYS.findIndex((entry) => entry.day === left) - DAYS.findIndex((entry) => entry.day === right),
                                  ),
                            }
                          : candidate,
                      ),
                    )
                  }
                >
                  {letter}
                  <span className="sr-only">{position}</span>
                </button>
              ))}
            </div>
            <div className="rule-line">
              <input
                className="input mono"
                type="time"
                value={rule.start}
                onChange={(event) => setWeekly(weekly.map((candidate, other) => (other === index ? { ...candidate, start: event.target.value } : candidate)))}
              />
              <span className="faint">to</span>
              <input
                className="input mono"
                type="time"
                value={rule.end}
                onChange={(event) => setWeekly(weekly.map((candidate, other) => (other === index ? { ...candidate, end: event.target.value } : candidate)))}
              />
              <button className="ghost" type="button" aria-label="Remove rule" onClick={() => setWeekly(weekly.filter((_, other) => other !== index))}>
                <Icon name="trash" size={14} />
              </button>
            </div>
          </div>
        ))}
        <button className="btn small" type="button" onClick={() => setWeekly([...weekly, { days: ["sat"], start: "09:00", end: "13:00" }])}>
          <Icon name="plus" size={13} strokeWidth={1.8} />
          Add hours
        </button>
        <span className="hint">An end at or before the start runs past midnight, for a night shift.</span>
      </div>

      <div className="stack-tight">
        <span className="section-title">Holidays</span>
        {holidays.map((holiday, index) => (
          <div key={index} className="rule">
            <input
              className="input"
              value={holiday.name}
              placeholder="Christmas"
              onChange={(event) => setHolidays(holidays.map((candidate, other) => (other === index ? { ...candidate, name: event.target.value } : candidate)))}
            />
            <div className="rule-line">
              <input
                className="input mono"
                type="date"
                value={holiday.date}
                onChange={(event) => setHolidays(holidays.map((candidate, other) => (other === index ? { ...candidate, date: event.target.value } : candidate)))}
              />
              <label className="row" style={{ gap: 6, fontSize: 12.5, whiteSpace: "nowrap" }}>
                <input
                  type="checkbox"
                  checked={holiday.annual}
                  onChange={(event) => setHolidays(holidays.map((candidate, other) => (other === index ? { ...candidate, annual: event.target.checked } : candidate)))}
                />
                every year
              </label>
              <button className="ghost" type="button" aria-label="Remove holiday" onClick={() => setHolidays(holidays.filter((_, other) => other !== index))}>
                <Icon name="trash" size={14} />
              </button>
            </div>
          </div>
        ))}
        <button
          className="btn small"
          type="button"
          onClick={() => setHolidays([...holidays, { name: "", date: new Date().toISOString().slice(0, 10), annual: true }])}
        >
          <Icon name="plus" size={13} strokeWidth={1.8} />
          Add holiday
        </button>
      </div>

      <div className="stack-tight">
        <span className="section-title">Force by hand</span>
        <div className="seg wrap">
          <button type="button" className={record.override ? "" : "on"} onClick={() => void force(null)}>
            Follow the hours
          </button>
          {OUTCOMES.map((outcome) => (
            <button
              key={outcome.value}
              type="button"
              className={record.override?.forced === outcome.value ? "on" : ""}
              onClick={() => void force(outcome.value)}
            >
              {outcome.label}
            </button>
          ))}
        </div>
        <span className="hint">Forcing lasts until the hours next change on their own, or until you set it back.</span>
      </div>

      <div className="panel-foot">
        <button className="btn danger" type="button" onClick={() => setRemoving(true)}>
          Delete
        </button>
        <button className="btn primary" type="button" disabled={!changed || busy} onClick={() => void save()}>
          {busy ? "Saving…" : changed ? "Save changes" : "Saved"}
        </button>
      </div>
      {removing ? (
        <Confirm
          title={`Delete “${record.name}”?`}
          message="A flow that branches on it keeps it."
          confirm="Delete"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </div>
  );
}
