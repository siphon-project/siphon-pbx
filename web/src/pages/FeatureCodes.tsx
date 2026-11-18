import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { FeatureCode, FeatureCodeSettings } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import type { FeatureAction } from "../api/types";
import {
  canAnnounce,
  describeFeatureCode,
  FORWARD_WORDS,
  isFeatureCode,
  unclaimedSuggestions,
} from "../featureCodes";

/** The kinds of code, in the order the picker lists them, with the action each starts as. */
const KINDS: { kind: FeatureAction["kind"]; label: string; start: FeatureAction }[] = [
  { kind: "set_toggle", label: "Set an override", start: { kind: "set_toggle", toggle: "", state: "on" } },
  { kind: "pick_up", label: "Pick up a call", start: { kind: "pick_up" } },
  { kind: "set_do_not_disturb", label: "Do not disturb", start: { kind: "set_do_not_disturb", state: "on" } },
  { kind: "forward", label: "Forward calls", start: { kind: "forward", when: "always" } },
  { kind: "cancel_forward", label: "Cancel a forward", start: { kind: "cancel_forward", when: "always" } },
];

/** A blank code, with the safer of the three states already picked. */
function blank(): FeatureCodeSettings {
  return {
    code: "",
    name: "",
    action: { kind: "set_toggle", toggle: "", state: "on" },
    confirmation: null,
  };
}

export function FeatureCodes() {
  const directory = useDirectory();
  const [editing, setEditing] = useState<FeatureCodeSettings | null>(null);
  /** The code being changed, or null while a new one is being claimed. */
  const [claimed, setClaimed] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState<FeatureCode | null>(null);

  useEffect(() => {
    if (directory.loaded) void refresh("featureCodes", "toggles", "prompts");
  }, []);

  const save = async () => {
    if (!editing) return;
    setSaving(true);
    try {
      if (claimed === null) await api.featureCodes.create(editing);
      else await api.featureCodes.update(claimed, editing);
      // Both lists: a code holds an override, so the Overrides page's own "still flipped by" refusal
      // changes the moment one is claimed or given up.
      await refresh("featureCodes", "toggles");
      toast(`${editing.code} saved`);
      setEditing(null);
      setClaimed(null);
    } catch (error) {
      toastError(error);
    } finally {
      setSaving(false);
    }
  };

  const remove = async (code: FeatureCode) => {
    try {
      await api.featureCodes.remove(code.code);
      await refresh("featureCodes", "toggles");
      toast(`${code.code} given up`);
    } catch (error) {
      toastError(error);
    }
  };

  const edit = (code: FeatureCode) => {
    setClaimed(code.code);
    setEditing({
      code: code.code,
      name: code.name,
      action: code.action,
      confirmation: code.confirmation,
    });
  };

  // The action, narrowed once, so the fields below it can read the settings an override code has and a
  // pickup code does not. Narrowing inside each handler instead would not survive the closure.
  const setsAToggle = editing !== null && editing.action.kind === "set_toggle" ? editing.action : null;
  const silences = editing !== null && editing.action.kind === "set_do_not_disturb" ? editing.action : null;
  const forwards = editing !== null && editing.action.kind === "forward" ? editing.action : null;
  const cancels = editing !== null && editing.action.kind === "cancel_forward" ? editing.action : null;
  const suggestions = claimed === null ? unclaimedSuggestions(directory.featureCodes) : [];

  // What the save button is allowed to be pressed for. The server checks all of this again; this is so
  // the operator is not told about it by a toast after a round trip.
  const ready =
    editing !== null &&
    isFeatureCode(editing.code) &&
    editing.name.trim() !== "" &&
    // A pickup names nobody: whose call it takes comes from the digits dialled after the code.
    (editing.action.kind !== "set_toggle" || editing.action.toggle !== "");

  return (
    <>
      <Topbar
        title="Feature codes"
        note={directory.loaded ? `${directory.featureCodes.length} claimed` : undefined}
        actions={
          editing === null ? (
            <button
              className="btn primary"
              type="button"
              disabled={!directory.loaded}
              onClick={() => {
                setClaimed(null);
                setEditing(blank());
              }}
            >
              <Icon name="plus" size={14} strokeWidth={1.8} />
              Claim a code
            </button>
          ) : undefined
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="keypad" />
          <span>
            A feature code is something your own phones dial to do a thing rather than to reach somebody, such as putting
            the office into night service. A code starts with <span className="mono">*</span> or{" "}
            <span className="mono">#</span>, which is what keeps it from ever clashing with an extension or a number. Only
            a phone registered to this organisation can dial one.
          </span>
        </div>

        {editing ? (
          <div className="card stack">
            <Field
              label="Code"
              hint={
                editing.code === "" || isFeatureCode(editing.code)
                  ? "What a phone dials. Start with * or #, then digits."
                  : "Start with * or #, then up to 15 more of * # or a digit."
              }
            >
              <input
                className="input mono"
                value={editing.code}
                placeholder="*72"
                disabled={claimed !== null}
                onChange={(event) => setEditing({ ...editing, code: event.target.value })}
              />
              {claimed !== null ? (
                <div className="faint" style={{ marginTop: 6 }}>
                  A code is how a phone addresses it, so it cannot be renamed. Give this one up and claim the other.
                </div>
              ) : null}
            </Field>
            <Field label="Name" hint="What it is for, as the list shows it.">
              <input
                className="input"
                value={editing.name}
                placeholder="Night service on"
                onChange={(event) => setEditing({ ...editing, name: event.target.value })}
              />
            </Field>
            {suggestions.length ? (
              <Field
                label="Suggestions"
                hint="The usual codes for a desk phone's own forwarding and do not disturb. Pressing one fills the form in; nothing is claimed until you save."
              >
                <div className="row" style={{ flexWrap: "wrap", gap: 6 }}>
                  {suggestions.map((suggestion) => (
                    <button
                      key={suggestion.code}
                      type="button"
                      className="btn"
                      onClick={() =>
                        setEditing({
                          code: suggestion.code,
                          name: suggestion.name,
                          action: suggestion.action,
                          confirmation: editing.confirmation,
                        })
                      }
                    >
                      <span className="mono">{suggestion.code}</span> {suggestion.name}
                    </button>
                  ))}
                </div>
              </Field>
            ) : null}
            <Field
              label="What it does"
              hint="A code sets one of your switches, picks up a ringing call, or changes the do not disturb or forwarding of the phone that dials it."
            >
              <select
                className="select"
                value={editing.action.kind}
                onChange={(event) => {
                  const kind = KINDS.find((candidate) => candidate.kind === event.target.value);
                  if (!kind) return;
                  setEditing({
                    ...editing,
                    action: kind.start,
                    confirmation: canAnnounce(kind.start) ? editing.confirmation : null,
                  });
                }}
              >
                {KINDS.map((kind) => (
                  <option key={kind.kind} value={kind.kind}>
                    {kind.label}
                  </option>
                ))}
              </select>
            </Field>
            {editing.action.kind === "pick_up" ? (
              <div className="notice info">
                <Icon name="keypad" />
                <span>
                  Dialled on its own, it takes whichever call has been ringing longest. Dialled with an extension after
                  it — <span className="mono">{editing.code || "*8"}201</span> — it takes the call ringing at that
                  extension, which is what a busy-lamp key sends. It cannot announce anything: taking the call puts the
                  two people straight through to each other.
                </span>
              </div>
            ) : null}
            {silences ? (
              <Field
                label="Which way"
                hint="Changes only the phone that dials it. Its forwards are kept and apply again when it is switched off."
              >
                <div className="seg">
                  {(["on", "off", "flip"] as const).map((state) => (
                    <button
                      key={state}
                      type="button"
                      className={silences.state === state ? "on" : ""}
                      onClick={() => setEditing({ ...editing, action: { ...silences, state } })}
                    >
                      {state === "flip" ? "Flip it" : `Turn it ${state}`}
                    </button>
                  ))}
                </div>
              </Field>
            ) : null}
            {forwards || cancels ? (
              <Field
                label="Which forward"
                hint={
                  forwards
                    ? "Changes only the phone that dials it."
                    : "Changes only the phone that dials it. Cancelling one that is not set does nothing."
                }
              >
                <div className="seg">
                  {([...(["always", "busy", "no_answer"] as const), ...(cancels ? (["all"] as const) : [])] as const).map(
                    (when) => (
                      <button
                        key={when}
                        type="button"
                        className={(forwards ?? cancels)?.when === when ? "on" : ""}
                        onClick={() =>
                          setEditing({
                            ...editing,
                            action: forwards
                              ? { kind: "forward", when: when as "always" | "busy" | "no_answer" }
                              : { kind: "cancel_forward", when },
                          })
                        }
                      >
                        {when === "all" ? "All three" : FORWARD_WORDS[when]}
                      </button>
                    ),
                  )}
                </div>
              </Field>
            ) : null}
            {forwards ? (
              <div className="notice info">
                <Icon name="keypad" />
                <span>
                  The phone dials the number after the code: <span className="mono">{editing.code || "*72"}201</span>{" "}
                  forwards to extension 201, and a number outside is dialled the way the phone dials it, with its area
                  code. Dialled with no number, it does nothing. An emergency number is refused.
                </span>
              </div>
            ) : null}
            {setsAToggle ? (
              <>
            <Field label="Override" hint="The switch it sets. Flows branch on it with an Override block.">
              {directory.toggles.length ? (
                <select
                  className="select"
                  value={setsAToggle.toggle}
                  onChange={(event) =>
                    setEditing({ ...editing, action: { ...setsAToggle, toggle: event.target.value } })
                  }
                >
                  <option value="">Pick an override…</option>
                  {directory.toggles.map((toggle) => (
                    <option key={toggle.id} value={toggle.id}>
                      {toggle.name}
                    </option>
                  ))}
                </select>
              ) : (
                <div className="notice warn">
                  <Icon name="warning" />
                  <span>There are no overrides yet. Add an Override block to a flow to make one.</span>
                </div>
              )}
            </Field>
            <Field
              label="Which way"
              hint={
                setsAToggle.state === "flip"
                  ? "Two people dialling it in the same minute leave the switch where it started. Two codes, on and off, are safer."
                  : "Dialling it twice leaves the switch where it is, which is what makes it safe to repeat."
              }
            >
              <div className="seg">
                {(["on", "off", "flip"] as const).map((state) => (
                  <button
                    key={state}
                    type="button"
                    className={setsAToggle.state === state ? "on" : ""}
                    onClick={() => setEditing({ ...editing, action: { ...setsAToggle, state } })}
                  >
                    {state === "flip" ? "Flip it" : `Turn it ${state}`}
                  </button>
                ))}
              </div>
            </Field>
              </>
            ) : null}
            {canAnnounce(editing.action) ? (
            <Field
              label="Confirmation"
              hint="Played when the code did what it says. With none, the call simply ends, which is the usual sign that it took. Nothing is played when it did not work."
            >
              <select
                className="select"
                value={editing.confirmation ?? ""}
                onChange={(event) => setEditing({ ...editing, confirmation: event.target.value || null })}
              >
                <option value="">Say nothing, just hang up</option>
                {directory.prompts.map((prompt) => (
                  <option key={prompt.id} value={prompt.id}>
                    {prompt.name}
                  </option>
                ))}
              </select>
            </Field>
            ) : null}
            <div className="row">
              <button className="btn primary" type="button" disabled={!ready || saving} onClick={() => void save()}>
                {claimed === null ? "Claim it" : "Save"}
              </button>
              <button
                className="btn"
                type="button"
                disabled={saving}
                onClick={() => {
                  setEditing(null);
                  setClaimed(null);
                }}
              >
                Cancel
              </button>
            </div>
          </div>
        ) : null}

        <div className="card table-card">
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.featureCodes.length === 0 ? (
            <Empty title="No feature codes yet">
              <span>
                Claim one and your phones can dial it to flip an override, to grab a call ringing on somebody
                else's desk, or to switch their own forwarding and do not disturb, without opening the console.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th style={{ width: 110 }}>Code</th>
                  <th>Name</th>
                  <th>What it does</th>
                  <th style={{ width: 180 }}>Confirmation</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {directory.featureCodes.map((code) => (
                  <tr key={code.code}>
                    <td className="mono" style={{ fontWeight: 500 }}>
                      {code.code}
                    </td>
                    <td>{code.name}</td>
                    <td>{describeFeatureCode(code, directory.toggles)}</td>
                    <td className="faint">
                      {code.action.kind === "pick_up"
                        ? "not available"
                        : code.confirmation
                          ? (directory.prompts.find((prompt) => prompt.id === code.confirmation)?.name ??
                            "a prompt that no longer exists")
                          : "none"}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => edit(code)}>
                        Edit
                      </button>
                      <button className="link danger" type="button" onClick={() => setRemoving(code)}>
                        Give up
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {removing ? (
        <Confirm
          title={`Give up ${removing.code}?`}
          message="Dialling it will reach nothing afterwards. Anything it already changed is left exactly as it is."
          confirm="Give it up"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}
