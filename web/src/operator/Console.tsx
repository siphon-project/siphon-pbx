// The operator console, at the operator address: the organisations on this siphon-pbx, every call
// captured, and the system itself.

import { type ReactNode, useEffect } from "react";
import { api } from "../api/client";
import type { Operator } from "../api/types";
import { Icon, type IconName, Logo } from "../components/Icon";
import { toastError } from "../components/Toasts";
import { Calls } from "../pages/Calls";
import { Link, match, navigate, useLocation } from "../router";
import { OrganisationPage } from "./Organisation";
import { Organisations } from "./Organisations";
import { SystemPage } from "./System";

const SECTIONS: { to: string; label: string; icon: IconName }[] = [
  { to: "/organisations", label: "Organisations", icon: "people" },
  { to: "/calls", label: "Calls", icon: "pulse" },
  { to: "/system", label: "System", icon: "server" },
];

export function Console({ operator, release, onSignedOut }: { operator: Operator; release: string; onSignedOut: () => void }) {
  const { path } = useLocation();

  useEffect(() => {
    if (!SECTIONS.some((section) => path.startsWith(section.to))) navigate("/organisations", { replace: true });
  }, [path]);

  const signOut = async () => {
    try {
      await api.operator.signOut();
    } catch (error) {
      toastError(error);
    }
    onSignedOut();
  };

  const opened = match("/organisations/:id", path);
  let page: ReactNode;
  if (opened?.id) page = <OrganisationPage id={opened.id} key={opened.id} />;
  else if (path.startsWith("/calls")) page = <Calls source={api.operator.captures} operator />;
  else if (path.startsWith("/system")) page = <SystemPage />;
  else page = <Organisations />;

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <Logo />
          <div className="wordmark">
            SIPhon <b>PBX</b>
            <span className="tag">operator</span>
          </div>
        </div>
        <nav className="nav" aria-label="Main">
          <div className="nav-label">System</div>
          {SECTIONS.map((section) => (
            <Link key={section.to} to={section.to} className={path.startsWith(section.to) ? "nav-item on" : "nav-item"}>
              <Icon name={section.icon} size={17} strokeWidth={1.5} />
              {section.label}
            </Link>
          ))}
        </nav>
        <div className="sidebar-foot">
          <span className="row" style={{ justifyContent: "space-between" }}>
            <span title={operator.email} style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {operator.name}
            </span>
            <button className="link" type="button" onClick={() => void signOut()}>
              Sign out
            </button>
          </span>
          <span>siphon-pbx {release}</span>
        </div>
      </aside>
      <div className="content">{page}</div>
    </div>
  );
}
