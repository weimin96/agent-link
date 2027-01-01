import {expect,it} from 'vitest';
import {connectionDuration} from './sessionClock';

it('formats real elapsed connection time and never invents a start',()=>{
  const start='2026-12-31T12:00:00Z', now=Date.parse(start);
  expect(connectionDuration(start,now+65_000)).toBe('00:01:05');
  expect(connectionDuration(start,now+100*3600_000+9_000)).toBe('100:00:09');
  expect(connectionDuration(start,now-1000)).toBe('00:00:00');
  expect(connectionDuration(undefined,now)).toBe('待核实');
  expect(connectionDuration('invalid',now)).toBe('待核实');
});
