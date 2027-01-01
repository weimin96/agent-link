import {expect,it} from 'vitest';
import {TerminalReadPolicy} from './terminalReadPolicy';

it('adapts quickly to real input, output and foreground, then stays at one read per idle second',()=>{
  const reader=new TerminalReadPolicy();
  reader.wake(0);
  expect(reader.next(0,false,true,10)).toBe(30);
  expect(reader.next(0,false,true,401)).toBe(150);
  expect(reader.next(0,false,true,551)).toBe(250);
  expect(reader.next(0,false,true,801)).toBe(500);
  expect(reader.next(0,false,true,1301)).toBe(1000);
  expect(reader.next(0,false,true,2301)).toBe(1000);
  reader.wake(2302);
  expect(reader.next(0,false,true,2303)).toBe(30);
  expect(reader.next(4,false,true,2400)).toBe(50);
  expect(reader.next(24576,true,true,2450)).toBe(0);
  expect(reader.next(4,true,true,2450)).toBe(30);
  expect(reader.next(0,true,true,2460)).toBe(30);
  expect(reader.next(0,false,false,2460)).toBe(1000);
  expect(reader.next(4,false,false,2460)).toBe(250);
  expect(reader.next(24576,true,false,2460)).toBe(0);
  reader.wake(3000);
  expect(reader.next(0,false,true,3001)).toBe(30);
});
