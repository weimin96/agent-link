import {describe, expect, it, vi} from 'vitest';
import {SnapshotOrder} from './snapshotOrder';
function deferred<T>() {
  let resolve!: (v:T)=>void, reject!: (r:Error)=>void;
  const promise=new Promise<T>((ok,fail)=>{resolve=ok;reject=fail;});
  return {promise,resolve,reject};
}
describe('desktop native observation order',()=>{
  it('a failed newer read does not erase a valid older result or its own error',async()=>{
    const order=new SnapshotOrder(), slow=deferred<string>(), apply=vi.fn(), report=vi.fn();
    const first=order.read(()=>slow.promise,()=>true,apply,report);
    const reason=Error('fixture unavailable');
    await expect(order.read(()=>Promise.reject(reason),()=>true,apply,report)).rejects.toBe(reason);
    slow.resolve('last observed'); expect(await first).toBe('last observed');
    expect(apply).toHaveBeenCalledExactlyOnceWith('last observed');expect(report).toHaveBeenCalledExactlyOnceWith(reason);
  });
  it('old results cannot cross newer confirmed state, mutations or a retired view',async()=>{
    const order=new SnapshotOrder(), apply=vi.fn(), report=vi.fn();
    for(const kind of ['confirmed','mutation','view']){
      let live=true;const slow=deferred<string>();
      const old=order.read(()=>slow.promise,()=>live,apply,report);
      if(kind==='confirmed')await order.read(()=>Promise.resolve('new'),()=>true,apply,report);
      if(kind==='mutation')order.retire();
      if(kind==='view')live=false;
      slow.resolve('stale');expect(await old).toBeNull();
    }
    expect(apply).toHaveBeenCalledExactlyOnceWith('new');
  });
});
