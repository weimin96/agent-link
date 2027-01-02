import {render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {NetworkWorkspace} from './NetworkWorkspace';
import {NetworkApprovalDetails,readNetworkApproval} from './NetworkApprovalDetails';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';

it('saves and edits a group without granting access, then opens both services and stops them with one request',async()=>{
 localStorage.clear();
 const a={host:'first.invalid',port:443},b={host:'second.invalid',port:8443};
 const row={...rule('group',24000),targets:[a,b]};
 let active=false;
 const start=vi.fn(async()=>{active=true;return row;});
 const stop=vi.fn(async()=>{active=false;});
 const bridge={remoteNetworkStart:start,remoteNetworkStop:stop,remoteNetworkList:async()=>active?[row]:[]} as unknown as RemoteWorkspaceBridge;
 const view=render(<NetworkWorkspace bridge={bridge} deviceId="peer-group" disabled={false}/>);
 const u=userEvent.setup(),field=screen.getByLabelText('服务地址');
 await u.type(field,'first.invalid:443');
 await u.click(screen.getByRole('button',{name:'保存服务组'}));
 await u.click(screen.getByRole('button',{name:'编辑服务组'}));
 await u.click(screen.getByRole('button',{name:'编辑多个服务'}));
 const group=screen.getByRole('dialog',{name:'编辑服务列表'});
 await u.type(within(group).getByLabelText('服务列表'),'{End}{Enter}second.invalid:8443');
 await u.click(within(group).getByRole('button',{name:'确认服务列表'}));
 expect(screen.getByRole('button',{name:'编辑服务列表：2 个服务'})).toBeVisible();
 await u.click(screen.getByRole('button',{name:'保存修改'}));
 expect(start).not.toHaveBeenCalled();
 const data={mode:'socks5',targets:[a,b],local_port:0};
 expect(JSON.parse(localStorage.getItem('agentlink.network-presets.v1.peer-group')!)).toEqual([data]);
 view.unmount();
 render(<NetworkWorkspace bridge={bridge} deviceId="peer-group" disabled={false}/>);
 expect(start).not.toHaveBeenCalled();
 await u.click(screen.getByRole('button',{name:'开启服务组'}));
 expect(start).toHaveBeenCalledExactlyOnceWith(data);
 expect(await screen.findByText('127.0.0.1:24000')).toBeVisible();
 await u.click(screen.getByRole('button',{name:'关闭转发'}));
 expect(stop).toHaveBeenCalledExactlyOnceWith('group');
 localStorage.clear();
});

it('uses a single exact-service field by default; group editing is explicit and bounded',async()=>{
 const start=vi.fn().mockRejectedValue(Error('PERMISSION_DENIED'));
 render(<NetworkWorkspace bridge={{remoteNetworkStart:start,remoteNetworkList:async()=>[]} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
 const u=userEvent.setup();const field=screen.getByLabelText('服务地址');expect(field.tagName).toBe('INPUT');await u.type(field,'fixture.invalid:8080');
 await u.click(screen.getByRole('button',{name:'编辑多个服务'}));let d=screen.getByRole('dialog',{name:'编辑服务列表'}),list=within(d).getByLabelText('服务列表');
 await u.clear(list);await u.type(list,'first.invalid:443{Enter}*.invalid:8443');expect(within(d).getByRole('button',{name:'确认服务列表'})).toBeDisabled();
 await u.clear(list);await u.type(list,Array.from({length:9},(_,i)=>`fixture${i}.invalid:443`).join('{Enter}'));expect(within(d).getByRole('button',{name:'确认服务列表'})).toBeDisabled();
 await u.click(within(d).getByRole('button',{name:'取消'}));expect(screen.getByLabelText('服务地址')).toHaveValue('fixture.invalid:8080');expect(start).not.toHaveBeenCalled();
 await u.click(screen.getByLabelText('服务地址'));await u.paste('first.invalid:443\nsecond.invalid:8443');d=screen.getByRole('dialog',{name:'编辑服务列表'});expect(within(d).getByLabelText('服务列表')).toHaveValue('first.invalid:443\nsecond.invalid:8443');
 await u.click(within(d).getByRole('button',{name:'确认服务列表'}));const groupControl=screen.getByRole('button',{name:'编辑服务列表：2 个服务'});expect(groupControl).toBeVisible();await waitFor(()=>expect(groupControl).toHaveFocus());expect(start).not.toHaveBeenCalled();
 await u.selectOptions(screen.getByLabelText('模式'),'tcp');expect(screen.getByRole('button',{name:'开启转发'})).toBeDisabled();expect(screen.getByText('TCP 一次只支持一个服务，请编辑服务列表。')).toBeVisible();
 await u.click(screen.getByRole('button',{name:'编辑服务列表：2 个服务'}));d=screen.getByRole('dialog',{name:'编辑服务列表'});list=within(d).getByLabelText('服务列表');await u.clear(list);await u.type(list,'first.invalid:443');await u.click(within(d).getByRole('button',{name:'确认服务列表'}));
 const port=screen.getByLabelText('本机监听端口');await u.type(port,'65536');expect(screen.getByRole('button',{name:'开启转发'})).toBeDisabled();await u.clear(port);await u.type(port,'18080');await u.click(screen.getByRole('button',{name:'开启转发'}));
 expect(start).toHaveBeenCalledExactlyOnceWith({mode:'tcp',targets:[{host:'first.invalid',port:443}],local_port:18080});
});

it('requires exact destinations and actual remote approval; never retries a denied start',async()=>{
 const remoteNetworkStart=vi.fn().mockRejectedValue(new Error('目标设备拒绝了请求'));
 const remoteNetworkList=vi.fn().mockResolvedValue([]);
 render(<NetworkWorkspace bridge={{remoteNetworkStart,remoteNetworkList,remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
 const u=userEvent.setup(), start=screen.getByRole('button',{name:'开启转发'});
 expect(start).toBeDisabled();  await u.selectOptions(screen.getByLabelText('模式'),'tcp'); await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:8080');
 await u.click(start);
 expect(remoteNetworkStart).toHaveBeenCalledWith({mode:'tcp',local_port:0,targets:[{host:'fixture.invalid',port:8080}]});
 await waitFor(()=>expect(screen.getByRole('alert')).toBeVisible());
 expect(remoteNetworkStart).toHaveBeenCalledTimes(1);
});

it('lists only actual rows, hides one-time secret and stops exact ID',async()=>{
 const row={id:'tunnel-a',mode:'socks5',targets:[{host:'fixture.invalid',port:8080}],local_port:22222,path:'relay',state:'active',active_connections:1,bytes_sent:4,bytes_received:3};
 let active=false;
 const remoteNetworkList=vi.fn(async()=>active?[row]:[]);
 const remoteNetworkStart=vi.fn(async()=>{active=true;return {...row,socks_username:'local',socks_password:'fixture-only-secret'};});
 const remoteNetworkStop=vi.fn(async()=>{active=false;});
 render(<NetworkWorkspace bridge={{remoteNetworkStart,remoteNetworkList,remoteNetworkStop} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
 const u=userEvent.setup();
 await u.selectOptions(screen.getByLabelText('模式'),'socks5');
 await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:8080');await u.click(screen.getByRole('button',{name:'开启转发'}));
 expect(await screen.findByText('127.0.0.1:22222')).toBeVisible();expect(screen.queryByText('fixture-only-secret')).toBeNull();
 await u.click(screen.getByRole('button',{name:'显示本次代理凭据'}));expect(screen.getByText('fixture-only-secret')).toBeVisible();
 await u.click(screen.getByRole('button',{name:'关闭转发'}));expect(remoteNetworkStop).toHaveBeenCalledWith('tunnel-a');
 await waitFor(()=>expect(screen.queryByText('fixture-only-secret')).toBeNull());
});

it('rejects unconstrained routes, duplicate names, truncated approval, or a bad port before submitting',async()=>{
 const {readNetworkApproval}=await import('./NetworkApprovalDetails');
 const {readServices}=await import('./networkServices');
 for(const text of ['*:443','fixture.invalid:0','fixture.invalid:65536','10.0.0.0/8:80','https://fixture.invalid:80','u@fixture.invalid:443','a:1\nA:1']){
   expect(readServices(text,'socks5')).toBeNull();
 }
 expect(readServices('[::1]:443','tcp')).toEqual([{host:'::1',port:443}]);
 expect(readServices('a:1\nb:2','tcp')).toBeNull();
 const valid={peer:'test-peer',session:'test-session',mode:'tcp',targets:[{host:'fixture.invalid',port:8443}]};
 expect(readNetworkApproval(valid)).toEqual(valid);
 for(const details of [{...valid,targets:[]},{...valid,peer:' '},{...valid,mode:'udp'},{...valid,targets:Array(9).fill(valid.targets[0])}])expect(readNetworkApproval(details)).toBeNull();
});

it('does not show an old session receipt after disconnect or replay it on resume',async()=>{
 let finish!:(s:unknown)=>void;
 const remoteNetworkStart=vi.fn(()=>new Promise(resolve=>{finish=resolve;}));
 const b={remoteNetworkStart,remoteNetworkList:vi.fn().mockResolvedValue([]),remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 const view=render(<NetworkWorkspace bridge={b} disabled={false}/>);
 const u=userEvent.setup();await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:80');
 await u.click(screen.getByRole('button',{name:'开启转发'}));view.rerender(<NetworkWorkspace bridge={b} disabled/>);
 finish({id:'old',mode:'socks5',targets:[],local_port:49999,path:'relay',state:'active',socks_username:'olduser',socks_password:'oldsecret'});
 view.rerender(<NetworkWorkspace bridge={b} disabled={false}/>);
 await waitFor(()=>expect(b.remoteNetworkList).toHaveBeenCalledTimes(2));
 expect(screen.queryByText('127.0.0.1:49999')).toBeNull();expect(screen.queryByText('oldsecret')).toBeNull();expect(remoteNetworkStart).toHaveBeenCalledTimes(1);
});

it('saves only service configuration, never credentials or authority; reopening needs a fresh request and is isolated by device',async()=>{
 localStorage.clear();
 const row={id:'private-grant-id',mode:'socks5',targets:[{host:'fixture.invalid',port:443}],local_port:23001,path:'relay',state:'active',active_connections:2,bytes_sent:12,bytes_received:5};
 let active=false;
 const remoteNetworkStart=vi.fn(async()=>{active=true;return {...row,socks_username:'private-user',socks_password:'private-secret'};});
 const b={remoteNetworkStart,remoteNetworkList:async()=>active?[row]:[],remoteNetworkStop:async()=>{active=false;}} as unknown as RemoteWorkspaceBridge;
 const view=render(<NetworkWorkspace deviceId="peer-a" bridge={b} disabled={false}/>);
 const u=userEvent.setup();await u.selectOptions(screen.getByLabelText('模式'),'socks5');await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:443');await u.click(screen.getByRole('button',{name:'开启转发'}));
 await u.type(screen.getByLabelText('本机监听端口'),'23001');await u.click(screen.getByRole('button',{name:'保存服务组'}));
 const value=JSON.parse(localStorage.getItem('agentlink.network-presets.v1.peer-a')!);
 expect(value).toEqual([{mode:'socks5',targets:row.targets,local_port:23001}]);
 expect(screen.getByRole('button',{name:'开启服务组'})).toBeDisabled();
 await u.click(screen.getByRole('button',{name:'关闭转发'}));view.unmount();
 const other=render(<NetworkWorkspace key="peer-b" deviceId="peer-b" bridge={b} disabled={false}/>);
 expect(screen.queryByRole('button',{name:'开启服务组'})).toBeNull();other.unmount();
 render(<NetworkWorkspace deviceId="peer-a" bridge={b} disabled={false}/>);
 expect(remoteNetworkStart).toHaveBeenCalledTimes(1);
 await u.click(screen.getByRole('button',{name:'开启服务组'}));expect(remoteNetworkStart).toHaveBeenCalledTimes(2);
 expect(remoteNetworkStart).toHaveBeenLastCalledWith(value[0]);
 await u.click(screen.getByRole('button',{name:'移除预设'}));expect(screen.queryByRole('button',{name:'开启服务组'})).toBeNull();
 localStorage.clear();
});

it('browser proxy is an explicit distinct exact-service grant and never acquires or displays credentials',async()=>{
 const {readNetworkApproval,NetworkApprovalDetails}=await import('./NetworkApprovalDetails');
 const row={id:'browser-lane',mode:'browser_socks5',targets:[{host:'service.invalid',port:8443}],local_port:22345,path:'relay',state:'active',active_connections:0,bytes_sent:0,bytes_received:0};
 let active=false;const remoteNetworkStart=vi.fn(async()=>{active=true;return {...row,socks_username:'unexpected',socks_password:'not-for-browser'};});
 const b={remoteNetworkStart,remoteNetworkList:async()=>active?[row]:[],remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 const v=render(<NetworkWorkspace bridge={b} disabled={false}/>);
 expect(screen.getByLabelText('模式')).toHaveValue('socks5');
 const u=userEvent.setup();await u.selectOptions(screen.getByLabelText('模式'),'browser_socks5');
 expect(screen.getByText(/任何本机进程/)).toBeVisible();expect(remoteNetworkStart).not.toHaveBeenCalled();
 await u.type(screen.getByLabelText('服务地址'),'service.invalid:8443');await u.click(screen.getByRole('button',{name:'开启转发'}));
 expect(remoteNetworkStart).toHaveBeenCalledWith({mode:'browser_socks5',targets:row.targets,local_port:0});
 expect(await screen.findByText(/地址栏继续输入服务原网址/)).toBeVisible();expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
 v.unmount();
 render(<NetworkApprovalDetails approval={readNetworkApproval({peer:'peer-1',session:'session-1',mode:'browser_socks5',targets:row.targets})}/>);
 expect(screen.getByText(/任何本机进程/)).toBeVisible();expect(screen.getByText('service.invalid:8443')).toBeVisible();
});

it('conforms to the same service contract as the Rust wire and target checks',async()=>{
 const {readServices}=await import('./networkServices');
 const {default:cases}=await import('../../../../crates/protocol/fixtures/v1/network-services.contract.json');
 for(const c of cases){
   const text=c.targets.map(r=>(r.host.includes(':')?'['+r.host+']':r.host)+':'+r.port).join('\n');
   expect(readServices(text,c.mode as 'tcp'|'socks5'|'browser_socks5')?.map(r=>r.host)??null,c.name).toEqual(c.canonicalHosts);
 }
});

function rule(id:string,local_port:number,state='active'){
 return {id,mode:'socks5' as const,targets:[{host:'fixture.invalid',port:443}],local_port,path:'relay',state,active_connections:0,bytes_sent:0,bytes_received:0};
}
it('keeps each unopened credential across workspace navigation and discards only the one disclosed',async()=>{
 const {RemoteWorkspace}=await import('./RemoteWorkspace');
 const {within}=await import('@testing-library/react');
 const session={sessionId:'s1',peerDeviceId:'device-a',peerAlias:'a',state:'active' as const,capabilities:['network_forward' as const],expiresAt:''};
 const rows:ReturnType<typeof rule>[]=[];
 const bridge={remoteNetworkList:vi.fn(async()=>[...rows]),remoteNetworkStart:vi.fn(async()=>{
   const id='grant-'+(rows.length+1),r=rule(id,22001+rows.length);rows.push(r);
   return {...r,socks_username:'test-user',socks_password:'synthetic-'+id};
 }),remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 const props={bridge,session,onTask:vi.fn(),transfers:[]};
 const v=render(<RemoteWorkspace {...props} section="network"/>);
 const u=userEvent.setup();await u.selectOptions(await screen.findByLabelText('模式'),'socks5');
 await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:443');
 const start=screen.getByRole('button',{name:'开启转发'});await u.click(start);await u.click(start);
 expect(await screen.findAllByRole('button',{name:'显示本次代理凭据'})).toHaveLength(2);
 v.rerender(<RemoteWorkspace {...props} section="tasks"/>);
 expect(screen.queryByLabelText('网络转发')).toBeNull();
 v.rerender(<RemoteWorkspace {...props} section="network"/>);
 const first=await screen.findByText('127.0.0.1:22001');
 await u.click(await within(first.closest('tr')!).findByRole('button',{name:'显示本次代理凭据'}));
 expect(screen.getByText('synthetic-grant-1')).toBeVisible();
 v.rerender(<RemoteWorkspace {...props} section="tasks"/>);
 v.rerender(<RemoteWorkspace {...props} section="network"/>);
 expect(screen.queryByText('synthetic-grant-1')).toBeNull();
 const buttons=await screen.findAllByRole('button',{name:'显示本次代理凭据'});expect(buttons).toHaveLength(1);
 await u.click(buttons[0]!);expect(screen.getByText('synthetic-grant-2')).toBeVisible();
 await u.click(screen.getByRole('button',{name:'清除显示'}));expect(screen.queryByText('synthetic-grant-2')).toBeNull();
 expect(JSON.stringify({...localStorage,...sessionStorage})).not.toContain('synthetic-grant');
 expect(bridge.remoteNetworkStart).toHaveBeenCalledTimes(2);
});

it('accepts a scoped late approval after navigating away; switching device or losing authorization invalidates it',async()=>{
 const {RemoteWorkspace}=await import('./RemoteWorkspace');
 const {act}=await import('@testing-library/react');
 const session={sessionId:'s1',peerDeviceId:'device-a',peerAlias:'A',state:'active' as const,capabilities:['network_forward' as const],expiresAt:''};
 const rows:ReturnType<typeof rule>[]=[];
 let approve:()=>void=()=>{};
 const bridge={remoteNetworkList:async()=>[...rows],remoteNetworkStart:()=>new Promise(resolve=>{approve=()=>{
   const r=rule('one',23455);rows.push(r);resolve({...r,socks_username:'u',socks_password:'synthetic-one'});
 };})} as unknown as RemoteWorkspaceBridge;
 const props={bridge,session,onTask:vi.fn(),transfers:[]};
 const v=render(<RemoteWorkspace {...props} section="network"/>);
 const u=userEvent.setup();await u.selectOptions(await screen.findByLabelText('模式'),'socks5');await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:443');
 await u.click(screen.getByRole('button',{name:'开启转发'}));v.rerender(<RemoteWorkspace {...props} section="tasks"/>);
 await act(async()=>approve());v.rerender(<RemoteWorkspace {...props} section="network"/>);
 expect(await screen.findByRole('button',{name:'显示本次代理凭据'})).toBeVisible();
 // Identical grant and session strings from a different peer must not rehydrate a secret.
 v.rerender(<RemoteWorkspace {...props} session={{...session,peerDeviceId:'device-b'}} section="network"/>);
 await screen.findByText('127.0.0.1:23455');
 expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
 v.rerender(<RemoteWorkspace {...props} session={{...session,state:'revoked'}} section="network"/>);
 expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
});

it('allows stopping A and refreshing while B is waiting for approval, including during a pause',async()=>{
 const {act}=await import('@testing-library/react');
 let rows=[rule('A',23100)],deny:()=>void=()=>{};
 const stop=vi.fn(async(id:string)=>{rows=rows.filter(r=>r.id!==id);});
 const bridge={remoteNetworkList:vi.fn(async()=>[...rows]),remoteNetworkStart:()=>new Promise((_,reject)=>{deny=()=>reject(new Error('denied'));}),remoteNetworkStop:stop} as unknown as RemoteWorkspaceBridge;
 const v=render(<NetworkWorkspace bridge={bridge} disabled={false}/>);
 const u=userEvent.setup();await screen.findByText('127.0.0.1:23100');await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:443');await u.click(screen.getByRole('button',{name:'开启转发'}));
 expect(screen.getByRole('button',{name:'刷新'})).toBeEnabled();
 expect(screen.getByRole('button',{name:'开启转发'})).toHaveAttribute('data-loading');
 await u.click(screen.getByRole('button',{name:'关闭转发'}));expect(stop).toHaveBeenCalledExactlyOnceWith('A');
 expect(screen.getByText('待确认…')).toBeVisible();
 await act(async()=>deny());
 rows=[rule('C',23101)];v.rerender(<NetworkWorkspace bridge={bridge} disabled={false} paused/>);
 await screen.findByText('127.0.0.1:23101');expect(screen.getByRole('button',{name:'开启转发'})).toBeDisabled();
 await u.click(screen.getByRole('button',{name:'关闭转发'}));expect(stop).toHaveBeenCalledWith('C');
});

it('shows fenced cleanup and stopping distinctly without allowing new or re-used grants',async()=>{
 const {within}=await import('@testing-library/react');
 const rows=[rule('A',23001,'cleanup_unknown'),rule('B',23002,'stopping'),rule('C',23003,'stopped')];
 const start=vi.fn(),stop=vi.fn();
 render(<NetworkWorkspace bridge={{remoteNetworkList:async()=>rows,remoteNetworkStart:start,remoteNetworkStop:stop} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
 const unknown=within((await screen.findByText('127.0.0.1:23001')).closest('tr')!);
 expect(unknown.getByText('清理待核实')).toBeVisible();
 expect(unknown.getByRole('button',{name:'关闭转发'})).toBeDisabled();
 expect(unknown.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
 const stopping=within(screen.getByText('127.0.0.1:23002').closest('tr')!);
 expect(stopping.getByText('关闭中',{exact:true})).toBeVisible();
 expect(stopping.getByRole('button',{name:'关闭转发'})).toBeDisabled();
 expect(screen.getByRole('button',{name:'开启转发'})).toBeDisabled();
 expect(within(screen.getByText('127.0.0.1:23003').closest('tr')!).getByRole('button',{name:'重新申请'})).toBeDisabled();
 expect(start).not.toHaveBeenCalled();expect(stop).not.toHaveBeenCalled();
});

it('shows only valid actions for stopped, pending or unknown state; reapplication sends a new scoped request',async()=>{
 const {within}=await import('@testing-library/react');
 const rows=[{...rule('A',23001,'stopped'),stop_reason:'stream_limit'},rule('B',23002,'pending'),rule('C',23003,'unknown')];
 const start=vi.fn().mockRejectedValue(new Error('denied'));
 const bridge={remoteNetworkList:async()=>rows,remoteNetworkStart:start,remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 render(<NetworkWorkspace bridge={bridge} disabled={false}/>);
 const u=userEvent.setup(),stopped=within((await screen.findByText('127.0.0.1:23001')).closest('tr')!);
 expect(stopped.getByText(/已达连接次数上限/)).toBeVisible();
 expect(stopped.queryByRole('button',{name:'关闭转发'})).toBeNull();expect(stopped.queryByRole('button',{name:'复制本地地址'})).toBeNull();
 expect(within(screen.getByText('127.0.0.1:23002').closest('tr')!).queryByRole('button')).toBeNull();
 const unknown=within(screen.getByText('127.0.0.1:23003').closest('tr')!);expect(unknown.queryByRole('button',{name:'复制本地地址'})).toBeNull();
 expect(unknown.getByRole('button',{name:'关闭转发'})).toBeEnabled();
 await u.click(stopped.getByRole('button',{name:'重新申请'}));expect(start).toHaveBeenCalledExactlyOnceWith({targets:rows[0]!.targets,local_port:23001,mode:'socks5'});
});

it('revocation during an unmounted view cannot disclose a stale secret before reconciliation',async()=>{
 const {RemoteWorkspace}=await import('./RemoteWorkspace');
 const {act}=await import('@testing-library/react');
 const session={sessionId:'s',peerDeviceId:'d',peerAlias:'p',state:'active' as const,capabilities:['network_forward' as const],expiresAt:''};
 let held=false,added=false;
 let finish:((r:ReturnType<typeof rule>[])=>void)|undefined;
 const r=rule('r',23456),bridge={remoteNetworkList:async()=>held?new Promise(resolve=>{finish=resolve;}):(added?[r]:[]),
   remoteNetworkStart:async()=>{added=true;return {...r,socks_username:'u',socks_password:'fixture-revoked'};}} as unknown as RemoteWorkspaceBridge;
 const props={bridge,session,onTask:vi.fn(),transfers:[]};
 const view=render(<RemoteWorkspace {...props} section="network"/>);const u=userEvent.setup();
 await u.selectOptions(await screen.findByLabelText('模式'),'socks5');await u.type(screen.getByLabelText('服务地址'),'fixture.invalid:443');await u.click(screen.getByRole('button',{name:'开启转发'}));
 await screen.findByRole('button',{name:'显示本次代理凭据'});
 view.rerender(<RemoteWorkspace {...props} section="tasks"/>);held=true;
 view.rerender(<RemoteWorkspace {...props} section="network"/>);
 await waitFor(()=>expect(finish).toBeTypeOf('function'));
 expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
 await act(async()=>finish!([{...r,state:'stopped'}]));
 expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();expect(screen.getByRole('button',{name:'重新申请'})).toBeEnabled();
 // Even a stale active-list record cannot recreate a destroyed one-time credential.
 held=false;await u.click(screen.getByRole('button',{name:'刷新'}));expect(await screen.findByText('127.0.0.1:23456')).toBeVisible();
 expect(screen.queryByRole('button',{name:'显示本次代理凭据'})).toBeNull();
});

it('consumes backend per-operation admission, keeping network stop available while all new requests are paused',async()=>{
 const {RemoteWorkspace}=await import('./RemoteWorkspace');
 const {mapSharedSession}=await import('../../lib/sessionReadiness');
 let rows=[rule('existing',24444)];
 const start=vi.fn(), stop=vi.fn(async()=>{rows=[];});
 const bridge={remoteNetworkList:async()=>[...rows],remoteNetworkStart:start,remoteNetworkStop:stop} as unknown as RemoteWorkspaceBridge;
 const scoped=mapSharedSession({session_id:'s',target_device_id:'d',target_fingerprint:'f',transport_mode:'wss',granted_capabilities:['network_forward'],
   readiness:{state:'active',target_admission:'paused',operations:{'network.open':'paused','network.list':'requestable','network.stop':'requestable'}}},true);
 render(<RemoteWorkspace bridge={bridge} session={scoped} transfers={[]} onTask={vi.fn()} section="network"/>);
 const u=userEvent.setup();await screen.findByText('127.0.0.1:24444');
 expect(screen.getByRole('button',{name:'开启转发'})).toBeDisabled();
 expect(screen.getByRole('button',{name:'刷新'})).toBeEnabled();
 await u.click(screen.getByRole('button',{name:'关闭转发'}));expect(stop).toHaveBeenCalledExactlyOnceWith('existing');
 expect(start).not.toHaveBeenCalled();
});

it('keeps rule actions focused on forwarding and never exposes redundant copy or bookmark actions',async()=>{
 const row={...rule('copy-a',24001),targets:[{host:'fixture.invalid',port:443}]};
 const bridge={remoteNetworkList:vi.fn(async()=>[row]),remoteNetworkStart:vi.fn(),remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 render(<NetworkWorkspace deviceId="fixture-device" bridge={bridge} disabled={false}/>);
 expect(await screen.findByText('127.0.0.1:24001')).toBeVisible();
 expect(screen.getByRole('button',{name:'关闭转发'})).toBeVisible();
 expect(screen.queryByRole('button',{name:'复制本地地址'})).toBeNull();
 expect(screen.queryByRole('button',{name:'保存为常用转发'})).toBeNull();
 expect(screen.getByRole('button',{name:'保存服务组'})).toBeVisible();
});

it('only spins refresh while an actual list request is pending, and pulses only confirmed active traffic',async()=>{
 const {act}=await import('@testing-library/react');
 const active={...rule('live',23001),active_connections:2},stopped=rule('done',23002,'stopped');
 let release:(value:(typeof active)[])=>void=()=>{};
 const list=vi.fn().mockResolvedValueOnce([active,stopped]).mockImplementationOnce(()=>new Promise(resolve=>{release=resolve;}));
 const bridge={remoteNetworkList:list,remoteNetworkStart:vi.fn(),remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 render(<NetworkWorkspace bridge={bridge} disabled={false}/>);
 const activeRow=await screen.findByText('127.0.0.1:23001');
 expect(activeRow.closest('tr')!.querySelector('[data-wii-badge]')).toHaveAttribute('data-pulse');
 expect(screen.getByText('127.0.0.1:23002').closest('tr')!.querySelector('[data-wii-badge]')).not.toHaveAttribute('data-pulse');
 const refresh=screen.getByRole('button',{name:'刷新'});
 expect(refresh).not.toHaveAttribute('data-loading');
 await userEvent.click(refresh);
 expect(refresh).toHaveAttribute('data-loading');expect(refresh).toBeDisabled();
 await act(async()=>release([active,stopped]));
 expect(refresh).not.toHaveAttribute('data-loading');expect(refresh).toBeEnabled();
});

it('uses short mode names and explains exact authentication and routing in a WiUI help popover',async()=>{
 const start=vi.fn(async()=>rule('help-fixture',23010));
 const bridge={remoteNetworkStart:start,remoteNetworkList:async()=>[],remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 render(<NetworkWorkspace bridge={bridge} deviceId="help-fixture" disabled={false}/>);
 const user=userEvent.setup(),selector=screen.getByRole('combobox',{name:'模式'});
 expect(within(selector).getAllByRole('option').map(option=>option.textContent)).toEqual(['远端网络','TCP','浏览器代理']);
 const help=screen.getByRole('button',{name:'了解转发模式'});
 help.focus();await user.keyboard('{Enter}');
 const details=await screen.findByRole('dialog',{name:'网络转发模式说明'});
 expect(details).toHaveTextContent('用户名和密码的 SOCKS5');
 expect(details).toHaveTextContent('最多 8 项');
 expect(details).toHaveTextContent('一个对端服务');
 expect(details).toHaveTextContent('任何本机进程');
 expect(details).toHaveTextContent('不改系统代理');
 expect(start).not.toHaveBeenCalled();
 await user.keyboard('{Escape}');
 await waitFor(()=>expect(screen.queryByRole('dialog',{name:'网络转发模式说明'})).toBeNull());
 expect(help).toHaveFocus();
 await user.selectOptions(selector,'browser_socks5');
 expect(screen.getByText('本机免密码，任何本机进程均可访问获准服务。')).toBeVisible();
 expect(start).not.toHaveBeenCalled();
});


it('suspends hidden display-only list polling but continues revoking held one-time credentials',async()=>{
 const {NetworkSession}=await import('./networkSession');
 vi.useFakeTimers();
 let shown=true;
 const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
 const toggle=(visible:boolean)=>{shown=visible;document.dispatchEvent(new Event('visibilitychange'));};
 const r=rule('held',23456);
 let rows:ReturnType<typeof rule>[]=[];
 const list=vi.fn(async()=>[...rows]);
 const session=new NetworkSession('test-session');
 const deactivate=session.activate();
 session.observe({remoteNetworkList:list,remoteNetworkStart:async()=>{rows=[r];return {...r,socks_username:'u',socks_password:'fixture-onetime'};}} as unknown as RemoteWorkspaceBridge);
 try{
  await vi.advanceTimersByTimeAsync(0);expect(list).toHaveBeenCalledTimes(1);
  toggle(false);await vi.advanceTimersByTimeAsync(12000);expect(list).toHaveBeenCalledTimes(1);
  toggle(true);await vi.advanceTimersByTimeAsync(0);expect(list).toHaveBeenCalledTimes(2);
  await session.start({mode:'socks5',targets:r.targets,local_port:0});
  await vi.advanceTimersByTimeAsync(0);expect(session.hasCredential(r.id)).toBe(true);
  const count=list.mock.calls.length;
  toggle(false);await vi.advanceTimersByTimeAsync(4000);expect(list).toHaveBeenCalledTimes(count+1);
  rows=[{...r,state:'stopped'}];await vi.advanceTimersByTimeAsync(4000);
  expect(session.hasCredential(r.id)).toBe(false);expect(list).toHaveBeenCalledTimes(count+2);
  await vi.advanceTimersByTimeAsync(8000);expect(list).toHaveBeenCalledTimes(count+2);
  toggle(true);await vi.advanceTimersByTimeAsync(0);expect(list).toHaveBeenCalledTimes(count+3);
  expect(session.take(r.id)).toBeNull();
 }finally{deactivate();visibility.mockRestore();vi.useRealTimers();}
});

it('templates fill editable drafts for each forwarding mode without starting a rule or approving a range',async()=>{
 const remoteNetworkStart=vi.fn();
 const bridge={remoteNetworkStart,remoteNetworkList:vi.fn(async()=>[]),remoteNetworkStop:vi.fn()} as unknown as RemoteWorkspaceBridge;
 render(<NetworkWorkspace bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();
 await user.click(screen.getByRole('button',{name:'TCP · Web 服务'}));
 expect(screen.getByLabelText('模式')).toHaveValue('tcp');
 expect(screen.getByLabelText('服务地址')).toHaveValue('127.0.0.1:8080');
 await user.clear(screen.getByLabelText('服务地址'));await user.type(screen.getByLabelText('服务地址'),'127.0.0.1:5432');
 expect(screen.getByLabelText('服务地址')).toHaveValue('127.0.0.1:5432');
 await user.click(screen.getByRole('button',{name:'远端网络 · 内网网段'}));
 expect(screen.getByLabelText('模式')).toHaveValue('socks5');
 expect(screen.getByLabelText('服务地址')).toHaveValue('192.168.1.0/24:443');
 expect(screen.getByRole('button',{name:'开启转发'})).toBeEnabled();
 await user.click(screen.getByRole('button',{name:'了解服务地址'}));
 expect(await screen.findByRole('dialog',{name:'服务地址说明'})).toHaveTextContent('不支持通配符或端口范围');
 await user.keyboard('{Escape}');
 await user.click(screen.getByRole('button',{name:'浏览器代理 · 开发页面'}));
 expect(screen.getByLabelText('模式')).toHaveValue('browser_socks5');
 expect(screen.getByLabelText('服务地址')).toHaveValue('127.0.0.1:3000');
 expect(remoteNetworkStart).not.toHaveBeenCalled();
});

it('review displays the exact subnet and TCP port rather than implying unrestricted network access',()=>{
 const details={peer:'peer-1',session:'session-1',mode:'socks5',targets:[{host:'192.168.1.0/24',port:443}]};
 render(<NetworkApprovalDetails approval={readNetworkApproval(details)}/>);
 expect(screen.getByText('192.168.1.0/24:443')).toBeVisible();
 expect(screen.getByText(/不授权其他地址或端口/)).toBeVisible();
 expect(readNetworkApproval({...details,mode:'browser_socks5'})).toBeNull();
});
