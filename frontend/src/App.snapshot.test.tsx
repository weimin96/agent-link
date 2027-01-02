import {act, render, screen, waitFor, within} from '@testing-library/react';
import {describe,expect,it,vi} from 'vitest';
import userEvent from '@testing-library/user-event';
import {App} from './App';
import type {AppStateSnapshot} from './lib/types';
import type {DesktopBridge} from './lib/bridge';

const base:AppStateSnapshot={runtimeConnected:true,deviceId:'host',localDeviceName:'fixture',localFingerprint:null,
  networkPolicy:'auto',relayUrl:'https://example.invalid',relayStatus:'disconnected',activeSession:null,
  pendingApproval:null,pendingFingerprint:null,tasks:[],transfers:[],auditEvents:[],enterpriseLocked:false,enterpriseLockReason:''};

describe('App snapshot authority',()=>{
  it('does not infer a connected relay from generating an assistance code',async()=>{
    const bridge={getAppState:vi.fn(async()=>base),listAuditEvents:vi.fn(async()=>[]),createInvite:vi.fn(async()=>({
      invite_code:'AB12-CD34-EF56',target_device_id:'host',local_fingerprint:'fixture',expires_at:new Date(Date.now()+600000).toISOString()
    }))} as unknown as DesktopBridge;
    render(<App bridge={bridge}/>);
    await userEvent.setup().click(await screen.findByRole('button',{name:'生成一次性协助码'}));
    await waitFor(()=>expect(bridge.createInvite).toHaveBeenCalledOnce());
    expect(screen.queryByLabelText('接收状态：可连接')).not.toBeInTheDocument();
  });
  it('drops a pending approval as soon as its native snapshot disappears',async()=>{
    let notify=()=>{};
    const pending={sessionId:'pending',peerAlias:'peer',peerDeviceId:'device',peerFingerprint:'A',localFingerprint:'B',directory:'dir',requestedCapabilities:['diagnostics' as const],ttlSeconds:60,dataDestination:'local'};
    let snapshot:AppStateSnapshot={...base,pendingApproval:pending};
    const bridge={getAppState:vi.fn(async()=>snapshot),subscribeStateChanges:vi.fn(async fn=>{notify=fn;return ()=>{};})} as unknown as DesktopBridge;
    render(<App bridge={bridge}/>);
    expect(await screen.findByRole('dialog')).toBeVisible();
    await waitFor(()=>expect(bridge.subscribeStateChanges).toHaveBeenCalledOnce());
    snapshot=base;act(()=>notify());
    await waitFor(()=>expect(screen.queryByRole('dialog')).toBeNull());
  });
});

it('keeps direct collection distinct from connecting and no obsolete star next to connect',async()=>{
  const id='11111111-2222-4333-8444-555555555555';
  let entries:import('./lib/favorites').FavoriteDevice[]=[];
  const save=vi.fn(async(input:import('./lib/favorites').FavoriteInput)=>{
    const item={id:'favorite-1',address:input.address!,device_id:null,label:input.label??null,has_code:false,verified:false,bound:false,active_sessions:[]};
    entries=[item];return item;
  });
  const bridge={getAppState:vi.fn(async()=>({...base,deviceId:id})),publicDeviceAddress:vi.fn(async()=>456123789),shared:{devices:vi.fn(async()=>({devices:[],manager_running:true})),favoriteList:vi.fn(async()=>entries),favoriteSave:save,favoriteRemove:vi.fn(),favoriteConnect:vi.fn(),sessions:vi.fn(async()=>({sessions:[]}))}} as unknown as DesktopBridge;
  const u=userEvent.setup();render(<App bridge={bridge}/>);
  expect(await screen.findByText('456 123 789')).toBeVisible();
  expect(within(screen.getByRole('heading',{name:'连接伙伴设备'}).closest('[data-wii-card]')!).queryByRole('button',{name:'收藏设备'})).toBeNull();
  await u.click(screen.getByRole('button',{name:'收藏设备'}));
  await u.click(await screen.findByRole('button',{name:'添加收藏'}));
  await u.type(screen.getByLabelText('设备 ID'),'123456789');
  await u.type(screen.getByLabelText('名称（可选）'),'新收藏');
  await u.click(screen.getByRole('button',{name:'保存收藏'}));
  expect(await screen.findByText('新收藏')).toBeVisible();
  expect(save).toHaveBeenCalledWith({address:'123456789',label:'新收藏'});
  expect(bridge.shared?.favoriteConnect).not.toHaveBeenCalled();
});



it('records shows only authenticated inbound operations, not controller task or transfer cache',async()=>{
  const task={id:'old-task',sessionId:'old-session',name:'历史构建',deviceAlias:'设备',durationLabel:'1 秒',state:'running' as const,exitCode:null,truncated:false,logs:['本机缓存日志']};
  const transfer={id:'old-transfer',sessionId:'old-session',direction:'push' as const,targetPath:'fixture.txt',transferredBytes:10,totalBytes:10,status:'completed' as const,error:null};
  const refresh=vi.fn(async()=>({has_more:false,latest_unavailable:false}));
  const cancel=vi.fn();
  const listIncomingOperations=vi.fn(async()=>[{event_id:'incoming',host_connection_id:'grant',session_id:'received-session',request_id:'input',peer_device_id:'peer',peer_name:'已授权对端',action:'computer_operate' as const,outcome:'dispatched' as const,at:new Date().toISOString()}]);
  const bridge={getAppState:vi.fn(async()=>({...base,tasks:[task],transfers:[transfer]})),remoteRefreshTask:refresh,cancelTask:cancel,listIncomingOperations} as unknown as DesktopBridge;
  render(<App bridge={bridge}/>);
  const nav=await screen.findByRole('navigation',{name:'主导航'});
  expect(within(nav).queryByRole('button',{name:'任务'})).toBeNull();
  await userEvent.setup().click(within(nav).getByRole('button',{name:'记录'}));
  const records=await screen.findByRole('region',{name:'远端操作记录'});
  expect(await within(records).findByText('已授权对端')).toBeVisible();
  expect(within(records).getByText('已发送输入')).toBeVisible();
  expect(screen.queryByText('历史构建')).toBeNull();
  expect(screen.queryByText('fixture.txt')).toBeNull();
  expect(screen.queryByText('本机缓存日志')).toBeNull();
  expect(bridge.getAppState).not.toHaveBeenCalledWith({id:'old-task',sessionId:'old-session'});
  expect(refresh).not.toHaveBeenCalled();
  expect(cancel).not.toHaveBeenCalled();
});

it.each([['connected','未开放'],['disconnected','离线'],['reconnecting','连接中'],['offline','离线'],['unverified','离线']] as const)('shows verified toolbar status %s without a logo or duplicate product title',async(status,label)=>{
  const bridge={getAppState:vi.fn(async()=>({...base,relayStatus:status,localDeviceName:'本机测试'}))} as unknown as DesktopBridge;
  render(<App bridge={bridge}/>);
  const toolbar=screen.getByRole('banner',{name:'状态栏'});
  expect(within(toolbar).queryByRole('button',{name:'本机身份'})).toBeNull();
  expect(await within(toolbar).findByLabelText('本机协助名称')).toHaveTextContent('本机测试');
  expect(within(toolbar).getByLabelText('接收状态：'+label)).toHaveTextContent(label);
  expect(within(toolbar).queryByText('AgentLink')).toBeNull();
  expect(toolbar.querySelector('img')).toBeNull();
});


it.each([['host','active','connected','接受协助'],['controller','active','connected',null],['host','pending','connected',null],['controller','active','disconnected',null]] as const)('keeps global toolbar clean across session roles (%s/%s/%s)',async(role,state,relayStatus,label)=>{
  const activeSession={sessionId:'fixture-session',peerDeviceId:'device',peerAlias:'对方设备',role,state,capabilities:['diagnostics' as const],expiresAt:new Date(Date.now()+60_000).toISOString()};
  const bridge={getAppState:vi.fn(async()=>({...base,relayStatus,activeSession}))} as unknown as DesktopBridge;
  render(<App bridge={bridge}/>);
  const toolbar=screen.getByRole('banner',{name:'状态栏'});
  expect(within(toolbar).queryByRole('button',{name:'本机身份'})).toBeNull();
  await within(toolbar).findByLabelText('本机协助名称');
  expect(within(toolbar).queryByRole('img',{name:'接受协助'})).toBeNull();expect(within(toolbar).queryByRole('img',{name:'协助对方'})).toBeNull();
  if(label)expect(await screen.findByRole('region',{name:'当前连接'})).toBeVisible();
});

it('keeps ordinary outgoing controls only in the workbench and restores them through sidebar navigation',async()=>{
 const activeSession={sessionId:'fixture-session',peerDeviceId:'device',peerAlias:'对方设备',role:'controller' as const,state:'active' as const,capabilities:['diagnostics' as const],expiresAt:new Date(Date.now()+60_000).toISOString()};
 const bridge={getAppState:vi.fn(async()=>({...base,relayStatus:'connected' as const,activeSession}))} as unknown as DesktopBridge;
 render(<App bridge={bridge}/>);const u=userEvent.setup();
 const toolbar=screen.getByRole('banner',{name:'状态栏'});await screen.findByRole('region',{name:'工程协助概览'});
 expect(toolbar.querySelector('.toolbar-session-zone')).toBeNull();
 expect(screen.getByRole('button',{name:'断开连接'})).toBeVisible();
 for(const name of ['收藏设备','记录','设置']){
   await u.click(within(screen.getByRole('navigation',{name:'主导航'})).getByRole('button',{name}));
   expect(toolbar.querySelector('.toolbar-session-zone')).toBeNull();
   expect(within(toolbar).queryByRole('button',{name:'断开连接'})).toBeNull();
   expect(within(toolbar).queryByLabelText('本次授权范围')).toBeNull();
 }
 await u.click(within(screen.getByRole('navigation',{name:'主导航'})).getByRole('button',{name:'远程协助'}));
 await screen.findByRole('region',{name:'工程协助概览'});expect(toolbar.querySelector('.toolbar-session-zone')).toBeNull();
 expect(screen.getByRole('button',{name:'断开连接'})).toBeVisible();
 expect(screen.getByLabelText('本次授权范围')).toBeVisible();
});

it('opens the current inbound records without the retired recovery panels',async()=>{
  const listIncomingOperations=vi.fn(async()=>[]);
  const bridge={getAppState:vi.fn(async()=>({...base,resources:{project_root:null,allow_file_write:false,actions_file:null,task_db:null}})),
    listIncomingOperations} as unknown as DesktopBridge;
  render(<App bridge={bridge}/>);
  const u=userEvent.setup();
  await screen.findByText('fixture');
  await u.click(screen.getByRole('button',{name:'设置'}));
  expect(screen.queryByRole('button',{name:'传输与断点'})).toBeNull();
  expect(screen.getByRole('button',{name:'工作目录'})).toBeVisible();
  await u.click(screen.getByRole('button',{name:'记录'}));
  await waitFor(()=>expect(listIncomingOperations).toHaveBeenCalled());
  expect(screen.queryByText('本机恢复管理',{exact:true})).toBeNull();
  expect(screen.queryByRole('button',{name:'查看下载断点'})).toBeNull();
  expect(screen.queryByRole('button',{name:'查看保留断点'})).toBeNull();
});
