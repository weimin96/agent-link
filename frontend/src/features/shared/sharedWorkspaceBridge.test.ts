import {describe,it,expect,vi} from 'vitest';
import {sharedWorkspaceBridge,mapSharedTransfers} from './sharedWorkspaceBridge';
import type {SharedCliApi,SharedTransferReceipt} from '../../lib/types';
describe('typed shared workspace',()=>{
  it('binds every remote operation to the selected daemon session without falling back',async()=>{
    const workspace=vi.fn(async(session:string,operation:unknown)=>({entries:[],task_id:'task',session,operation}));
    const api={workspace,actions:vi.fn(async()=>[]),run:vi.fn(async()=>({task_id:'task',state:'accepted'}))} as unknown as SharedCliApi;
    const bridge=sharedWorkspaceBridge(api,'selected');
    await bridge.remoteInfo(); await bridge.remoteListFiles('.');
    await bridge.remotePushAuto!('/local/a','a');
    await bridge.remotePullAuto!('a','/local/b');
    await bridge.remoteTerminal({operation:'close',body:{terminal_id:'terminal'}});
    await bridge.remoteRequestTaskHistory('old-task');
    await bridge.remoteBrowserCheckTools?.('browser-check');
    await bridge.remoteBrowserRead?.('browser-read',{url:'https://fixture.test/'});
    await bridge.remoteBrowserRead?.('browser-follow',{url:'https://fixture.test/',action:{kind:'follow',target:'https://fixture.test/next'}});
    await bridge.remoteBrowserRead?.('browser-current',{action:{kind:'current'}});
    await bridge.remoteBrowserOperate?.('browser-inspect',{kind:'inspect'});
    await bridge.remoteBrowserOperate?.('browser-click',{kind:'click',control_id:'opaque-browser'});
    await bridge.remoteComputerOperate?.('computer-op',{kind:'press',control_id:'opaque'});
    await bridge.remoteComputerOperate?.('computer-snapshot',{kind:'snapshot'});
    await bridge.remoteComputerOperate?.('computer-click',{kind:'click',frame_id:'opaque-frame',x:12,y:8,click_count:2});
    expect(workspace.mock.calls.map(c=>c[0])).toEqual(Array(15).fill('selected'));
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_check_tools',body:{request_id:'browser-check'}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_read',body:{request_id:'browser-read',request:{url:'https://fixture.test/'}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_read',body:{request_id:'browser-follow',request:{url:'https://fixture.test/',action:{kind:'follow',target:'https://fixture.test/next'}}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_read',body:{request_id:'browser-current',request:{action:{kind:'current'}}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_operate',body:{request_id:'browser-inspect',operation:{kind:'inspect'}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'browser_operate',body:{request_id:'browser-click',operation:{kind:'click',control_id:'opaque-browser'}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'computer_operate',body:{request_id:'computer-op',operation:{kind:'press',control_id:'opaque'}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'computer_operate',body:{request_id:'computer-snapshot',operation:{kind:'snapshot'}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'computer_operate',body:{request_id:'computer-click',operation:{kind:'click',frame_id:'opaque-frame',x:12,y:8,click_count:2}}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'push_auto',body:{local:'/local/a',remote:'a'}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'pull_auto',body:{remote:'a',local:'/local/b'}});
    expect(workspace).toHaveBeenCalledWith('selected',{operation:'history',body:{task_id:'old-task'}});
    await expect(sharedWorkspaceBridge({...api,workspace:undefined},'selected').remoteInfo()).rejects.toThrow('共享核心');
  });
  it('never shows other sessions or infers progress from expected bytes',()=>{
    const row:SharedTransferReceipt={id:'row',session_id:'selected',direction:'pull',target_path:'a',state:'unknown',transferred_bytes:5,total_bytes:10,error:'Interrupted'};
    expect(mapSharedTransfers([row,{...row,id:'wrong',session_id:'old'}],'selected')).toEqual([{id:'row',sessionId:'selected',direction:'pull',targetPath:'a',status:'unknown',transferredBytes:5,totalBytes:10,error:'Interrupted',transferRequestId:undefined}]);
  });
});

it('binds directory transfer to a selected session and local picker handle, never generic workspace RPC',async()=>{
  const workspace=vi.fn(),directoryTransfer=vi.fn(async()=>({state:'completed'}));
  const api={workspace,directoryTransfer} as unknown as SharedCliApi;
  const bridge=sharedWorkspaceBridge(api,'folder-session');
  await bridge.remotePushDirectoryAuto!('local-grant','parent/src','src');
  await bridge.remotePullDirectoryAuto!('parent/public','local-grant','public');
  expect(directoryTransfer.mock.calls).toEqual([
    ['folder-session',{direction:'push',folderId:'local-grant',localRelative:'parent/src',remote:'src'}],
    ['folder-session',{direction:'pull',folderId:'local-grant',localRelative:'public',remote:'parent/public'}],
  ]);
  expect(workspace).not.toHaveBeenCalled();
  expect(sharedWorkspaceBridge({...api,directoryTransfer:undefined},'folder-session').remotePushDirectoryAuto).toBeUndefined();
});
it('maps directory identity and actual byte/owner state without converting a sibling session or inventing progress',()=>{
  const directory:SharedTransferReceipt={id:'directory-row',session_id:'selected',direction:'push',target_path:'src',entry_kind:'directory',state:'verifying',transferred_bytes:42,total_bytes:42,owner_controlled:true,can_continue:false,can_retry:true,error:null};
  expect(mapSharedTransfers([directory,{...directory,session_id:'other'}],'selected')).toEqual([
    {id:'directory-row',sessionId:'selected',direction:'push',entryKind:'directory',targetPath:'src',status:'verifying',transferredBytes:42,totalBytes:42,ownerControlled:true,canContinue:false,canRetry:true,error:null,transferRequestId:undefined},
  ]);
});

it('preserves native measured rate even if the first UI receipt is already completed',()=>{
 const row:SharedTransferReceipt={id:'small',session_id:'selected',direction:'push',target_path:'small.txt',state:'completed',transferred_bytes:3763,total_bytes:3763,measured_bytes_per_second:188150,error:null};
 expect(mapSharedTransfers([row],'selected')[0]?.measuredBytesPerSecond).toBe(188150);
});
