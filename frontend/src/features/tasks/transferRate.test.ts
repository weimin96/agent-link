import {describe,it,expect} from 'vitest';
import {observeTransferRates,formatTransferRate} from './transferRate';
import type {TransferItem} from '../../lib/types';
const row:TransferItem={id:'t',sessionId:'s',transferRequestId:'t',targetPath:'fixture',direction:'push',status:'streaming',transferredBytes:1000,sentBytes:999999,totalBytes:100000,error:null};
describe('durable transfer speed',()=>{
 it('requires an observed confirmed delta and uses real elapsed time, not sent bytes or total',()=>{
  let s=observeTransferRates(new Map(),[row],1000);
  expect(s.rates.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,sentBytes:1000000}],1500);
  expect(s.rates.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:2024}],2000);
  expect([...s.rates.values()]).toEqual([1024]);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:2024}],2500);
  expect([...s.rates.values()]).toEqual([683]);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:2024}],5000);
  expect([...s.rates.values()]).toEqual([0]);
 });
 it('drops speed on pause and restarts baseline on resumed or changed identity or byte rollback',()=>{
  let s=observeTransferRates(new Map(),[row],1000);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:2000}],1500);
  expect([...s.rates.values()]).toEqual([2000]);
  s=observeTransferRates(s.observations,[{...row,status:'paused',transferredBytes:2000}],2000);
  expect(s.rates.size).toBe(0);expect(s.observations.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:2000}],2500);
  expect(s.rates.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:3000}],3000);
  expect([...s.rates.values()]).toEqual([2000]);
  s=observeTransferRates(s.observations,[{...row,transferredBytes:10}],3500);
  expect(s.rates.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,sessionId:'other',transferredBytes:3000}],4000);
  expect(s.rates.size).toBe(0);
  s=observeTransferRates(s.observations,[{...row,sessionId:'other',transferredBytes:1024*1024,status:'completed'}],4500);
  expect(s.rates.size).toBe(0);
 });
 it('freezes the last measured speed across verification and completion, without counting verification time',()=>{
  const final={...row,transferredBytes:row.totalBytes!};
  let s=observeTransferRates(new Map(),[row],1000);
  s=observeTransferRates(s.observations,[final],1500);
  const measured=[...s.rates.values()];
  expect(measured).toEqual([198000]);
  for(const status of ['verifying','completed','completed'] as const){
   s=observeTransferRates(s.observations,[{...final,status}],9000);
   expect([...s.rates.values()]).toEqual(measured);
  }
 });
 it('does not turn a final stall, unmeasured receipt, rollback or unsuccessful attempt into a completed speed',()=>{
  const final={...row,transferredBytes:2000,totalBytes:2000};
  const start=observeTransferRates(new Map(),[{...final,transferredBytes:0}],1000);
  const measured=observeTransferRates(start.observations,[final],2000);
  const idle=observeTransferRates(measured.observations,[final],5500);
  const stalled=observeTransferRates(idle.observations,[final],8500);
  expect([...stalled.rates.values()]).toEqual([0]);
  const done={...final,status:'completed' as const};
  expect([...observeTransferRates(stalled.observations,[done],9000).rates.values()]).toEqual([2000]);
  for(const status of ['paused','suspended','failed','unknown','cancelled','preparing'] as const){
   const stopped=observeTransferRates(measured.observations,[{...final,status}],3500);
   expect(observeTransferRates(stopped.observations,[done],9000).rates.size).toBe(0);
  }
  for(const changed of [{sessionId:'other'},{transferRequestId:'retry'},{direction:'pull' as const},{transferredBytes:1},{totalBytes:3000}]){
   expect(observeTransferRates(measured.observations,[{...done,...changed}],9000).rates.size).toBe(0);
  }
  expect(observeTransferRates(new Map(),[done],9000).rates.size).toBe(0);
 });
 it('uses compact units and never implies speed before the first measured delta',()=>{
  expect(formatTransferRate(undefined)).toBe('—');
  expect(formatTransferRate(0)).toBe('0 B/s');
  expect(formatTransferRate(1024)).toBe('1.0 KB/s');
  expect(formatTransferRate(2*1024*1024)).toBe('2.0 MB/s');
 });
});
