import {useEffect,useRef} from 'react';
import type {SharedChangeBatch,SharedCliApi,SharedEventCursor} from '../../lib/types';

type Signal={available:boolean;batch?:SharedChangeBatch};
type Listener=(signal:Signal)=>void;

/** Exactly one local long-poll per API object even with several mounted
 * surfaces; failures/restarts invalidate snapshots, no implicit daemon start. */
export class SharedEventHub {
  private listeners=new Set<Listener>();
  private generation=0;
  private running=false;
  private available=false;
  constructor(private api:SharedCliApi){}
  subscribe(listener:Listener){
    this.listeners.add(listener);
    if(this.running&&this.available)listener({available:true});
    if(!this.running){
      this.running=true;
      void this.loop(++this.generation);
    }
    return ()=>{
      this.listeners.delete(listener);
      // The current invocation is bounded by the local core. Let it settle
      // before starting another even if a surface immediately remounts.
    };
  }
  private emit(signal:Signal){for(const listener of this.listeners){listener(signal);}}
  private async loop(generation:number){
    let cursor:SharedEventCursor|null=null;
    let reportedFailure=false;
    while(generation===this.generation&&this.listeners.size){
      try{
        if(!this.api.watchChanges)throw Error('local change notifications unavailable');
        const batch=await this.api.watchChanges(cursor,5000);
        if(generation!==this.generation)break;
        // A stale cursor cannot certify a view. Reset on any epoch change or
        // revision rollback even if a malformed peer forgot the reset bit.
        const reset=batch.reset||!cursor||cursor.epoch!==batch.cursor.epoch||batch.cursor.revision<cursor.revision;
        const first=!this.available;
        cursor=batch.cursor;this.available=true;reportedFailure=false;
        if(first||reset||batch.scopes.length)this.emit({available:true,batch:{...batch,reset}});
        // Defensive: avoid a tight loop against an unexpectedly immediate
        // empty response (old/mock local core).
        await new Promise<void>(resolve=>setTimeout(resolve,150));
      }catch{
        if(generation!==this.generation)break;
        cursor=null;this.available=false;
        if(!reportedFailure){reportedFailure=true;this.emit({available:false});}
        await new Promise<void>(resolve=>setTimeout(resolve,3000));
      }
    }
    if(generation===this.generation){
      this.running=false;this.available=false;
      if(this.listeners.size){this.running=true;void this.loop(++this.generation);}
    }
  }
}
const hubs=new WeakMap<SharedCliApi,SharedEventHub>();
function hub(api:SharedCliApi){let existing=hubs.get(api);if(!existing){existing=new SharedEventHub(api);hubs.set(api,existing);}return existing;}

/** Coalesced invalidation and initial/fallback/calibration snapshots. The
 * callback reads the authoritative state, not business data from events. */
export function useSharedRefresh(
  api:SharedCliApi|undefined,
  refresh:(batch?:SharedChangeBatch)=>Promise<void>,
  relevant:(batch:SharedChangeBatch)=>boolean,
  fallbackMs:number,
  enabled=true,
){
  const filter=useRef(relevant);filter.current=relevant;
  useEffect(()=>{
    if(!enabled||!api)return;
    let alive=true,connected=false,running=false,dirty=false;
    let pending:SharedChangeBatch|undefined;
    let queued:number|undefined,calibration:number|undefined;
    const schedule=()=>{
      if(!alive||running||queued!==undefined)return;
      queued=window.setTimeout(()=>{queued=undefined;void drain();},250);
    };
    const drain=async()=>{
      if(!alive||running||!dirty)return;
      running=true;dirty=false;
      const batch=pending;pending=undefined;
      try{await refresh(batch);}catch{/* authoritative refresh reports its own error */}
      finally{running=false;if(dirty)schedule();}
    };
    const invalidate=(batch?:SharedChangeBatch,immediate=false)=>{
      if(!alive)return;
      if(!dirty)pending=batch;
      else if(!pending||!batch||pending.reset||batch.reset)pending=undefined;
      else {
        const scopes=new Map([...pending.scopes,...batch.scopes].map(scope=>[scope.kind+':'+(scope.session_id??''),scope]));
        pending=scopes.size>256?undefined:{cursor:batch.cursor,reset:false,scopes:[...scopes.values()]};
      }
      dirty=true;
      if(immediate)void drain();else schedule();
    };
    const calibrate=()=>{
      window.clearTimeout(calibration);
      // Background surfaces still receive real invalidation events, but
      // periodic reconciliation is less frequent until the page is visible.
      const interval=connected?15000:fallbackMs;
      if(alive)calibration=window.setTimeout(()=>{invalidate(undefined,true);calibrate();},document.visibilityState==='hidden'?Math.max(15000,interval*4):interval);
    };
    const visible=()=>{
      calibrate();
      if(document.visibilityState==='visible')invalidate(undefined,true);
    };
    document.addEventListener('visibilitychange',visible);
    invalidate(undefined,true);calibrate();
    const unsubscribe=api.watchChanges?hub(api).subscribe(signal=>{
      const stateChanged=connected!==signal.available;connected=signal.available;
      if(stateChanged)calibrate();
      if(signal.batch&&(signal.batch.reset||filter.current(signal.batch)))invalidate(signal.batch);
      else if(stateChanged)invalidate();
    }):()=>{};
    return()=>{alive=false;unsubscribe();document.removeEventListener('visibilitychange',visible);window.clearTimeout(queued);window.clearTimeout(calibration);};
  },[api,refresh,fallbackMs,enabled]);
}
