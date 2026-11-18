// The signed-in user's own page: who they are here, what they may do, the extensions they hold, and the
// ways to change how they sign in. Every user has it; for a member it is half of what there is.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { CallForwarding, Extension, Me } from "../api/types";
import { CallsIn } from "../components/CallsIn";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { type Account, AccountActions } from "../components/SignedIn";
import { avatarTint, initials } from "../format";
import { sectionDescription, sectionLabel } from "../sections";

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
          {user.role === "member" ? (
            <div>
              <div className="nav-label" style={{ padding: 0, marginBottom: 6 }}>
                Granted to you
              </div>
              {user.sections.length ? (
                <ul className="stack-tight" style={{ margin: 0, paddingLeft: 18 }}>
                  {user.sections.map((section) => (
                    <li key={section}>
                      <span style={{ fontWeight: 500 }}>{sectionLabel(section)}</span>
                      {sectionDescription(section) ? <span className="faint"> {sectionDescription(section)}</span> : null}
                    </li>
                  ))}
                </ul>
              ) : (
                <span className="faint">Nothing beyond your own extensions, voicemail and calls. Ask an administrator for more.</span>
              )}
            </div>
          ) : null}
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
        {user.extensions.length ? <YourCalls numbers={user.extensions} /> : null}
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

/**
 * Do-not-disturb and forwards for the extensions the signed-in user holds. Read from the extensions list, which
 * shows a member only what they hold; the directory is an administrator's and is not loaded for a member.
 */
function YourCalls({ numbers }: { numbers: string[] }) {
  const [held, setHeld] = useState<Extension[]>([]);
  const load = useCallback(() => {
    api.extensions.list().then(
      (all) => setHeld(all.filter((extension) => numbers.includes(extension.number))),
      toastError,
    );
  }, [numbers]);
  useEffect(load, [load]);

  const replace = (updated: Extension) =>
    setHeld((current) => current.map((extension) => (extension.number === updated.number ? updated : extension)));
  const doNotDisturb = async (extension: Extension, on: boolean) => {
    try {
      replace(await api.extensions.setDoNotDisturb(extension.number, on));
      toast(on ? `Extension ${extension.number} is on do not disturb` : `Extension ${extension.number} takes calls again`);
    } catch (error) {
      toastError(error);
    }
  };
  const forwarding = async (extension: Extension, forwards: CallForwarding) => {
    try {
      replace(await api.extensions.setForwarding(extension.number, forwards));
      toast(`Forwards of extension ${extension.number} saved`);
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <>
      {held.map((extension) => (
        <div className="card panel stack" key={extension.number}>
          <div className="nav-label" style={{ padding: 0 }}>
            Extension {extension.number}
          </div>
          <CallsIn
            extension={extension}
            onDoNotDisturb={(on) => void doNotDisturb(extension, on)}
            onForwarding={(forwards) => void forwarding(extension, forwards)}
          />
        </div>
      ))}
    </>
  );
}
