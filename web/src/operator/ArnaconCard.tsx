// The deployment as an Arnacon app endpoint, as the operator sees it. Whether it is one is the deployment's
// (SIPHON_PBX_ARNACON_DOMAIN and the Arnacon compose layer), so there is nothing to set here; which extension an
// app identity calls as is the organisation's own, on its Arnacon page.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { ArnaconDeployment } from "../api/types";
import { Icon } from "../components/Icon";
import { toastError } from "../components/Toasts";

export function ArnaconCard() {
  const [deployment, setDeployment] = useState<ArnaconDeployment | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.arnacon().then(
      (loaded) => {
        if (active) setDeployment(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  if (!deployment) {
    return (
      <div className="card panel stack">
        <div className="panel-head">
          <h2>Arnacon</h2>
        </div>
        <span className="muted">Loading…</span>
      </div>
    );
  }
  return <ArnaconDeploymentCard deployment={deployment} />;
}

/** The card once the deployment is known. */
export function ArnaconDeploymentCard({ deployment }: { deployment: ArnaconDeployment }) {
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Arnacon</h2>
      </div>
      {!deployment.enabled || !deployment.domain ? (
        <div className="notice">
          <Icon name="warning" />
          <span>
            This deployment is not an Arnacon app endpoint. Set SIPHON_PBX_ARNACON_DOMAIN, with the Arnacon compose
            layer, before an organisation can bind app identities to its extensions.
          </span>
        </div>
      ) : (
        <>
          <p className="muted" style={{ margin: 0 }}>
            The organisation's administrator binds app identities to its extensions on its Arnacon page. Each
            identity is reached as <span className="mono">sip:&lt;identity&gt;@{deployment.domain}</span>.
          </p>
          <dl className="review">
            <dt>App domain</dt>
            <dd className="mono">{deployment.domain}</dd>
            <dt>DNS</dt>
            <dd>
              An A or AAAA record for <span className="mono">{deployment.domain}</span> at this deployment's public
              address. The TLS proxy takes a certificate for it.
            </dd>
          </dl>
          <div className="notice">
            <Icon name="warning" />
            <span>
              Sign-in and wake are refused for now: this release cannot yet check an app's signature or push to
              its device, and calls from the app are not routed yet.
            </span>
          </div>
        </>
      )}
    </div>
  );
}
