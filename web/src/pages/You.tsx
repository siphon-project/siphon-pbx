// The signed-in user's own page: who they are here, what they may do, the extensions they hold, and the
// ways to change how they sign in. Every user has it; for a member it is half of what there is.

import type { Me } from "../api/types";
import { Topbar } from "../components/Page";
import { type Account, AccountActions } from "../components/SignedIn";
import { avatarTint, initials } from "../format";

export function You({ me, account }: { me: Me; account: Account }) {
  const user = me.user;
  if (!user) return null;
  return (
    <>
      <Topbar title="You" note={me.organisation.name} />
      <div className="page stack">
        <div className="card panel stack">
          <div className="row" style={{ gap: 12 }}>
            <span className="avatar" style={avatarTint(user.email)}>
              {initials(user.name)}
            </span>
            <span>
              <span style={{ fontWeight: 600, display: "block" }}>{user.name}</span>
              <span className="mono faint" style={{ fontSize: 12.5 }}>
                {user.email}
              </span>
            </span>
            <span className={user.role === "admin" ? "pill ok" : "pill idle"} style={{ marginLeft: "auto" }}>
              {user.role === "admin" ? "Administrator" : "Member"}
            </span>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            {user.role === "admin"
              ? "You set this organisation up: its phones, numbers, call flows and people."
              : "You hear the voicemail of the extensions you hold. An administrator decides which those are."}
          </p>
          <div>
            <div className="nav-label" style={{ padding: 0, marginBottom: 6 }}>
              Your extensions
            </div>
            {user.extensions.length ? (
              <span className="mono">{user.extensions.join(", ")}</span>
            ) : (
              <span className="faint">None yet.</span>
            )}
          </div>
        </div>
        <div className="card panel stack">
          <div className="nav-label" style={{ padding: 0 }}>
            Signing in
          </div>
          <AccountActions {...account} />
        </div>
      </div>
    </>
  );
}
