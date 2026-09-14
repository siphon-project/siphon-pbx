// The operator console, at the operator address: the organisations on this siphon-pbx.

import { useEffect } from "react";
import { api } from "../api/client";
import type { Operator } from "../api/types";
import { Icon, Logo } from "../components/Icon";
import { toastError } from "../components/Toasts";
import { Link, match, navigate, useLocation } from "../router";
import { OrganisationPage } from "./Organisation";
import { Organisations } from "./Organisations";

export function Console({ operator, release, onSignedOut }: { operator: Operator; release: string; onSignedOut: () => void }) {
  const { path } = useLocation();

  useEffect(() => {
    if (!path.startsWith("/organisations")) navigate("/organisations", { replace: true });
  }, [path]);

  const opened = match("/organisations/:id", path);

  const signOut = async () => {
    try {
      await api.operator.signOut();
    } catch (error) {
      toastError(error);
    }
    onSignedOut();
  };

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
          <Link to="/organisations" className={path.startsWith("/organisations") ? "nav-item on" : "nav-item"}>
            <Icon name="people" size={17} strokeWidth={1.5} />
            Organisations
          </Link>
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
      <div className="content">{opened?.id ? <OrganisationPage id={opened.id} key={opened.id} /> : <Organisations />}</div>
    </div>
  );
}
