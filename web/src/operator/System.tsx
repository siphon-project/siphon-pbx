// The system itself, for the operator: this build, every siphon-pbx instance running against the
// database, and whether calls go live.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { SystemInfo } from "../api/types";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { ago } from "../format";

export function SystemPage() {
  const [system, setSystem] = useState<SystemInfo | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.system().then((loaded) => {
      if (active) setSystem(loaded);
    }, toastError);
    return () => {
      active = false;
    };
  }, []);

  return (
    <>
      <Topbar title="System" />
      <div className="page">
        {!system ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="split">
            <div className="stack">
              <div className="card panel stack">
                <div className="panel-head">
                  <h2>Running instances</h2>
                </div>
                <div className="stack-tight">
                  {system.instances.map((instance) => (
                    <div key={instance.id} className="list-row">
                      <Icon name="server" size={15} />
                      <span className="mono">{instance.release}</span>
                      <span className="faint">schema {instance.schema_version}</span>
                      <span className="faint" style={{ marginLeft: "auto" }}>
                        started {ago(instance.started_at)}
                      </span>
                    </div>
                  ))}
                </div>
                {system.instances.length > 1 ? (
                  <div className="notice info">
                    <Icon name="server" />
                    <span>More than one instance is running: an upgrade is in progress, or siphon-pbx runs on several machines.</span>
                  </div>
                ) : null}
              </div>
            </div>
            <div className="stack">
              <div className="card panel stack">
                <div className="panel-head">
                  <h2>This build</h2>
                </div>
                <dl className="review">
                  <dt>Release</dt>
                  <dd className="mono">{system.release}</dd>
                  <dt>Schema</dt>
                  <dd className="mono">{system.schema_version}</dd>
                </dl>
              </div>
              <div className="card panel stack">
                <div className="panel-head">
                  <h2>Live calls</h2>
                </div>
                <div className={system.live_calls.connected ? "notice ok" : "notice warn"}>
                  <Icon name={system.live_calls.connected ? "check" : "warning"} />
                  <span>
                    {!system.live_calls.configured
                      ? "This siphon-pbx takes no live calls: no siphon-sip control plane is configured."
                      : !system.live_calls.connected
                        ? "Live calls are configured, but siphon-sip's control plane is not answering. Until it does, siphon-sip answers calls itself with 503."
                        : "Connected to siphon-sip's control plane."}
                  </span>
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </>
  );
}
