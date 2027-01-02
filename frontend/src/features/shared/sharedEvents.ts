import {useEffect,useRef} from 'react';
import type {SharedChangeBatch,SharedCliApi,SharedDaemonChange,SharedDaemonSnapshot,SharedEventCursor} from '../../lib/types';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';

export interface SharedSignal {
  daemonPresent:boolean;
  available:boolean;
  batch?:SharedChangeBatch;
  statusChanged?:boolean;
  calibration?:boolean;
  replay?:boolean;
}
type Listener=(signal:SharedSignal)=>void;

const COALESCE_MS=250;
const CONNECTED_CALIBRATION_MS=15000;
const ABSENT_CALIBRATION_MS=60000;
const FOREGROUND_MIN_GAP_MS=5000;
const LEGACY_RETRY_BASE_MS=3000;
const LEGACY_RETRY_MAX_VISIBLE_MS=30000;
const LEGACY_RETRY_MAX_HIDDEN_MS=60000;

/** One shared-daemon observer per API object. With the desktop's native observer
 * transport, only one Rust task probes endpoints and long-polls changes; idle
 * keepalives never reach React. Legacy `watchChanges` APIs (tests/alternate hosts)
 * share one bounded-backoff loop, never one loop per mounted surface. */
export class SharedEventHub {
  private listeners=new Set<Listener>();
  private daemonPresent=false;
  private available=false;
  private lastCursor:SharedEventCursor|null=null;
  private lastSeq=0;
  private nativeStarted=false;
  private nativeGeneration=0;
  private legacyRunning=false;
  private legacyWake:(()=>void)|null=null;
  private timer:number|undefined;
  private lastCalibrationAt=0;
  private lastDiscoveryWake=-Infinity;
  private unsubActivity:(()=>void)|undefined;

  constructor(private api:SharedCliApi){
    this.lastCalibrationAt=Date.now();
  }

  subscribe(listener:Listener){
    this.listeners.add(listener);
    listener({daemonPresent:this.daemonPresent,available:this.available,replay:true});
    if(this.listeners.size===1)this.startShared();
    this.scheduleTimer();
    return ()=>{
      this.listeners.delete(listener);
      if(this.listeners.size===0)this.stopShared();
    };
  }

  private hidden(){
    return typeof document!=='undefined'&&document.visibilityState==='hidden';
  }

  private startShared(){
    this.unsubActivity=subscribeWindowActivity(activity=>{
      if(activity==='hidden'){this.scheduleTimer();return;}
      if(activity!=='foreground')return;
      // This is a probe, not consumption of a known state change. Visibility,
      // focus and pageshow can fire together; only discovery is throttled.
      const now=Date.now();
      if(now-this.lastDiscoveryWake>=FOREGROUND_MIN_GAP_MS){
        this.lastDiscoveryWake=now;
        void Promise.resolve(this.api.wakeDaemonDiscovery?.()).catch(()=>{});
        this.legacyWake?.();
      }
      if(now-this.lastCalibrationAt>=FOREGROUND_MIN_GAP_MS)this.emitCalibration();
      else this.scheduleTimer();
    });
    if(this.api.subscribeDaemonChanges&&this.api.daemonSnapshot){
      if(!this.nativeStarted){this.nativeStarted=true;this.startNative(++this.nativeGeneration);}
    }else if(this.api.watchChanges&&!this.legacyRunning){
      void this.legacyLoop();
    }
  }

  private stopShared(){
    window.clearTimeout(this.timer);this.timer=undefined;
    this.unsubActivity?.();this.unsubActivity=undefined;
    // Interrupt a legacy retry sleep so an idle hub settles immediately once
    // the last surface unmounts. Native observation stays subscribed once per
    // API object and emits nothing while `listeners` is empty.
    this.legacyWake?.();
  }

  private emit(signal:SharedSignal){
    for(const listener of [...this.listeners])listener(signal);
  }

  private emitCalibration(){
    if(!this.listeners.size)return;
    this.lastCalibrationAt=Date.now();
    this.emit({daemonPresent:this.daemonPresent,available:this.available,calibration:true});
    this.scheduleTimer();
  }

  /** Hub-owned single calibration clock. While hidden there are no periodic
   * shared calibration ticks at all; native push delivers what matters. */
  private scheduleTimer(){
    window.clearTimeout(this.timer);this.timer=undefined;
    if(!this.listeners.size||this.hidden())return;
    const interval=this.available?Math.max(CONNECTED_CALIBRATION_MS,ABSENT_CALIBRATION_MS/4):ABSENT_CALIBRATION_MS;
    this.timer=window.setTimeout(()=>{
      this.timer=undefined;
      if(!this.listeners.size)return;
      this.emitCalibration();
    },interval);
  }

  private startNative(generation:number){
    const apply=(value:SharedDaemonSnapshot|SharedDaemonChange,isEvent:boolean)=>{
      if(this.nativeGeneration!==generation)return;
      this.applyNative(value,isEvent);
    };
    Promise.resolve(this.api.subscribeDaemonChanges!(change=>apply(change,true)))
      .then(unlisten=>{
        if(this.nativeGeneration!==generation){unlisten();return;}
        return Promise.resolve(this.api.daemonSnapshot!()).then(snapshot=>apply(snapshot,false));
      })
      .catch(()=>{
        if(this.nativeGeneration!==generation)return;
        const changed=this.available||this.daemonPresent;
        this.daemonPresent=false;this.available=false;this.scheduleTimer();
        if(changed)this.emit({daemonPresent:false,available:false,statusChanged:true});
      });
  }

  private applyNative(value:SharedDaemonSnapshot|SharedDaemonChange,isEvent:boolean){
    if(isEvent&&value.seq<=this.lastSeq&&value.seq!==0)return;
    if(value.seq<this.lastSeq)return;
    if(value.seq>this.lastSeq)this.lastSeq=value.seq;

    const nextPresent=value.endpointPresent;
    const nextAvailable=value.watching;
    const statusChanged=nextPresent!==this.daemonPresent||nextAvailable!==this.available;
    this.daemonPresent=nextPresent;this.available=nextAvailable;
    if(statusChanged)this.scheduleTimer();

    const rawBatch='batch' in value?value.batch??undefined:undefined;
    if(rawBatch){
      const reset=rawBatch.reset||!this.lastCursor||this.lastCursor.epoch!==rawBatch.cursor.epoch||rawBatch.cursor.revision<this.lastCursor.revision;
      const batch={...rawBatch,reset};
      const cursorChanged=!this.lastCursor||this.lastCursor.epoch!==batch.cursor.epoch||this.lastCursor.revision!==batch.cursor.revision;
      this.lastCursor=batch.cursor;
      if(statusChanged||reset||batch.scopes.length>0||cursorChanged){
        this.emit({daemonPresent:this.daemonPresent,available:this.available,batch,statusChanged});
      }
      return;
    }
    // Status-only snapshot: close any gap between event-listener registration
    // and snapshot read by comparing cursors, without replaying stale batches.
    const cursor=value.cursor??null;
    const cursorGap=!!cursor&&(!this.lastCursor||this.lastCursor.epoch!==cursor.epoch||this.lastCursor.revision!==cursor.revision);
    if(cursorGap)this.lastCursor=cursor;
    if(statusChanged||cursorGap){
      this.emit({
        daemonPresent:this.daemonPresent,
        available:this.available,
        batch:cursor&&cursorGap?{cursor,reset:true,scopes:[]}:undefined,
        statusChanged,
      });
    }
  }

  private sleepLegacy(ms:number){
    return new Promise<void>(resolve=>{
      const done=()=>{
        window.clearTimeout(timer);
        if(this.legacyWake===done)this.legacyWake=null;
        resolve();
      };
      const timer=window.setTimeout(done,ms);
      this.legacyWake=done;
    });
  }

  private async legacyLoop(){
    this.legacyRunning=true;
    let cursor:SharedEventCursor|null=null;
    let retryMs=LEGACY_RETRY_BASE_MS;
    try{
      while(this.listeners.size>0){
        try{
          const watch=this.api.watchChanges;
          if(!watch)break;
          const batch=await watch(cursor,5000);
          const reset=batch.reset||!cursor||cursor.epoch!==batch.cursor.epoch||batch.cursor.revision<cursor.revision;
          const statusChanged=!this.available;
          cursor=batch.cursor;this.lastCursor=batch.cursor;
          this.daemonPresent=true;this.available=true;retryMs=LEGACY_RETRY_BASE_MS;
          if(statusChanged||reset||batch.scopes.length)this.emit({daemonPresent:true,available:true,statusChanged:statusChanged||undefined,batch:{...batch,reset}});
          this.scheduleTimer();
          await new Promise<void>(resolve=>setTimeout(resolve,150));
        }catch{
          const statusChanged=this.available||this.daemonPresent;
          cursor=null;this.lastCursor=null;
          this.available=false;this.daemonPresent=false;
          if(statusChanged)this.emit({daemonPresent:false,available:false,statusChanged:true});
          this.scheduleTimer();
          if(this.listeners.size===0)break;
          await this.sleepLegacy(retryMs);
          const cap=this.hidden()?LEGACY_RETRY_MAX_HIDDEN_MS:LEGACY_RETRY_MAX_VISIBLE_MS;
          retryMs=Math.min(cap,retryMs*2);
        }
      }
    }finally{
      this.legacyRunning=false;
    }
  }
}

const hubs=new WeakMap<SharedCliApi,SharedEventHub>();
function hub(api:SharedCliApi){let existing=hubs.get(api);if(!existing){existing=new SharedEventHub(api);hubs.set(api,existing);}return existing;}

/** Coalesced invalidation driven by the shared hub. Hidden windows only record
 * pending dirtiness and perform one authoritative read on foreground return. */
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
    let alive=true,running=false,dirty=false,lastCalibrationRun=0;
    const minCalibrationGap=Math.max(1000,fallbackMs);
    let pending:SharedChangeBatch|undefined;
    let queued:number|undefined;
    const schedule=()=>{
      if(!alive||running||queued!==undefined||!isWindowVisible())return;
      queued=window.setTimeout(()=>{queued=undefined;void drain();},COALESCE_MS);
    };
    const drain=async()=>{
      if(!alive||running||!dirty||!isWindowVisible())return;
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
      if(!isWindowVisible())return;
      if(immediate)void drain();else schedule();
    };
    const unsubscribe=hub(api).subscribe(signal=>{
      if(signal.replay){invalidate(undefined,true);return;}
      if(signal.batch){
        if(signal.statusChanged||signal.batch.reset||filter.current(signal.batch))invalidate(signal.batch);
      }else if(signal.statusChanged){
        invalidate(undefined);
      }else if(signal.calibration){
        const now=Date.now();
        if(now-lastCalibrationRun<minCalibrationGap)return;
        lastCalibrationRun=now;invalidate(undefined);
      }
    });
    const stopActivity=subscribeWindowActivity(activity=>{
      if(activity!=='foreground'||!dirty)return;
      // Known dirty state must not wait behind the hub's probe/calibration
      // throttle. Coalesced duplicate foreground events remain single-flight.
      window.clearTimeout(queued);queued=undefined;
      void drain();
    });
    return()=>{alive=false;unsubscribe();stopActivity();window.clearTimeout(queued);};
  },[api,refresh,fallbackMs,enabled]);
}
