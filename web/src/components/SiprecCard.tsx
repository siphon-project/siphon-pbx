// Whether an organisation takes SIPREC recording sessions, and from which networks. The same card on the
// operator's organisation page, where it is always editable, and on the organisation's own recording page,
// where it is editable only while the operator lets organisations manage their own.

import { type FormEvent, useEffect, useState } from "react";
import type { SiprecSettings, SiprecView } from "../api/types";
import { describeSiprec, rowsOf, type SourceRow, sourcesProblem, toSettings } from "../siprec";
import { SwitchRow } from "./Fields";
import { Icon } from "./Icon";
import { toast } from "./Toasts";

export function SiprecCard({
  view,
  editable,
  readOnlyNote,
  domain,
  onSave,
}: {
  view: SiprecView | null;
  editable: boolean;
  /** Shown instead of the save button when the card is read only. */
  readOnlyNote?: string;
  /** The SIP domain sessions are attributed by, when known. */
  domain?: string | null;
  onSave: (settings: SiprecSettings) => Promise<SiprecView>;
}) {
  const [enabled, setEnabled] = useState(false);
  const [rows, setRows] = useState<SourceRow[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!view) return;
    setEnabled(view.enabled);
    setRows(rowsOf(view));
  }, [view]);

  const problem = sourcesProblem(rows);
  const change = (index: number, field: keyof SourceRow, value: string) =>
    setRows((current) => current.map((row, at) => (at === index ? { ...row, [field]: value } : row)));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem || !editable) return;
    setBusy(true);
    setError(null);
    try {
      const written = await onSave(toSettings(enabled, rows));
      setEnabled(written.enabled);
      setRows(rowsOf(written));
      toast("SIPREC recording saved");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Recordings from another PBX (SIPREC)</h2>
      </div>
      {!view ? (
        <div className="loading">Loading…</div>
      ) : (
        <form className="stack" onSubmit={submit}>
          <div className="notice info">
            <Icon name="record" />
            <span>{describeSiprec({ enabled, sources: rows.map((row) => ({ ...row, created_at: "" })) }, domain)}</span>
          </div>
          <SwitchRow
            label="Take SIPREC recording sessions"
            hint="A PBX or SBC that records its calls sends each one here as a recording session (RFC 7866), addressed to this organisation's SIP domain."
            on={enabled}
            onChange={(on) => editable && setEnabled(on)}
          />
          <div className="stack-tight">
            <span className="section-title">Networks it may send from</span>
            {rows.length === 0 ? (
              <span className="muted">None listed. Every session is refused until one is.</span>
            ) : null}
            {rows.map((row, index) => (
              // The rows have no identity of their own until saved; the position is what the form edits.
              <div key={index} style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <input
                  className="input mono"
                  style={{ flex: "0 0 220px" }}
                  value={row.network}
                  placeholder="198.51.100.0/24"
                  aria-label="Network"
                  spellCheck={false}
                  disabled={!editable}
                  onChange={(event) => change(index, "network", event.target.value)}
                />
                <input
                  className="input"
                  style={{ flex: 1 }}
                  value={row.note}
                  placeholder="What it is"
                  aria-label="Note"
                  disabled={!editable}
                  onChange={(event) => change(index, "note", event.target.value)}
                />
                {editable ? (
                  <button
                    className="btn small"
                    type="button"
                    aria-label={`Remove ${row.network || "this network"}`}
                    onClick={() => setRows((current) => current.filter((_, at) => at !== index))}
                  >
                    <Icon name="trash" />
                  </button>
                ) : null}
              </div>
            ))}
            {editable ? (
              <div>
                <button
                  className="btn small"
                  type="button"
                  onClick={() => setRows((current) => [...current, { network: "", note: "" }])}
                >
                  <Icon name="plus" /> Add network
                </button>
              </div>
            ) : null}
            <span className="faint" style={{ fontSize: 12.5 }}>
              A network in CIDR form or one address, at most a /16 for IPv4 or a /32 for IPv6. The address is the
              recording client's own, as the connection shows it.
            </span>
          </div>
          {error ? <div className="notice danger">{error}</div> : null}
          <div className="panel-foot" style={{ alignItems: "center" }}>
            {editable ? (
              <>
                <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
                  {problem}
                </span>
                <button className="btn primary" type="submit" disabled={busy || problem !== null}>
                  {busy ? "Saving…" : "Save"}
                </button>
              </>
            ) : (
              <span className="muted">{readOnlyNote}</span>
            )}
          </div>
        </form>
      )}
    </div>
  );
}
