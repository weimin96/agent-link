import {useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject} from 'react';
import type {DesktopBridge} from '../../lib/bridge';
import type {AppStateSnapshot} from '../../lib/types';
import {SnapshotOrder} from './snapshotOrder';
import {isWindowVisible, refreshNativeWindowVisibility, subscribeWindowActivity} from '../../lib/windowActivity';

type Selection = {id: string; sessionId: string} | null;
type Options = {
  bridge: DesktopBridge; apply: (snap: AppStateSnapshot) => void;
  selected: RefObject<Selection>; stopping: RefObject<boolean>;
  connected: boolean; watching: boolean;
};
const always = () => true;
// Mirrors Section::Connection (bit 0) and Section::Settings (bit 1) in
// apps/desktop/src/state_delta.rs. Payloads carry `urgent` explicitly; the mask
// is only a compatibility hint when `urgent` is omitted.
const URGENT_SECTIONS = 0b11;

export function useDesktopSnapshot({bridge, apply, selected, stopping, connected, watching}: Options) {
  const owner = useMemo(() => ({bridge, order:new SnapshotOrder()}), [bridge]);
  const {order} = owner;
  const active = useRef<typeof owner | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [events, setEvents] = useState(false);
  useLayoutEffect(() => {
    active.current = owner;
    return () => { active.current = null; order.retire(); };
  }, [order, owner]);

  const read = useCallback((current = always) => {
    const selection = selected.current;
    if (active.current !== owner || !current()) return Promise.resolve(null);
    return order.read(() => bridge.getAppState(selection),
      () => active.current === owner && selected.current === selection && current(),
      apply, reason => setError(reason === null ? null : String(reason)));
  }, [apply, bridge, order, owner, selected]);
  const retire = useCallback(() => order.retire(), [order]);

  // Events and calibration share a single flight plus a dirty bit. Even a
  // slow IPC cannot turn a burst into a backlog of per-event native reads.
  const pump = useMemo(() => {
    let running = false, dirty = false;
    return async () => {
      if (active.current !== owner || stopping.current) return;
      dirty = true;
      if (running) return;
      running = true;
      try {
        while (dirty && active.current === owner && !stopping.current) {
          dirty = false;
          try { await read(() => !stopping.current); } catch { /* read records its own error */ }
        }
      } finally { running = false; }
    };
  }, [owner, read, stopping]);

  useEffect(() => { void pump(); }, [pump]);
  useEffect(() => {
    setEvents(false);
    if (!connected || !bridge.subscribeStateChanges) return;
    let alive = true, unlisten: (() => void) | undefined;
    void bridge.subscribeStateChanges((change) => {
      if (!alive) return;
      const urgent = change?.urgent ?? (change?.changed_sections !== undefined
        ? (change.changed_sections & URGENT_SECTIONS) !== 0
        : true);
      // Skipping a hint never consumes data: bridge cursors only advance inside
      // readState, so the next pump reads every section committed since then.
      if (!isWindowVisible() && !urgent) return;
      void pump();
    }).then(dispose => {
      if (!alive) { dispose(); return; }
      unlisten = dispose;
      setEvents(true);
      void pump(); // close the initial snapshot/listener registration gap
    }).catch(() => { /* retain polling fallback */ });
    return () => { alive = false; unlisten?.(); };
  }, [bridge, connected, pump]);
  useEffect(() => {
    if (!connected) return;
    let timer: number | undefined;
    let alive = true;
    const schedule = () => {
      window.clearTimeout(timer);
      // With native push active, a hidden window has no periodic display
      // timer. Real authority/approval changes push immediately; everything
      // else is read once on foreground return. Without native push retain
      // the bounded fallback poll.
      if (!isWindowVisible() && events) return;
      const delay = watching ? (events ? 5000 : 1000) : 15000;
      timer = window.setTimeout(() => {
        // Native visibility is authoritative on platforms where the WebView
        // never receives visibilitychange. Probe before a display-only state
        // request; urgent pushes and the no-subscription fallback still run.
        void refreshNativeWindowVisibility().then(visible => {
          if (!alive) return;
          if (visible || !events) void pump();
          schedule();
        });
      }, delay);
    };
    const unsubscribe = subscribeWindowActivity(activity => {
      schedule();
      // Focus/pageshow includes recovery from OS suspend. This only refreshes
      // projection state; native grants, revocation and transfer lifetime run
      // independently of the window's visibility.
      if (activity === 'foreground') void pump();
    });
    schedule();
    return () => { alive = false; window.clearTimeout(timer); unsubscribe(); };
  }, [connected, events, pump, watching]);
  return {read, retire, error, events};
}
