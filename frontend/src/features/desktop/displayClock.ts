import {useEffect, useReducer, useSyncExternalStore} from 'react';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';

let value = 0, timer: number | undefined;
const listeners = new Set<() => void>();
const tick = () => { value = Date.now(); listeners.forEach(listener => listener()); };
let stopActivity:(()=>void)|undefined;
const clearTicker=()=>{window.clearInterval(timer);timer=undefined;};
const startTicker=()=>{
  clearTicker();
  if(!listeners.size||!isWindowVisible())return;
  tick();
  timer=window.setInterval(tick,1000);
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  if(listeners.size===1){
    startTicker();
    stopActivity=subscribeWindowActivity(activity=>{
      if(activity==='hidden')clearTicker();
      else if(activity==='foreground')startTicker();
    });
  }
  return () => {
    listeners.delete(listener);
    if(!listeners.size){clearTicker();stopActivity?.();stopActivity=undefined;}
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
    // Authority deadlines still run while hidden; resume rechecks wall time
    // after sleep instead of trusting the delayed display clock.
    const stop=subscribeWindowActivity(activity=>{if(activity==='foreground')schedule();});
    return () => {window.clearTimeout(timer);stop();};
  }, [next]);
  return now;
}
