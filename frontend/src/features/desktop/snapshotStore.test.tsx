import {StrictMode} from 'react';
import {act,render} from '@testing-library/react';
import {describe,expect,it,vi} from 'vitest';
import {createSnapshotStore,shallowEqual,useSnapshotSelector} from './snapshotStore';
import type {AppStateSnapshot,TaskItem} from '../../lib/types';

const task:TaskItem={id:'t1',sessionId:'s1',name:'build',deviceAlias:'peer',durationLabel:'—',state:'running',exitCode:null,truncated:false,logs:[]};
const base:AppStateSnapshot={runtimeConnected:true,deviceId:'dev',localFingerprint:'fp',networkPolicy:'auto',relayUrl:'https://relay',relayStatus:'connected',activeSession:null,pendingApproval:null,pendingFingerprint:null,tasks:[task],transfers:[],auditEvents:[],enterpriseLocked:false,enterpriseLockReason:''};

describe('snapshotStore slice subscriptions',()=>{
  it('notifies only matching slices, ignores no-op commits and caches object selectors',()=>{
    const store=createSnapshotStore(base);
    let taskRenders=0,connectedRenders=0;
    function TaskProbe(){taskRenders++;const tasks=useSnapshotSelector(store,s=>s.tasks);return <span data-testid="tasks">{tasks.length}</span>;}
    function FlagProbe(){connectedRenders++;const connected=useSnapshotSelector(store,s=>s.runtimeConnected);return <span>{String(connected)}</span>;}
    const view=render(<StrictMode><><TaskProbe/><FlagProbe/></></StrictMode>);
    const t0=taskRenders,c0=connectedRenders;

    act(()=>store.setSnapshot(store.getSnapshot()));
    act(()=>store.patch({relayStatus:base.relayStatus}));
    expect(taskRenders).toBe(t0);expect(connectedRenders).toBe(c0);

    act(()=>store.setSnapshot({...base,tasks:[task,{...task,id:'t2'}]}));
    expect(taskRenders).toBeGreaterThan(t0);expect(connectedRenders).toBe(c0);
    expect(view.getByTestId('tasks').textContent).toBe('2');

    const consoleError=vi.spyOn(console,'error');
    function ObjectProbe(){const slice=useSnapshotSelector(store,s=>({tasks:s.tasks,relayStatus:s.relayStatus}),shallowEqual);return <span>{slice.relayStatus}</span>;}
    const inner=render(<StrictMode><ObjectProbe/></StrictMode>);
    const before=consoleError.mock.calls.length;
    act(()=>store.patch({auditEvents:[{eventId:'e',actor:'a',action:'b',decision:'c',result:'d',at:'2027-01-01T00:00:00Z'}]}));
    expect(consoleError.mock.calls.slice(before).flat().some(message=>String(message).includes('should be cached'))).toBe(false);
    view.unmount();inner.unmount();consoleError.mockRestore();
  });
});
