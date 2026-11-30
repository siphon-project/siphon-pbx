// The websites allowed to open the organisation's browser SIP connection. The same card in the organisation's
// settings and on the operator's page for one organisation, where it is recorded in the organisation's audit log
// as the operator.

import { useEffect, useState } from "react";
import type { WebsocketOrigins } from "../api/types";
import { unavailable, useViewing } from "../view";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { toast } from "./Toasts";

/** What the list does, in one sentence. */
export function describeOrigins(origins: string[]): string {
  return origins.length === 0
    ? "No list: any website may open this organisation's browser SIP connection."
    : "Only this organisation's own addresses and the origins below may open a browser SIP connection; any other website gets a 403. A client that is not a browser is not affected.";
}

/** Whether two lists hold the same entries, whatever order they were written in. */
export function sameOrigins(left: string[], right: string[]): boolean {
  return left.length === right.length && [...left].sort().join("\n") === [...right].sort().join("\n");
}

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

  const changed = view !== null && !sameOrigins(origins, view.origins);

  const add = () => {
    // Nothing else is checked here: the server judges what an origin is and says why it refuses one.
    if (typed.trim() === "") return;
    setOrigins([...origins, typed.trim()]);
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
                {origins.map((origin, index) => (
                  <tr key={index}>
                    <td className="mono">{origin}</td>
                    <td style={{ textAlign: "right" }}>
                      <button
                        className="btn small"
                        type="button"
                        aria-label={`Remove ${origin}`}
                        title="Remove"
                        onClick={() => setOrigins(origins.filter((_, at) => at !== index))}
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
              hint="https://host or https://host:port, with no path. http only for localhost. At most 32."
            >
              <input
                className="input mono"
                value={typed}
                placeholder="https://shop.example.com"
                spellCheck={false}
                onChange={(event) => setTyped(event.target.value)}
              />
            </Field>
            <button className="btn" type="submit" disabled={typed.trim() === ""}>
              <Icon name="plus" /> Add origin
            </button>
          </form>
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
