import {afterEach,describe,expect,it,vi} from 'vitest';
import {invoke} from '@tauri-apps/api/core';
import {createTauriBridge} from './bridge';

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}));
vi.mock('@tauri-apps/api/event',()=>({listen:vi.fn(async()=>()=>{})}));

describe('native state and output cursors',()=>{
  afterEach(()=>{vi.resetAllMocks();Reflect.deleteProperty(window,'__TAURI_INTERNALS__');});
  it('uses the exact native rename command and observes the persisted name in the next state delta',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const mock=vi.mocked(invoke);
    const bridge=createTauriBridge();
    mock.mockResolvedValueOnce('studio-mac');
    expect(await bridge.updateDeviceName?.('studio-mac')).toBe('studio-mac');
    expect(mock).toHaveBeenLastCalledWith('update_device_name',{name:'studio-mac'});
    mock.mockResolvedValueOnce({epoch:'rename-epoch',revision:1,changes:{
      device_id:'fixture-id',local_device_name:'studio-mac',local_fingerprint:'AAAA-BBBB-CCCC-DDDD',
      network_policy:'offline',active_session:null,pending_approval:null,pending_fingerprint:null,
      tasks:[],transfers:[],audit_events:[]
    }});
    expect((await bridge.getAppState()).localDeviceName).toBe('studio-mac');
  });
  it('reuses unchanged task, transfer and audit projections across deltas, never across an epoch reset',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const task={id:'task',session_id:'sess',peer_device_id:'peer',device_alias:'peer',name:'build',state:'running',exit_code:null,truncated:false,log_start_offset:0,next_offset:3,total_output_bytes:3,logs:[]};
    const transfer={id:'transfer',session_id:'sess',direction:'push',target_path:'synthetic',state:'streaming',transferred_bytes:4096,total_bytes:8192,error:null};
    const audit={event_id:'audit',actor:'local-owner',action:'session.approve',decision:'approved',result:'ok',at:'2027-01-01T00:00:00Z'};
    const session={session_id:'sess',peer_device_id:'peer',peer_alias:'peer',state:'active',role:'controller',capabilities:['diagnostics'],expires_at:new Date(Date.now()+60000).toISOString(),rpc_queue:{waiting:1,active:1,acquired:1,cancelled_waiters:0,max_waiting:2,last_wait_us:10,max_wait_us:20}};
    const approval={session_id:'pending-1',peer_device_id:'peer',peer_alias:'peer',peer_fingerprint:'fp',local_fingerprint:'lfp',requested_capabilities:['file_read'],requested_ttl_seconds:60};
    const base={device_id:'device',local_fingerprint:'fp',network_policy:'auto',relay_url:'https://relay',relay_status:'connected',active_session:session,pending_approval:approval,pending_fingerprint:null,pending_operation:null,busy:false,connection_error:null,resources:{project_root:null,allow_file_write:false,actions_file:null,task_db:null},tasks:[task],transfers:[transfer],audit_events:[audit]};
    const mocked=vi.mocked(invoke);
    mocked
      .mockResolvedValueOnce({epoch:'sections-1',revision:1,changes:base})
      .mockResolvedValueOnce({epoch:'sections-1',revision:2,changes:{transfers:[{...transfer,transferred_bytes:8192,state:'completed'}]}})
      .mockResolvedValueOnce({epoch:'sections-1',revision:3,changes:{audit_events:[{...audit,event_id:'new-audit'}]}})
      .mockResolvedValueOnce({epoch:'sections-1',revision:4,changes:{tasks:[{...task,state:'succeeded'}]}})
      .mockResolvedValueOnce({epoch:'sections-2',revision:1,changes:base});
    const bridge=createTauriBridge();
    const first=await bridge.getAppState();
    const progress=await bridge.getAppState();
    expect(progress.tasks).toBe(first.tasks);
    expect(progress.auditEvents).toBe(first.auditEvents);
    expect(progress.transfers).not.toBe(first.transfers);
    expect(progress.transfers[0]?.transferredBytes).toBe(8192);
    expect(progress.activeSession).toBe(first.activeSession);
    expect(progress.pendingApproval).toBe(first.pendingApproval);
    const audited=await bridge.getAppState();
    expect(audited.tasks).toBe(progress.tasks);
    expect(audited.transfers).toBe(progress.transfers);
    expect(audited.auditEvents).not.toBe(progress.auditEvents);
    const finished=await bridge.getAppState();
    expect(finished.auditEvents).toBe(audited.auditEvents);
    expect(finished.transfers).toBe(audited.transfers);
    expect(finished.tasks).not.toBe(audited.tasks);
    expect(finished.tasks[0]?.state).toBe('succeeded');
    const restarted=await bridge.getAppState();
    expect(restarted.tasks).not.toBe(finished.tasks);
    expect(restarted.transfers).not.toBe(finished.transfers);
    expect(restarted.auditEvents).not.toBe(finished.auditEvents);
    expect(restarted.activeSession).not.toBe(finished.activeSession);
    expect(restarted.pendingApproval).not.toBe(finished.pendingApproval);
    expect(restarted.transfers[0]?.transferredBytes).toBe(4096);
    expect(mocked.mock.calls.every(([name])=>name==='get_app_state_delta')).toBe(true);
  });
  it('maps the core connection instant independently of the grant deadline',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const connectedAt=new Date(Date.now()-65_000).toISOString();
    vi.mocked(invoke).mockResolvedValueOnce({epoch:'connection-epoch',revision:1,changes:{
      device_id:'fixture-id',local_fingerprint:'AAAA-BBBB-CCCC-DDDD',network_policy:'auto',
      active_session:{session_id:'session',peer_device_id:'peer',peer_alias:'peer alias',state:'active',role:'host',capabilities:['diagnostics'],connected_at:connectedAt,expires_at:new Date(Date.now()+60_000).toISOString(),until_disconnect:true},
      pending_approval:null,pending_fingerprint:null,tasks:[],transfers:[],audit_events:[]
    }});
    expect((await createTauriBridge().getAppState()).activeSession?.connectedAt).toBe(connectedAt);
  });
  it('dispatches the same typed workspace commands with an exact source and session, without fallback',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const mock=vi.mocked(invoke);
    const bridge=createTauriBridge();
    const direct=bridge.directWorkspace?.('direct-id');
    mock.mockResolvedValueOnce({entries:[{relative_path:'file.txt'}]});
    expect(await direct?.remoteListFiles('.')).toEqual({entries:[{relative_path:'file.txt'}]});
    expect(mock).toHaveBeenLastCalledWith('controller_workspace',{target:{source:'direct',session_id:'direct-id'},operation:{operation:'list_files',body:{path:'.'}}});
    mock.mockResolvedValueOnce({task_id:'task',state:'accepted'});
    expect(await bridge.shared?.run('shared-id','request-id','check')).toEqual({task_id:'task',state:'accepted'});
    expect(mock).toHaveBeenLastCalledWith('controller_workspace',{target:{source:'shared',session_id:'shared-id'},operation:{operation:'run',body:{request_id:'request-id',action_name:'check'}}});
    mock.mockRejectedValueOnce(Error('session revoked'));
    await expect(direct?.remoteInfo()).rejects.toMatchObject({message:expect.stringContaining('协助已结束')});
    expect(mock).toHaveBeenCalledTimes(3);
  });
  it('receives only deltas, loads the selected log, appends and trims, and resets after an epoch change',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const task={id:'task',session_id:'sess',peer_device_id:'peer',device_alias:'peer',name:'build',state:'running',exit_code:null,truncated:false,log_start_offset:0,next_offset:3,total_output_bytes:3,logs:[]};
    const base={device_id:'device',local_fingerprint:'fp',network_policy:'auto',relay_url:'https://relay',relay_status:'connected',active_session:null,pending_approval:null,pending_fingerprint:null,pending_operation:null,busy:false,connection_error:null,resources:{project_root:null,allow_file_write:false,actions_file:null,task_db:null},tasks:[task],transfers:[],audit_events:[]};
    const mocked=vi.mocked(invoke);
    mocked
      .mockResolvedValueOnce({epoch:'epoch-1',revision:1,changes:base})
      .mockResolvedValueOnce({epoch:'epoch-1',revision:1,changes:{}})
      .mockResolvedValueOnce({start_offset:0,next_offset:3,from_offset:0,reset:true,chunks:['中']})
      .mockResolvedValueOnce({epoch:'epoch-1',revision:2,changes:{tasks:[{...task,next_offset:7,total_output_bytes:7}]}})
      .mockResolvedValueOnce({start_offset:0,next_offset:7,from_offset:3,reset:false,chunks:['😀']})
      .mockResolvedValueOnce({epoch:'epoch-1',revision:3,changes:{tasks:[{...task,log_start_offset:3,next_offset:10,total_output_bytes:10,cache_truncated:true}]}})
      .mockResolvedValueOnce({start_offset:3,next_offset:10,from_offset:7,reset:false,chunks:['文']})
      .mockResolvedValueOnce({epoch:'epoch-2',revision:1,changes:base})
      .mockResolvedValueOnce({start_offset:0,next_offset:3,from_offset:0,reset:true,chunks:['新']});
    const bridge=createTauriBridge();
    expect((await bridge.getAppState()).tasks[0]?.logs).toEqual([]);
    const selected={id:'task',sessionId:'sess'};
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['中']);
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['中😀']);
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['😀文']);
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['新']);
    expect(mocked.mock.calls.filter(([cmd])=>cmd==='get_cached_task_log').map(([,args])=>(args as {knownEnd:number|null}).knownEnd)).toEqual([null,3,7,null]);
    expect(mocked.mock.calls.every(([cmd])=>cmd!=='get_app_state')).toBe(true);
  });
  it('tries one exact cache reset for an invalid byte delta, but never retries a denied cache read',async()=>{
    Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
    const task={id:'task',session_id:'sess',peer_device_id:'peer',device_alias:'peer',name:'build',state:'running',exit_code:null,truncated:false,log_start_offset:0,next_offset:3,total_output_bytes:3,logs:[]};
    const base={device_id:'device',local_fingerprint:'fp',network_policy:'auto',active_session:null,pending_approval:null,pending_fingerprint:null,tasks:[task],transfers:[],audit_events:[]};
    const mock=vi.mocked(invoke);
    mock
      .mockResolvedValueOnce({epoch:'epoch',revision:1,changes:base})
      .mockResolvedValueOnce({start_offset:0,next_offset:3,from_offset:0,reset:true,chunks:['中']})
      .mockResolvedValueOnce({epoch:'epoch',revision:2,changes:{tasks:[{...task,next_offset:6,total_output_bytes:6}]}})
      .mockResolvedValueOnce({start_offset:1,next_offset:6,from_offset:3,reset:false,chunks:['新']})
      .mockResolvedValueOnce({start_offset:0,next_offset:6,from_offset:0,reset:true,chunks:['中新']})
      .mockResolvedValueOnce({epoch:'epoch',revision:3,changes:{tasks:[{...task,next_offset:9,total_output_bytes:9}]}})
      .mockRejectedValueOnce(Error('session revoked'));
    const bridge=createTauriBridge(),selected={id:'task',sessionId:'sess'};
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['中']);
    expect((await bridge.getAppState(selected)).tasks[0]?.logs).toEqual(['中新']);
    const failed=(await bridge.getAppState(selected)).tasks[0];
    expect(failed?.logs).toEqual([]);
    expect(failed?.logCacheError).toBeTruthy();
    const calls=mock.mock.calls.filter(([cmd])=>cmd==='get_cached_task_log');
    expect(calls.map(([,args])=>(args as {knownEnd:number|null}).knownEnd)).toEqual([null,3,null,6]);
    for(const [,args] of calls)expect(args).toMatchObject({sessionId:'sess',taskId:'task'});
  });

});

it('uses the UI-only directory grant command for both exact routes without an unbound operation or fallback',async()=>{
  Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
  try{
    const mock=vi.mocked(invoke);mock.mockClear();mock.mockResolvedValue({state:'completed'});
    const bridge=createTauriBridge();
    await bridge.directWorkspace?.('direct-id').remotePushDirectoryAuto?.('folder-id','a/src','src');
    expect(mock).toHaveBeenLastCalledWith('directory_transfer',{target:{source:'direct',session_id:'direct-id'},direction:'push',folderId:'folder-id',localRelative:'a/src',remote:'src'});
    await bridge.shared?.directoryTransfer?.('shared-id',{direction:'pull',folderId:'other-folder',localRelative:'public',remote:'remote/public'});
    expect(mock).toHaveBeenLastCalledWith('directory_transfer',{target:{source:'shared',session_id:'shared-id'},direction:'pull',folderId:'other-folder',localRelative:'public',remote:'remote/public'});
    expect(mock).toHaveBeenCalledTimes(2);
  }finally{vi.resetAllMocks();Reflect.deleteProperty(window,'__TAURI_INTERNALS__');}
});

it('maps only typed registered receiver facts and exact route deadlines from native snapshots',async()=>{
  Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
  try{
    const mock=vi.mocked(invoke);mock.mockReset();
    const expires='2027-01-01T10:10:00Z';
    const base={device_id:'fixture',network_policy:'auto',relay_status:'connected',active_session:null,pending_approval:null,pending_fingerprint:null,tasks:[],transfers:[],audit_events:[]};
    mock
      .mockResolvedValueOnce({epoch:'receive-legacy',revision:1,changes:base})
      .mockResolvedValueOnce({epoch:'receive-v2',revision:1,changes:{...base,host_invite_editable:true,host_short_available:true,host_long_available:false,host_invite_expires_at:expires}})
      .mockResolvedValueOnce({epoch:'receive-v2',revision:2,changes:{host_short_available:'true',host_long_available:'true',host_invite_expires_at:'unknown'}})
    const bridge=createTauriBridge();
    expect(await bridge.getAppState()).toMatchObject({hostShortAvailable:null,hostLongAvailable:null,hostInviteExpiresAt:null});
    expect(await bridge.getAppState()).toMatchObject({hostInviteEditable:true,hostShortAvailable:true,hostLongAvailable:false,hostInviteExpiresAt:expires});
    expect(await bridge.getAppState()).toMatchObject({hostShortAvailable:null,hostLongAvailable:null,hostInviteExpiresAt:null});
  }finally{Reflect.deleteProperty(window,'__TAURI_INTERNALS__');}
});
