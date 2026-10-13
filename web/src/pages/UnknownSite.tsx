// A host this server serves nothing at: it is not the operator address, and no organisation answers on
// it. Nothing is shown about the organisations here, and nothing about the product either: no wordmark,
// no logo, no name. The API tells such a host nothing, and neither does the page.

export function UnknownSite({ host = window.location.hostname }: { host?: string }) {
  return (
    <div className="center">
      <div className="card auth-card stack">
        <div>
          <h1 style={{ fontSize: 20 }}>Nothing is set up here</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            No organisation opens at <span className="mono">{host}</span>. Check the address you were given. If you
            run this server, give the address to an organisation in the operator console.
          </p>
        </div>
      </div>
    </div>
  );
}
