// The calls that are up now, beside the call log: who is calling, where in its flow the call is, who it is
// ringing or connected to, and a button to end it. An administrator sees every call of the organisation; a
// member only those on their own extensions (the API filters them). Read again every few seconds.

import { useCallback, useEffect, useState } from "react";
import { api, ApiError } from "../api/client";
import type { LiveCallList, LiveCallView } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { useDirectory } from "../directory";
import { callAge, callParty, callPlace, canTranslate, translationLabel, translationRequest, unreachableWords } from "../liveCalls";
import { navigate } from "../router";

/** How often the list is read again, in milliseconds. */
const REFRESH_MS = 3_000;

/** The two ways to look at calls: the log of the finished ones, and the ones that are up. */
export function CallTabs({ on }: { on: "log" | "live" }) {
  return (
    <div className="seg" role="group" aria-label="Calls" style={{ width: 220 }}>
      <button type="button" className={on === "log" ? "on" : ""} onClick={() => navigate("/calls")}>
        Call log
      </button>
      <button type="button" className={on === "live" ? "on" : ""} onClick={() => navigate("/calls/live")}>
        Live now
      </button>
    </div>
  );
}

export function LiveCalls({ member = false }: { member?: boolean }) {
  const directory = useDirectory();
  const [list, setList] = useState<LiveCallList | null>(null);
  const [ending, setEnding] = useState<LiveCallView | null>(null);
  // Re-renders each second so the age of a call keeps counting between reads.
  const [now, setNow] = useState(() => Date.now());

  const load = useCallback(() => {
    api.calls.live().then(setList, (error) => {
      if (!(error instanceof ApiError)) toastError(error);
    });
  }, []);

  useEffect(() => {
    load();
    const reading = window.setInterval(load, REFRESH_MS);
    const ticking = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => {
      window.clearInterval(reading);
      window.clearInterval(ticking);
    };
  }, [load]);

  const end = (call: LiveCallView) => {
    api.calls.endLive(call.id).then(
      () => {
        toast("The call was ended");
        load();
      },
      (error) => {
        // A call that was over by the time the button was pressed is not a failure worth a red banner.
        if (error instanceof ApiError && (error.status === 404 || error.status === 410)) {
          toast("That call was already over");
          load();
          return;
        }
        toastError(error);
      },
    );
  };

  const translate = (call: LiveCallView) => {
    const on = translationRequest(call);
    if (on === null) return;
    api.calls.translateLive(call.id, on).then(
      () => {
        toast(on ? "The call is being translated" : "Translation was switched off");
        load();
      },
      (error) => {
        if (error instanceof ApiError && (error.status === 404 || error.status === 410)) {
          toast("That call was already over");
          load();
          return;
        }
        // The server says why in plain words: no translator, a person with no spoken language, the call not
        // being connected to a second party yet.
        toastError(error);
        load();
      },
    );
  };

  const unreachable = list ? unreachableWords(list.unreachable_nodes) : null;

  return (
    <>
      <Topbar
        title="Calls"
        note={list ? `${list.calls.length} up now` : undefined}
        actions={<CallTabs on="live" />}
      />
      <div className="page">
        {unreachable ? <div className="notice warn">{unreachable}</div> : null}
        {list === null ? (
          <div className="loading">Loading…</div>
        ) : list.calls.length === 0 ? (
          <div className="card">
            <Empty title="No call is up">
              <span>
                {member
                  ? "The calls on your extensions that are ringing or connected show here while they are up."
                  : "Calls that are ringing or connected show here while they are up. Finished calls are in the call log."}
              </span>
            </Empty>
          </div>
        ) : (
          <div className="card table-card">
            <table className="table">
              <thead>
                <tr>
                  <th style={{ width: 70 }}>Up for</th>
                  <th>Call</th>
                  {member ? null : <th>Flow</th>}
                  <th>With</th>
                  <th style={{ width: list.translator_available ? 230 : 90 }} />
                </tr>
              </thead>
              <tbody>
                {list.calls.map((call) => (
                  <tr key={call.id}>
                    <td className="mono faint">{callAge(call, now)}</td>
                    <td>
                      <span className="stack-tight" style={{ gap: 2 }}>
                        <span className="mono">
                          {call.caller_extension ?? (call.caller_number || "unknown")} → {call.dialled_number}
                        </span>
                        <span className="faint">
                          {call.direction === "outbound" ? "Outbound" : "Inbound"}
                          {call.caller_name ? ` · ${call.caller_name}` : ""}
                        </span>
                      </span>
                    </td>
                    {member ? null : <td>{callPlace(call)}</td>}
                    <td>{callParty(call, directory)}</td>
                    <td>
                      <span className="row" style={{ gap: 6, justifyContent: "flex-end" }}>
                        {canTranslate(call, list.translator_available) ? (
                          <button
                            className={`btn small${call.translation === "on" ? " active" : ""}`}
                            type="button"
                            aria-pressed={call.translation === "on"}
                            disabled={call.translation === "ending"}
                            onClick={() => translate(call)}
                          >
                            <Icon name="translate" size={13} strokeWidth={1.8} />
                            {translationLabel(call)}
                          </button>
                        ) : null}
                        <button className="btn small" type="button" onClick={() => setEnding(call)}>
                          <Icon name="hangup" size={13} strokeWidth={1.8} />
                          End call
                        </button>
                      </span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
      {ending ? (
        <Confirm
          title="End this call?"
          message={`Everyone on the call between ${ending.caller_number || "the caller"} and ${ending.dialled_number} is cut off at once. It is recorded as ended by you.`}
          confirm="End the call"
          onConfirm={() => end(ending)}
          onClose={() => setEnding(null)}
        />
      ) : null}
    </>
  );
}
