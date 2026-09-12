// Start-up and the shell: setup until it is done, then sign-in, then the app.

import { type ReactNode, useCallback, useEffect, useState } from "react";
import { ApiError, api, whenUnauthorized } from "./api/client";
import type { Me } from "./api/types";
import { Icon, type IconName, Logo } from "./components/Icon";
import { Toasts } from "./components/Toasts";
import { clearDirectory, useDirectory } from "./directory";
import { FlowEditor } from "./editor/FlowEditor";
import { Calls } from "./pages/Calls";
import { Extensions } from "./pages/Extensions";
import { Flows } from "./pages/Flows";
import { Mailboxes } from "./pages/Mailboxes";
import { Prompts } from "./pages/Prompts";
import { Queues } from "./pages/Queues";
import { Schedules } from "./pages/Schedules";
import { Settings } from "./pages/Settings";
import { SetupWizard } from "./pages/Setup";
import { SignIn } from "./pages/SignIn";
import { Toggles } from "./pages/Toggles";
import { Link, match, navigate, useLocation } from "./router";

type Boot =
  | { state: "loading" }
  | { state: "setup" }
  | { state: "signed-out" }
  | { state: "signed-in"; me: Me; release: string }
  | { state: "unreachable"; message: string };

export function App() {
  const [boot, setBoot] = useState<Boot>({ state: "loading" });
  const [release, setRelease] = useState("");

  const start = useCallback(async () => {
    try {
      const status = await api.status();
      setRelease(status.release);
      if (status.setup_required) {
        setBoot({ state: "setup" });
        return;
      }
      try {
        const me = await api.me();
        setBoot({ state: "signed-in", me, release: status.release });
      } catch (error) {
        if (error instanceof ApiError && error.status === 401) setBoot({ state: "signed-out" });
        else throw error;
      }
    } catch (error) {
      setBoot({ state: "unreachable", message: error instanceof Error ? error.message : String(error) });
    }
  }, []);

  useEffect(() => {
    whenUnauthorized(() => {
      clearDirectory();
      setBoot({ state: "signed-out" });
    });
    void start();
  }, [start]);

  const signedIn = (me: Me) => {
    setBoot({ state: "signed-in", me, release });
    const { pathname } = window.location;
    if (pathname === "/setup" || pathname === "/sign-in") navigate("/flows", { replace: true });
  };

  let body: ReactNode;
  switch (boot.state) {
    case "loading":
      body = <div className="loading">Loading…</div>;
      break;
    case "unreachable":
      body = (
        <div className="center">
          <div className="card auth-card stack">
            <Logo />
            <h1 style={{ fontSize: 18 }}>siphon-pbx cannot be reached</h1>
            <p className="muted" style={{ margin: 0 }}>
              {boot.message}
            </p>
            <button className="btn primary" type="button" onClick={() => void start()}>
              Try again
            </button>
          </div>
        </div>
      );
      break;
    case "setup":
      body = <SetupWizard onDone={signedIn} />;
      break;
    case "signed-out":
      body = <SignIn onSignedIn={signedIn} />;
      break;
    case "signed-in":
      body = (
        <Shell
          me={boot.me}
          release={boot.release}
          onSignedOut={() => {
            clearDirectory();
            setBoot({ state: "signed-out" });
          }}
        />
      );
      break;
  }
  return (
    <>
      {body}
      <Toasts />
    </>
  );
}

interface NavEntry {
  to: string;
  label: string;
  icon: IconName;
  count?: number;
}

function Shell({ me, release, onSignedOut }: { me: Me; release: string; onSignedOut: () => void }) {
  const { path } = useLocation();
  const directory = useDirectory();

  useEffect(() => {
    if (path === "/" || path === "/setup" || path === "/sign-in") navigate("/flows", { replace: true });
  }, [path]);

  const editor = match("/flows/:id", path);
  if (editor?.id) return <FlowEditor id={editor.id} key={editor.id} />;

  const sections: { label: string; entries: NavEntry[] }[] = [
    {
      label: "Overview",
      entries: [{ to: "/calls", label: "Calls", icon: "pulse" }],
    },
    {
      label: "Routing",
      entries: [
        { to: "/flows", label: "Flows", icon: "flows" },
        { to: "/schedules", label: "Schedules", icon: "calendar", count: directory.schedules.length },
        { to: "/overrides", label: "Overrides", icon: "toggle", count: directory.toggles.length },
      ],
    },
    {
      label: "People",
      entries: [
        { to: "/extensions", label: "Extensions", icon: "phone", count: directory.extensions.length },
        { to: "/queues", label: "Queues", icon: "queue", count: directory.queues.length },
        { to: "/voicemail", label: "Voicemail", icon: "voicemail", count: directory.mailboxes.length },
      ],
    },
    {
      label: "Media",
      entries: [{ to: "/prompts", label: "Prompts", icon: "speaker", count: directory.prompts.length }],
    },
    { label: "System", entries: [{ to: "/settings", label: "Settings", icon: "settings" }] },
  ];

  let page: ReactNode;
  if (path.startsWith("/calls")) page = <Calls />;
  else if (path.startsWith("/flows")) page = <Flows />;
  else if (path.startsWith("/schedules")) page = <Schedules />;
  else if (path.startsWith("/overrides")) page = <Toggles />;
  else if (path.startsWith("/extensions")) page = <Extensions />;
  else if (path.startsWith("/queues")) page = <Queues />;
  else if (path.startsWith("/voicemail")) page = <Mailboxes />;
  else if (path.startsWith("/prompts")) page = <Prompts />;
  else if (path.startsWith("/settings")) page = <Settings me={me} onSignedOut={onSignedOut} />;
  else page = <Flows />;

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
            <span className="tag" title={me.organisation.name}>
              {me.organisation.name}
            </span>
          </div>
        </div>
        <nav className="nav" aria-label="Main">
          {sections.map((section) => (
            <div key={section.label} style={{ display: "contents" }}>
              <div className="nav-label">{section.label}</div>
              {section.entries.map((entry) => (
                <Link key={entry.to} to={entry.to} className={path.startsWith(entry.to) ? "nav-item on" : "nav-item"}>
                  <Icon name={entry.icon} size={17} strokeWidth={1.5} />
                  {entry.label}
                  {entry.count !== undefined && directory.loaded ? <span className="count">{entry.count}</span> : null}
                </Link>
              ))}
            </div>
          ))}
        </nav>
        <div className="sidebar-foot">
          <span
            className="row"
            style={{ gap: 7 }}
            title="Calls reach siphon-pbx through siphon-sip's control plane, which does not have the pieces the PBX needs yet. Everything here can be built, published and simulated."
          >
            <span className="dot" style={{ background: "var(--warn)" }} />
            live calls not connected
          </span>
          <span>siphon-pbx {release}</span>
        </div>
      </aside>
      <div className="content">{page}</div>
    </div>
  );
}
