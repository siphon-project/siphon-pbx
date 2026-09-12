// Short-lived messages in the corner: what just happened, or what went wrong.

import { useSyncExternalStore } from "react";
import { Icon } from "./Icon";

interface Toast {
  id: number;
  text: string;
  error: boolean;
}

let toasts: Toast[] = [];
let next = 1;
const listeners = new Set<() => void>();

function publish(): void {
  for (const listener of listeners) listener();
}

export function toast(text: string, options: { error?: boolean } = {}): void {
  const id = next++;
  toasts = [...toasts, { id, text, error: options.error ?? false }];
  publish();
  window.setTimeout(
    () => {
      toasts = toasts.filter((entry) => entry.id !== id);
      publish();
    },
    options.error ? 7000 : 3500,
  );
}

/** Show an error from anything thrown. */
export function toastError(error: unknown): void {
  toast(error instanceof Error ? error.message : String(error), { error: true });
}

export function Toasts() {
  const current = useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => toasts,
  );
  return (
    <div className="toasts" role="status" aria-live="polite">
      {current.map((entry) => (
        <div key={entry.id} className={entry.error ? "toast error" : "toast"}>
          <Icon name={entry.error ? "warning" : "check"} size={15} />
          <span>{entry.text}</span>
        </div>
      ))}
    </div>
  );
}
