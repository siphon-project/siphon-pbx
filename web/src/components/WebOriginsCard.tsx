// The websites allowed to open the organisation's browser SIP connection. The same card in the organisation's
// settings and on the operator's page for one organisation, where it is recorded in the organisation's audit log
// as the operator.

import { useEffect, useState } from "react";
import type { WebsocketOrigins } from "../api/types";
import { addProblem, describeOrigins, MAX_ORIGINS, sameOrigins, withOrigin } from "../webOrigins";
import { unavailable, useViewing } from "../view";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { toast } from "./Toasts";

export function WebOriginsCard({
  view,
  onSave,
}: {
  view: WebsocketOrigins | null;
  onSave: (written: WebsocketOrigins) => Promise<WebsocketOrigins>;
}) {
  const [origins, setOrigins] = useState<string[]>(view?.origins ?? []);
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const viewing = useViewing();

  useEffect(() => {
    if (view) setOrigins(view.origins);
  }, [view]);

  const problem = typed.trim() === "" ? null : addProblem(typed, origins);
  const changed = view !== null && !sameOrigins(origins, view.origins);

  const add = () => {
    if (typed.trim() === "" || problem) return;
    setOrigins(withOrigin(origins, typed));
    setTyped("");
    setError(null);
  };

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      const written = await onSave({ origins });
      setOrigins(written.origins);
      toast("Allowed web origins saved");
    } catch (failure) {
      // The server's own words, which name the entry it refused.
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Allowed web origins</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Websites that may open this organisation's browser SIP connection. An empty list enforces nothing.
      </p>
      {!view ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          <div className="notice">
            <Icon name="shield" />
            <span>{describeOrigins(origins)}</span>
          </div>
          {origins.length > 0 ? (
            <table className="table">
              <thead>
                <tr>
                  <th>Origin</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {origins.map((origin) => (
                  <tr key={origin}>
                    <td className="mono">{origin}</td>
                    <td style={{ textAlign: "right" }}>
                      <button
                        className="btn small"
                        type="button"
                        aria-label={`Remove ${origin}`}
                        title="Remove"
                        onClick={() => setOrigins(origins.filter((other) => other !== origin))}
                      >
                        <Icon name="trash" />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : null}
          <form
            className="row"
            style={{ flexWrap: "wrap", alignItems: "flex-end" }}
            onSubmit={(event) => {
              event.preventDefault();
              add();
            }}
          >
            <Field
              label="Origin"
              hint={`https://host or https://host:port, with no path. http only for localhost. At most ${MAX_ORIGINS}.`}
            >
              <input
                className={problem ? "input mono invalid" : "input mono"}
                value={typed}
                placeholder="https://shop.example.com"
                spellCheck={false}
                onChange={(event) => setTyped(event.target.value)}
              />
            </Field>
            <button className="btn" type="submit" disabled={typed.trim() === "" || problem !== null}>
              <Icon name="plus" /> Add origin
            </button>
          </form>
          {problem ? <span className="faint" style={{ fontSize: 12.5 }}>{problem}</span> : null}
          {error ? <div className="notice danger">{error}</div> : null}
          <div className="panel-foot">
            <button
              className="btn primary"
              type="button"
              disabled={!changed || busy}
              onClick={() => void save()}
              {...unavailable(viewing, "destructive")}
            >
              {busy ? "Saving…" : changed ? "Save" : "Saved"}
            </button>
          </div>
        </>
      )}
    </div>
  );
}
