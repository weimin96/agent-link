import {expect,it,vi} from 'vitest';
import {applyCachedLogDelta} from './taskLogWindow';

const bytes=(text:string)=>new TextEncoder().encode(text).length;
const reset=(chunks:string[],start=0)=>applyCachedLogDelta('s:t',null,{reset:true,start_offset:start,from_offset:start,next_offset:start+chunks.reduce((sum,text)=>sum+bytes(text),0),chunks});
it('keeps exact UTF-8 byte offsets through partial head trim and preserves literal BOM and emoji',()=>{
  const old=reset(['中','😀','\ufeff','文字']);
  const next=applyCachedLogDelta('s:t',old,{reset:false,start_offset:7,from_offset:old.end,next_offset:old.end+3,chunks:['新']});
  expect(next.logs.join('')).toBe('\ufeff文字新');
  expect(old.logs.join('')).toBe('中😀\ufeff文字');
  expect(()=>applyCachedLogDelta('s:t',old,{reset:false,start_offset:4,from_offset:old.end,next_offset:old.end,chunks:[]})).toThrow();
});
it('append cost is independent of an already cached 120 KiB window and shallow trims reuse whole chunk records',()=>{
  const source='x'.repeat(120*1024);
  const old=reset([source]);
  expect(old.chunks.length).toBe(30);
  const encoded:string[]=[];
  const original=TextEncoder.prototype.encode;
  const spy=vi.spyOn(TextEncoder.prototype,'encode').mockImplementation(function(this:TextEncoder,value=''){encoded.push(value);return original.call(this,value);});
  try{
    const updated=applyCachedLogDelta('s:t',old,{reset:false,start_offset:4096,from_offset:old.end,next_offset:old.end+3,chunks:['新']});
    expect(encoded).toEqual(['新']);
    expect(updated.chunks[0]).toBe(old.chunks[1]);
    expect(updated.logs.join('')).toBe(source.slice(4096)+'新');
    const partial=applyCachedLogDelta('s:t',updated,{reset:false,start_offset:4097,from_offset:updated.end,next_offset:updated.end+4,chunks:['😀']});
    expect(encoded.map(s=>s.length)).toEqual([1,4096,2]);
    expect(partial.logs.join('')).toBe(source.slice(4097)+'新😀');
  }finally{spy.mockRestore();}
});
it('coalesces tiny consecutive writes and rejects malformed intervals or a non-reset without known state',()=>{
  let state=reset([]);
  for(let index=0;index<10000;index++)state=applyCachedLogDelta('s:t',state,{reset:false,start_offset:0,from_offset:state.end,next_offset:state.end+1,chunks:['a']});
  expect(state.chunks.length).toBe(3);expect(state.logs.join('')).toBe('a'.repeat(10000));
  for(const page of [
    {reset:false,start_offset:0,from_offset:0,next_offset:3,chunks:['中']},
    {reset:true,start_offset:0,from_offset:1,next_offset:3,chunks:['ab']},
    {reset:true,start_offset:-1,from_offset:0,next_offset:3,chunks:['中']},
    {reset:true,start_offset:0,from_offset:0,next_offset:2,chunks:['中']},
  ])expect(()=>applyCachedLogDelta('s:t',null,page)).toThrow();
});
