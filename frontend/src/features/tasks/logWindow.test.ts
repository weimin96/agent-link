import {describe,it,expect,vi} from 'vitest';
import {appendLogWindow} from './logWindow';
describe('bounded contiguous log window',()=>{
 it('never pretends noncontiguous pages are continuous',()=>{
  const head={offset:0,next_offset:3,data:'abc',truncated:false};
  const gap={offset:4,next_offset:6,data:'de',truncated:false};
  expect(appendLogWindow(head,gap)).toEqual(gap);
 });
 it('preserves a literal UTF-8 byte order marker in task output',()=>{
  const result=appendLogWindow({offset:0,next_offset:3,data:'\uFEFF',truncated:false},{offset:3,next_offset:4,data:'x',truncated:false});
  expect(result.data).toBe('\uFEFFx');
 });
 it('retains exact UTF-8 boundaries under the cache limit',()=>{
  const text='中😀'.repeat(15000);
  const bytes=new TextEncoder().encode(text).length;
  const page=appendLogWindow({offset:0,next_offset:bytes,data:text,truncated:false},{offset:bytes,next_offset:bytes+3,data:'文',truncated:true});
  expect(page.data.endsWith('文')).toBe(true);
  expect(page.data.includes('�')).toBe(false);
  expect(new TextEncoder().encode(page.data).length).toBe(page.next_offset-page.offset);
  expect(page.next_offset-page.offset).toBeLessThanOrEqual(64*1024);
  expect(page.truncated).toBe(true);
 });
 it('does not re-encode the entire joined window, including when the cut falls inside the new page',()=>{
  const previous={offset:0,next_offset:3,data:'旧',truncated:false};
  const text='😀中'.repeat(12000);
  const bytes=new TextEncoder().encode(text).length;
  const next={offset:3,next_offset:3+bytes,data:text,truncated:false};
  const encode=vi.spyOn(TextEncoder.prototype,'encode');
  let retained;
  try{
    retained=appendLogWindow(previous,next);
    expect(encode).toHaveBeenCalledTimes(2);
    expect(encode.mock.calls.map(([value])=>value)).toEqual([previous.data,next.data]);
  }finally{encode.mockRestore();}
  expect(retained.data.includes('旧')).toBe(false);
  expect(retained.data.includes('�')).toBe(false);
  expect(new TextEncoder().encode(retained.data).length).toBe(retained.next_offset-retained.offset);
  expect(retained.next_offset-retained.offset).toBeLessThanOrEqual(64*1024);
 });
 it('does not join a malformed byte interval',()=>{
  const previous={offset:0,next_offset:2,data:'旧',truncated:false};
  const next={offset:2,next_offset:5,data:'新',truncated:false};
  expect(appendLogWindow(previous,next)).toBe(next);
 });

});
