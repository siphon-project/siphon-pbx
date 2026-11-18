import { type ReactNode, createContext, useContext, useEffect } from "react";
import { setPageTitle } from "../brand";
import { AccountMenu, type Account } from "./SignedIn";

/** The signed-in account supplied by either console shell. */
export const AccountContext = createContext<Account | null>(null);

/** A page's title, which also names the browser tab while the page is shown: `<title> - <product>`. */
export function usePageTitle(title: string | undefined): void {
  useEffect(() => {
    setPageTitle(title);
    return () => setPageTitle(undefined);
  }, [title]);
}

export function Topbar({ title, note, actions }: { title: string; note?: ReactNode; actions?: ReactNode }) {
  usePageTitle(title);
  const account = useContext(AccountContext);
  return (
    <header className="topbar">
      <h1>{title}</h1>
      {note ? (
        <span className="faint" style={{ fontSize: 12.5 }}>
          {note}
        </span>
      ) : null}
      {actions ? <div className="actions">{actions}</div> : null}
      {account ? <AccountMenu {...account} /> : null}
    </header>
  );
}

const WINDOWS = [
  { hours: 1, label: "Last hour" },
  { hours: 24, label: "Last day" },
  { hours: 24 * 7, label: "Last week" },
];

/** How far back a list of calls looks. */
export function WindowPicker({ hours, onChange }: { hours: number; onChange: (hours: number) => void }) {
  return (
    <div className="seg" style={{ width: 300 }}>
      {WINDOWS.map((window) => (
        <button key={window.hours} type="button" className={hours === window.hours ? "on" : ""} onClick={() => onChange(window.hours)}>
          {window.label}
        </button>
      ))}
    </div>
  );
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <strong>{title}</strong>
      {children}
    </div>
  );
}
