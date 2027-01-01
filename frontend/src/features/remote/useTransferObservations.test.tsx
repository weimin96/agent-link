import {act,renderHook} from '@testing-library/react';
import {afterEach,describe,it,expect,vi} from 'vitest';
import type {SharedChangeBatch,SharedCliApi,TransferItem} from '../../lib/types';
import {useTransferObservations} from './useTransferObservations';
const row=(status:TransferItem['status']='streaming',bytes=8,sessionId='exact'):TransferItem=>({id:'one',sessionId,direction:'pull',targetPath:'project',status,transferredBytes:bytes,totalBytes:100,error:null,ownerControlled:true,canContinue:status==='paused'});
const flush=async()=>{await act(async()=>{await Promise.resolve();});};
const tick=async(ms:number)=>act(async()=>vi.advanceTimersByTimeAsync(ms));
const recoveries=(read:ReturnType<typeof vi.fn>)=>read.mock.calls.filter(([recover])=>recover===true).length;

describe('transfer observations and durable recovery',()=>{
  afterEach(()=>{vi.useRealTimers();vi.restoreAllMocks();});
  it('consumes direct progress without reading SQLite, calibrates once for external changes and pauses hidden work',async()=>{
    vi.useFakeTimers();
    let source:TransferItem[]=[row()];
    const read=vi.fn<(recover?:boolean)=>Promise<TransferItem[]>>(async()=>source);
    const visibility=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
    const view=renderHook(({snapshot}:{snapshot:TransferItem[]})=>useTransferObservations({sessionId:'exact',enabled:true,read,snapshot}),{initialProps:{snapshot:source}});
    await flush();expect(recoveries(read)).toBe(1);
    for(let i=0;i<20;i++){
      source=[row('streaming',9+i)];view.rerender({snapshot:source});await tick(500);
    }
    expect(view.result.current.rows[0]?.transferredBytes).toBe(28);
    expect(recoveries(read)).toBe(1); // old 500ms path would add 20 recovery inspections
    source=[row('paused',32)];view.rerender({snapshot:source});await flush();
    expect(recoveries(read)).toBe(2);expect(view.result.current.rows[0]?.canContinue).toBe(true);
    // Independent process removes the durable stop record: the next bounded
    // recovery calibration reads current authority, not the old React state.
    source=[];await tick(15000);expect(recoveries(read)).toBe(3);expect(view.result.current.rows).toEqual([]);
    visibility.mockReturnValue('hidden');await act(async()=>document.dispatchEvent(new Event('visibilitychange')));
    await tick(60000);expect(recoveries(read)).toBe(3);
    source=[row('paused',64),row('paused',64,'other')];visibility.mockReturnValue('visible');
    await act(async()=>document.dispatchEvent(new Event('visibilitychange')));await flush();
    expect(recoveries(read)).toBe(4);expect(view.result.current.rows).toEqual([source[0]]);
  });
  it('retires late recovery responses on session switch and never overwrites newer direct progress',async()=>{
    let finish:(rows:TransferItem[])=>void=()=>{};
    const read=vi.fn(()=>new Promise<TransferItem[]>(resolve=>{finish=resolve;}));
    const view=renderHook(({session,snapshot}:{session:string;snapshot:TransferItem[]})=>useTransferObservations({sessionId:session,enabled:true,read,snapshot}),{initialProps:{session:'exact',snapshot:[row()]}});
    view.rerender({session:'exact',snapshot:[row('streaming',50)]});
    await act(async()=>finish([row('streaming',8)]));expect(view.result.current.rows[0]?.transferredBytes).toBe(50);
    act(()=>view.result.current.refresh());const oldFinish=finish;
    view.rerender({session:'second',snapshot:[row('streaming',7,'second')]});
    await act(async()=>oldFinish([row('paused',50)]));expect(view.result.current.rows[0]?.sessionId).toBe('second');
    await act(async()=>finish([row('paused',9,'second')]));expect(view.result.current.rows[0]?.status).toBe('paused');
  });
  it('shared events use the memory route, overview never inspects recovery DB, and related terminal and cross-process changes refresh recovery',async()=>{
    vi.useFakeTimers();
    let resolve:(batch:SharedChangeBatch)=>void=()=>{};
    const watchChanges=vi.fn(()=>new Promise<SharedChangeBatch>(done=>{resolve=done;}));
    const sharedApi={watchChanges} as unknown as SharedCliApi;
    let rows:TransferItem[]=[row()];const read=vi.fn<(recover?:boolean)=>Promise<TransferItem[]>>(async()=>rows);
    const view=renderHook(({recoveryEnabled})=>useTransferObservations({sessionId:'exact',enabled:true,read,sharedApi,recoveryEnabled}),{initialProps:{recoveryEnabled:false}});
    await flush();
    const change=async(revision:number,session_id='exact',reset=false)=>{await act(async()=>{resolve({cursor:{epoch:'core',revision},reset,scopes:reset?[]:[{kind:'transfers',session_id}]});await vi.advanceTimersByTimeAsync(400);});};
    await change(1,'exact',true);expect(read).toHaveBeenCalledWith(false);expect(recoveries(read)).toBe(0);
    rows=[row('streaming',12)];await change(2);expect(view.result.current.rows[0]?.transferredBytes).toBe(12);expect(recoveries(read)).toBe(0);
    view.rerender({recoveryEnabled:true});await flush();const initial=recoveries(read);expect(initial).toBe(1);
    for(let i=3;i<13;i++){rows=[row('streaming',12+i)];await change(i);}
    expect(view.result.current.rows[0]?.transferredBytes).toBe(24);expect(recoveries(read)).toBe(initial);
    const beforeOther=read.mock.calls.length;await change(13,'other');expect(read).toHaveBeenCalledTimes(beforeOther);
    rows=[row('paused',30)];await change(14);await flush();expect(recoveries(read)).toBe(initial+1);
    // A separate process can change the durable index without emitting an
    // event into this daemon's journal. Connected calibration still recovers.
    rows=[];await tick(16000);expect(recoveries(read)).toBe(initial+2);expect(view.result.current.rows).toEqual([]);
  });
});
