import {useEffect, useReducer, useSyncExternalStore} from 'react';

let value = 0, timer: number | undefined;
const listeners = new Set<() => void>();
const tick = () => { value = Date.now(); listeners.forEach(listener => listener()); };
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  if (timer === undefined) {
    tick();
    timer = window.setInterval(tick, 1000);
    document.addEventListener('visibilitychange', tick);
  }
  return () => {
    listeners.delete(listener);
    if (!listeners.size) {
      window.clearInterval(timer);
      timer = undefined;
      document.removeEventListener('visibilitychange', tick);
    }
  };
};
const idle = () => () => {};
const getClock = () => value;
const zero = () => 0;
/** Only a mounted elapsed/countdown display subscribes to the shared second.
 * getSnapshot is cached as required by useSyncExternalStore. */
export function useDisplayClock(active: boolean) {
  return useSyncExternalStore(active ? subscribe : idle, active ? getClock : zero, zero) || Date.now();
}

/** Parent authorization controls update at the next true deadline, not on every
 * display tick. Re-evaluate from wall time after a hidden/suspended window. */
export function useDeadlineClock(deadlines: readonly (string | null | undefined)[]) {
  const [, refresh] = useReducer(value => value + 1, 0);
  const now = Date.now();
  const next = deadlines.reduce<number>((first, date) => {
    const end = date ? Date.parse(date) : NaN;
    return end > now ? Math.min(end, first) : first;
  }, Infinity);
  useEffect(() => {
    if (!Number.isFinite(next)) return;
    let timer: number | undefined;
    const schedule = () => {
      window.clearTimeout(timer);
      const wait = next-Date.now();
      if(wait <= 0) refresh();
      else timer=window.setTimeout(schedule, Math.min(wait, 2_147_000_000));
    };
    schedule();
    document.addEventListener('visibilitychange', schedule);
    return () => {window.clearTimeout(timer); document.removeEventListener('visibilitychange', schedule);};
  }, [next]);
  return now;
}
