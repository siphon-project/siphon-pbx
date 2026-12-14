// One log of the cluster, kept current: the newest page when it is opened or its filters change, then what is
// new since, read again on an interval (quick when following live, slow otherwise), and the page before on
// request. The merging is in `clusterLog.ts`; this is only the timing and the guard against a slow answer
// landing after the filters it was asked under have changed.

import { useCallback, useEffect, useRef, useState } from "react";
import type { ClusterLog, LogQuery } from "../api/types";
import { type LogView, followed, startView, withOlder } from "../clusterLog";

/** How often a log followed live is read again. */
export const LIVE_MS = 2_000;
/** How often it is read when not followed live: the same interval the rest of the System view uses. */
export const QUIET_MS = 30_000;

export interface ClusterLogState<Detail> {
  view: LogView<Detail> | null;
  /** A read of the page before the oldest line is in flight. */
  loadingOlder: boolean;
  /** The last read failed; the lines already held stay on screen. */
  failed: boolean;
  loadOlder: () => void;
}

export function useClusterLog<Detail, Page extends ClusterLog<Detail>>(
  read: (query: LogQuery) => Promise<Page>,
  filters: { level: string; node: string },
  live: boolean,
): ClusterLogState<Detail> {
  const [view, setView] = useState<LogView<Detail> | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [failed, setFailed] = useState(false);
  const held = useRef<LogView<Detail> | null>(null);
  // Bumped whenever the filters change, so an answer to an earlier question is dropped.
  const generation = useRef(0);
  const reading = useRef(read);
  reading.current = read;

  const keep = useCallback((next: LogView<Detail> | null) => {
    held.current = next;
    setView(next);
  }, []);

  // One read at a time, so two answers cannot land out of order and move the follow cursor backwards.
  const inFlight = useRef(false);

  const tick = useCallback(() => {
    if (inFlight.current) return;
    inFlight.current = true;
    const mine = generation.current;
    const current = held.current;
    const base: LogQuery = { level: filters.level || undefined, node: filters.node || undefined };
    reading
      .current(current ? { ...base, after: current.newest } : base)
      .then(
        (page) => {
          if (generation.current !== mine) return;
          setFailed(false);
          const now = held.current;
          keep(now ? followed(now, page) : startView(page));
        },
        () => {
          if (generation.current === mine) setFailed(true);
        },
      )
      .finally(() => {
        if (generation.current === mine) inFlight.current = false;
      });
  }, [filters.level, filters.node, keep]);

  // A new question: what was held answered another one, and so does any read still in flight for it.
  useEffect(() => {
    generation.current += 1;
    inFlight.current = false;
    keep(null);
    setFailed(false);
    tick();
  }, [tick, keep]);

  useEffect(() => {
    const timer = window.setInterval(tick, live ? LIVE_MS : QUIET_MS);
    return () => window.clearInterval(timer);
  }, [tick, live]);

  const loadOlder = useCallback(() => {
    const current = held.current;
    if (!current || current.older === null) return;
    const mine = generation.current;
    setLoadingOlder(true);
    reading
      .current({ level: filters.level || undefined, node: filters.node || undefined, before: current.older })
      .then(
        (page) => {
          if (generation.current === mine && held.current) keep(withOlder(held.current, page));
        },
        () => {
          if (generation.current === mine) setFailed(true);
        },
      )
      .finally(() => setLoadingOlder(false));
  }, [filters.level, filters.node, keep]);

  return { view, loadingOlder, failed, loadOlder };
}
