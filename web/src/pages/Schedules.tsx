import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { Day, Holiday, OverrideReset, Schedule, ScheduleOutcome, ScheduleRecord, ScheduleStatus, WeeklyRule } from "../api/types";
import { endNotAfterStart, normaliseHours } from "../clock";
import { EditorPanel } from "../components/EditorPanel";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { TimeInput } from "../components/TimeInput";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { weekdayTime } from "../format";
import { isDate, normaliseHolidays, rangeProblem, withFrom } from "../holidays";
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

const RESETS: { value: OverrideReset; label: string; hint: string }[] = [
  {
    value: "next_change",
    label: "Until the hours change",
    hint: "Forcing ends the next time the opening hours change on their own, and the schedule follows its hours from then.",
  },
  {
    value: "manual",
    label: "Until I set it back",
    hint: "Forcing stays, however often the opening hours change, until someone picks Follow the hours.",
  },
];

/** The hours a holiday gets when it stops covering whole days: the afternoon. */
const AFTERNOON = { start: "12:00", end: "24:00" };

/** A schedule not saved yet: weekday office hours in the organisation's time zone, and no name. */
function newSchedule(zone: string): Schedule {
  return {
    name: "",
    time_zone: zone,
    weekly: [{ days: ["mon", "tue", "wed", "thu", "fri"], start: "09:00", end: "17:30" }],
    holidays: [],
  };
}

/** What the panel beside the list shows: nothing, a new schedule not saved yet, or a saved one. */
type Opened = null | "new" | { id: string };

export function Schedules() {
  const directory = useDirectory();
  const [opened, setOpened] = useState<Opened>(null);
  const [organisationZone, setOrganisationZone] = useState("UTC");

  useEffect(() => {
    api.organisation.get().then((organisation) => setOrganisationZone(organisation.time_zone), toastError);
  }, []);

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
              <ScheduleEditor key="new" record={null} organisationZone={organisationZone} onClose={close} />
            ) : record ? (
              <ScheduleEditor key={record.id} record={record} organisationZone={organisationZone} onClose={close} />
            ) : (
              <div className="card panel hint">Pick a schedule to see or change it, or make a new one.</div>
            )}
          </div>
        )}
      </div>
    </>
  );
}

/** Edits a saved schedule, or a new one (`record` null) that Save creates. */
function ScheduleEditor({
  record,
  organisationZone,
  onClose,
}: {
  record: ScheduleRecord | null;
  organisationZone: string;
  onClose: () => void;
}) {
  const [initial] = useState<Schedule>(() => record ?? newSchedule(organisationZone));
  const [name, setName] = useState(initial.name);
  const [zone, setZone] = useState(initial.time_zone);
  const [weekly, setWeekly] = useState<WeeklyRule[]>(initial.weekly);
  const [holidays, setHolidays] = useState<Holiday[]>(initial.holidays);
  const [status, setStatus] = useState<ScheduleStatus | null>(null);
  // How long the next force lasts; while one is set, the segment shows that one's instead.
  const [reset, setReset] = useState<OverrideReset>(record?.override?.reset ?? "next_change");
  const [removing, setRemoving] = useState(false);
  const [busy, setBusy] = useState(false);

  const id = record?.id;
  const updatedAt = record?.updated_at;
  useEffect(() => {
    if (!id) return;
    api.schedules.status(id).then(setStatus, toastError);
  }, [id, updatedAt]);

  // The hours as they would be saved: null while a time cannot be read or a rule does not end after
  // it starts, which keeps Save off.
  const hours = normaliseHours(weekly);
  // The holidays likewise: null while a date or a time cannot be read, or a holiday's days or hours
  // cannot be saved.
  const holidaysToSave = normaliseHolidays(holidays);
  const changed =
    record === null ||
    name !== record.name ||
    zone !== record.time_zone ||
    JSON.stringify(hours ?? weekly) !== JSON.stringify(record.weekly) ||
    JSON.stringify(holidaysToSave ?? holidays) !== JSON.stringify(record.holidays);
  const ready = name.trim() !== "" && hours !== null && holidaysToSave !== null;
  // The stored override counts only while the status says it still decides the outcome: one that
  // lasted until the hours changed stays stored after it lapses.
  const forcedNow = record?.override && status?.forced ? record.override : null;
  const shownReset = forcedNow?.reset ?? reset;

  const save = async () => {
    if (hours === null || holidaysToSave === null) return;
    setBusy(true);
    const schedule: Schedule = { name, time_zone: zone, weekly: hours, holidays: holidaysToSave };
    try {
      if (record) await api.schedules.update(record.id, schedule);
      else await api.schedules.create(schedule);
      await refresh("schedules");
      toast(record ? "Schedule saved" : "Schedule created");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  const force = async (forced: ScheduleOutcome | null, until: OverrideReset) => {
    if (!record) return;
    try {
      if (forced) await api.schedules.force(record.id, forced, until);
      else await api.schedules.clearOverride(record.id);
      await refresh("schedules");
      setStatus(await api.schedules.status(record.id));
    } catch (error) {
      toastError(error);
    }
  };

  const chooseReset = (until: OverrideReset) => {
    setReset(until);
    if (forcedNow && forcedNow.reset !== until) void force(forcedNow.forced, until);
  };

  const remove = async () => {
    if (!record) return;
    try {
      await api.schedules.remove(record.id);
      await refresh("schedules");
      onClose();
      toast(`“${record.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <EditorPanel
      title={record ? record.name : "New schedule"}
      onClose={onClose}
      footer={
        <>
          {record ? (
            <button className="btn danger" type="button" style={{ marginRight: "auto" }} onClick={() => setRemoving(true)}>
              Delete
            </button>
          ) : null}
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="button" disabled={!changed || !ready || busy} onClick={() => void save()}>
            {busy ? "Saving…" : !record ? "Save schedule" : changed ? "Save changes" : "Saved"}
          </button>
        </>
      }
    >
      {record && status ? (
        <div className={status.outcome === "inside" ? "notice ok" : status.outcome === "holiday" ? "notice info" : "notice warn"}>
          <Icon name="clock" />
          <span>
            Right now: <strong>{OUTCOMES.find((entry) => entry.value === status.outcome)?.label.toLowerCase()}</strong>
            {status.forced ? " (forced)" : ""} · {status.explanation}
            {status.next_change ? (
              <>
                <br />
                The hours next change at <span className="mono">{weekdayTime(status.next_change, record.time_zone)}</span>
              </>
            ) : null}
          </span>
        </div>
      ) : null}

      <div className="grid-2">
        <Field label="Name">
          <input className="input" value={name} placeholder="Office hours" autoFocus={!record} onChange={(event) => setName(event.target.value)} />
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
              <TimeInput
                value={rule.start}
                label="Start"
                onChange={(start) => setWeekly(weekly.map((candidate, other) => (other === index ? { ...candidate, start } : candidate)))}
              />
              <span className="faint">to</span>
              <TimeInput
                value={rule.end}
                label="End"
                allowEndOfDay
                refused={endNotAfterStart(rule)}
                onChange={(end) => setWeekly(weekly.map((candidate, other) => (other === index ? { ...candidate, end } : candidate)))}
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
        <span className="hint">
          A rule ends on the day it starts, and 24:00 is the end of the day. A night shift is two rules, the second from 00:00.
        </span>
      </div>

      <div className="stack-tight">
        <span className="section-title">Holidays</span>
        {holidays.map((holiday, index) => {
          const change = (changed: Holiday) => setHolidays(holidays.map((candidate, other) => (other === index ? changed : candidate)));
          // A date that cannot be read marks its own field; days that cannot be saved mark the last one.
          const problem = rangeProblem(holiday);
          const fromInvalid = !isDate(holiday.from);
          const toInvalid = !isDate(holiday.to) || problem !== null;
          const holidayHours = holiday.hours;
          return (
            <div key={index} className="rule">
              <div className="rule-line">
                <input
                  className="input holiday-name"
                  value={holiday.name}
                  placeholder="Christmas"
                  aria-label="Holiday name"
                  onChange={(event) => change({ ...holiday, name: event.target.value })}
                />
                <label className="row" style={{ gap: 6, fontSize: 12.5, whiteSpace: "nowrap" }}>
                  <input type="checkbox" checked={holiday.annual} onChange={(event) => change({ ...holiday, annual: event.target.checked })} />
                  every year
                </label>
                <button className="ghost" type="button" aria-label="Remove holiday" onClick={() => setHolidays(holidays.filter((_, other) => other !== index))}>
                  <Icon name="trash" size={14} />
                </button>
              </div>
              <div className="rule-line holiday-dates">
                <input
                  className={fromInvalid ? "input mono invalid" : "input mono"}
                  type="date"
                  aria-label="From"
                  aria-invalid={fromInvalid}
                  value={holiday.from}
                  onChange={(event) => change(withFrom(holiday, event.target.value))}
                />
                <span className="faint">to</span>
                <input
                  className={toInvalid ? "input mono invalid" : "input mono"}
                  type="date"
                  aria-label="To"
                  aria-invalid={toInvalid}
                  value={holiday.to}
                  onChange={(event) => change({ ...holiday, to: event.target.value })}
                />
              </div>
              <div className="rule-line">
                <label className="row" style={{ gap: 6, fontSize: 12.5, whiteSpace: "nowrap" }}>
                  <input
                    type="checkbox"
                    checked={holidayHours === undefined}
                    onChange={(event) => {
                      const { name: holidayName, from, to, annual } = holiday;
                      change(event.target.checked ? { name: holidayName, from, to, annual } : { ...holiday, hours: { ...AFTERNOON } });
                    }}
                  />
                  All day
                </label>
                {holidayHours ? (
                  <>
                    <TimeInput value={holidayHours.start} label="Holiday start" onChange={(start) => change({ ...holiday, hours: { ...holidayHours, start } })} />
                    <span className="faint">to</span>
                    <TimeInput
                      value={holidayHours.end}
                      label="Holiday end"
                      allowEndOfDay
                      refused={endNotAfterStart(holidayHours)}
                      onChange={(end) => change({ ...holiday, hours: { ...holidayHours, end } })}
                    />
                  </>
                ) : null}
              </div>
              {problem ? <span className="hint holiday-problem">{problem}</span> : null}
            </div>
          );
        })}
        <button
          className="btn small"
          type="button"
          onClick={() => {
            const today = new Date().toISOString().slice(0, 10);
            setHolidays([...holidays, { name: "", from: today, to: today, annual: true }]);
          }}
        >
          <Icon name="plus" size={13} strokeWidth={1.8} />
          Add holiday
        </button>
        <span className="hint">
          A holiday runs from its first day to its last, all day or only between two times on each of them. Every year repeats it on the
          same dates, across New Year too.
        </span>
      </div>

      <div className="stack-tight">
        <span className="section-title">Force by hand</span>
        {record ? (
          <>
            <div className="seg wrap">
              <button type="button" className={forcedNow ? "" : "on"} onClick={() => void force(null, shownReset)}>
                Follow the hours
              </button>
              {OUTCOMES.map((outcome) => (
                <button
                  key={outcome.value}
                  type="button"
                  className={forcedNow?.forced === outcome.value ? "on" : ""}
                  onClick={() => void force(outcome.value, shownReset)}
                >
                  {outcome.label}
                </button>
              ))}
            </div>
            <div className="seg">
              {RESETS.map((entry) => (
                <button key={entry.value} type="button" className={shownReset === entry.value ? "on" : ""} onClick={() => chooseReset(entry.value)}>
                  {entry.label}
                </button>
              ))}
            </div>
            <span className="hint">{RESETS.find((entry) => entry.value === shownReset)?.hint}</span>
          </>
        ) : (
          <span className="hint">Save the schedule to force it by hand.</span>
        )}
      </div>

      {record && removing ? (
        <Confirm
          title={`Delete “${record.name}”?`}
          message="A flow that branches on it keeps it."
          confirm="Delete"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </EditorPanel>
  );
}
