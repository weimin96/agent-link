import {act,fireEvent,render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {SettingsView} from './SettingsView';
const commit=(input:HTMLElement)=>fireEvent.keyDown(input,{key:'Enter',code:'Enter'});

const base={
  runtimeConnected:true,networkPolicy:'auto' as const,relayUrl:'https://old.example.test',
  relayStatus:'disconnected' as const,enterpriseLocked:false,enterpriseLockReason:'',
  onUpdatePolicy:vi.fn(),onCheckRelayHealth:vi.fn(),
};
it('keeps an edited relay and forbids testing the previous address after a failed save',async()=>{
  const save=vi.fn(async()=>{throw Error('地址未获准');});
  const {rerender}=render(<SettingsView {...base} onUpdateRelayUrl={save}/>);
  const address=screen.getByRole('textbox',{name:'中继地址'});
  fireEvent.change(address,{target:{value:'https://draft.example.test'}});
  expect(screen.getByText('尚未保存')).toBeVisible();
  rerender(<SettingsView {...base} relayUrl="https://other.example.test" onUpdateRelayUrl={save}/>);
  expect(address).toHaveValue('https://draft.example.test');
  expect(screen.getByRole('button',{name:'测试中继连通性'})).toBeDisabled();
  commit(screen.getByRole('textbox',{name:'中继地址'}));
  expect(await screen.findByRole('alert')).toHaveTextContent('设置操作未完成');
  expect(address).toHaveValue('https://draft.example.test');
  expect(screen.queryByText('地址已保存')).toBeNull();
  expect(address).toBeEnabled();
  expect(screen.queryByRole('button',{name:'保存地址'})).toBeNull();
});
it('exposes the enforced reason on both fields',()=>{
  render(<SettingsView {...base} enterpriseLocked enterpriseLockReason="企业策略指定中继" onUpdateRelayUrl={vi.fn()}/>);
  expect(screen.getByRole('textbox',{name:'中继地址'})).toHaveAccessibleDescription(/企业策略指定中继/);
  expect(screen.getByRole('combobox',{name:'网络模式'})).toHaveAccessibleDescription(/企业策略指定中继/);
});

it('does not infer successful persistence from a resolved callback without matching host state',async()=>{
  const save=vi.fn(async()=>{});
  const {rerender}=render(<SettingsView {...base} onUpdateRelayUrl={save}/>);
  fireEvent.change(screen.getByRole('textbox',{name:'中继地址'}),{target:{value:'https://pending.example.test'}});
  commit(screen.getByRole('textbox',{name:'中继地址'}));
  expect(await screen.findByText('等待配置确认')).toBeVisible();
  expect(screen.queryByText(/地址已保存/)).toBeNull();
  rerender(<SettingsView {...base} relayUrl="https://pending.example.test" onUpdateRelayUrl={save}/>);
  expect(screen.queryByText(/地址已保存/)).toBeNull();
  expect(screen.queryByText('等待配置确认')).toBeNull();
  expect(screen.getByRole('textbox',{name:'中继地址'})).toHaveValue('https://pending.example.test');
  expect(screen.getByRole('button',{name:'测试中继连通性'})).toBeEnabled();
  rerender(<SettingsView {...base} relayUrl="https://new-authoritative.example.test" onUpdateRelayUrl={save}/>);
  expect(screen.getByRole('textbox',{name:'中继地址'})).toHaveValue('https://new-authoritative.example.test');
});

it('saves a manually entered STUN endpoint, then clears the optional override',async()=>{
  const save=vi.fn(async (endpoint:string)=>endpoint);
  const {rerender}=render(<SettingsView {...base} networkPolicy="p2p-direct" onUpdateRelayUrl={vi.fn()} stunEndpoint="" onUpdateStunEndpoint={save}/>);
  expect(screen.queryByLabelText('STUN 服务器')).toBeNull();
  fireEvent.click(screen.getByRole("button",{name:/高级设置/}));
  const input=screen.getByLabelText('STUN 服务器');
  expect(input).toHaveValue('');
  expect(screen.queryByRole('button',{name:'保存 STUN'})).toBeNull();
  fireEvent.change(input,{target:{value:'1.2.3.4:3478'}});
  await act(async()=>{commit(screen.getByLabelText('STUN 服务器'));});
  expect(save).toHaveBeenCalledWith('1.2.3.4:3478');
  rerender(<SettingsView {...base} networkPolicy="p2p-direct" onUpdateRelayUrl={vi.fn()} stunEndpoint="1.2.3.4:3478" onUpdateStunEndpoint={save}/>);
  expect(await screen.findByDisplayValue('1.2.3.4:3478')).toBeVisible();
  fireEvent.change(input,{target:{value:''}});
  await act(async()=>{commit(screen.getByLabelText('STUN 服务器'));});
  expect(save).toHaveBeenLastCalledWith('');
});

it('saves normalized STUN DNS settings without allowing URL syntax or TURN hostnames',async()=>{
  const stun=vi.fn(async(v:string)=>v.toLowerCase().replace(/\.:/,':'));
  const turn=vi.fn(async(v:string)=>v);
  const props={...base,onUpdateRelayUrl:vi.fn(),onUpdateStunEndpoint:stun,onUpdateTurnEndpoint:turn};
  const {rerender}=render(<SettingsView {...props} stunEndpoint=""/>);
  fireEvent.click(screen.getByRole('button',{name:/高级设置/}));
  const field=screen.getByLabelText('STUN 服务器');
  for(const invalid of ['127.1:3478','http://stun.example.com:3478','a.local:3478','stun.example.com:53']){
    fireEvent.change(field,{target:{value:invalid}});
    await act(async()=>commit(field));
    expect(stun).not.toHaveBeenCalled();
    expect(screen.getByText('请输入有效的公网 IP 或域名:端口。')).toBeVisible();
  }
  fireEvent.change(field,{target:{value:'STUN.Example.COM.:3478'}});
  await act(async()=>commit(field));
  expect(stun).toHaveBeenCalledExactlyOnceWith('STUN.Example.COM.:3478');
  rerender(<SettingsView {...props} stunEndpoint="stun.example.com:3478"/>);
  expect(field).toHaveValue('stun.example.com:3478');
  fireEvent.change(screen.getByLabelText('TURN 中继'),{target:{value:'turn.example.com:3478'}});
  fireEvent.change(screen.getByLabelText('TURN 用户名'),{target:{value:'fixture-user'}});
  const password=screen.getByLabelText('TURN 密码');
  fireEvent.change(password,{target:{value:'fixture-password'}});
  await act(async()=>commit(password));
  expect(turn).not.toHaveBeenCalled();
});

it('stores optional TURN credentials through the owner action and clears the input after save',async()=>{
  const save=vi.fn(async (endpoint:string)=>endpoint);
  const {rerender}=render(<SettingsView {...base} networkPolicy="p2p-direct" onUpdateRelayUrl={vi.fn()} turnEndpoint="" onUpdateTurnEndpoint={save}/>);
  expect(screen.queryByLabelText('TURN 中继')).toBeNull();
  fireEvent.click(screen.getByRole("button",{name:/高级设置/}));
  fireEvent.change(screen.getByLabelText('TURN 中继'),{target:{value:"1.2.3.4:3478"}});
  fireEvent.change(screen.getByLabelText("TURN 用户名"),{target:{value:"temp-user"}});
  const password=screen.getByLabelText("TURN 密码");
  expect(password).toHaveAttribute("type","password");
  expect(screen.getByLabelText("TURN 用户名")).toHaveAttribute("type","password");
  fireEvent.change(password,{target:{value:"synthetic-password"}});
  await act(async()=>{commit(screen.getByLabelText('TURN 密码'));});
  expect(save).toHaveBeenCalledWith("1.2.3.4:3478","temp-user","synthetic-password");
  rerender(<SettingsView {...base} networkPolicy="p2p-direct" onUpdateRelayUrl={vi.fn()} turnEndpoint="1.2.3.4:3478" onUpdateTurnEndpoint={save}/>);
  expect(password).toHaveValue("");
  await act(async()=>{fireEvent.click(screen.getByRole('button',{name:'关闭 TURN'}));});
  expect(save).toHaveBeenLastCalledWith("","","");
});

it('distinguishes untested addresses and explicit unsuccessful probe receipts',async()=>{
  const check=vi.fn(async()=> 'disconnected' as const);
  const {rerender}=render(<SettingsView {...base} onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  expect(screen.queryByText('未检测',{exact:true})).toBeNull();
  expect(screen.queryByLabelText('已保存地址的连通性')).toBeNull();
  expect(screen.queryByText(/不可达/)).toBeNull();
  await act(async()=>{fireEvent.click(screen.getByRole('button',{name:'测试中继连通性'}));});
  expect(screen.getByText('不可达或服务异常',{exact:true})).toBeVisible();
  rerender(<SettingsView {...base} relayUrl="https://different.example.test" onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  expect(screen.queryByText('未检测',{exact:true})).toBeNull();
  expect(screen.queryByLabelText('已保存地址的连通性')).toBeNull();
  expect(screen.queryByText(/不可达/)).toBeNull();
});

it('does not present a failed invocation as a failed network probe',async()=>{
  const check=vi.fn(async()=>{throw Error('本机读取失败');});
  render(<SettingsView {...base} onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  await act(async()=>{fireEvent.click(screen.getByRole('button',{name:'测试中继连通性'}));});
  expect(screen.getByText('检测失败',{exact:true})).toBeVisible();
  expect(screen.getByText('设置操作未完成')).toBeVisible();
  expect(screen.queryByText(/不可达/)).toBeNull();
});

it('does not silently save partial TURN credentials when STUN is saved or advanced settings close',async()=>{
  const stun=vi.fn(async (v:string)=>v),turn=vi.fn(async (v:string)=>v);
  render(<SettingsView {...base} onUpdateRelayUrl={vi.fn()} onUpdateStunEndpoint={stun} onUpdateTurnEndpoint={turn}/>);
  const advanced=screen.getByRole('button',{name:/高级设置/});
  fireEvent.click(advanced);
  fireEvent.change(screen.getByLabelText('TURN 中继'),{target:{value:'192.0.2.1:3478'}});
  fireEvent.change(screen.getByLabelText('TURN 用户名'),{target:{value:'synthetic-user'}});
  expect(screen.queryByRole('button',{name:'保存 TURN'})).toBeNull();
  fireEvent.change(screen.getByLabelText('STUN 服务器'),{target:{value:'192.0.2.2:3478'}});
  await act(async()=>{commit(screen.getByLabelText('STUN 服务器'));});
  expect(stun).toHaveBeenCalledWith('192.0.2.2:3478');
  expect(turn).not.toHaveBeenCalled();
  fireEvent.click(advanced);
  expect(screen.queryByLabelText('TURN 用户名')).toBeNull();
  fireEvent.click(advanced);
  expect(screen.getByLabelText('TURN 用户名')).toHaveValue('');
  expect(turn).not.toHaveBeenCalled();
});

it('keeps the relay check disabled by offline policy and omits diagnostics from network settings',()=>{
  const check=vi.fn();
  render(<SettingsView {...base} networkPolicy="offline" enterpriseLocked relayStatus="offline" onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  expect(screen.getByRole('button',{name:'测试中继连通性'})).toBeDisabled();
  expect(screen.getByRole('textbox',{name:'中继地址'})).toBeDisabled();
  expect(screen.queryByText('本机诊断')).toBeNull();
  expect(screen.queryByRole('button',{name:'预览本机状态'})).toBeNull();
  expect(check).not.toHaveBeenCalled();
});

it('ignores a delayed relay result when the saved address changes before completion',async()=>{
  let finish!:(status:'disconnected')=>void;
  const check=vi.fn(()=>new Promise<'disconnected'>(resolve=>{finish=resolve;}));
  const {rerender}=render(<SettingsView {...base} onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  fireEvent.click(screen.getByRole('button',{name:'测试中继连通性'}));
  expect(screen.getByRole('textbox',{name:'中继地址'})).toBeDisabled();
  rerender(<SettingsView {...base} relayUrl="https://new.example.test" onUpdateRelayUrl={vi.fn()} onCheckRelayHealth={check}/>);
  await act(async()=>finish('disconnected'));
  expect(screen.queryByText('未检测',{exact:true})).toBeNull();
  expect(screen.queryByLabelText('已保存地址的连通性')).toBeNull();
  expect(screen.queryByText(/不可达/)).toBeNull();
});

it('shows a TURN save error without exposing credentials or switching to the new endpoint',async()=>{
  const save=vi.fn(async()=>{throw Error('synthetic-user:synthetic-password is not accepted');});
  render(<SettingsView {...base} onUpdateRelayUrl={vi.fn()} turnEndpoint="192.0.2.1:3478" onUpdateTurnEndpoint={save}/>);
  fireEvent.click(screen.getByRole('button',{name:/高级设置/}));
  fireEvent.change(screen.getByLabelText('TURN 中继'),{target:{value:'192.0.2.2:3478'}});
  fireEvent.change(screen.getByLabelText('TURN 用户名'),{target:{value:'synthetic-user'}});
  fireEvent.change(screen.getByLabelText('TURN 密码'),{target:{value:'synthetic-password'}});
  await act(async()=>{commit(screen.getByLabelText('TURN 密码'));});
  expect(screen.getByRole('alert')).toHaveTextContent('设置操作未完成');
  expect(screen.getByRole('alert')).not.toHaveTextContent('synthetic-password');
  expect(screen.getByText('有未保存修改')).toBeVisible();
  expect(screen.getByLabelText('TURN 密码')).toBeEnabled();
});

it('does not write incomplete relay syntax or partial keystrokes, then commits once on blur',async()=>{
  let finish!:(v:string)=>void;
  const save=vi.fn(()=>new Promise<string>(resolve=>{finish=resolve;}));
  render(<SettingsView {...base} onUpdateRelayUrl={save}/>);
  const address=screen.getByRole('textbox',{name:'中继地址'});
  fireEvent.change(address,{target:{value:'https://'}});
  commit(address);
  expect(save).not.toHaveBeenCalled();
  expect(screen.getByText('请输入完整的 HTTP 或 HTTPS 地址。')).toBeVisible();
  fireEvent.change(address,{target:{value:'https://valid.example.test'}});
  expect(save).not.toHaveBeenCalled();
  fireEvent.blur(address,{relatedTarget:screen.getByRole('combobox',{name:'网络模式'})});
  expect(save).toHaveBeenCalledOnce();
  commit(address);
  expect(save).toHaveBeenCalledOnce();
  await act(async()=>finish('https://valid.example.test'));
  expect(screen.getByText('等待配置确认')).toBeVisible();
  commit(address);
  expect(save).toHaveBeenCalledOnce();
});

it('renders actual default STUN value and respects a saved empty override without resaving it',async()=>{
  const save=vi.fn(async (v:string)=>v);
  const props={...base,onUpdateRelayUrl:vi.fn(),onUpdateStunEndpoint:save};
  const {rerender}=render(<SettingsView {...props} stunEndpoint="stun.wiblog.cn:3478"/>);
  fireEvent.click(screen.getByRole('button',{name:/高级设置/}));
  const input=screen.getByLabelText('STUN 服务器');
  expect(input).toHaveValue('stun.wiblog.cn:3478');
  expect(screen.queryByText('仅 P2P 使用，下次连接生效。')).toBeNull();
  expect(screen.queryByText('公网 IP:端口；留空使用默认值。')).toBeNull();
  commit(input);
  expect(save).not.toHaveBeenCalled();
  fireEvent.change(input,{target:{value:''}});
  await act(async()=>commit(input));
  expect(save).toHaveBeenCalledExactlyOnceWith('');
  rerender(<SettingsView {...props} stunEndpoint=""/>);
  expect(input).toHaveValue('');
  commit(input);
  expect(save).toHaveBeenCalledTimes(1);
});

it('does not commit TURN while moving between fields, nor on empty or partial credentials',async()=>{
  const save=vi.fn(async(v:string)=>v);
  render(<SettingsView {...base} turnEndpoint="1.2.3.4:3478" onUpdateTurnEndpoint={save} onUpdateRelayUrl={vi.fn()}/>);
  fireEvent.click(screen.getByRole('button',{name:/高级设置/}));
  const endpoint=screen.getByLabelText('TURN 中继'),user=screen.getByLabelText('TURN 用户名'),password=screen.getByLabelText('TURN 密码');
  fireEvent.change(endpoint,{target:{value:''}});
  commit(endpoint);
  expect(save).not.toHaveBeenCalled();
  fireEvent.change(endpoint,{target:{value:'1.2.3.5:3478'}});
  fireEvent.change(user,{target:{value:'fixture'}});
  fireEvent.blur(user,{relatedTarget:password});
  expect(save).not.toHaveBeenCalled();
  fireEvent.change(password,{target:{value:'fixture-password'}});
  expect(save).not.toHaveBeenCalled();
  await act(async()=>fireEvent.blur(password,{relatedTarget:screen.getByRole('combobox',{name:'网络模式'})}));
  expect(save).toHaveBeenCalledExactlyOnceWith('1.2.3.5:3478','fixture','fixture-password');
  expect(password).toHaveValue('');
});

it('blocks endpoint auto-save in active assistance while allowing explicit policy and diagnostic controls',()=>{
  const save=vi.fn(),stun=vi.fn(),turn=vi.fn();
  render(<SettingsView {...base} connectionActive onUpdateRelayUrl={save} onUpdateStunEndpoint={stun} onUpdateTurnEndpoint={turn}/>);
  const address=screen.getByRole('textbox',{name:'中继地址'});
  expect(address).toBeDisabled();
  expect(screen.getByRole('combobox',{name:'网络模式'})).toBeEnabled();
  expect(screen.getByRole('button',{name:'测试中继连通性'})).toBeEnabled();
  fireEvent.click(screen.getByRole('button',{name:/高级设置/}));
  expect(screen.getByLabelText('STUN 服务器')).toBeDisabled();
  expect(screen.getByLabelText('TURN 密码')).toBeDisabled();
  expect(save).not.toHaveBeenCalled();
  expect(stun).not.toHaveBeenCalled();
  expect(turn).not.toHaveBeenCalled();
});

it('keeps the advanced panel free of idle status captions while preserving meaningful edit feedback',async()=>{
  const props={...base,onUpdateRelayUrl:vi.fn(),onUpdateStunEndpoint:vi.fn(),onUpdateTurnEndpoint:vi.fn()};
  const {rerender}=render(<SettingsView {...props}/>);
  const advanced=screen.getByRole('button',{name:'高级设置'});
  fireEvent.click(advanced);
  expect(screen.queryByText('STUN / TURN')).toBeNull();
  expect(screen.queryByText('未配置',{exact:true})).toBeNull();
  fireEvent.change(screen.getByLabelText('TURN 中继'),{target:{value:'1.2.3.4:3478'}});
  expect(screen.getByText('有未保存修改')).toBeVisible();
  rerender(<SettingsView {...props} turnEndpoint="1.2.3.4:3478"/>);
  expect(screen.queryByText(/已配置 · 更新需重新填写凭据/)).toBeNull();
  expect(screen.getByRole('button',{name:'关闭 TURN'})).toBeVisible();
  expect(screen.getByLabelText('TURN 用户名')).toHaveAttribute('placeholder','重新填写用户名');
});


it('offers one shared keyboard-accessible explanation per network label without saving configuration',async()=>{
  const policy=vi.fn(),relay=vi.fn(),stun=vi.fn(),turn=vi.fn(),user=userEvent.setup();
  render(<SettingsView {...base} onUpdatePolicy={policy} connectionActive onUpdateRelayUrl={relay} onUpdateStunEndpoint={stun} onUpdateTurnEndpoint={turn}/>);
  const mode=screen.getByRole('button',{name:'了解网络模式'});
  mode.focus();await user.keyboard('{Enter}');
  const modes=await screen.findByRole('dialog',{name:'网络模式说明'});
  for(const label of ['自动','局域网直连优先','P2P 直连优先','企业策略','仅中继','离线'])expect(modes).toHaveTextContent(label);
  expect(modes).toHaveTextContent('不主动直连');
  expect(modes).toHaveTextContent('不绕行');
  expect(mode).toHaveAttribute('aria-expanded','true');
  await user.keyboard('{Escape}');await waitFor(()=>expect(screen.queryByRole('dialog',{name:'网络模式说明'})).toBeNull());expect(mode).toHaveFocus();
  await user.click(screen.getByRole('button',{name:'高级设置'}));
  expect(screen.getByLabelText('STUN 服务器')).toBeDisabled();
  expect(screen.getByLabelText('TURN 中继')).toBeDisabled();
  const stunHelp=screen.getByRole('button',{name:'了解 STUN 服务器'});
  await user.click(stunHelp);const stunDetails=await screen.findByRole('dialog',{name:'STUN 服务器说明'});
  expect(stunDetails).toHaveTextContent('公网 IP 和端口映射');expect(stunDetails).toHaveTextContent('不转发协助数据');
  await user.keyboard('{Escape}');await waitFor(()=>expect(screen.queryByRole('dialog',{name:'STUN 服务器说明'})).toBeNull());expect(stunHelp).toHaveFocus();
  const turnHelp=screen.getByRole('button',{name:'了解 TURN 中继'});
  await user.click(turnHelp);const turnDetails=await screen.findByRole('dialog',{name:'TURN 中继说明'});
  expect(turnDetails).toHaveTextContent('UDP 端口');expect(turnDetails).toHaveTextContent('服务认证凭据');expect(turnDetails).toHaveTextContent('服务器带宽');
  expect(policy).not.toHaveBeenCalled();expect(relay).not.toHaveBeenCalled();expect(stun).not.toHaveBeenCalled();expect(turn).not.toHaveBeenCalled();
});

it('reading STUN/TURN help neither commits a pending edit nor exposes credentials',async()=>{
  const stun=vi.fn(async (v:string)=>v),turn=vi.fn(async (v:string)=>v),user=userEvent.setup();
  const relay=vi.fn();const {rerender}=render(<SettingsView {...base} onUpdateRelayUrl={relay} onUpdateStunEndpoint={stun} onUpdateTurnEndpoint={turn}/>);
  await user.click(screen.getByRole('button',{name:'高级设置'}));
  const stunField=screen.getByLabelText('STUN 服务器');
  await user.type(stunField,'stun.example.com:3478');
  await user.click(screen.getByRole('button',{name:'了解 STUN 服务器'}));
  expect(await screen.findByRole('dialog',{name:'STUN 服务器说明'})).toBeVisible();
  expect(stun).not.toHaveBeenCalled();
  await user.keyboard('{Escape}');await waitFor(()=>expect(screen.queryByRole('dialog',{name:'STUN 服务器说明'})).toBeNull());
  expect(stun).not.toHaveBeenCalled();
  expect(stunField).toHaveValue('stun.example.com:3478');
  // Explicit submission remains the existing settings operation.
  await act(async()=>commit(stunField));expect(stun).toHaveBeenCalledExactlyOnceWith('stun.example.com:3478');
  rerender(<SettingsView {...base} stunEndpoint="stun.example.com:3478" onUpdateRelayUrl={relay} onUpdateStunEndpoint={stun} onUpdateTurnEndpoint={turn}/>);
  await user.type(screen.getByLabelText('TURN 中继'),'192.0.2.8:3478');
  await user.type(screen.getByLabelText('TURN 用户名'),'fixture-user');
  await user.type(screen.getByLabelText('TURN 密码'),'fixture-secret');
  await user.click(screen.getByRole('button',{name:'了解 TURN 中继'}));
  const details=await screen.findByRole('dialog',{name:'TURN 中继说明'});
  expect(details).not.toHaveTextContent('fixture-user');expect(details).not.toHaveTextContent('fixture-secret');expect(turn).not.toHaveBeenCalled();
  expect(screen.getByLabelText('TURN 密码')).toHaveAttribute('type','password');
  await user.keyboard('{Escape}');await waitFor(()=>expect(screen.queryByRole('dialog',{name:'TURN 中继说明'})).toBeNull());
  expect(turn).not.toHaveBeenCalled();
});
