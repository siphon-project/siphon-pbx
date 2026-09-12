import type { ReactNode } from "react";

export function Topbar({ title, note, actions }: { title: string; note?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="topbar">
      <h1>{title}</h1>
      {note ? (
        <span className="faint" style={{ fontSize: 12.5 }}>
          {note}
        </span>
      ) : null}
      {actions ? <div className="actions">{actions}</div> : null}
    </header>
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
