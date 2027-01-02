import {expect, it} from 'vitest';
import * as fc from 'fast-check';
import type {TransferItem} from '../../lib/types';
import {propertyCheck} from '../../test-utils/propertyCheck';
import {observeTransferRates} from './transferRate';

const row: TransferItem = {id:'transfer', sessionId:'session', transferRequestId:'attempt',
  targetPath:'fixture', direction:'push', status:'streaming', transferredBytes:0, totalBytes:1_000_000, error:null};
const barriers = ['new-session', 'new-attempt', 'rollback', 'new-size', 'pause', 'vanish', 'clock-regression'] as const;

it('property: completion retains only the measured rate, regardless of verification duration or unconfirmed sent bytes',()=>{
  fc.assert(fc.property(fc.integer({min:1,max:1_000_000}),fc.integer({min:250,max:2000}),
    fc.integer({min:1,max:100_000}),fc.nat(10_000_000),(bytes,elapsed,verifyMs,extraSent)=>{
      const item={...row,totalBytes:bytes,transferredBytes:0};
      const active={...item,transferredBytes:bytes,sentBytes:bytes+extraSent};
      let state=observeTransferRates(new Map(),[item],100);
      state=observeTransferRates(state.observations,[active],100+elapsed);
      const measured=[...state.rates.values()];
      expect(measured).toEqual([Math.round(bytes*1000/elapsed)]);
      state=observeTransferRates(state.observations,[{...active,status:'verifying'}],100+elapsed+1);
      state=observeTransferRates(state.observations,[{...active,status:'completed'}],100+elapsed+verifyMs);
      expect([...state.rates.values()]).toEqual(measured);
    }),propertyCheck(100));
});

it('property: speed never inherits samples across attempts, discontinuities or inactive rows', () => {
  fc.assert(fc.property(fc.integer({min:1,max:100_000}), fc.integer({min:1,max:100_000}),
    fc.integer({min:250,max:2000}), fc.constantFrom(...barriers), (initial, increment, elapsed, barrier) => {
      const start = 10_000;
      const before = {...row, transferredBytes: initial};
      let state = observeTransferRates(new Map(), [before], start);
      const current = {...before, transferredBytes: initial+increment};
      state = observeTransferRates(state.observations, [current], start+elapsed);
      expect([...state.rates.values()]).toEqual([Math.round(increment*1000/elapsed)]);

      let next = {...current}, at = start+2*elapsed;
      switch (barrier) {
        case 'new-session': next.sessionId='replacement'; break;
        case 'new-attempt': next.transferRequestId='replacement'; break;
        case 'rollback': next.transferredBytes=initial; break;
        case 'new-size': next.totalBytes=2_000_000; break;
        case 'clock-regression': at=start+elapsed-1; break;
        case 'pause': next.status='paused'; break;
        case 'vanish': break;
      }
      state = observeTransferRates(state.observations, barrier==='vanish'?[]:[next], at);
      expect(state.rates.size).toBe(0);
      if (barrier==='pause'||barrier==='vanish') {
        next={...next,status:'streaming'}; at+=elapsed;
        state=observeTransferRates(state.observations,[next],at);
        expect(state.rates.size).toBe(0);
      }
      state=observeTransferRates(state.observations,[{...next,transferredBytes:next.transferredBytes+increment}],at+elapsed);
      expect([...state.rates.values()]).toEqual([Math.round(increment*1000/elapsed)]);
    }), propertyCheck(180));
});

it('property: arbitrary sent-byte noise cannot alter durable transfer speed or grow retained history', () => {
  const burst=fc.array(fc.record({elapsed:fc.integer({min:0,max:1000}),confirmed:fc.nat(1000),sent:fc.nat(1_000_000)}),
    {minLength:33,maxLength:80});
  fc.assert(fc.property(burst, (samples) => {
    let now=1000, confirmed=0;
    let trusted=observeTransferRates(new Map(),[row],now);
    let noisy=trusted;
    for(const sample of samples) {
      now+=sample.elapsed;
      confirmed+=sample.confirmed;
      trusted=observeTransferRates(trusted.observations,[{...row,transferredBytes:confirmed}],now);
      noisy=observeTransferRates(noisy.observations,[{...row,transferredBytes:confirmed,sentBytes:sample.sent}],now);
      expect(noisy.rates).toEqual(trusted.rates);
      for(const value of noisy.rates.values()) expect(Number.isFinite(value)&&value>=0).toBe(true);
      for(const observed of noisy.observations.values()) expect(observed.samples.length).toBeLessThanOrEqual(32);
    }
  }),propertyCheck(100));
});
