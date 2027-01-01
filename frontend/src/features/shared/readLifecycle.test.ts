import {describe,expect,it,vi} from 'vitest';
import {ReadLifecycle} from './readLifecycle';

function deferred<T>(){
  let resolve!:(value:T)=>void;
  let reject!:(error:unknown)=>void;
  const promise=new Promise<T>((ok,fail)=>{resolve=ok;reject=fail;});
  return {promise,resolve,reject};
}

describe('shared authoritative read lifecycle',()=>{
  it('coalesces concurrent refreshes, waits for the trailing snapshot, and ignores the superseded one',async()=>{
    const reads=new ReadLifecycle(),first=deferred<number>(),last=deferred<number>();
    const accept=vi.fn(),reject=vi.fn(),initial=vi.fn(()=>first.promise),refresh=vi.fn(()=>last.promise);
    const a=reads.read('tasks',initial,accept,reject);
    await Promise.resolve();
    const b=reads.read('tasks',refresh,accept,reject);
    const c=reads.read('tasks',refresh,accept,reject);
    expect(initial).toHaveBeenCalledTimes(1);
    expect(refresh).not.toHaveBeenCalled();
    first.resolve(1);
    await vi.waitFor(()=>expect(refresh).toHaveBeenCalledTimes(1));
    expect(accept).not.toHaveBeenCalled();
    last.resolve(2);
    await Promise.all([a,b,c]);
    expect(accept).toHaveBeenCalledExactlyOnceWith(2);
    expect(reject).not.toHaveBeenCalled();
  });
  it('retires stale successes and errors across disconnect/reconnect without overlapping the same resource',async()=>{
    const reads=new ReadLifecycle(),old=deferred<number>(),next=deferred<number>();
    const accept=vi.fn(),reject=vi.fn(),reload=vi.fn(()=>next.promise);
    const a=reads.read('history',()=>old.promise,accept,reject);
    await Promise.resolve();
    reads.invalidate();
    const b=reads.read('history',reload,accept,reject);
    expect(reload).not.toHaveBeenCalled();
    old.reject(Error('old connection'));
    await vi.waitFor(()=>expect(reload).toHaveBeenCalledOnce());
    next.resolve(42);
    await Promise.all([a,b]);
    expect(accept).toHaveBeenCalledExactlyOnceWith(42);
    expect(reject).not.toHaveBeenCalled();
  });
  it('one slow resource does not block another and invalidation suppresses a late response',async()=>{
    const reads=new ReadLifecycle(),slow=deferred<number>(),accept=vi.fn(),reject=vi.fn();
    const a=reads.read('tasks',()=>slow.promise,accept,reject);
    await Promise.resolve();
    await reads.read('transfers',async()=>12,accept,reject);
    reads.invalidate('tasks');
    slow.resolve(99);await a;
    expect(accept).toHaveBeenCalledExactlyOnceWith(12);
  });
});

it('allows an explicit mutation to retire one query without opening unbounded additional reads',async()=>{
 const reads=new ReadLifecycle(),a=deferred<number>(),b=deferred<number>(),c=deferred<number>();
 const accept=vi.fn(),reject=vi.fn(),next=vi.fn(()=>c.promise);
 const first=reads.read('status',()=>a.promise,accept,reject);
 await Promise.resolve();
 reads.retire('status');
 const second=reads.read('status',()=>b.promise,accept,reject);
 await Promise.resolve();
 for(let i=0;i<5;i++){reads.retire('status');void reads.read('status',next,accept,reject);}
 expect(next).not.toHaveBeenCalled();
 b.resolve(2);
 await vi.waitFor(()=>expect(next).toHaveBeenCalledOnce());
 c.resolve(3);await second;expect(accept).toHaveBeenCalledExactlyOnceWith(3);
 a.resolve(1);await first;expect(accept).toHaveBeenCalledTimes(1);
});
