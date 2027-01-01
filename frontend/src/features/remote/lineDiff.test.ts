import {describe,it,expect} from 'vitest';
import {lineDiff} from './lineDiff';
function reproduce(before:string|null,after:string|null){
  const d=lineDiff(before,after);
  expect(d.lines.filter(l=>l.kind!=='add').map(l=>l.text).join('')).toBe(before??'');
  expect(d.lines.filter(l=>l.kind!=='remove').map(l=>l.text).join('')).toBe(after??'');
  return d;
}
describe('bounded exact line diff',()=>{
  it('preserves UTF-8, CRLF and missing final newline, including insertion/deletion',()=>{
    const diff=reproduce('甲\r\n共同\n旧\n末尾','甲\r\n共同\n新\n额外\n末尾\n');
    expect(diff.added).toBe(3); expect(diff.removed).toBe(2);
    expect(diff.lines.find(l=>l.text==='共同\n')?.kind).toBe('context');
    expect(reproduce(null,'新增\n').added).toBe(1);
    expect(reproduce('删除\n',null).removed).toBe(1);
    expect(reproduce('','').lines).toEqual([]);
  });
  it('bounds oversized middle while preserving exact bytes in both directions',()=>{
    const a=Array.from({length:1100},(_,i)=>'old'+i+'\n').join(''),b=Array.from({length:1100},(_,i)=>'new'+i+'\n').join('');
    expect(reproduce(a,b).coarse).toBe(true);
  });
});
