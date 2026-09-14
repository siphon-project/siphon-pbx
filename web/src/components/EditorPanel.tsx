// The panel beside a list that edits one thing: a title with a close button, the form, and its
// actions. Closing it unmounts the form, so whatever was not saved is dropped.

import { type ReactNode, useId } from "react";
import { Icon } from "./Icon";

export function EditorPanel({
  title,
  onClose,
  children,
  footer,
}: {
  title: ReactNode;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
}) {
  const heading = useId();
  return (
    <section className="card panel stack editor-panel" aria-labelledby={heading}>
      <div className="panel-head">
        <h2 id={heading}>{title}</h2>
        <button className="ghost" type="button" aria-label="Close" onClick={onClose}>
          <Icon name="close" size={14} />
        </button>
      </div>
      {children}
      {footer ? <div className="panel-foot">{footer}</div> : null}
    </section>
  );
}
