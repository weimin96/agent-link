import {useCallback,useRef,useSyncExternalStore} from 'react';
import type {AppStateSnapshot} from '../../lib/types';
import {disconnectedFacts} from './desktopFacts';

export interface SnapshotStore {
  subscribe:(listener:()=>void)=>()=>void;
  getSnapshot:()=>AppStateSnapshot;
  setSnapshot:(snap:AppStateSnapshot)=>void;
  patch:(patch:Partial<AppStateSnapshot>)=>void;
}

/** External slice store shared by workspace slots. Unchanged slices keep their
 * identity so useSyncExternalStore selectors bail out without touching App. */
export function createSnapshotStore(initial:AppStateSnapshot=disconnectedFacts):SnapshotStore{
  let value=initial;
  const listeners=new Set<()=>void>();
  const commit=(next:AppStateSnapshot)=>{
    if(Object.is(value,next))return;
    value=next;
    for(const listener of [...listeners])listener();
  };
  return {
    subscribe:listener=>{listeners.add(listener);return ()=>{listeners.delete(listener);};},
    getSnapshot:()=>value,
    setSnapshot:commit,
    patch:patch=>commit({...value,...patch}),
  };
}

export function shallowEqual(a:Record<string,unknown>,b:Record<string,unknown>):boolean{
  const left=Object.keys(a),right=Object.keys(b);
  if(left.length!==right.length)return false;
  for(const key of left)if(!Object.hasOwn(b,key)||!Object.is(a[key],b[key]))return false;
  return true;
}

/** Cached selector result: useSyncExternalStore never receives a fresh
 * unmemoized object per call. Custom isEqual retains the prior cached value. */
export function useSnapshotSelector<T>(
  store:SnapshotStore,
  selector:(snap:AppStateSnapshot)=>T,
  isEqual:(a:T,b:T)=>boolean=Object.is,
):T{
  const latest=useRef({selector,isEqual});
  latest.current={selector,isEqual};
  const cache=useRef<{value:T}|null>(null);
  const getSnapshot=useCallback(()=>{
    const {selector:select,isEqual:equal}=latest.current;
    const next=select(store.getSnapshot());
    if(cache.current&&equal(cache.current.value,next))return cache.current.value;
    cache.current={value:next};
    return next;
  },[store]);
  return useSyncExternalStore(store.subscribe,getSnapshot,getSnapshot);
}
