import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { App } from './App';
import type { DesktopBridge } from './lib/bridge';

vi.mock('./features/remote/NativeTerminalViewport',()=>import('./features/remote/NativeTerminalViewport.fixture'));
import type {
  ActiveSession,
  AppStateSnapshot,
  IncomingOperation,
  NetworkPolicy,
  PendingApprovalRequest,
  PendingFingerprint,
} from './lib/types';

function fixtureLocalBrowser(name='report.zip'){
  return {
    defaultFolder:vi.fn(async()=>({id:'folder',path:'/tmp/Desktop'})),
    choose:vi.fn(async()=>({id:'folder',path:'/tmp/Desktop'})),
    list:vi.fn(async()=>({entries:[{name,is_dir:false,size_bytes:42,modified_ms:null}],partial:false})),
    resolve:vi.fn(async(_id:string,path:string)=>'/tmp/Desktop/'+path),
    close:vi.fn(async()=>{}),
  };
}
function createMockBridge(): DesktopBridge {
  let policy: NetworkPolicy = 'auto';
  let relayUrl = 'https://dev.wiblog.cn';
  let activeSession: ActiveSession | null = null;
  let pendingFingerprint: PendingFingerprint | null = null;
  const auditEvents = [
    {
      eventId: 'evt-1',
      actor: 'local-owner',
      action: 'app.start',
      decision: 'ready',
      result: 'ok',
      at: '2026-12-26T09:00:00Z',
    },
  ];

  return {
    getAppState: vi.fn(async () => ({
      runtimeConnected: true,
      deviceId: '11111111-1111-4111-8111-111111111111',
      localFingerprint: 'AAAA-BBBB-CCCC-DDDD',
      networkPolicy: policy,
      relayUrl,
      relayStatus: policy === 'offline' ? ('offline' as const) : ('connected' as const),
      activeSession,
      pendingApproval: null,
      pendingFingerprint,
      tasks: [],
      transfers: [],
      auditEvents,
      enterpriseLocked: false,
      enterpriseLockReason: '',
    })),
    createInvite: vi.fn(async () => ({
      target_device_id: '11111111-2222-4333-8444-555555555555',
      invite_code: 'AB12-CD34-EF56',
      local_fingerprint: 'AAAA-BBBB-CCCC-DDDD',
      expires_at: new Date(Date.now() + 600_000).toISOString(),
    })),
    startConnect: vi.fn(async () => {
      pendingFingerprint = {
        id: "fixture-fingerprint",
        peerDeviceId: '33333333-3333-4333-8333-333333333333',
        peerFingerprint: '9999-8888-7777-6666',
        localFingerprint: 'AAAA-BBBB-CCCC-DDDD',
        alreadyPinned: false,
      };
    }),
    confirmPeerFingerprint: vi.fn(async (_id, confirm) => {
      pendingFingerprint = null;
      if (confirm) {
        activeSession = {
          role:'controller',
          sessionId: 'sess-ctrl-1',
          peerDeviceId: '33333333-3333-4333-8333-333333333333',
          peerAlias: '远程设备 (9999-888)',
          state: 'active',
          capabilities: ['diagnostics'],
          expiresAt: new Date(Date.now() + 1800_000).toISOString(),
        };
      }
    }),
    approveIncomingSession: vi.fn(async (params) => {
      activeSession = {
        role:'host',
        sessionId: 'sess-real-1',
        peerDeviceId: "test-peer",
        peerAlias: "test-device",
        state: 'active',
        capabilities: params.capabilities,
        untilDisconnect: params.untilDisconnect,
        expiresAt: new Date(Date.now() + 1800_000).toISOString(),
      };
    }),
    configureResources: vi.fn(async () => {}),
    confirmOperation: vi.fn(async () => {}),
    remoteInfo: vi.fn(async () => ({})),
    remoteActions: vi.fn(async () => []),
    remoteRunTask: vi.fn(async () => "test-task"),
    remoteRequestTaskHistoryByRequest: vi.fn(async () => "history-task"),
    remoteRequestTaskHistory: vi.fn(async () => "history-task"),
    remoteRefreshTask: vi.fn(async () => {}),
    remoteReadTaskLogAt:vi.fn(async()=>({offset:0,next_offset:0,data:"",truncated:false})),
    remoteSearchTaskLogs:vi.fn(async()=>({offset:0,next_offset:0,end:0,matches:[],truncated:false})),
    remoteReadTaskLogBefore:vi.fn(async()=>({offset:0,next_offset:0,data:"",truncated:false})),
    remoteListFiles: vi.fn(async () => ({entries:[],has_more:false,next_cursor:null,partial:false})),
    remotePushAuto:vi.fn(async()=>({suspended:true,transfer_id:'push-retained',confirmed_offset:10,size_bytes:42})),
    remotePullAuto:vi.fn(async()=>({suspended:true,transfer_id:'pull-retained',confirmed_offset:4,size_bytes:12})),
    remoteTerminal:vi.fn(async()=>({terminal_id:"fixture",cols:80,rows:24,state:"running" as const})),
    denyIncomingSession: vi.fn(async () => {}),
    setHostNewOperationsPaused: vi.fn(async (id,paused) => {
      if (!activeSession || activeSession.sessionId!==id || activeSession.role!=='host') throw new Error("no host session");
      activeSession={...activeSession,newOperationsPaused:paused}; return paused;
    }),
    revokeActiveSession: vi.fn(async () => {
      activeSession = null;
    }),
    checkRelayHealth: vi.fn(async () =>
      policy === 'offline' ? ('offline' as const) : ('connected' as const),
    ),
    updateRelayUrl: vi.fn(async (nextUrl) => {
      relayUrl = nextUrl;
      return relayUrl;
    }),
    updateNetworkPolicy: vi.fn(async (next) => {
      policy = next;
      return next;
    }),
    cancelTask: vi.fn(async () => {}),
    listAuditEvents: vi.fn(async () => auditEvents),
  };
}

describe('AgentLink Desktop UI (real bridge + host/controller flows)', () => {
  it('keeps the saved device name when a pre-save native snapshot arrives late',async()=>{
    const bridge=createMockBridge();
    const base=await bridge.getAppState();
    let persisted='agentlink-fixture';
    const actual=()=>({...base,localDeviceName:persisted});
    vi.mocked(bridge.getAppState).mockImplementation(async()=>actual());
    bridge.updateDeviceName=vi.fn(async name=>{persisted=name;return name;});
    let notify:()=>void=()=>{};
    bridge.subscribeStateChanges=vi.fn(async change=>{notify=change;return ()=>{};});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    expect(await screen.findByLabelText('本机协助名称')).toHaveTextContent(persisted);
    await waitFor(()=>expect(bridge.getAppState).toHaveBeenCalledTimes(3));
    await user.click(screen.getByRole('button',{name:'本机身份'}));
    await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    await user.clear(screen.getByLabelText('新设备名'));await user.type(screen.getByLabelText('新设备名'),'workstation-renamed');
    const stale=actual();
    let release!:(value:AppStateSnapshot)=>void;
    const oldRead=new Promise<AppStateSnapshot>(resolve=>{release=resolve;});
    vi.mocked(bridge.getAppState).mockReturnValueOnce(oldRead);
    act(()=>notify());
    await waitFor(()=>expect(bridge.getAppState).toHaveBeenCalledTimes(4));
    await user.keyboard('{Enter}');
    expect(bridge.updateDeviceName).toHaveBeenCalledExactlyOnceWith('workstation-renamed');
    await waitFor(()=>expect(screen.getByLabelText('本机协助名称')).toHaveTextContent('workstation-renamed'));
    await act(async()=>{release(stale);await oldRead;});
    expect(screen.getByLabelText('本机协助名称')).toHaveTextContent('workstation-renamed');
    expect(screen.getByRole('region',{name:'本机身份信息'})).toHaveTextContent('workstation-renamed');
  });
  it('navigates to the in-page identity without covering other controls', async()=>{
    const mock=createMockBridge();render(<App bridge={mock}/>);
    const user=userEvent.setup();
    const identity=await screen.findByRole('button',{name:'本机身份'});
    expect(screen.queryByText('本机设备指纹')).not.toBeInTheDocument();
    await user.click(identity);
    const panel=await screen.findByRole('region',{name:'本机身份信息'});
    expect(panel).toHaveTextContent('AAAA-BBBB-CCCC-DDDD');
    expect(identity.closest('details')).toBeNull();
    expect(screen.queryByRole('button',{name:'我的设备'})).toBeNull();
    expect(screen.getByRole('region',{name:'本机身份设置'})).toContainElement(panel);
    expect(screen.queryByRole('button',{name:'可信设备'})).toBeNull();
    await user.click(screen.getByRole('button',{name:'收藏设备'}));
    expect(screen.getByRole('heading',{name:'收藏设备'})).toBeVisible();
  });

  it('shows honest disconnected state without fake fingerprint in plain browser preview', async () => {
    render(<App />);
    await waitFor(() => {
      expect(screen.getByLabelText('接收状态：离线')).toBeInTheDocument();
    });
    expect(screen.queryByText('无设备指纹')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /生成一次性协助码/ })).toBeDisabled();
    await userEvent.setup().click(screen.getByRole('button',{name:'本机身份'}));
    expect(screen.getByRole('region',{name:'本机身份信息'})).toHaveTextContent('未获取设备指纹');
  });

  it('reports legacy probe as unverified rather than connected',async()=>{
    const bridge=createMockBridge();
    const snap=await bridge.getAppState();
    vi.mocked(bridge.getAppState).mockResolvedValue({...snap,relayStatus:'unverified'});
    render(<App bridge={bridge}/>);
    expect(await screen.findByLabelText('接收状态：离线')).toBeInTheDocument();
    expect(screen.queryByLabelText('接收状态：可连接')).not.toBeInTheDocument();
  });

  it('generates real invite from Rust bridge and copies cleanly', async () => {
    const bridge = createMockBridge();
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined);
    render(<App bridge={bridge} />);

    await waitFor(() => {
      expect(screen.getByLabelText('接收状态：未开放')).toBeInTheDocument();
    });

    await user.click(screen.getByRole('button', { name: /生成一次性协助码/ }));
    expect(screen.getByTestId('invite-code-value').textContent).toBe('AB12-CD34-EF56');

    await user.click(screen.getByRole('button', { name: '复制临时连接信息' }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith('设备 ID：11111111-2222-4333-8444-555555555555\n协助码：AB12-CD34-EF56');
      expect(screen.getByRole('button', { name: '复制临时连接信息' })).not.toHaveAttribute('title');
    });
    const copy=screen.getByRole('button',{name:'复制临时连接信息'});
    await user.unhover(copy);
    await user.hover(copy);
    expect(await screen.findByRole('tooltip')).toHaveTextContent('已复制');
  });

  it('does not render outgoing waiting status or displace the launcher during local receiving operations', async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    let snapshot:AppStateSnapshot={...base,busy:false,hostInviteEditable:false,hostShortAvailable:false,hostLongAvailable:false};
    let notify=()=>{};
    let completeGenerate!:()=>void,completeStop!:()=>void;
    const generateGate=new Promise<void>(resolve=>{completeGenerate=resolve;});
    const stopGate=new Promise<void>(resolve=>{completeStop=resolve;});
    const expiresAt=new Date(Date.now()+900_000).toISOString();
    bridge.subscribeStateChanges=vi.fn(async callback=>{notify=callback;return()=>{};});
    vi.mocked(bridge.getAppState).mockImplementation(async()=>snapshot);
    vi.mocked(bridge.createInvite).mockImplementation(async()=>{
      snapshot={...snapshot,busy:true,hostInviteEditable:false,relayStatus:'disconnected'};notify();
      await generateGate;
      snapshot={...snapshot,busy:true,hostInviteEditable:true,hostShortAvailable:true,hostInviteExpiresAt:expiresAt,relayStatus:'connected'};notify();
      return {target_device_id:base.deviceId!,invite_code:'123456',local_fingerprint:'fixture',expires_at:expiresAt};
    });
    vi.mocked(bridge.revokeActiveSession).mockImplementation(async()=>{
      snapshot={...snapshot,busy:true,hostInviteEditable:false,hostShortAvailable:false,relayStatus:'disconnected'};notify();
      await stopGate;
      snapshot={...snapshot,busy:false,hostInviteEditable:false,hostShortAvailable:false,relayStatus:'connected'};notify();
    });
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await screen.findByLabelText('接收状态：未开放');
    const heading=screen.getByRole('heading',{name:'远程协助'}).closest('header')!;
    const form=screen.getByRole('article',{name:'连接伙伴设备'});
    const device=screen.getByLabelText('对方设备 ID');
    await user.type(device,'123456789');
    await user.click(screen.getByRole('button',{name:'生成一次性协助码'}));
    await screen.findByLabelText('接收状态：离线');
    expect(screen.queryByText('等待连接 / 核验')).not.toBeInTheDocument();
    expect(screen.queryByText('状态待核实')).not.toBeInTheDocument();
    expect(screen.getByRole('heading',{name:'远程协助'}).closest('header')).toBe(heading);
    expect(screen.getByRole('article',{name:'连接伙伴设备'})).toBe(form);
    expect(device).toHaveValue('123456789');
    expect(screen.getByRole('button',{name:'连接设备'})).toBeDisabled();
    await act(async()=>{completeGenerate();await generateGate;});
    const stop=await screen.findByRole('button',{name:'停止全部接收'});
    expect(heading).toContainElement(stop);
    await user.click(stop);
    expect(heading).toContainElement(screen.getByRole('button',{name:'正在停止协助'}));
    expect(screen.queryByText('等待连接 / 核验')).not.toBeInTheDocument();
    expect(screen.queryByRole('region',{name:'当前活跃会话控制'})).not.toBeInTheDocument();
    await act(async()=>{completeStop();await stopGate;});
    await waitFor(()=>expect(screen.getByRole('button',{name:'生成一次性协助码'})).toBeEnabled());
    expect(screen.getByRole('article',{name:'连接伙伴设备'})).toBe(form);
    expect(device).toHaveValue('123456789');
    expect(bridge.revokeActiveSession).toHaveBeenCalledExactlyOnceWith('immediate_disconnect');
  });

  it('keeps an unconfirmed receive stop retriable in the header without a new page row',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    let snapshot:AppStateSnapshot={...base,busy:true,hostInviteEditable:true,hostShortAvailable:true,hostLongAvailable:false,hostInviteExpiresAt:new Date(Date.now()+60000).toISOString()};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>snapshot);
    vi.mocked(bridge.revokeActiveSession).mockRejectedValueOnce(Error('IPC failure')).mockImplementationOnce(async()=>{
      snapshot={...snapshot,busy:false,hostInviteEditable:false,hostShortAvailable:false};
    });
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    const first=await screen.findByRole('button',{name:'停止全部接收'});
    const header=first.closest('header')!;
    await user.click(first);
    expect(await screen.findByText('停止状态待核实')).toBeVisible();
    const retry=screen.getByRole('button',{name:'重试停止'});
    expect(header).toContainElement(retry);
    expect(screen.queryByText('等待连接 / 核验')).not.toBeInTheDocument();
    expect(screen.getByRole('button',{name:'连接设备'})).toBeDisabled();
    await user.click(retry);
    await waitFor(()=>expect(screen.getByRole('button',{name:'生成一次性协助码'})).toBeEnabled());
    expect(bridge.revokeActiveSession).toHaveBeenCalledTimes(2);
  });

  it('waits for target authorization without an initiating identity popup', async()=>{
    const bridge=createMockBridge(), base=await bridge.getAppState();
    let snapshot:AppStateSnapshot={...base,busy:false,pendingFingerprint:null};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>snapshot);
    vi.mocked(bridge.startConnect).mockImplementation(async()=>{snapshot={...snapshot,busy:true};});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await user.type(await screen.findByLabelText('对方设备 ID'),'123456789');
    await user.type(screen.getByLabelText('对方协助码'),'123456');
    await user.click(screen.getByRole('button',{name:'连接设备'}));
    await waitFor(()=>expect(screen.getByText('等待对方确认',{exact:true})).toBeVisible());
    expect(screen.queryByRole('dialog',{name:'连接确认'})).not.toBeInTheDocument();
    expect(bridge.confirmPeerFingerprint).not.toHaveBeenCalled();
  });

  it('verifies an unknown peer inline without a modal', async () => {
    const bridge = createMockBridge();
    const user = userEvent.setup();
    render(<App bridge={bridge} />);

    await waitFor(() => {
      expect(screen.getByLabelText('接收状态：未开放')).toBeInTheDocument();
    });

    await user.type(screen.getByLabelText('对方设备 ID'),'11111111-2222-4333-8444-555555555555');

    await user.type(screen.getByLabelText('对方协助码'), 'ABCD-EF01-2345');
    await user.click(screen.getByRole('button', { name: '连接设备' }));

    await waitFor(() => {
      expect(bridge.startConnect).toHaveBeenCalledWith({deviceId:'11111111-2222-4333-8444-555555555555',inviteCode:'ABCD-EF01-2345',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']});
      expect(screen.getByRole('dialog', { name: '连接确认' })).toBeInTheDocument();
    });
    expect(screen.queryByText('9999-8888-7777-6666')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'查看身份核验码与指纹'}));
    expect(screen.getByText('9999-8888-7777-6666')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: '允许本次连接' }));
    await waitFor(() => {
      expect(bridge.confirmPeerFingerprint).toHaveBeenCalledWith("fixture-fingerprint", true);
      expect(screen.getByRole('region', { name: '当前活跃会话控制' })).toBeInTheDocument();
    });
  });

  it('uses the same-user shared core from the native homepage instead of a separate controller',async()=>{
    const bridge=createMockBridge();
    bridge.startSharedConnect=vi.fn(async()=>{});
    bridge.shared={
      workspace:async<T,>()=>[] as T,
      sessions:vi.fn(async()=>({sessions:[]})),
      tasks:vi.fn(async()=>({tasks:[],omitted:0})),
      actions:vi.fn(async()=>[]),
      run:vi.fn(async()=>({task_id:'fixture',state:'accepted'})),
      observe:vi.fn(async()=>({status:{task_id:'fixture',state:'running',exit_code:null},logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:true})),
      cancel:vi.fn(async()=>({task_id:'fixture',state:'cancelled',exit_code:null})),
      stop:vi.fn(async()=>({local_stopped:true,remote_acknowledged:false})),
    };
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await screen.findByLabelText('接收状态：未开放');
    await user.type(screen.getByLabelText('对方设备 ID'),'11111111-2222-4333-8444-555555555555');
    await user.type(screen.getByLabelText('对方协助码'),'ABCD-EF01-2345');
    await user.click(screen.getByRole('button',{name:'连接设备'}));
    await waitFor(()=>expect(bridge.startSharedConnect).toHaveBeenCalledWith({deviceId:'11111111-2222-4333-8444-555555555555',inviteCode:'ABCD-EF01-2345',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']}));
    expect(bridge.startConnect).not.toHaveBeenCalled();
    expect(screen.queryByRole('button',{name:'AI 协助'})).not.toBeInTheDocument();
    expect(screen.getByRole('heading',{name:'远程协助'})).toBeInTheDocument();
  });

  it('preserves direct input on rejection and retires the draft only after an observed successful session',async()=>{
    const bridge=createMockBridge();vi.mocked(bridge.startConnect).mockRejectedValueOnce(Error('PERMISSION_DENIED'));
    const u=userEvent.setup();render(<App bridge={bridge}/>);await screen.findByLabelText('接收状态：未开放');
    const id=screen.getByLabelText('对方设备 ID'),code=screen.getByLabelText('对方协助码'),connect=screen.getByRole('button',{name:'连接设备'});
    await u.type(id,'123456789');await u.type(code,'654321');await u.click(connect);
    await waitFor(()=>expect(connect).toBeEnabled());expect(id).toHaveValue('123456789');expect(code).toHaveValue('654321');expect(code).toHaveAttribute('type','password');
    await u.click(connect);await screen.findByRole('dialog',{name:'连接确认'});
    expect(code).toHaveValue('654321');await u.click(screen.getByRole('button',{name:'允许本次连接'}));
    await screen.findByRole('region',{name:'当前活跃会话控制'});expect(screen.queryByLabelText('对方协助码')).not.toBeInTheDocument();
    await u.click(screen.getByRole('button',{name:'断开连接'}));expect(await screen.findByLabelText('对方协助码')).toHaveValue('');
  });

  it('retains same-user shared draft through accepted request, late denial, and a fresh edited retry',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();let current:AppStateSnapshot={...base,busy:false},notify=()=>{};
    bridge.subscribeStateChanges=vi.fn(async cb=>{notify=cb;return ()=>{}});vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    bridge.startSharedConnect=vi.fn(async()=>{current={...base,busy:true,sharedConnectPending:true};});
    bridge.shared={workspace:async<T,>()=>[] as T,sessions:vi.fn(async()=>({sessions:[]})),tasks:vi.fn(async()=>({tasks:[],omitted:0}))} as unknown as NonNullable<DesktopBridge['shared']>;
    const u=userEvent.setup();render(<App bridge={bridge}/>);await screen.findByLabelText('接收状态：未开放');
    const id=screen.getByLabelText('对方设备 ID'),code=screen.getByLabelText('对方协助码'),connect=screen.getByRole('button',{name:'连接设备'});
    await u.type(id,'123456789');await u.type(code,'654321');await u.click(connect);await waitFor(()=>expect(bridge.startSharedConnect).toHaveBeenCalledOnce());expect(code).toHaveValue('654321');
    current={...base,busy:false,sharedConnectPending:false,connectionError:'PERMISSION_DENIED: owner rejected'};await act(async()=>{notify()});await waitFor(()=>expect(connect).toBeEnabled());
    expect(id).toHaveValue('123456789');expect(code).toHaveValue('654321');await u.clear(code);await u.type(code,'111222');await u.click(connect);
    await waitFor(()=>expect(bridge.startSharedConnect).toHaveBeenCalledTimes(2));expect(bridge.startSharedConnect).toHaveBeenLastCalledWith(expect.objectContaining({deviceId:'123456789',inviteCode:'111222'}));
    expect(code).toHaveValue('111222');expect(bridge.startConnect).not.toHaveBeenCalled();
  });

  it('hands a manually entered favorite code to the homepage through a deferred denial, without storage or reading a saved code',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();let current:AppStateSnapshot={...base,busy:false},notify=()=>{};
    bridge.subscribeStateChanges=vi.fn(async cb=>{notify=cb;return ()=>{}});vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    const row={id:'favorite-test',address:'123456789',device_id:null,label:'收藏测试',has_code:false,verified:false,bound:false,active_sessions:[]};
    const favoriteConnect=vi.fn(async()=>{current={...base,busy:true,sharedConnectPending:true};});const favoriteSave=vi.fn();
    bridge.shared={sessions:vi.fn(async()=>({sessions:[]})),devices:vi.fn(async()=>({devices:[],manager_running:true})),favoriteList:vi.fn(async()=>[row]),favoriteSave,favoriteRemove:vi.fn(),favoriteConnect} as unknown as NonNullable<DesktopBridge['shared']>;
    const u=userEvent.setup();render(<App bridge={bridge}/>);await screen.findByLabelText('接收状态：未开放');await u.click(screen.getByRole('button',{name:'收藏设备'}));
    await u.click(await screen.findByRole('button',{name:'连接'}));await u.type(screen.getByLabelText('协助码'),'001234');await u.click(screen.getByRole('button',{name:'连接设备'}));
    const id=await screen.findByLabelText('对方设备 ID'),code=screen.getByLabelText('对方协助码');expect(id).toHaveValue('123456789');expect(code).toHaveValue('001234');expect(code).toHaveAttribute('type','password');
    current={...base,busy:false,sharedConnectPending:false,connectionError:'PERMISSION_DENIED: owner rejected'};await act(async()=>{notify()});const connect=screen.getByRole('button',{name:'连接设备'});await waitFor(()=>expect(connect).toBeEnabled());
    expect(code).toHaveValue('001234');await u.click(connect);await waitFor(()=>expect(favoriteConnect).toHaveBeenCalledTimes(2));expect(favoriteConnect).toHaveBeenLastCalledWith(row.id,'001234',true,['browser','network_forward','computer']);expect(favoriteSave).not.toHaveBeenCalled();
    current={...base,busy:false,sharedConnectPending:false,connectionError:'PERMISSION_DENIED: owner rejected again'};await act(async()=>{notify()});await waitFor(()=>expect(connect).toBeEnabled());
    await u.click(screen.getByRole('button',{name:'收藏设备'}));await u.click(screen.getByRole('button',{name:'远程协助'}));expect(await screen.findByLabelText('对方协助码')).toHaveValue('');
    expect(Object.values(localStorage)).not.toContain('001234');
  });

  it('treats a failed state read after submission as observation, not a failed connection',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const peer='33333333-3333-4333-8333-333333333333';
    let current:AppStateSnapshot={...base,busy:false},readFailure=false;
    let notify=()=>{};
    bridge.subscribeStateChanges=vi.fn(async callback=>{notify=callback;return ()=>{};});
    vi.mocked(bridge.getAppState).mockImplementation(async()=>{if(readFailure)throw Error('TIMEOUT');return current;});
    vi.mocked(bridge.createInvite).mockRejectedValueOnce(Error('NETWORK_FAILURE'));
    vi.mocked(bridge.startConnect).mockImplementation(async()=>{readFailure=true;current={...base,busy:true};});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await screen.findByLabelText('接收状态：未开放');
    await user.click(screen.getByRole('button',{name:'生成一次性协助码'}));
    await screen.findByText('网络连接异常');
    await user.type(screen.getByLabelText('对方设备 ID'),peer);
    await user.type(screen.getByLabelText('对方协助码'),'123456');
    await user.click(screen.getByRole('button',{name:'连接设备'}));
    expect(await screen.findByText('连接状态待核实')).toBeVisible();
    expect(screen.queryByText('未及时收到响应')).not.toBeInTheDocument();
    const waiting=await screen.findByText('等待连接 / 核验');
    expect(screen.getByRole('heading',{name:'远程协助'}).closest('header')).toContainElement(waiting);
    expect(waiting).toBeVisible();
    const session:ActiveSession={role:'controller',sessionId:'fresh',peerDeviceId:peer,peerPublicAddress:123456789,peerAlias:'目标设备',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    current={...base,busy:true,activeSession:session};readFailure=false;
    await act(async()=>{notify();});
    await screen.findByRole('region',{name:'当前活跃会话控制'});
    await waitFor(()=>expect(screen.queryByText('连接状态待核实')).not.toBeInTheDocument());
    expect(screen.getByText('网络连接异常')).toBeVisible();
    expect(bridge.startConnect).toHaveBeenCalledTimes(1);
  });

  it('waits for the exact connection receipt when a submission response itself is lost',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const peer='33333333-3333-4333-8333-333333333333';
    let current:AppStateSnapshot={...base,busy:false};let notify=()=>{};
    bridge.subscribeStateChanges=vi.fn(async callback=>{notify=callback;return ()=>{};});
    vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    vi.mocked(bridge.startConnect).mockRejectedValueOnce(Error('TIMEOUT'));
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await screen.findByLabelText('接收状态：未开放');await user.type(screen.getByLabelText('对方设备 ID'),peer);
    await user.type(screen.getByLabelText('对方协助码'),'123456');
    await user.click(screen.getByRole('button',{name:'连接设备'}));
    expect(await screen.findByText('连接结果待核实')).toBeVisible();
    expect(screen.getByRole('button',{name:'连接设备'})).toBeDisabled();
    expect(screen.queryByText('未及时收到响应')).not.toBeInTheDocument();
    current={...base,busy:true,activeSession:{role:'controller',sessionId:'confirmed',peerDeviceId:peer,peerPublicAddress:123456789,peerAlias:'目标设备',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()}};
    await act(async()=>{notify();});
    await screen.findByRole('region',{name:'当前活跃会话控制'});
    await waitFor(()=>expect(screen.queryByText('连接结果待核实')).not.toBeInTheDocument());
    expect(bridge.startConnect).toHaveBeenCalledTimes(1);
  });

  it('opens manual transfers only after connection, sends the selected file once and retains in-flight state across the two workspaces',async()=>{
    const bridge=createMockBridge();const base=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'manual-file-session',peerDeviceId:'peer',peerAlias:'目标工作站',state:'active',capabilities:['file_read','file_write'],expiresAt:new Date(Date.now()+60000).toISOString()};
    let snapshot=base;let notify:()=>void=()=>{};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>snapshot);
    bridge.subscribeStateChanges=vi.fn(async cb=>{notify=cb;return ()=>{};});
    bridge.localBrowser=fixtureLocalBrowser();
    let finish!:(value:unknown)=>void;
    vi.mocked(bridge.remotePushAuto!).mockImplementation(()=>new Promise(resolve=>{finish=resolve;}));
    render(<App bridge={bridge}/>);const user=userEvent.setup();const nav=screen.getByRole('navigation',{name:'主导航'});
    await waitFor(()=>expect(bridge.getAppState).toHaveBeenCalled());
    expect(within(nav).queryByRole('button',{name:'文件传输'})).toBeNull();
    snapshot={...base,activeSession:session};act(()=>notify());
    const workspace=await screen.findByRole('navigation',{name:'会话工作区'});
    expect(within(workspace).getAllByRole('button').map(button=>button.textContent)).toEqual(['概览','文件传输','命令行','网络转发']);
    expect(within(nav).queryByRole('button',{name:'文件传输'})).toBeNull();
    const tab=within(workspace).getByRole('button',{name:'文件传输'});await user.click(tab);
    expect(tab).toHaveAttribute('aria-current','page');
    await screen.findByLabelText('选择 report.zip');
    expect(bridge.localBrowser!.defaultFolder).toHaveBeenCalledOnce();expect(bridge.remotePushAuto).not.toHaveBeenCalled();
    expect(screen.queryByText('高级：指定路径与断点续传')).toBeNull();
    expect(screen.queryByRole('button',{name:'变更审阅'})).toBeNull();
    await user.click(screen.getByLabelText('选择 report.zip'));
    await user.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(bridge.remotePushAuto).toHaveBeenCalledExactlyOnceWith('/tmp/Desktop/report.zip','report.zip');
    await user.click(within(workspace).getByRole('button',{name:'概览'}));await user.click(tab);
    expect(screen.getByRole('button',{name:'发送到远端'})).toBeDisabled();
    expect(bridge.remotePushAuto).toHaveBeenCalledTimes(1);
    await act(async()=>finish({relative_path:'report.zip',size_bytes:42,sha256:'a'.repeat(64),transfer_id:'complete'}));
    expect(await screen.findByText('已确认 1 / 1 个文件')).toBeVisible();
    snapshot={...base,activeSession:null};act(()=>notify());
    await waitFor(()=>expect(screen.queryByRole('navigation',{name:'会话工作区'})).toBeNull());
    expect(within(nav).queryByRole('button',{name:'文件传输'})).toBeNull();
    expect(screen.queryByRole('button',{name:'发送到远端'})).toBeNull();
  });

  it('keeps command and network navigation visible without granting or starting remote operations',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    bridge.remoteNetworkList=vi.fn(async()=>[]);
    const session:ActiveSession={role:'controller',sessionId:'limited',peerDeviceId:'peer',peerAlias:'limited',state:'active',capabilities:['file_read'],expiresAt:new Date(Date.now()+60_000).toISOString()};
    vi.mocked(bridge.getAppState).mockResolvedValue({...base,activeSession:session});
    render(<App bridge={bridge}/>);const user=userEvent.setup();
    const nav=await screen.findByRole('navigation',{name:'会话工作区'});
    await user.click(within(nav).getByRole('button',{name:'命令行'}));
    expect(screen.getByText('本次会话未授权完整命令行。')).toBeVisible();
    expect(bridge.remoteTerminal).not.toHaveBeenCalled();
    await user.click(within(nav).getByRole('button',{name:'网络转发'}));
    expect(screen.getByText('本次会话未授权网络转发。')).toBeVisible();
    expect(bridge.remoteNetworkList).not.toHaveBeenCalled();
  });

  it('requests exact-scope network forwarding from the selected shared connection without an initial grant',async()=>{
    const bridge=createMockBridge();
    const session:import('./lib/types').SharedCliSession={session_id:'review-after-connection',target_device_id:'peer-review',target_alias:'授权测试',target_fingerprint:'FIXTURE',transport_mode:'wss',granted_capabilities:['diagnostics'],expires_at:new Date(Date.now()+60000).toISOString(),readiness:{state:'active',target_admission:'open',operations:{'network.list':'requestable','network.open':'approval_required','network.stop':'requestable'}}};
    const rows:import('./lib/types').NetworkStatus[]=[];
    let deny!:(error:Error)=>void,requests=0;
    const workspace=vi.fn(async(_sid:string,op:import('./lib/types').SharedWorkspaceOperation)=>{
      if(op.operation!=='network')return [];
      if(op.body.action==='list')return rows.slice();
      if(op.body.action==='stop'){rows.length=0;return {stopped:true};}
      if(++requests===1)return new Promise((_resolve,reject)=>{deny=reject;});
      const row:import('./lib/types').NetworkStatus={...op.body.request,id:'exact-scope-rule',local_port:45678,path:'relay',state:'active',active_connections:0,bytes_sent:0,bytes_received:0};
      rows.push(row);return row;
    });
    bridge.shared={workspace:workspace as unknown as NonNullable<import('./lib/types').SharedCliApi['workspace']>,sessions:vi.fn(async()=>({sessions:[session]})),tasks:vi.fn(async()=>({tasks:[],omitted:0})),actions:vi.fn(async()=>[]),run:vi.fn(async()=>({task_id:'fixture',state:'accepted'})),observe:vi.fn(async()=>({status:{task_id:'fixture',state:'running',exit_code:null},logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:true})),cancel:vi.fn(async()=>({task_id:'fixture',state:'cancelled',exit_code:null})),stop:vi.fn(async()=>({local_stopped:true,remote_acknowledged:false}))};
    render(<App bridge={bridge}/>);const user=userEvent.setup();
    const nav=await screen.findByRole('navigation',{name:'会话工作区'});
    await user.click(within(nav).getByRole('button',{name:'网络转发'}));
    expect(await screen.findByText('暂无转发')).toBeVisible();
    expect(requests).toBe(0);
    const button=screen.getByRole('button',{name:'申请网络转发'});
    await user.selectOptions(screen.getByLabelText('模式'),'tcp');
    await user.type(screen.getByLabelText('服务地址'),'127.0.0.1:8080');
    await user.click(button);
    const request={mode:'tcp',targets:[{host:'127.0.0.1',port:8080}],local_port:0};
    expect(workspace).toHaveBeenCalledWith(session.session_id,{operation:'network',body:{action:'start',request,show_credentials:false}});
    expect(screen.getByText('待确认…')).toBeVisible();
    expect(button).toBeDisabled();
    expect(screen.queryByRole('button',{name:'复制本地地址'})).toBeNull();
    await act(async()=>deny(Error('PERMISSION_DENIED')));
    expect(await screen.findByText('转发未获授权，请核对服务地址。')).toBeVisible();
    expect(screen.getByText('暂无转发')).toBeVisible();
    expect(screen.queryByRole('button',{name:'关闭转发'})).toBeNull();
    await user.click(button);
    expect(await screen.findByRole('button',{name:'关闭转发'})).toBeVisible();
    expect(screen.getByText('127.0.0.1:45678')).toBeVisible();
    expect(requests).toBe(2);
    expect(session.granted_capabilities).not.toContain('network_forward');
    await user.click(screen.getByRole('button',{name:'关闭转发'}));
    await waitFor(()=>expect(workspace).toHaveBeenCalledWith(session.session_id,{operation:'network',body:{action:'stop',id:'exact-scope-rule'}}));
    await screen.findByText('暂无转发');
  });

  it('shows the receiving side without fabricating a send capability or destination outside the grant',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const session:ActiveSession={role:'host',sessionId:'receiving-files',peerDeviceId:'peer',peerAlias:'发送方',state:'active',capabilities:['file_write'],expiresAt:new Date(Date.now()+60000).toISOString()};
    vi.mocked(bridge.getAppState).mockResolvedValue({...base,activeSession:session,resources:{project_root:'/tmp/approved',allow_file_write:true,actions_file:null,task_db:null}});
    render(<App bridge={bridge}/>);
    expect(await screen.findByRole('region',{name:'当前连接'})).toHaveTextContent('发送方');
    expect(within(screen.getByRole('navigation',{name:'主导航'})).queryByRole('button',{name:'文件传输'})).toBeNull();
    expect(screen.queryByRole('navigation',{name:'会话工作区'})).toBeNull();
    expect(screen.queryByRole('button',{name:'发送到远端'})).toBeNull();expect(bridge.remotePushAuto).not.toHaveBeenCalled();
  });

  it('shows the receiving workspace, leaves toolbar clear and keeps stop reachable',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const session:ActiveSession={role:'host',sessionId:'receiving',peerDeviceId:'peer',peerPublicAddress:123456789,commandPreauthorized:true,peerAlias:'对方测试设备',state:'active',capabilities:['file_write'],connectedAt:new Date(Date.now()-65_000).toISOString(),expiresAt:new Date(Date.now()+60000).toISOString(),untilDisconnect:true};
    vi.mocked(bridge.getAppState).mockResolvedValue({...base,activeSession:session});
    render(<App bridge={bridge}/>);
    const card=await screen.findByRole('region',{name:'当前连接'});
    expect(within(card).getByText('对方测试设备')).toBeVisible();
    const elapsed=within(card).getByLabelText('连接时长');
    expect(elapsed.textContent).toMatch(/^00:01:0[45-7]$/);
    const initial=elapsed.textContent;
    await waitFor(()=>expect(elapsed.textContent).not.toBe(initial),{timeout:2500});
    expect(screen.getByRole('region',{name:'被协助端会话概况'})).toBeVisible();
    expect(within(card).getByRole('button',{name:'断开连接'})).toBeVisible();
    expect(within(screen.getByRole('banner',{name:'状态栏'})).queryByRole('button',{name:'断开连接'})).not.toBeInTheDocument();
    await userEvent.click(within(card).getByLabelText('本次授权范围'));
    expect(screen.getByText('设备 ID：123 456 789')).toBeVisible();
    expect(screen.queryByText(/本次命令免重复审批/)).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button',{name:'设置'}));
    expect(screen.getByRole('button',{name:'断开连接'})).toBeVisible();
    expect(within(screen.getByRole('banner',{name:'状态栏'})).queryByRole('button',{name:'断开连接'})).not.toBeInTheDocument();
  });

  it.each([['remote_revoked','对方已断开连接'],['connection_lost','连接已中断']] as const)('shows authenticated direct end once (%s)',async(reason,title)=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'observed-direct',peerDeviceId:'peer',peerAlias:'对端',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    let snapshot:AppStateSnapshot={...base,activeSession:session}, notify=()=>{};
    bridge.subscribeStateChanges=vi.fn(async cb=>{notify=cb;return()=>{};});
    vi.mocked(bridge.getAppState).mockImplementation(async()=>snapshot);
    render(<App bridge={bridge}/>);
    await screen.findByRole('region',{name:'工程协助概览'});
    snapshot={...base,activeSession:null,busy:false,controllerEnd:{session_id:session.sessionId,reason}};
    await act(async()=>{notify();});
    const dialog=await screen.findByRole('alertdialog',{name:title});
    expect(screen.queryByRole('region',{name:'工程协助概览'})).not.toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole('button',{name:'知道了'}));
    await act(async()=>{notify();});expect(screen.queryByRole('alertdialog',{name:title})).not.toBeInTheDocument();
    snapshot={...snapshot,controllerEnd:{session_id:'unobserved',reason}};
    await act(async()=>{notify();});expect(screen.queryByRole('alertdialog',{name:title})).not.toBeInTheDocument();
  });

  it('shows one remote disconnect modal on shared session journal events',async()=>{
    const bridge=createMockBridge(),base=await bridge.getAppState();
    const session:import('./lib/types').SharedCliSession={session_id:'observed-shared',target_device_id:'peer',target_alias:'目标设备',target_fingerprint:'FINGERPRINT-A',transport_mode:'wss',granted_capabilities:['diagnostics']};
    let rows:import('./lib/types').SharedCliSession[]=[session];
    let ended:import('./lib/types').SessionEnd[]=[];
    let emit:(change:import('./lib/types').SharedDaemonChange)=>void=()=>{};
    bridge.shared={workspace:async<T,>()=>[] as T,sessions:vi.fn(async()=>({sessions:rows,ended})),tasks:vi.fn(async()=>({tasks:[],omitted:0})),actions:vi.fn(async()=>[]),
      daemonSnapshot:vi.fn(async()=>({seq:1,endpointPresent:true,watching:true,cursor:{epoch:'test',revision:1}})),
      subscribeDaemonChanges:vi.fn(async cb=>{emit=cb;return()=>{};})} as unknown as NonNullable<DesktopBridge['shared']>;
    vi.mocked(bridge.getAppState).mockResolvedValue({...base,preferredSharedSession:session.session_id});
    render(<App bridge={bridge}/>);
    await screen.findByRole('region',{name:'当前协助工作台'});
    rows=[];ended=[{session_id:session.session_id,reason:'remote_revoked'}];
    await act(async()=>{emit({seq:2,endpointPresent:true,watching:true,cursor:{epoch:'test',revision:2},batch:{cursor:{epoch:'test',revision:2},reset:false,scopes:[{kind:'sessions',session_id:session.session_id}]}});});
    const dialog=await screen.findByRole('alertdialog',{name:'对方已断开连接'});
    expect(screen.queryByRole('region',{name:'当前协助工作台'})).not.toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole('button',{name:'知道了'}));
    await act(async()=>{emit({seq:3,endpointPresent:true,watching:true,cursor:{epoch:'test',revision:3},batch:{cursor:{epoch:'test',revision:3},reset:false,scopes:[{kind:'sessions',session_id:session.session_id}]}});});
    expect(screen.queryByRole('alertdialog',{name:'对方已断开连接'})).not.toBeInTheDocument();
  });

  it('routes shared desktop file transmission to the exact selected daemon session',async()=>{
    const bridge=createMockBridge(),local=fixtureLocalBrowser('test.txt');
    const localModule=await import('./lib/localBrowser');const browserSpy=vi.spyOn(localModule,'localFolderBrowser').mockReturnValue(local);
    const session:import('./lib/types').SharedCliSession={session_id:'shared-file-session',target_device_id:'peer',target_alias:'共享设备',target_fingerprint:'FINGERPRINT',transport_mode:'wss',granted_capabilities:['file_read','file_write'],expires_at:new Date(Date.now()+60000).toISOString()};
    const workspace=vi.fn(async(_sid:string,op:import('./lib/types').SharedWorkspaceOperation)=>op.operation==='transfers'?[]:op.operation==='list_files'?{entries:[],next_cursor:null,partial:false,has_more:false}:{relative_path:'test.txt',size_bytes:42,sha256:'a'.repeat(64),transfer_id:'done'});
    bridge.shared={workspace:workspace as unknown as NonNullable<import('./lib/types').SharedCliApi['workspace']>,sessions:vi.fn(async()=>({sessions:[session]})),tasks:vi.fn(async()=>({tasks:[],omitted:0})),actions:vi.fn(async()=>[]),run:vi.fn(async()=>({task_id:'fixture',state:'accepted'})),observe:vi.fn(async()=>({status:{task_id:'fixture',state:'running',exit_code:null},logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:true})),cancel:vi.fn(async()=>({task_id:'fixture',state:'cancelled',exit_code:null})),stop:vi.fn(async()=>({local_stopped:true,remote_acknowledged:false}))};
    const view=render(<App bridge={bridge}/>);const user=userEvent.setup();
    try{
      await user.click(within(await screen.findByRole('navigation',{name:'会话工作区'})).getByRole('button',{name:'文件传输'}));
      await user.click(await screen.findByLabelText('选择 test.txt'));
      await user.click(screen.getByRole('button',{name:'发送到远端'}));
      await waitFor(()=>expect(workspace).toHaveBeenCalledWith(session.session_id,{operation:'push_auto',body:{local:'/tmp/Desktop/test.txt',remote:'test.txt'}}));
      expect(bridge.remotePushAuto).not.toHaveBeenCalled();
      expect(await screen.findByText('已确认 1 / 1 个文件')).toBeVisible();
    }finally{view.unmount();browserSpy.mockRestore();}
  });

  it('keeps the shared toolbar and overview on one ticking clock and authoritative connection status',async()=>{
    localStorage.clear();const bridge=createMockBridge();const snap=await bridge.getAppState();vi.mocked(bridge.getAppState).mockResolvedValue({...snap,relayStatus:'disconnected'});
    const session:import('./lib/types').SharedCliSession={session_id:'clock-shared',target_device_id:'peer',target_fingerprint:'FINGERPRINT-CLOCK',connected_at:new Date(Date.now()-65_000).toISOString(),transport_mode:'wss',granted_capabilities:['diagnostics'],expires_at:new Date(Date.now()+120_000).toISOString(),until_disconnect:false};
    bridge.shared={workspace:async<T,>()=>[] as T,sessions:vi.fn(async()=>({sessions:[session]})),tasks:vi.fn(async()=>({tasks:[],omitted:0})),actions:vi.fn(async()=>[]),run:vi.fn(async()=>({task_id:'fixture',state:'accepted'})),observe:vi.fn(async()=>({status:{task_id:'fixture',state:'running',exit_code:null},logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:true})),cancel:vi.fn(async()=>({task_id:'fixture',state:'cancelled',exit_code:null})),stop:vi.fn(async()=>({local_stopped:true,remote_acknowledged:false}))};
    render(<App bridge={bridge}/>);
    const bar=await screen.findByRole('region',{name:'已连接设备控制'});
    await userEvent.click(within(bar).getByLabelText('本次授权范围'));
    const grant=screen.getByRole('dialog',{name:'当前协助信息'});
    const initial=within(grant).getByLabelText(/授权剩余/).textContent;
    await waitFor(()=>expect(within(grant).getByLabelText(/授权剩余/).textContent).not.toBe(initial),{timeout:2500});
    const overview=screen.getByRole('region',{name:'工程协助概览'});
    expect(screen.getByLabelText('连接时长').textContent).toMatch(/^00:01:0[5-9]$/);
    expect(overview.querySelector('dt')).not.toBeNull();
    expect(within(overview).getByRole('button',{name:'断开连接'})).toBeVisible();
    expect(screen.getByLabelText('接收状态：未开放')).toBeVisible();
    expect(within(overview).getByRole('button',{name:'断开连接'})).toBeVisible();
    expect(screen.queryByRole('heading',{name:'正在协助另一台设备'})).toBeNull();
    expect(screen.queryByText('离线')).not.toBeInTheDocument();
  });

  it('discovers an independently started session at home and keeps outgoing controls in the workbench and retains uncertain stop recovery across pages',async()=>{
    localStorage.clear();
    const bridge=createMockBridge();
    const session:import('./lib/types').SharedCliSession={session_id:'active-shared',target_device_id:'peer',target_fingerprint:'FINGERPRINT-A',transport_mode:'wss',granted_capabilities:['diagnostics']};
    let active=[session];
    const stop=vi.fn(async()=>{throw Error('receipt lost');});
    bridge.shared={
      workspace:async<T,>()=>[] as T,
      sessions:vi.fn(async()=>({sessions:active})),tasks:vi.fn(async()=>({tasks:[],omitted:0})),actions:vi.fn(async()=>[]),
      run:vi.fn(async()=>({task_id:'fixture',state:'accepted'})),
      observe:vi.fn(async()=>({status:{task_id:'fixture',state:'running',exit_code:null},logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:true})),
      cancel:vi.fn(async()=>({task_id:'fixture',state:'cancelled',exit_code:null})),
      stop,
    };
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    expect(await screen.findByRole('region',{name:'当前协助工作台'})).toBeInTheDocument();
    expect(screen.queryByRole('button',{name:'AI 协助'})).not.toBeInTheDocument();
    expect(screen.queryByRole('heading',{name:'接受协助'})).not.toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'设置'}));
    expect(screen.queryByRole('region',{name:'已连接设备控制'})).not.toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'远程协助'}));
    expect(screen.getByRole('region',{name:'已连接设备控制'})).toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'断开连接'}));
    await waitFor(()=>expect(stop).toHaveBeenCalledWith('active-shared'));
    expect(await screen.findByText('协助停止待确认')).toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'设置'}));
    expect(screen.getByRole('button',{name:'重试停止协助'})).toBeInTheDocument();
    bridge.shared.stop=vi.fn(async()=>{active=[];return {local_stopped:true,remote_acknowledged:false};});
    await user.click(screen.getByRole('button',{name:'重试停止协助'}));
    await waitFor(()=>expect(bridge.shared?.stop).toHaveBeenCalledWith('active-shared'));
    await waitFor(()=>expect(screen.queryByRole('region',{name:'已连接设备控制'})).not.toBeInTheDocument());
    expect(screen.queryByRole('button',{name:'重试停止协助'})).not.toBeInTheDocument();
    localStorage.clear();
  });

  it('queries a lost task receipt by the exact original request ID', async () => {
    const bridge = createMockBridge();
    const session: ActiveSession={role:'controller',sessionId:'new-session',peerDeviceId:'peer',peerAlias:'remote',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const onTask=vi.fn();
    const {RemoteWorkspace}=await import('./features/remote/RemoteWorkspace');
    render(<RemoteWorkspace section="tasks" bridge={bridge} session={session} onTask={onTask} transfers={[]}/>);
    const user=userEvent.setup();
    await user.click(screen.getByRole('button',{name:'高级：申请历史任务只读授权'}));
    await user.selectOptions(screen.getByLabelText('历史查询类型'),'request');
    await user.type(screen.getByLabelText('原编号'),'00000000-1111-4222-8333-444444444444');
    await user.click(screen.getByRole('button',{name:'申请读取历史'}));
    await waitFor(()=>expect(bridge.remoteRequestTaskHistoryByRequest).toHaveBeenCalledWith('00000000-1111-4222-8333-444444444444'));
    expect(bridge.remoteRequestTaskHistory).not.toHaveBeenCalled();
    await waitFor(()=>expect(onTask).toHaveBeenCalled());
  });

  it('resends exactly the selected file and destination through native automatic checkpoint recognition',async()=>{
    const bridge=createMockBridge();
    bridge.localBrowser=fixtureLocalBrowser('artifact.bin');
    const session:ActiveSession={role:'controller',sessionId:'new-session',peerDeviceId:'peer',peerAlias:'remote',state:'active',capabilities:['file_read','file_write'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const {RemoteWorkspace}=await import('./features/remote/RemoteWorkspace');
    render(<RemoteWorkspace section="transfers" bridge={bridge} session={session} onTask={vi.fn()} transfers={[]}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByLabelText('选择 artifact.bin'));
    await user.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText(/已保留断点/)).toBeVisible();
    await user.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(bridge.remotePushAuto).toHaveBeenCalledTimes(2);
    expect(bridge.remotePushAuto).toHaveBeenLastCalledWith('/tmp/Desktop/artifact.bin','artifact.bin');
    expect(screen.queryByLabelText('原传输编号')).toBeNull();
  });

  it('invokes the native auto-resumable pull only after selecting a remote file and clicking download',async()=>{
    const bridge=createMockBridge();
    bridge.localBrowser=fixtureLocalBrowser('local.txt');
    vi.mocked(bridge.remoteListFiles).mockResolvedValue({entries:[{relative_path:'artifact.bin',is_dir:false,size_bytes:12}],has_more:false,next_cursor:null,partial:false});
    const session:ActiveSession={role:'controller',sessionId:'new-session',peerDeviceId:'peer',peerAlias:'remote',state:'active',capabilities:['file_read'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const {RemoteWorkspace}=await import('./features/remote/RemoteWorkspace');
    render(<RemoteWorkspace section="transfers" bridge={bridge} session={session} onTask={vi.fn()} transfers={[]}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByLabelText('选择 artifact.bin'));
    expect(bridge.remotePullAuto).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button',{name:'下载到本机'}));
    expect(await screen.findByText(/已保留断点/)).toBeVisible();
    expect(bridge.remotePullAuto).toHaveBeenCalledExactlyOnceWith('artifact.bin','/tmp/Desktop/artifact.bin');
    expect(screen.queryByLabelText('原下载编号')).toBeNull();
  });


  it('shows exact inverse content on target recovery approval',async()=>{
    const {OperationDialog}=await import('./features/remote/RemoteWorkspace');
    const confirm=vi.fn(async()=>{});
    render(<OperationDialog operation={{kind:'change_review',id:'pending',details:{operation:'restore',peer:'peer',review_sha256:'review-sha',workspace_path:'/private/worktree',review:{change_id:'change-id',base_commit:'base',validation_actions:[],files:[{path:'source.txt',before_utf8:'original text',after_utf8:'applied text',before_sha256:'old-hash',after_sha256:'new-hash'}]}}}} onDecision={confirm}/>);
    expect(screen.getByText(/拟恢复原件/)).toBeInTheDocument();
    const diff=screen.getByRole('region',{name:'文件逐行差异'});
    const removed=within(diff).getByRole('group',{name:/删除行/});
    const added=within(diff).getByRole('group',{name:/新增行/});
    expect(removed).toHaveTextContent('applied text');
    expect(added).toHaveTextContent('original text');
    expect(confirm).not.toHaveBeenCalled();
    await userEvent.setup().click(screen.getByRole('button',{name:'拒绝'}));
    expect(confirm).toHaveBeenCalledWith(false);
  });


  it.each([undefined,'cr'] as const)('automatically opens a visible terminal and sends native CR regardless of line adapter metadata %s',async(lineEnding)=>{
    const bridge=createMockBridge();
    const {TerminalWorkspace}=await import('./features/remote/TerminalWorkspace');
    let id='';let emitted=false;
    vi.mocked(bridge.remoteTerminal).mockImplementation(async request=>{
      if(request.operation==='open'){id=request.body.terminal_id;return {terminal_id:id,state:'running',cols:80,rows:24,idle_lease_seconds:12,line_ending:lineEnding};}
      if(request.operation==='read'){
        const bytes=new TextEncoder().encode('中文');
        if(emitted)return {terminal_id:id,start_offset:bytes.length,next_offset:bytes.length,produced_offset:bytes.length,gap:false,data_b64:'',state:'running',exit_code:null};
        emitted=true;return {terminal_id:id,start_offset:0,next_offset:bytes.length,produced_offset:bytes.length,gap:false,data_b64:btoa(Array.from(bytes,b=>String.fromCharCode(b)).join('')),state:'running',exit_code:null};
      }
      if(request.operation==='input')return {terminal_id:id,accepted_bytes:atob(request.body.data_b64).length};
      if(request.operation==='close')return {terminal_id:id,state:'closed',exit_code:0};
      return {terminal_id:id,cols:80,rows:24};
    });
    render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
    const user=userEvent.setup();
    await waitFor(()=>expect(screen.getByLabelText('真实终端输出')).toHaveTextContent('中文'));
    await user.type(screen.getByLabelText('终端输入'),'echo fixture{enter}');
    await waitFor(()=>expect(vi.mocked(bridge.remoteTerminal).mock.calls.flatMap(([r])=>r.operation==='input'&&r.body.terminal_id===id?[atob(r.body.data_b64)]:[]).join('')).toBe('echo fixture\r'));
    await waitFor(()=>expect(screen.getByRole('button',{name:'关闭远程终端'})).toBeEnabled());
    await user.click(screen.getByRole('button',{name:'关闭远程终端'}));
    await waitFor(()=>expect(bridge.remoteTerminal).toHaveBeenCalledWith({operation:'close',body:{terminal_id:id}}));
  });


  it.each([
    {supportsConnectedLifetime:true, chooseFixed:false, expected:true},
    {supportsConnectedLifetime:true, chooseFixed:true, expected:false},
    {supportsConnectedLifetime:false, chooseFixed:false, expected:false},
  ])('passes the reviewed lifetime through the real App to desktop IPC ($expected)',async ({supportsConnectedLifetime,chooseFixed,expected})=>{
    const bridge=createMockBridge();
    const pending:PendingApprovalRequest={sessionId:'lifetime-fixture',peerAlias:'fixture',peerDeviceId:'fixture-peer',peerFingerprint:'1234-5678',localFingerprint:'ABCD-EF01',directory:'~/project',requestedCapabilities:['diagnostics','file_read','full_terminal'],ttlSeconds:1800,supportsConnectedLifetime,dataDestination:'主控端'};
    const first=await bridge.getAppState();vi.mocked(bridge.getAppState).mockResolvedValueOnce({...first,pendingApproval:pending});
    const user=userEvent.setup();render(<App bridge={bridge}/>);await screen.findByRole('dialog');
    if(supportsConnectedLifetime){const mode=screen.getByRole('combobox',{name:'会话时长'});expect(mode).toHaveValue('connected');if(chooseFixed)await user.selectOptions(mode,'fixed');}
    await user.click(screen.getByRole('button',{name:'批准本次协助'}));
    await waitFor(()=>expect(bridge.approveIncomingSession).toHaveBeenCalledWith({sessionId:'lifetime-fixture',fingerprintVerified:true,capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:expected,sessionOperationsPreauthorized:true}));
    const control=await screen.findByRole('region',{name:'当前活跃会话控制'});
    await user.click(within(control).getByLabelText('本次授权范围'));
    const grant=screen.getByRole('dialog',{name:'当前协助信息'});
    if(expected)expect(within(grant).getByText('直到断开')).toBeVisible();
    else expect(within(grant).queryByText('直到断开')).not.toBeInTheDocument();
  });

  it('enforces approval modal safety and immediate disconnect through bridge', async () => {
    const bridge = createMockBridge();
    const pending: PendingApprovalRequest = {
      sessionId: 'sess-incoming',
      peerAlias: 'MacBook-Pro',
      peerDeviceId: '22222222-2222-4222-8222-222222222222',
      peerFingerprint: '1234-5678-90AB-CDEF',
      localFingerprint: 'AAAA-BBBB-CCCC-DDDD',
      directory: '~/Projects/demo',
      requestedCapabilities: ['diagnostics', 'full_terminal'],
      ttlSeconds: 1800,
      dataDestination: '主控端本地 CLI',
    };

    const user = userEvent.setup();
    const first=await bridge.getAppState();vi.mocked(bridge.getAppState).mockResolvedValueOnce({...first,pendingApproval:pending});
    render(<App bridge={bridge}/>);await screen.findByRole('dialog');

    const denyBtn = screen.getByRole('button', { name: '拒绝' });
    const approveBtn = screen.getByRole('button', { name: '批准本次协助' });

    expect(denyBtn).toHaveFocus();
    expect(approveBtn).toBeDisabled();
    expect(within(screen.getByRole("dialog")).getByLabelText(/完整用户终端/)).not.toBeChecked();

    await user.click(within(screen.getByRole('dialog')).getByLabelText(/完整用户终端/));
    expect(approveBtn).toBeEnabled();
    await user.click(approveBtn);

    await waitFor(() => {
      expect(screen.getByRole('region', { name: '当前活跃会话控制' })).toBeInTheDocument();
    });

    await user.click(screen.getByLabelText('本次授权范围'));
    await user.click(screen.getByRole('button', {name:'暂停新操作'}));
    await waitFor(()=>expect(screen.getByRole('button',{name:'恢复新操作'})).toBeInTheDocument());
    expect(bridge.setHostNewOperationsPaused).toHaveBeenCalledWith('sess-real-1',true);
    expect(screen.getByText(/已批准的操作仍可继续/)).toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'恢复新操作'}));
    await waitFor(()=>expect(screen.getByRole('button',{name:'暂停新操作'})).toBeInTheDocument());
    expect(bridge.setHostNewOperationsPaused).toHaveBeenCalledWith('sess-real-1',false);
    await user.click(screen.getByRole('button', { name: /断开连接/ }));
    await waitFor(() => {
      expect(bridge.revokeActiveSession).toHaveBeenCalledWith('immediate_disconnect');
      expect(screen.queryByRole('region', { name: '当前活跃会话控制' })).not.toBeInTheDocument();
    });
  });

  it('retains the stop control until a fresh core snapshot confirms local stop', async () => {
    const bridge=createMockBridge();
    const snap=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'test-A',peerDeviceId:'peer-A',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    let current={...snap,activeSession:session as ActiveSession|null};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    vi.mocked(bridge.revokeActiveSession).mockRejectedValueOnce(new Error('IPC failure')).mockImplementationOnce(async()=>{current={...current,activeSession:null};});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:'断开连接'}));
    expect(await screen.findByText('无法确认会话是否已停止')).toBeInTheDocument();
    expect(screen.getByRole('region',{name:'当前活跃会话控制'})).toBeInTheDocument();
    expect(screen.queryByText(/已断开连接/)).not.toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'重试停止'}));
    await waitFor(()=>expect(screen.queryByRole('region',{name:'当前活跃会话控制'})).not.toBeInTheDocument());
    const closeNotice=screen.queryByRole('button',{name:'关闭停止结果提示'});
    if(closeNotice)await user.click(closeNotice);
    expect(screen.queryByText(/已断开连接/)).not.toBeInTheDocument();
  });

  it('can stop the entire session while an operation approval overlays the work area', async()=>{
    const bridge=createMockBridge();
    const snap=await bridge.getAppState();
    const activeSession:ActiveSession={role:'host',sessionId:'host-A',peerDeviceId:'peer',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    let current={...snap,activeSession:activeSession as ActiveSession|null,pendingOperation:{id:'operation-A',kind:'task',details:{action:'check'}} as import('./lib/types').OperationApproval|null};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    vi.mocked(bridge.revokeActiveSession).mockRejectedValueOnce(new Error('IPC failure')).mockImplementationOnce(async()=>{current={...current,activeSession:null,pendingOperation:null};});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    const dialog=await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button',{name:'立即停止整个协助'}));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('无法确认会话是否已停止');
    expect(within(dialog).getByRole('button',{name:'仅批准本次'})).toBeDisabled();
    await user.click(within(dialog).getByRole('button',{name:'重试停止整个协助'}));
    await waitFor(()=>expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(screen.queryByRole('region',{name:'当前活跃会话控制'})).not.toBeInTheDocument();
    expect(bridge.confirmOperation).not.toHaveBeenCalled();
  });

  it('preserves approval focus and selection when the same request is refreshed',async()=>{
    const {ApprovalModal}=await import('./features/assist/ApprovalModal');
    const request:PendingApprovalRequest={sessionId:'same',peerAlias:'peer',peerDeviceId:'peer',peerFingerprint:'1234-5678',localFingerprint:'ABCD-EF01',directory:'~/project',requestedCapabilities:['diagnostics','file_write'],ttlSeconds:600,dataDestination:'主控端'};
    const user=userEvent.setup();
    const {rerender}=render(<ApprovalModal request={request} onApprove={vi.fn()} onDeny={vi.fn()}/>);
    const check=screen.getByLabelText('文件写入');
    await user.click(check);
    expect(check).toHaveFocus();
    rerender(<ApprovalModal request={{...request}} onApprove={vi.fn()} onDeny={vi.fn()}/>);
    expect(check).toHaveFocus();
    expect(check).toBeChecked();
    rerender(<ApprovalModal request={{...request,sessionId:'different'}} onApprove={vi.fn()} onDeny={vi.fn()}/>);
    expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
    expect(screen.getByLabelText('文件写入')).not.toBeChecked();
  });

  it('scopes task refresh to the currently active session after switching devices', async()=>{
    const bridge=createMockBridge();
    const snap=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'session-A',peerDeviceId:'peer-A',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const old:import('./lib/types').TaskItem={id:'old-A',sessionId:'session-A',deviceId:'peer-A',name:'旧任务',deviceAlias:'设备 A',durationLabel:'—',state:'running',exitCode:null,truncated:false,logs:[]};
    let current={...snap,activeSession:session,tasks:[old]};
    vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByLabelText('本次授权范围'));
    expect(within(screen.getByRole('dialog',{name:'当前协助信息'})).getByText(/协助进行中/)).toBeVisible();
    await user.keyboard('{Escape}');
    await user.click(within(await screen.findByRole('navigation',{name:'会话工作区'})).getByRole('button',{name:'命令行'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
    await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledWith('old-A','session-A'));
    current={...current,activeSession:{...session,sessionId:'session-B',peerDeviceId:'peer-B',peerAlias:'设备 B'},tasks:[old,{...old,id:'new-B',sessionId:'session-B',deviceId:'peer-B',name:'新任务'}]};
    await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledWith('new-B','session-B'),{timeout:3000});
    expect(vi.mocked(bridge.remoteRefreshTask).mock.calls.every(([id,sid])=>id==='old-A'?sid==='session-A':id==='new-B'&&sid==='session-B')).toBe(true);
    expect(screen.queryByText('旧任务')).toBeNull();
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    expect(screen.getByRole('menuitemradio',{name:'任务'})).toHaveAttribute('aria-checked','true');
    await user.click(screen.getByRole('menuitemradio',{name:'终端'}));
    expect(screen.getByText('本次会话未授权完整命令行。')).toBeVisible();
  });

  it('displays actual ordered RPC pressure without hiding the stop control',async()=>{
    const bridge=createMockBridge();
    const snapshot=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'queue',peerDeviceId:'peer',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString(),rpcQueue:{active:1,waiting:2,max_waiting:2,acquired:1,cancelled_waiters:0,last_wait_us:0,max_wait_us:0}};
    vi.mocked(bridge.getAppState).mockResolvedValue({...snapshot,activeSession:session});
    render(<App bridge={bridge}/>);
    await userEvent.setup().click(await screen.findByLabelText('本次授权范围'));
    expect(await screen.findByText(/有 2 项请求正在排队/)).toBeVisible();
    expect(screen.getByRole('button',{name:'断开连接'})).toBeEnabled();
  });

  it('drains reported log backlog without waiting for the normal interval',async()=>{
    const bridge=createMockBridge();
    const snapshot=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'log-session',peerDeviceId:'peer',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const task:import('./lib/types').TaskItem={id:'volume',sessionId:session.sessionId,deviceId:'peer',name:'large log',deviceAlias:'设备 A',durationLabel:'—',state:'running',exitCode:null,truncated:false,logs:[]};
    vi.mocked(bridge.getAppState).mockResolvedValue({...snapshot,activeSession:session,tasks:[task]});
    vi.mocked(bridge.remoteRefreshTask).mockResolvedValueOnce({has_more:true,latest_unavailable:false}).mockResolvedValue({has_more:false,latest_unavailable:false});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByLabelText('本次授权范围'));
    expect(within(screen.getByRole('dialog',{name:'当前协助信息'})).getByText(/协助进行中/)).toBeVisible();
    await user.keyboard('{Escape}');
    await user.click(within(await screen.findByRole('navigation',{name:'会话工作区'})).getByRole('button',{name:'命令行'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
    await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(2),{timeout:700});
  });

  it('pauses passive task-log catchup while hidden and resumes on foreground without overlapping a receipt',async()=>{
    const bridge=createMockBridge();
    const snapshot=await bridge.getAppState();
    const session:ActiveSession={role:'controller',sessionId:'hidden-task',peerDeviceId:'peer',peerAlias:'设备 A',state:'active',capabilities:['diagnostics'],expiresAt:new Date(Date.now()+60000).toISOString()};
    const task:import('./lib/types').TaskItem={id:'volume',sessionId:session.sessionId,deviceId:'peer',name:'large log',deviceAlias:'设备 A',durationLabel:'—',state:'running',exitCode:null,truncated:false,logs:[]};
    vi.mocked(bridge.getAppState).mockResolvedValue({...snapshot,activeSession:session,tasks:[task]});
    type Receipt={has_more:boolean;latest_unavailable:boolean};
    let settleFirst:(value:Receipt)=>void=()=>{},settleSecond:(value:Receipt)=>void=()=>{};
    vi.mocked(bridge.remoteRefreshTask)
      .mockImplementationOnce(()=>new Promise<Receipt>(resolve=>{settleFirst=resolve;}))
      .mockImplementationOnce(()=>new Promise<Receipt>(resolve=>{settleSecond=resolve;}))
      .mockResolvedValue({has_more:false,latest_unavailable:false});
    let shown=true;
    const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
    const toggle=(visible:boolean)=>{shown=visible;document.dispatchEvent(new Event('visibilitychange'));};
    const {unmount}=render(<App bridge={bridge}/>);
    try{
      const user=userEvent.setup();
      await user.click(within(await screen.findByRole('navigation',{name:'会话工作区'})).getByRole('button',{name:'命令行'}));
      await user.click(screen.getByRole('button',{name:'命令行工具'}));
      await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
      await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(1));
      await act(async()=>{toggle(false);settleFirst({has_more:true,latest_unavailable:false});await new Promise(resolve=>setTimeout(resolve,120));});
      expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(1);
      act(()=>toggle(true));
      await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(2));
      await act(async()=>{window.dispatchEvent(new Event('focus'));window.dispatchEvent(new Event('pageshow'));await new Promise(resolve=>setTimeout(resolve,40));});
      expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(2);
      await act(async()=>settleSecond({has_more:false,latest_unavailable:false}));
      await waitFor(()=>expect(bridge.remoteRefreshTask).toHaveBeenCalledTimes(3));
    }finally{unmount();visibility.mockRestore();}
  });

  it('shows only authenticated inbound records and never invokes recovery or a controller history read',async()=>{
    const bridge=createMockBridge();
    const now=new Date();
    const yesterday=new Date(now);yesterday.setDate(now.getDate()-1);
    const expired=new Date(now);expired.setDate(now.getDate()-7);
    bridge.listIncomingOperations=vi.fn(async():Promise<IncomingOperation[]>=>[
      {event_id:'one',host_connection_id:"local-grant-fixture",session_id:'target-session',request_id:'request-one',peer_device_id:'remote-a',peer_name:'联想电脑',action:'file_receive',outcome:'confirmed',at:now.toISOString()},
      {event_id:'two',host_connection_id:"local-grant-fixture",session_id:'target-session-2',request_id:'request-two',peer_device_id:'remote-b',peer_name:'测试电脑',action:'terminal_input',outcome:'dispatched',at:yesterday.toISOString()},
      {event_id:'old',host_connection_id:"local-grant-fixture",session_id:'expired',request_id:'older',peer_device_id:'remote-old',peer_name:'过期设备',action:'file_list',outcome:'confirmed',at:expired.toISOString()},
    ]);
    const snap=await bridge.getAppState();
    vi.mocked(bridge.getAppState).mockResolvedValue({...snap,resources:{project_root:null,allow_file_write:false,actions_file:null,task_db:null}});
    render(<App bridge={bridge}/>);
    const user=userEvent.setup();
    await screen.findByLabelText('接收状态：未开放');
    await user.click(screen.getByRole('button',{name:'记录'}));
    expect(await screen.findByText('联想电脑')).toBeVisible();
    expect(screen.getByText('测试电脑')).toBeVisible();
    expect(screen.queryByText('过期设备')).not.toBeInTheDocument();
    for(const text of ['本机启动','本机恢复管理','协助活动时间轴','高级：记录元数据','本机任务与传输记录'])expect(screen.queryByText(text)).not.toBeInTheDocument();
    expect(screen.queryByLabelText('筛选协助会话')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('事件类型')).not.toBeInTheDocument();
    expect(screen.queryByText('查看下载断点')).not.toBeInTheDocument();
    await user.type(screen.getByRole('searchbox',{name:'设备名称'}),'联想');
    expect(screen.getByText('联想电脑')).toBeVisible();
    expect(screen.queryByText('测试电脑')).not.toBeInTheDocument();
    expect(bridge.listIncomingOperations).toHaveBeenCalledTimes(1);
  });

  it('keeps software update settings available but disabled without a complete updater bridge', async () => {
    const bridge=createMockBridge();
    bridge.checkUpdate=vi.fn();
    bridge.downloadUpdate=undefined;
    bridge.installUpdate=undefined;
    const user=userEvent.setup();
    render(<App bridge={bridge}/>);
    await user.click(screen.getByRole('button',{name:'设置'}));
    await user.click(screen.getByRole('button',{name:'软件更新'}));
    expect(screen.getByText(/当前客户端不支持在线更新/)).toBeVisible();
    expect(screen.getByRole('button',{name:'检查更新'})).toBeDisabled();
    expect(bridge.checkUpdate).not.toHaveBeenCalled();
  });

  it('shows the startup update check in settings across navigation without duplicate checks', async () => {
    const bridge = createMockBridge();
    bridge.checkUpdate = vi.fn(async () => ({
      status: 'up_to_date' as const, current_version: '0.1.4', latest_version: null, token: null, notes: null,
    }));
    bridge.downloadUpdate = vi.fn();
    bridge.installUpdate = vi.fn();
    const user = userEvent.setup();
    render(<App bridge={bridge}/>);
    const open = async () => {
      await user.click(screen.getByRole('button', {name:'设置'}));
      await user.click(await screen.findByRole('button', {name:'软件更新'}));
    };
    await open();
    expect(screen.getByText(/当前版本/)).toBeVisible();
    await waitFor(()=>expect(bridge.checkUpdate).toHaveBeenCalledTimes(1));
    expect(await screen.findByText(/已是最新版本/)).toBeVisible();
    await user.click(screen.getByRole('button', {name:'远程协助'}));
    await open();
    expect(screen.getByText(/上次检查/)).toBeVisible();
    expect(bridge.checkUpdate).toHaveBeenCalledTimes(1);
    expect(bridge.installUpdate).not.toHaveBeenCalled();
  });


  it('auto-saves relay url, probes health, hides diagnostics and disables invite under offline policy', async () => {
    const bridge = createMockBridge();
    const user = userEvent.setup();
    render(<App bridge={bridge} />);

    await waitFor(() => {
      expect(screen.getByLabelText('接收状态：未开放')).toBeInTheDocument();
    });

    await user.click(screen.getByRole('button', { name: '设置' }));
    const relayInput = await screen.findByRole('textbox',{name:'中继地址'});
    await user.clear(relayInput);
    await user.type(relayInput, 'http://127.0.0.1:8443');
    expect(screen.queryByRole('button', { name: '保存地址' })).toBeNull();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(bridge.updateRelayUrl).toHaveBeenCalledWith('http://127.0.0.1:8443');
    });

    await user.click(screen.getByRole('button', { name: '测试中继连通性' }));
    await waitFor(() => {
      expect(bridge.checkRelayHealth).toHaveBeenCalled();
    });

    expect(screen.queryByRole('button',{name:'预览本机状态'})).not.toBeInTheDocument();
    expect(screen.queryByText('连接诊断',{exact:true})).not.toBeInTheDocument();
    expect(screen.queryByRole('button',{name:'离线诊断'})).not.toBeInTheDocument();

    await user.selectOptions(screen.getByRole('combobox',{name:'网络模式'}), 'offline');
    await waitFor(() => {
      expect(bridge.updateNetworkPolicy).toHaveBeenCalledWith('offline');
    });

    await user.click(screen.getByRole('button', { name: '远程协助' }));
    expect(screen.getByText('当前处于离线策略，无法连接或生成协助码。')).toBeVisible();
    expect(screen.getByRole('button', { name: /生成一次性协助码/ })).toBeDisabled();
  });
});

it('loads the local plugin catalog only from its standalone sidebar page and stops polling when leaving',async()=>{
  const bridge=createMockBridge();
  const list=vi.fn(async()=>[{id:'agent-browser' as const,name:'Agent Browser',capabilities:['浏览器协助'],current_version:null,available_version:'0.45.1',previous_version:null,enabled:false,sources:{github:true,mirror:true},unavailable_reason:null,progress:null}]);
  const change=vi.fn(),cancel=vi.fn();
  bridge.plugins={list,change,cancel};
  render(<App bridge={bridge}/>);
  const user=userEvent.setup();
  await user.click(await screen.findByRole('button',{name:'设置'}));
  expect(list).not.toHaveBeenCalled();
  expect(within(screen.getByRole('navigation',{name:'设置分类'})).queryByRole('button',{name:'插件中心'})).toBeNull();
  expect(screen.queryByRole('button',{name:'可信设备'})).toBeNull();
  await user.click(screen.getByRole('button',{name:'插件中心'}));
  expect(await screen.findByRole('article',{name:'Agent Browser'})).toBeVisible();
  expect(screen.getByRole('heading',{name:'插件中心'})).toBeVisible();
  expect(change).not.toHaveBeenCalled();
  await user.click(screen.getByRole('button',{name:'设置'}));
  expect(screen.queryByRole('region',{name:'本机插件'})).toBeNull();
  const count=list.mock.calls.length;
  await user.click(screen.getByRole('button',{name:'插件中心'}));
  expect(await screen.findByRole('article',{name:'Agent Browser'})).toBeVisible();
  expect(list.mock.calls.length).toBeGreaterThan(count);
});

it('quietly settles a locally confirmed pairing reject, without hiding unrelated permission errors',async()=>{
  const bridge=createMockBridge();
  const snap=await bridge.getAppState();
  let current:AppStateSnapshot={...snap,busy:true,pendingFingerprint:{id:'reject-fixture',peerDeviceId:'22222222-2222-4222-8222-222222222222',peerFingerprint:'AAAA',localFingerprint:'BBBB',alreadyPinned:false}};
  vi.mocked(bridge.getAppState).mockImplementation(async()=>current);
  vi.mocked(bridge.confirmPeerFingerprint).mockImplementationOnce(async()=>{current={...current,busy:false,pendingFingerprint:null,connectionError:'PermissionDenied: controller rejected target device fingerprint verification'};});
  render(<App bridge={bridge}/>);
  await userEvent.setup().click(await screen.findByRole('button',{name:'拒绝连接'}));
  await waitFor(()=>expect(screen.queryByRole('dialog')).toBeNull());
  expect(bridge.confirmPeerFingerprint).toHaveBeenCalledWith('reject-fixture',false);
  expect(screen.queryByText('连接未确认')).toBeNull();
  expect(screen.queryByText('此操作未获授权')).toBeNull();
});
it('continues surfacing unexpected native session revocation',async()=>{
  const bridge=createMockBridge();
  const snap=await bridge.getAppState();
  vi.mocked(bridge.getAppState).mockResolvedValue({...snap,connectionError:'SessionRevoked: session revoked'});
  render(<App bridge={bridge}/>);
  expect(await screen.findByText('协助已结束')).toBeVisible();
});
