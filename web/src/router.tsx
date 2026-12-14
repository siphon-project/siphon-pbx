// Client-side routing over the History API: a path, a way to change it, and links.

import { appPath, appUrl } from "./base";
import { type MouseEvent, type ReactNode, useSyncExternalStore } from "react";

const CHANGE = "siphon-pbx:navigate";

function subscribe(onChange: () => void): () => void {
  window.addEventListener("popstate", onChange);
  window.addEventListener(CHANGE, onChange);
  return () => {
    window.removeEventListener("popstate", onChange);
    window.removeEventListener(CHANGE, onChange);
  };
}

/** The address as the app routes it: the base the server wrote into the page taken off the path. */
const snapshot = () => appPath(window.location.pathname) + window.location.search;

/** The current path and query, re-rendering on every change. */
export function useLocation(): { path: string; query: URLSearchParams } {
  const location = useSyncExternalStore(subscribe, snapshot);
  const url = new URL(location, window.location.origin);
  return { path: url.pathname, query: url.searchParams };
}

export function navigate(to: string, options: { replace?: boolean } = {}): void {
  if (to === snapshot()) return;
  if (options.replace) window.history.replaceState(null, "", appUrl(to));
  else window.history.pushState(null, "", appUrl(to));
  window.dispatchEvent(new Event(CHANGE));
}

/** The parameters of `pattern` (`/flows/:id`) in `path`, or null when it does not match. */
export function match(pattern: string, path: string): Record<string, string> | null {
  const expected = pattern.split("/").filter(Boolean);
  const actual = path.split("/").filter(Boolean);
  if (expected.length !== actual.length) return null;
  const params: Record<string, string> = {};
  for (const [index, part] of expected.entries()) {
    const value = actual[index] ?? "";
    if (part.startsWith(":")) params[part.slice(1)] = decodeURIComponent(value);
    else if (part !== value) return null;
  }
  return params;
}

export function Link({
  to,
  className,
  children,
  title,
  onFollow,
}: {
  to: string;
  className?: string;
  children: ReactNode;
  title?: string;
  /** What following the link does instead of going straight there, such as saving first. */
  onFollow?: (to: string) => void;
}) {
  const follow = (event: MouseEvent<HTMLAnchorElement>) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
    event.preventDefault();
    if (onFollow) onFollow(to);
    else navigate(to);
  };
  return (
    <a href={appUrl(to)} className={className} onClick={follow} title={title}>
      {children}
    </a>
  );
}
