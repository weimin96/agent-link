import {act,render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {createElement,type ComponentProps} from 'react';
import {afterEach,describe,expect,it,vi} from 'vitest';
import {App} from './App';
import type {DesktopBridge} from './lib/bridge';
import type {AppStateSnapshot,TerminalRequest,TerminalResponse,TransferItem} from './lib/types';

const counters=vi.hoisted(()=>({shell:0,toolbar:0,overview:0,dashboard:0,dashboardProps:[] as Array<{events:unknown;transfers:Array<{transferredBytes:number}>}>}));

vi.mock('./components/layout/AppShell',async importOriginal=>{
  const mod=await importOriginal<typeof import('./components/layout/AppShell')>();
  return {AppShell:(props:ComponentProps<typeof mod.AppShell>)=>{counters.shell++;return createElement(mod.AppShell,props);}};
});
vi.mock('./components/layout/GlobalToolbar',async importOriginal=>{
  const mod=await importOriginal<typeof import('./components/layout/GlobalToolbar')>();
  return {GlobalToolbar:(props:ComponentProps<typeof mod.GlobalToolbar>)=>{counters.toolbar++;return createElement(mod.GlobalToolbar,props);}};
});
vi.mock('./features/remote/WorkspaceOverview',async importOriginal=>{
  const mod=await importOriginal<typeof import('./features/remote/WorkspaceOverview')>();
  return {
    ...mod,
    WorkspaceOverview:(props:ComponentProps<typeof mod.WorkspaceOverview>)=>{counters.overview++;return createElement(mod.WorkspaceOverview,props);},
    WorkspaceDashboard:(props:ComponentProps<typeof mod.WorkspaceDashboard>)=>{
      counters.dashboard++;counters.dashboardProps.push({events:props.events,transfers:props.transfers});
      return createElement(mod.WorkspaceDashboard,props);
    },
  };
});
vi.mock('@weimin96/wiui/terminal',async()=>{
  const fixture=await import('./features/remote/NativeTerminalViewport.fixture');
  return {Terminal:fixture.default};
});

afterEach(()=>{vi.restoreAllMocks();});

function fixtureSession(caps:('file_read'|'file_write'|'full_terminal'|'diagnostics')[]=['file_read','file_write','full_terminal','diagnostics']){
  return {sessionId:'s1',peerDeviceId:'peer-1',peerAlias:'目标设备',role:'controller' as const,state:'active' as const,capabilities:caps,expiresAt:new Date(Date.now()+600_000).toISOString()};
}

const settle=async(ms=40)=>{await act(async()=>{await new Promise(resolve=>setTimeout(resolve,ms));});};

describe('App slice subscriptions and workspace task retention',()=>{
  it('keeps App shell, toolbar, header and audit-derived events untouched on transfer and RPC timing frames',async()=>{
    const session=fixtureSession();
    const transfer:TransferItem={id:'t1',sessionId:'s1',direction:'push',targetPath:'file.bin',status:'streaming',transferredBytes:1024,totalBytes:1024*1024,error:null};
    let current:AppStateSnapshot={runtimeConnected:true,deviceId:'local',localDeviceName:'本机',localFingerprint:'fp',networkPolicy:'auto',relayUrl:'https://relay',relayStatus:'connected',activeSession:session,pendingApproval:null,pendingFingerprint:null,tasks:[],transfers:[transfer],auditEvents:[{eventId:'a1',actor:'local',action:'file.push',decision:'allowed',result:'ok',at:'2027-01-01T00:00:00Z'}],enterpriseLocked:false,enterpriseLockReason:''};
    let notify:(change?:unknown)=>void=()=>{};
    const bridge={getAppState:vi.fn(async()=>current),subscribeStateChanges:vi.fn(async(fn:(change?:unknown)=>void)=>{notify=fn;return ()=>{};})} as unknown as DesktopBridge;
    render(<App bridge={bridge}/>);

    await screen.findByRole('region',{name:'工程协助概览'});
    await waitFor(()=>expect(bridge.subscribeStateChanges).toHaveBeenCalledOnce());
    await settle(60);

    const shell0=counters.shell,toolbar0=counters.toolbar,overview0=counters.overview,dashboard0=counters.dashboard;
    const initialEvents=counters.dashboardProps[counters.dashboardProps.length-1]?.events;

    for(const bytes of [2048,4096,8192]){
      current={...current,transfers:[{...transfer,transferredBytes:bytes}]};
      await act(async()=>{notify();await new Promise(resolve=>setTimeout(resolve,20));});
    }
    await settle();

    expect(counters.shell-shell0).toBe(0);
    expect(counters.toolbar-toolbar0).toBe(0);
    expect(counters.overview-overview0).toBe(0);
    expect(counters.dashboard-dashboard0).toBeGreaterThanOrEqual(3);
    for(const entry of counters.dashboardProps.slice(dashboard0))expect(entry.events).toBe(initialEvents);
    expect(counters.dashboardProps[counters.dashboardProps.length-1]?.transfers[0]?.transferredBytes).toBe(8192);

    // RPC queue internal counters churn without changing queue depth: also ignored by shell.
    const shellBeforeRpc=counters.shell;
    const rpcBase={waiting:0,active:1,acquired:1,cancelled_waiters:0,max_waiting:2,last_wait_us:10,max_wait_us:20};
    for(const tick of [2,3]){
      current={...current,activeSession:{...session,rpcQueue:{...rpcBase,acquired:tick,last_wait_us:tick*7}}};
      await act(async()=>{notify();await new Promise(resolve=>setTimeout(resolve,15));});
    }
    await settle();
    expect(counters.shell-shellBeforeRpc).toBe(0);
  });

  it('keeps a running remote PTY alive across section and top-level tab switches without close or reopen',async()=>{
    const session=fixtureSession();
    const snapshot:AppStateSnapshot={runtimeConnected:true,deviceId:'local',localDeviceName:'本机',localFingerprint:'fp',networkPolicy:'auto',relayUrl:'https://relay',relayStatus:'connected',activeSession:session,pendingApproval:null,pendingFingerprint:null,tasks:[],transfers:[],auditEvents:[],enterpriseLocked:false,enterpriseLockReason:''};
    const idRef:{id:string}={id:''};
    let sent=false;
    const remoteTerminal=vi.fn(async(request:TerminalRequest):Promise<TerminalResponse>=>{
      const id=request.body.terminal_id;
      if(request.operation==='open'){idRef.id=id;sent=false;return {terminal_id:id,state:'running',cols:80,rows:24,idle_lease_seconds:60};}
      if(request.operation==='read'){
        const bytes=new TextEncoder().encode('PTY_ALIVE');
        if(sent)return {terminal_id:id,start_offset:bytes.length,next_offset:bytes.length,produced_offset:bytes.length,gap:false,data_b64:'',state:'running',exit_code:null};
        sent=true;
        return {terminal_id:id,start_offset:0,next_offset:bytes.length,produced_offset:bytes.length,gap:false,data_b64:btoa(String.fromCharCode(...bytes)),state:'running',exit_code:null};
      }
      if(request.operation==='close')return {terminal_id:id,state:'closed',exit_code:0};
      return {terminal_id:id,cols:80,rows:24};
    });
    const bridge={getAppState:vi.fn(async()=>snapshot),remoteTerminal} as unknown as DesktopBridge;
    const countOp=(op:TerminalRequest['operation'])=>remoteTerminal.mock.calls.filter(([r])=>r.operation===op).length;
    const user=userEvent.setup();
    render(<App bridge={bridge}/>);

    const workspaceNav=await screen.findByRole('navigation',{name:'会话工作区'});
    await user.click(within(workspaceNav).getByRole('button',{name:'命令行'}));
    await screen.findByText('PTY_ALIVE');
    await waitFor(()=>expect(countOp('open')).toBe(1));

    await user.click(within(workspaceNav).getByRole('button',{name:'概览'}));
    await user.click(within(workspaceNav).getByRole('button',{name:'命令行'}));
    await settle(30);
    expect(countOp('close')).toBe(0);expect(countOp('open')).toBe(1);

    const mainNav=screen.getByRole('navigation',{name:'主导航'});
    await user.click(within(mainNav).getByRole('button',{name:'设置'}));
    await screen.findByRole('textbox',{name:'中继地址'});
    await settle(50);
    expect(countOp('close')).toBe(0);

    await user.click(within(mainNav).getByRole('button',{name:'远程协助'}));
    await screen.findByText('PTY_ALIVE');
    expect(screen.getByText('PTY_ALIVE')).toBeVisible();
    expect(countOp('close')).toBe(0);
    expect(countOp('open')).toBe(1);
    expect(idRef.id).not.toBe('');
  });
});
