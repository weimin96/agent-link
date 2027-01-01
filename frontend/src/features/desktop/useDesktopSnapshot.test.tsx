import {act, renderHook} from '@testing-library/react';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {DesktopBridge} from '../../lib/bridge';
import type {AppStateSnapshot} from '../../lib/types';
import {useDesktopSnapshot} from './useDesktopSnapshot';
import {useDeadlineClock, useDisplayClock} from './displayClock';

afterEach(()=>vi.useRealTimers());
describe('native observation wiring', ()=>{
  it('coalesces event bursts and timer ticks and does not re-read after unmount',async()=>{
    vi.useFakeTimers();
    let resolve!: (v:AppStateSnapshot)=>void, notify=()=>{};
    const dispose=vi.fn(), apply=vi.fn(), selected={current:null}, stopping={current:false};
    const getAppState=vi.fn(()=>new Promise<AppStateSnapshot>(r=>{resolve=r;}));
    const bridge={getAppState,subscribeStateChanges:async(fn:()=>void)=>{notify=fn;return dispose;}} as unknown as DesktopBridge;
    const view=renderHook(()=>useDesktopSnapshot({bridge,apply,selected,stopping,connected:true,watching:true}));
    await act(async()=>{for(let i=0;i<100;i++)notify();await vi.advanceTimersByTimeAsync(5000);});
    expect(getAppState).toHaveBeenCalledTimes(1);
    const snap={} as AppStateSnapshot;
    await act(async()=>{resolve(snap);});
    expect(getAppState).toHaveBeenCalledTimes(2);expect(apply).toHaveBeenCalledTimes(1);
    view.unmount();notify();await act(async()=>{resolve(snap);await vi.advanceTimersByTimeAsync(20000);});
    expect(dispose).toHaveBeenCalledOnce();expect(getAppState).toHaveBeenCalledTimes(2);expect(apply).toHaveBeenCalledTimes(1);
  });
  it('shares display ticks without re-rendering the authority owner before expiry',async()=>{
    vi.useFakeTimers();vi.setSystemTime(600000);
    const end=new Date(Date.now()+1500).toISOString();const authority=vi.fn();
    const owner=renderHook(()=>{authority();return useDeadlineClock([end]);});
    const a=renderHook(()=>useDisplayClock(true)), b=renderHook(()=>useDisplayClock(true));
    await act(async()=>{await vi.advanceTimersByTimeAsync(1000);});
    expect(a.result.current).toBe(601000);expect(b.result.current).toBe(a.result.current);
    expect(authority).toHaveBeenCalledOnce();
    await act(async()=>{await vi.advanceTimersByTimeAsync(500);});
    expect(owner.result.current).toBeGreaterThanOrEqual(Date.parse(end));
    owner.unmount();a.unmount();b.unmount();expect(vi.getTimerCount()).toBe(0);
  });
});
