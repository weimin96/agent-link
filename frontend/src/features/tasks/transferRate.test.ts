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
 it('drops speed on pause/terminal and restarts baseline on resumed or changed identity or byte rollback',()=>{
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
 it('uses compact units and never implies speed before the first measured delta',()=>{
  expect(formatTransferRate(undefined)).toBe('—');
  expect(formatTransferRate(0)).toBe('0 B/s');
  expect(formatTransferRate(1024)).toBe('1.0 KB/s');
  expect(formatTransferRate(2*1024*1024)).toBe('2.0 MB/s');
 });
});
