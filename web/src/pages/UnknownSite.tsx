// A host siphon-pbx serves nothing at: it is not the operator address, and no organisation answers on
// it. Nothing about the organisations on this siphon-pbx is shown.

import { Logo } from "../components/Icon";

export function UnknownSite() {
  return (
    <div className="center">
      <div className="card auth-card stack">
        <div className="row" style={{ gap: 11 }}>
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
          </div>
        </div>
        <div>
          <h1 style={{ fontSize: 20 }}>Nothing is set up here</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            No organisation opens at <span className="mono">{window.location.hostname}</span>. Check the address you were
            given. If you run this siphon-pbx, give the address to an organisation in the operator console.
          </p>
        </div>
      </div>
    </div>
  );
}
