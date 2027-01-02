import {afterEach,describe,it,expect,vi} from 'vitest';
import {SharedEventHub,useSharedRefresh} from './sharedEvents';
import {act,renderHook} from '@testing-library/react';
import type {SharedChangeBatch,SharedCliApi,SharedDaemonChange,SharedDaemonSnapshot} from '../../lib/types';
import {refreshNativeWindowVisibility} from '../../lib/windowActivity';
const native=vi.hoisted(()=>({sync:vi.fn(),focus:vi.fn(),resize:vi.fn()}));
vi.mock('@tauri-apps/api/core',()=>({invoke:native.sync}));
vi.mock('@tauri-apps/api/window',()=>({getCurrentWindow:()=>({onFocusChanged:native.focus,onResized:native.resize})}));

afterEach(()=>{vi.useRealTimers();vi.restoreAllMocks();});

function nativeApi(initial:{endpointPresent:boolean;watching:boolean}){
  let handler:((change:SharedDaemonChange)=>void)|undefined;
  const state={...initial,seq:0,cursor:null as {epoch:string;revision:number}|null};
  const api={
    watchChanges:vi.fn(async()=>{throw Error('renderer must not call watchChanges in native mode');}),
    daemonSnapshot:vi.fn(async():Promise<SharedDaemonSnapshot>=>({seq:state.seq,endpointPresent:state.endpointPresent,watching:state.watching,cursor:state.cursor})),
    subscribeDaemonChanges:vi.fn(async(h:(change:SharedDaemonChange)=>void)=>{handler=h;return ()=>{if(handler===h)handler=undefined;};}),
    wakeDaemonDiscovery:vi.fn(async()=>{}),
  };
  const emit=(endpointPresent:boolean,watching:boolean,batch?:SharedChangeBatch)=>{
    state.endpointPresent=endpointPresent;state.watching=watching;state.seq+=1;
    if(batch)state.cursor=batch.cursor;
    const change:SharedDaemonChange={seq:state.seq,endpointPresent,watching,cursor:state.cursor,batch:batch??null};
    handler?.(change);
  };
  return {api:api as unknown as SharedCliApi,spies:api,emit,hasListener:()=>!!handler};
}

describe('shared event invalidation hub',()=>{
  it('multiplexes subscribers, detects epoch changes, recovers and never starts a second in-flight watch on remount',async()=>{
    vi.useFakeTimers();
    let settle:(value:SharedChangeBatch)=>void=()=>{};
    let fail:(error:Error)=>void=()=>{};
    const watch=vi.fn(()=>new Promise<SharedChangeBatch>((resolve,reject)=>{settle=resolve;fail=reject;}));
    const hub=new SharedEventHub({watchChanges:watch} as unknown as SharedCliApi);
    const one=vi.fn(),two=vi.fn();
    const stopOne=hub.subscribe(one),stopTwo=hub.subscribe(two);
    expect(watch).toHaveBeenCalledTimes(1);
    settle({cursor:{epoch:'a',revision:1},reset:true,scopes:[]});
    await vi.advanceTimersByTimeAsync(150);
    expect(two).toHaveBeenCalledWith(expect.objectContaining({available:true,batch:expect.objectContaining({reset:true})}));
    expect(watch).toHaveBeenCalledTimes(2);
    stopOne();stopTwo();
    const three=vi.fn();const stopThree=hub.subscribe(three);
    expect(watch).toHaveBeenCalledTimes(2);
    settle({cursor:{epoch:'b',revision:0},reset:false,scopes:[]});
    await vi.advanceTimersByTimeAsync(150);
    expect(three).toHaveBeenCalledWith(expect.objectContaining({batch:expect.objectContaining({reset:true})}));
    fail(Error('daemon unavailable'));
    await vi.advanceTimersByTimeAsync(3000);
    expect(three).toHaveBeenCalledWith(expect.objectContaining({available:false}));
    expect(watch).toHaveBeenLastCalledWith(null,5000);
    settle({cursor:{epoch:'c',revision:0},reset:true,scopes:[]});
    await vi.advanceTimersByTimeAsync(150);
    stopThree();
    settle({cursor:{epoch:'c',revision:0},reset:false,scopes:[]});
    await vi.advanceTimersByTimeAsync(150);
  });

  it('avoids independent fast snapshots when subscribed, filters unrelated events and stops disconnected fallback polling',async()=>{
    vi.useFakeTimers();
    let settle:(value:SharedChangeBatch)=>void=()=>{};
    let fail:(error:Error)=>void=()=>{};
    const watch=vi.fn(()=>new Promise<SharedChangeBatch>((resolve,reject)=>{settle=resolve;fail=reject;}));
    const api={watchChanges:watch} as unknown as SharedCliApi;
    const refresh=vi.fn(async()=>{});
    const {unmount}=renderHook(()=>useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='transfers'&&scope.session_id==='selected'),2000));
    expect(refresh).toHaveBeenCalledTimes(1);
    await act(async()=>{settle({cursor:{epoch:'a',revision:1},reset:true,scopes:[]});await vi.advanceTimersByTimeAsync(250);});
    const afterReset=refresh.mock.calls.length;
    await act(async()=>vi.advanceTimersByTimeAsync(6000));
    expect(refresh).toHaveBeenCalledTimes(afterReset);
    await act(async()=>{settle({cursor:{epoch:'a',revision:2},reset:false,scopes:[{kind:'transfers',session_id:'other'}]});await vi.advanceTimersByTimeAsync(250);});
    expect(refresh).toHaveBeenCalledTimes(afterReset);
    await act(async()=>{settle({cursor:{epoch:'a',revision:3},reset:false,scopes:[{kind:'transfers',session_id:'selected'}]});await vi.advanceTimersByTimeAsync(250);});
    expect(refresh).toHaveBeenCalledTimes(afterReset+1);
    // Failure emits one status reconciliation, then hub backoff takes over:
    // no per-hook 2s/3s fallback timer keeps refreshing an unavailable daemon.
    await act(async()=>{fail(Error('local endpoint lost'));await vi.advanceTimersByTimeAsync(60000);});
    expect(refresh.mock.calls.length).toBeLessThanOrEqual(afterReset+2);
    unmount();
    await act(async()=>vi.advanceTimersByTimeAsync(0));
    expect(vi.getTimerCount()).toBe(0);
  });

  it('uses bounded exponential backoff for legacy watch failures',async()=>{
    vi.useFakeTimers();
    const watch=vi.fn(async()=>{throw Error('daemon unavailable');});
    const api={watchChanges:watch} as unknown as SharedCliApi;
    const refresh=vi.fn(async()=>{});
    const {unmount}=renderHook(()=>useSharedRefresh(api,refresh,()=>true,2000));
    await act(async()=>vi.advanceTimersByTimeAsync(60000));
    // Old fixed 3s retry produced ~20 watch + ~21 refresh calls in 60s.
    expect(watch.mock.calls.length).toBeLessThanOrEqual(6);
    expect(refresh.mock.calls.length).toBeLessThanOrEqual(5);
    unmount();
    await act(async()=>vi.advanceTimersByTimeAsync(0));
    expect(vi.getTimerCount()).toBe(0);
  });

  it('does no hidden periodic calibration and reconciles on visibility return',async()=>{
    vi.useFakeTimers();
    const visibility=vi.spyOn(document,'visibilityState','get').mockReturnValue('hidden');
    const api={} as SharedCliApi;
    const refresh=vi.fn(async()=>{});
    const {unmount}=renderHook(()=>useSharedRefresh(api,refresh,()=>true,2000));
    // Mounting hidden records dirtiness without reading; no hidden timer polls.
    expect(refresh).toHaveBeenCalledTimes(0);
    await act(async()=>vi.advanceTimersByTimeAsync(60000));
    expect(refresh).toHaveBeenCalledTimes(0);
    visibility.mockReturnValue('visible');
    await act(async()=>{document.dispatchEvent(new Event('visibilitychange'));await vi.advanceTimersByTimeAsync(300);});
    expect(refresh).toHaveBeenCalledTimes(1);
    // Absent-daemon visible calibration is 60s, not fallbackMs (2s).
    await act(async()=>vi.advanceTimersByTimeAsync(30000));
    expect(refresh).toHaveBeenCalledTimes(1);
    await act(async()=>vi.advanceTimersByTimeAsync(30000));
    expect(refresh).toHaveBeenCalledTimes(2);
    unmount();
    await act(async()=>vi.advanceTimersByTimeAsync(2000));
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  it('stops hub calibration when the OS hides the WebView but the DOM stays visible',async()=>{
    vi.useFakeTimers();
    vi.stubGlobal('__TAURI_INTERNALS__',{});
    const dom=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
    native.focus.mockResolvedValue(()=>{});native.resize.mockResolvedValue(()=>{});
    native.sync.mockResolvedValue(true);
    const {api}=nativeApi({endpointPresent:false,watching:false});
    const hub=new SharedEventHub(api);
    const signal=vi.fn(),stop=hub.subscribe(signal);
    try {
      await refreshNativeWindowVisibility();
      await vi.advanceTimersByTimeAsync(1);
      native.sync.mockResolvedValue(false);
      await refreshNativeWindowVisibility();
      const hiddenCount=signal.mock.calls.length;
      await vi.advanceTimersByTimeAsync(120000);
      expect(signal).toHaveBeenCalledTimes(hiddenCount);
      native.sync.mockResolvedValue(true);
      await refreshNativeWindowVisibility();
      expect(signal.mock.calls.some(([value])=>value.calibration)).toBe(true);
    }finally{
      stop();dom.mockRestore();vi.unstubAllGlobals();vi.clearAllMocks();vi.useRealTimers();
    }
  });

  it('native transport: daemon absent foreground <=4 renderer calls/min and zero watchChanges',async()=>{
    vi.useFakeTimers();
    const {api,spies}=nativeApi({endpointPresent:false,watching:false});
    await act(async()=>{}); // settle any prior hub microtasks
    const refresh=vi.fn(async()=>{});
    const view=renderHook(()=>useSharedRefresh(api,refresh,()=>true,3000,true));
    await act(async()=>vi.advanceTimersByTimeAsync(1));
    await act(async()=>vi.advanceTimersByTimeAsync(59000));
    expect(spies.watchChanges).not.toHaveBeenCalled();
    expect(spies.daemonSnapshot).toHaveBeenCalledTimes(1);
    expect(refresh.mock.calls.length).toBeLessThanOrEqual(4);
    view.unmount();
  });

  it('native transport: daemon absent background does zero probes for 5 minutes and refreshes once on return',async()=>{
    vi.useFakeTimers();
    const visibility=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
    const {api,spies,emit}=nativeApi({endpointPresent:false,watching:false});
    const refresh=vi.fn(async()=>{});
    const view=renderHook(()=>useSharedRefresh(api,refresh,()=>true,3000,true));
    await act(async()=>vi.advanceTimersByTimeAsync(1));
    const initial=refresh.mock.calls.length;
    expect(initial).toBe(1);

    await act(async()=>{visibility.mockReturnValue('hidden');document.dispatchEvent(new Event('visibilitychange'));await vi.advanceTimersByTimeAsync(300000);});
    expect(refresh).toHaveBeenCalledTimes(initial);
    expect(spies.watchChanges).not.toHaveBeenCalled();

    // External CLI starts the daemon while hidden: observer pushes state, UI defers read.
    await act(async()=>{
      emit(true,true,{cursor:{epoch:'ext',revision:1},reset:true,scopes:[]});
      await vi.advanceTimersByTimeAsync(60000);
    });
    expect(refresh).toHaveBeenCalledTimes(initial);

    await act(async()=>{
      visibility.mockReturnValue('visible');
      document.dispatchEvent(new Event('visibilitychange'));
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(refresh.mock.calls.length).toBeGreaterThan(initial);
    expect(refresh.mock.calls.length-initial).toBeLessThanOrEqual(2);
    expect(spies.wakeDaemonDiscovery).toHaveBeenCalled();
    expect(spies.watchChanges).not.toHaveBeenCalled();
    view.unmount();
  });

  it('native transport: healthy daemon background pushes defer non-urgent scopes and deliver status on return',async()=>{
    vi.useFakeTimers();
    const visibility=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
    const {api,spies,emit}=nativeApi({endpointPresent:true,watching:true});
    const refresh=vi.fn(async()=>{});
    const view=renderHook(()=>useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='sessions'),3000,true));
    await act(async()=>vi.advanceTimersByTimeAsync(1));
    await act(async()=>{
      visibility.mockReturnValue('hidden');document.dispatchEvent(new Event('visibilitychange'));
    });
    const beforeHidden=refresh.mock.calls.length;
    await act(async()=>{
      for(let i=1;i<=12;i++){
        emit(true,true,{cursor:{epoch:'e',revision:i},reset:false,scopes:[{kind:'transfers',session_id:'s1'}]});
        await vi.advanceTimersByTimeAsync(5000);
      }
    });
    expect(refresh).toHaveBeenCalledTimes(beforeHidden);
    expect(spies.watchChanges).not.toHaveBeenCalled();

    await act(async()=>{visibility.mockReturnValue('visible');document.dispatchEvent(new Event('visibilitychange'));await vi.advanceTimersByTimeAsync(300);});
    expect(refresh.mock.calls.length).toBe(beforeHidden+1);
    view.unmount();
  });

  it('flushes known hidden changes immediately on a quick foreground return without duplicate reads',async()=>{
    vi.useFakeTimers();
    const visibility=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
    const {api,spies,emit}=nativeApi({endpointPresent:true,watching:true});
    const refresh=vi.fn<(batch?:SharedChangeBatch)=>Promise<void>>(async()=>{});
    const view=renderHook(()=>useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='sessions'),3000,true));
    await act(async()=>vi.advanceTimersByTimeAsync(1));
    await act(async()=>{emit(true,true,{cursor:{epoch:'e',revision:1},reset:true,scopes:[]});await vi.advanceTimersByTimeAsync(300);});
    const before=refresh.mock.calls.length;
    await act(async()=>{
      visibility.mockReturnValue('hidden');document.dispatchEvent(new Event('visibilitychange'));
      await vi.advanceTimersByTimeAsync(1000);
      emit(true,true,{cursor:{epoch:'e',revision:2},reset:false,scopes:[{kind:'sessions',session_id:null}]});
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(refresh).toHaveBeenCalledTimes(before);
    await act(async()=>{
      visibility.mockReturnValue('visible');
      document.dispatchEvent(new Event('visibilitychange'));
      window.dispatchEvent(new Event('focus'));
      window.dispatchEvent(new Event('pageshow'));
    });
    expect(refresh).toHaveBeenCalledTimes(before+1);
    expect(refresh).toHaveBeenLastCalledWith(expect.objectContaining({cursor:{epoch:'e',revision:2}}));
    expect(spies.wakeDaemonDiscovery).toHaveBeenCalledTimes(1);
    await act(async()=>vi.advanceTimersByTimeAsync(300));
    expect(refresh).toHaveBeenCalledTimes(before+1);
    view.unmount();
  });

  it('closes native snapshot/listen gaps by cursor and ignores stale sequence replays',async()=>{
    vi.useFakeTimers();
    const changes:((change:SharedDaemonChange)=>void)[]=[];
    const current:SharedDaemonSnapshot={seq:5,endpointPresent:true,watching:true,cursor:{epoch:'e',revision:9}};
    const api={
      subscribeDaemonChanges:vi.fn(async(h:(change:SharedDaemonChange)=>void)=>{changes.push(h);return ()=>{};}),
      daemonSnapshot:vi.fn(async()=>current),
    } as unknown as SharedCliApi;
    const signals:unknown[]=[];
    const hub=new SharedEventHub(api);
    const stop=hub.subscribe(signal=>signals.push(signal));
    await act(async()=>{await vi.advanceTimersByTimeAsync(1);});
    // Missed events 1..5 happened before listen; snapshot cursor 9 differs from null -> one reset invalidation.
    const resets=signals.filter((s):s is {batch?:SharedChangeBatch}=>!!(s as {batch?:SharedChangeBatch}).batch?.reset);
    expect(resets).toHaveLength(1);
    expect(resets[0]?.batch?.cursor.revision).toBe(9);
    // Re-delivering seq 5 or an older sequence never duplicates signals.
    const count=signals.length;
    for(const fn of changes)fn({seq:5,endpointPresent:true,watching:true,cursor:{epoch:'e',revision:9},batch:{cursor:{epoch:'e',revision:9},reset:false,scopes:[]}});
    expect(signals).toHaveLength(count);
    stop();
  });
});
