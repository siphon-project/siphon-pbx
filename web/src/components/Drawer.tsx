// A panel that slides over the right of a page to make or change one thing without leaving it: a
// title with a close button, the form, and its actions kept in view while the form scrolls. It covers
// its nearest positioned ancestor, in the flow editor the inspector. Escape or the close button closes
// it, and closing it unmounts the form, so whatever was not saved is dropped.

import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import { Icon } from "./Icon";

export function Drawer({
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
  const panel = useRef<HTMLElement>(null);
  // Read on the first render, before a field inside takes focus: where focus goes back to on closing.
  const [opener] = useState(() => (document.activeElement instanceof HTMLElement ? document.activeElement : null));

  useEffect(() => {
    const element = panel.current;
    // A field that asked for focus, such as a new schedule's name, keeps it; otherwise the drawer takes
    // it, so the keyboard carries on inside the drawer.
    if (element && !element.contains(document.activeElement)) element.focus();
    return () => {
      // Development runs effects twice with the drawer still in the document; only a real close counts.
      if (element?.isConnected) return;
      // Focus that was inside the drawer went with it. Focus someone moved elsewhere stays there.
      const focused = document.activeElement;
      if ((focused === null || focused === document.body) && opener?.isConnected) opener.focus();
    };
  }, [opener]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      // A dialog opened from the drawer, such as a delete to confirm, closes on Escape by itself. It
      // listens on the window, which hears the key after the document, so it is still open here.
      if (event.key === "Escape" && !document.querySelector('[aria-modal="true"]')) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <section ref={panel} className="drawer" role="dialog" aria-labelledby={heading} tabIndex={-1}>
      <div className="panel-head">
        <h2 id={heading}>{title}</h2>
        <button className="ghost" type="button" aria-label="Close" onClick={onClose}>
          <Icon name="close" size={14} />
        </button>
      </div>
      <div className="drawer-body stack">{children}</div>
      {footer ? <div className="panel-foot">{footer}</div> : null}
    </section>
  );
}
