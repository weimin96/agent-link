import {act,fireEvent,render,screen,waitFor,within} from '@testing-library/react';
import {describe,expect,it,vi} from 'vitest';
import {PluginCenter} from './PluginCenter';
import {NotificationProvider} from '../../components/NotificationProvider';
import type {LocalPlugin,PluginCenterApi,PluginOperation} from '../../lib/plugins';

const initial:LocalPlugin = {id:'agent-browser',name:'Agent Browser',available_version:'0.45.1',current_version:null,
  enabled:false,capabilities:['浏览器协助'],sources:{github:true,mirror:true},previous_version:null,unavailable_reason:null,progress:null};
function fixture(row:LocalPlugin=initial) {
  let current={...row};
  const change=vi.fn<PluginCenterApi['change']>(async(_id,operation:PluginOperation) => {
    switch(operation){
      case 'install': current={...current,current_version:current.available_version,enabled:false}; break;
      case 'enable': current={...current,enabled:true}; break;
      case 'disable': current={...current,enabled:false}; break;
      case 'recover': current={...current,management_blocked:false}; break;
      case 'uninstall': current={...current,current_version:null}; break;
    }
    return current;
  });
  const list=vi.fn(async()=>[current]);
  const cancel=vi.fn<PluginCenterApi['cancel']>(async()=>{});
  return {change,list,cancel};
}
describe('target-local plugin center',()=>{
  it('requires explicit acknowledgement for an unsigned Windows package and leaves remote driver disabled',async()=>{
    const api=fixture({...initial,sources:{github:true,mirror:false},unsigned_package_confirmation:true,
      enable_unavailable_reason:'无 Authenticode；远程运行待验收',remote_access:{builtin:true,status:'limited',operations:['静态网页读取']}});
    render(<PluginCenter api={api} networkAllowed/>);
    fireEvent.click(await screen.findByRole('button',{name:'安装'}));
    expect(api.change).not.toHaveBeenCalled();
    expect(screen.getByRole('group',{name:'未签名插件确认'})).toHaveTextContent('不打开浏览器');
    fireEvent.click(screen.getByRole('button',{name:'取消安装确认'}));
    expect(api.change).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button',{name:'安装'}));
    fireEvent.click(screen.getByRole('button',{name:'确认并检查版本'}));
    await waitFor(()=>expect(api.change).toHaveBeenCalledWith('agent-browser','install','auto',true));
    expect(await screen.findByRole('switch')).toBeDisabled();
  });
  it('uses automatic download selection, applies native receipts, and never installs or enables on mount',async()=>{
    const api=fixture();
    render(<PluginCenter api={api} networkAllowed/>);
    const card=await screen.findByRole('article',{name:'Agent Browser'});
    expect(card).toHaveAttribute('data-variant','plain');
    const row=within(card);
    expect(api.change).not.toHaveBeenCalled();
    expect(row.queryByRole('combobox')).toBeNull();
    const install=row.getByRole('button',{name:'安装'});expect(install).toHaveAttribute('data-size','sm');expect(install).toHaveAttribute('data-variant','primary');
    fireEvent.click(install);
    expect(await row.findByText('已停用')).toBeVisible();
    expect(api.change).toHaveBeenCalledWith('agent-browser','install','auto');
    fireEvent.click(row.getByRole('switch'));
    await row.findByText('已启用');
    expect(api.change).toHaveBeenCalledWith('agent-browser','enable',null);
    expect(row.queryByRole('button',{name:'卸载'})).not.toBeInTheDocument();
    fireEvent.click(row.getByRole('switch'));
    fireEvent.click(await row.findByRole('button',{name:'卸载'}));
    expect(api.change).not.toHaveBeenCalledWith('agent-browser','uninstall',null);
    fireEvent.click(row.getByRole('button',{name:'确认卸载'}));
    expect(await row.findByText('未安装')).toBeVisible();
  });
  it('blocks unavailable packages and offline downloads, but permits local disable',async()=>{
    const unavailable=fixture({...initial,id:'cua-driver',name:'Cua Driver',available_version:null,
      sources:{github:false,mirror:false},unavailable_reason:'当前平台尚未验证'});
    const {rerender}=render(<PluginCenter api={unavailable} networkAllowed/>);
    expect(await screen.findByText('当前平台尚未验证')).toBeVisible();
    expect(screen.queryByRole('button',{name:'安装'})).not.toBeInTheDocument();
    const supported=fixture();
    rerender(<PluginCenter api={supported} networkAllowed={false}/>);
    expect(await screen.findByRole('button',{name:'安装'})).toBeDisabled();
    expect(supported.change).not.toHaveBeenCalled();
    const active=fixture({...initial,current_version:'0.45.1',enabled:true});
    rerender(<PluginCenter api={active} networkAllowed={false}/>);
    expect(await screen.findByRole('switch')).toBeEnabled();
  });
  it('keeps cancellation distinct from completion and surfaces update errors',async()=>{
    const api=fixture({...initial,progress:{phase:'downloading',source:'github',received:1200,total:2400}});
    api.cancel.mockRejectedValueOnce(new Error('主进程无响应'));
    render(<PluginCenter api={api} networkAllowed/>);
    fireEvent.click(await screen.findByRole('button',{name:'取消下载'}));
    await waitFor(()=>expect(api.cancel).toHaveBeenCalledWith('agent-browser'));
    expect(await screen.findByRole('alert')).toHaveTextContent('插件操作未完成');
    expect(screen.queryByText(/主进程无响应/)).not.toBeInTheDocument();
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','1200');
    expect(screen.getByText('1.2 KiB / 2.3 KiB')).toBeVisible();
    expect(screen.getByText(/国内镜像|GitHub/)).toBeVisible();
    expect(screen.queryByText('已安装')).not.toBeInTheDocument();
  });
  it('displays indeterminate progress rather than a fake percentage for unknown byte totals',async()=>{
    const api=fixture({...initial,progress:{phase:'downloading',source:'mirror',received:1024,total:null}});
    render(<PluginCenter api={api} networkAllowed/>);
    const bar=await screen.findByRole('progressbar',{name:'Agent Browser 下载进度'});
    expect(bar).not.toHaveAttribute('aria-valuenow');
    expect(screen.getByText('1.0 KiB')).toBeVisible();
    expect(screen.getByText(/国内镜像/)).toBeVisible();
  });
  it('uses automatic update source or explicit local rollback without silently enabling or advancing versions on error',async()=>{
    const api=fixture({...initial,current_version:'0.44.0',previous_version:'0.43.0',sources:{github:true,mirror:false}});
    api.change.mockRejectedValueOnce(new Error('安装包校验失败')).mockResolvedValueOnce({...initial,current_version:'0.43.0'});
    render(<PluginCenter api={api} networkAllowed/>);
    const row=within(await screen.findByRole('article',{name:'Agent Browser'}));
    expect(row.queryByRole('combobox')).toBeNull();
    fireEvent.click(row.getByRole('button',{name:'更新'}));
    expect(await within(await screen.findByRole('complementary',{name:'通知'})).findByRole('alert')).toHaveTextContent('安装包校验未通过');
    expect(row.getByText('已装版本 0.44.0')).toBeVisible();
    expect(api.change).toHaveBeenCalledWith('agent-browser','update','auto');
    await waitFor(()=>expect(row.getByRole('button',{name:'回退至 0.43.0'})).toBeEnabled());
    fireEvent.click(row.getByRole('button',{name:'回退至 0.43.0'}));
    await waitFor(()=>expect(api.change).toHaveBeenCalledWith('agent-browser','rollback',null));
    expect(api.change).not.toHaveBeenCalledWith('agent-browser','enable',null);
  });
  it('shows a locally installed Cua with the native permission gate still closed',async()=>{
    const api=fixture({...initial,id:'cua-driver',name:'Cua Driver',current_version:'0.87.0',
      available_version:'0.87.0',sources:{github:true,mirror:false},
      enable_unavailable_reason:'待原生宿主授权验收'});
    render(<PluginCenter api={api} networkAllowed/>);
    expect(await screen.findByText('待原生宿主授权验收')).toBeVisible();
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(screen.getByRole('button',{name:'卸载'})).toBeEnabled();
    expect(api.change).not.toHaveBeenCalled();
  });

  it('checks installed Cua host attribution explicitly without enabling or requesting screen capture',async()=>{
    const base=fixture({...initial,id:'cua-driver',name:'Cua Driver',available_version:'0.87.0',
      current_version:'0.87.0',enable_unavailable_reason:'远程控制待验收',sources:{github:true,mirror:false}});
    const preflight=vi.fn<NonNullable<PluginCenterApi['preflight']>>(async()=>({status:'host_matched',reason:'宿主匹配；未授权控制',host_verified:true,accessibility:false,screen_recording:null,capture_verified:false}));
    render(<PluginCenter api={{...base,preflight}} networkAllowed={false}/>);
    expect(preflight).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByRole('button',{name:'检查宿主权限'}));
    expect(await screen.findByText('宿主匹配；未授权控制')).toBeVisible();
    expect(screen.getByText(/辅助功能：未授权/)).toBeVisible();
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(base.change).not.toHaveBeenCalled();
  });

  it('keeps the local switch independent from remote capability receipts and omits detailed remote metadata',async()=>{
    const base={...initial,current_version:'0.45.1',enabled:true};
    const {rerender}=render(<PluginCenter api={fixture(base)} networkAllowed/>);
    expect(await screen.findByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.queryByText(/远程能力：/)).toBeNull();
    expect(screen.queryByRole('button',{name:'更多操作'})).toBeNull();
    rerender(<PluginCenter api={fixture({...base,remote_access:{status:'blocked',reason:'待验证进程隔离'}})} networkAllowed/>);
    expect(await screen.findByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.queryByText('待验证进程隔离')).toBeNull();
    const api=fixture({...base,enabled:false,remote_access:{status:'available'}});
    rerender(<PluginCenter api={api} networkAllowed/>);
    expect(await screen.findByRole('switch')).toHaveAttribute('aria-checked','false');
    expect(api.change).not.toHaveBeenCalled();
  });
  it('loads window metadata only after local action and confirms only an opaque native candidate',async()=>{
    const base=fixture({...initial,id:'cua-driver',name:'Cua Driver',current_version:'0.87.0',enabled:true,computer_scope:{selection_supported:true}});
    const computerCandidates=vi.fn(async()=>({candidates:[{candidate_id:'opaque-fixture',scope_label:'测试窗口',expires_at_ms:Date.now()+60_000}]}));
    const computerSelect=vi.fn(async()=>{
      const row=(await base.list())[0]!;
      base.list.mockResolvedValue([{...row,computer_scope:{selection_supported:true,scope_label:'测试窗口'}}]);
      return {scope_label:'测试窗口',selected:true};
    });
    const computerClear=vi.fn(async()=>{});
    render(<PluginCenter api={{...base,computerCandidates,computerSelect,computerClear}} networkAllowed={false}/>);
    const toggle=await screen.findByRole('switch');
    expect(screen.queryByRole('region',{name:'电脑操作窗口范围'})).toBeNull();
    expect(computerCandidates).not.toHaveBeenCalled();
    fireEvent.click(toggle);
    expect(await screen.findByRole('radio',{name:'测试窗口'})).toBeVisible();
    expect(computerSelect).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('radio',{name:'测试窗口'}));
    fireEvent.click(screen.getByRole('button',{name:'确认本机窗口'}));
    await waitFor(()=>expect(computerSelect).toHaveBeenCalledWith('opaque-fixture'));
    expect(await screen.findByText('已选定窗口，本次已批准协助内免逐次确认。')).toBeVisible();
  });
  it('enables the managed browser only after a local origin selection and verified receipt',async()=>{
    const base=fixture({...initial,current_version:'0.45.1',browser_scope:{selection_supported:true,selected:false}});
    const browserSelect=vi.fn(async(url:string)=>{
      const row=(await base.list())[0]!;
      base.list.mockResolvedValue([{...row,browser_scope:{selection_supported:true,selected:true}}]);
      return {selected:true,url};
    });
    render(<PluginCenter api={{...base,browserSelect}} networkAllowed/>);
    const toggle=await screen.findByRole('switch');
    fireEvent.click(toggle);
    expect(await screen.findByRole('form',{name:'本机网页范围'})).toBeVisible();
    expect(base.change).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button',{name:'取消'}));
    expect(base.change).not.toHaveBeenCalled();
    fireEvent.click(toggle);
    fireEvent.change(screen.getByLabelText('网页地址'),{target:{value:'https://example.test/page'}});
    fireEvent.click(screen.getByRole('button',{name:'开启并确认'}));
    await waitFor(()=>expect(browserSelect).toHaveBeenCalledWith('https://example.test/page'));
    expect(base.change).toHaveBeenCalledWith('agent-browser','enable',null);
    expect(await screen.findByText('已启用 · 已选网页')).toBeVisible();
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.queryByRole('form',{name:'本机网页范围'})).toBeNull();
  });
  it('does not claim a browser scope if the native selection fails',async()=>{
    const base=fixture({...initial,current_version:'0.45.1',browser_scope:{selection_supported:true,selected:false}});
    const browserSelect=vi.fn(async()=>{throw new Error('验证失败');});
    render(<PluginCenter api={{...base,browserSelect}} networkAllowed/>);
    fireEvent.click(await screen.findByRole('switch'));
    fireEvent.change(screen.getByLabelText('网页地址'),{target:{value:'https://example.test'}});
    fireEvent.click(screen.getByRole('button',{name:'开启并确认'}));
    await waitFor(()=>expect(browserSelect).toHaveBeenCalledWith('https://example.test/'));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.queryByText('已启用 · 已选网页')).toBeNull();
    expect(screen.getByRole('form',{name:'本机网页范围'})).toBeVisible();
  });
  it('retains the cleanup block after restarting the local catalog',async()=>{
    const api=fixture({...initial,id:'cua-driver',name:'Cua Driver',current_version:'0.87.0',
      available_version:'0.87.0',management_blocked:true,enable_unavailable_reason:'待验收',sources:{github:true,mirror:false}});
    render(<PluginCenter api={api} networkAllowed/>);
    expect(await screen.findByText('检查清理待核实')).toBeVisible();
    expect(screen.queryByRole('button',{name:'卸载'})).toBeNull();
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(api.change).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button',{name:'核实并恢复'}));
    await waitFor(()=>expect(api.change).toHaveBeenCalledWith('cua-driver','recover',null));
    await waitFor(()=>expect(screen.getByRole('button',{name:'卸载'})).toBeEnabled());
    expect(screen.queryByRole('button',{name:'核实并恢复'})).not.toBeInTheDocument();
  });

  it('shows builtin browser access without claiming the optional driver is installed or enabled',async()=>{
    const api=fixture({...initial,current_version:null,enabled:false,available_version:null,sources:{github:false,mirror:false},
      remote_access:{builtin:true,status:'limited',reason:'内置 HTTPS 静态读取',operations:['网页读取']}});
    const {rerender}=render(<PluginCenter api={api} networkAllowed/>);
    expect(await screen.findByText('未安装')).toBeVisible();
    expect(screen.queryByText('内置网页读取')).toBeNull();
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','false');
    expect(screen.queryByText('支持范围：网页读取')).toBeNull();
    expect(screen.queryByRole('button',{name:'安装'})).not.toBeInTheDocument();
    expect(api.change).not.toHaveBeenCalled();
    rerender(<PluginCenter api={api} networkAllowed={false}/>);
    expect(screen.queryByText('当前网络策略禁止远程插件操作。')).toBeNull();
  });
  it('allows the native Windows window picker without an external Cua Driver, but keeps approval separate',async()=>{
    const base=fixture({...initial,id:'cua-driver',name:'电脑操作（Windows 原生）',current_version:null,available_version:null,enabled:false,sources:{github:false,mirror:false},
      computer_scope:{selection_supported:true,scope_label:null,reason:'原生窗口'},remote_access:{builtin:true,status:'blocked',reason:'先选窗'}});
    const computerCandidates=vi.fn(async()=>({candidates:[]}));
    const api={...base,computerCandidates,computerSelect:vi.fn(async()=>({scope_label:'',selected:false})),computerClear:vi.fn(async()=>{})};
    render(<PluginCenter api={api} networkAllowed/>);
    expect(await screen.findByText('内置 · 待选窗口')).toBeVisible();
    expect(screen.getByRole('switch')).toBeEnabled();
    expect(screen.queryByRole('button',{name:'安装'})).not.toBeInTheDocument();
    expect(computerCandidates).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('switch'));
    await waitFor(()=>expect(computerCandidates).toHaveBeenCalledTimes(1));
  });

  it('does not offer an enterprise-blocked remote capability merely because downloads are allowed',async()=>{
    const api=fixture({...initial,remote_access:{builtin:true,status:'limited',reason:'内置网页读取'}});
    render(<PluginCenter api={api} networkAllowed remoteAllowed={false}/>);
    expect(await screen.findByRole('button',{name:'安装'})).toBeEnabled();
    expect(screen.queryByText('当前网络策略禁止远程插件操作。')).toBeNull();
  });

});

it('retains confirmed plugin mutations when old catalog reads resolve, and bounds refresh after repeated actions',async()=>{
 const {act}=await import('@testing-library/react');
 vi.useFakeTimers();
 try{
 const api=fixture();
 render(<PluginCenter api={api} networkAllowed/>);await act(async()=>{});
 let before!:(rows:LocalPlugin[])=>void,during!:(rows:LocalPlugin[])=>void;
 api.list.mockReturnValueOnce(new Promise(r=>{before=r;}));
 await act(()=>vi.advanceTimersByTimeAsync(4000));expect(api.list).toHaveBeenCalledTimes(2);
 api.list.mockReturnValueOnce(new Promise(r=>{during=r;}));
 const realChange=api.change.getMockImplementation()!;
 let finish!:()=>void;
 api.change.mockImplementationOnce(async(...args)=>{
   await new Promise<void>(r=>{finish=r;});return realChange(...args);
 });
 fireEvent.click(screen.getByRole('button',{name:'安装'}));
 await act(async()=>{});expect(api.list).toHaveBeenCalledTimes(3);
 await act(async()=>finish());expect(screen.getByText('已停用')).toBeVisible();
 expect(api.list.mock.calls.length).toBeLessThanOrEqual(3);
 await act(async()=>during([initial]));
 await act(async()=>before([initial]));
 expect(screen.getByText('已停用')).toBeVisible();expect(screen.queryByRole('button',{name:'安装'})).toBeNull();
 }finally{vi.useRealTimers();}
});

it('exposes actionable plugin management directly without a source selector or hidden metadata',async()=>{
  const api=fixture({...initial,current_version:'0.44.0',previous_version:'0.43.0',remote_access:{status:'limited',operations:['自检']}});
  render(<PluginCenter api={api} networkAllowed/>);
  const row=within(await screen.findByRole('article',{name:'Agent Browser'}));
  expect(row.getByText('已停用')).toBeVisible();
  expect(row.getByText('已装版本 0.44.0')).toBeVisible();
  expect(row.getByRole('switch')).toHaveAttribute('aria-checked','false');
  expect(row.getByRole('button',{name:'更新'})).toBeVisible();
  expect(row.queryByRole('combobox')).toBeNull();
  expect(row.queryByRole('button',{name:'更多操作'})).toBeNull();
  expect(row.getByRole('button',{name:'卸载'})).toBeVisible();
  expect(row.getByRole('button',{name:'回退至 0.43.0'})).toBeVisible();
  expect(api.change).not.toHaveBeenCalled();
});
it('keeps interrupted cleanup actionable without opening management details',async()=>{
  const api=fixture({...initial,current_version:'0.45.1',cleanup_pending:true});
  render(<PluginCenter api={api} networkAllowed/>);
  const row=within(await screen.findByRole('article',{name:'Agent Browser'}));
  expect(row.getByText('卸载待重试')).toBeVisible();
  expect(row.getByRole('button',{name:'重试卸载'})).toBeEnabled();
  fireEvent.click(row.getByRole('button',{name:'重试卸载'}));
  expect(api.change).not.toHaveBeenCalled();
  fireEvent.click(row.getByRole('button',{name:'确认卸载'}));
  await waitFor(()=>expect(api.change).toHaveBeenCalledWith('agent-browser','uninstall',null));
});

it('labels retained install metadata as unverified when catalog refresh fails',async()=>{
  const {act}=await import('@testing-library/react');
  vi.useFakeTimers();
  try{
    const api=fixture({...initial,current_version:'0.45.1',enabled:true,remote_access:{status:'available'}});
    render(<PluginCenter api={api} networkAllowed/>);
    await act(async()=>{});
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.getByRole('switch')).toHaveAttribute('data-unverified','false');
    api.list.mockRejectedValueOnce(new Error('合成读取失败'));
    await act(()=>vi.advanceTimersByTimeAsync(4000));
    expect(screen.getByText('状态待核实')).toBeVisible();
    expect(screen.getByRole('switch')).toHaveAttribute('data-unverified','true');
    expect(screen.getByText('已装版本 0.45.1')).toBeVisible();
    expect(screen.getByRole('switch')).toBeEnabled();
    fireEvent.click(screen.getByRole('button',{name:'重新读取'}));
    await act(async()=>{});
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.getByRole('switch')).toHaveAttribute('data-unverified','false');
  }finally{vi.useRealTimers();}
});


it('does not activate a switch until a healthy matching native receipt or fresh native catalog confirms it',async()=>{
  const {act}=await import('@testing-library/react');
  vi.useFakeTimers();
  try{
    const disabled={...initial,current_version:'0.45.1',enabled:false};
    const active={...disabled,enabled:true};
    const api=fixture(disabled);
    render(<PluginCenter api={api} networkAllowed/>);
    await act(async()=>{});
    const toggle=()=>screen.getByRole('switch');
    let finish!:(row:LocalPlugin)=>void;
    api.change.mockReturnValueOnce(new Promise(r=>finish=r));
    fireEvent.click(toggle());
    await act(async()=>{});
    expect(toggle()).toHaveAttribute('aria-checked','false');
    expect(toggle()).toBeDisabled();
    expect(toggle()).toHaveAttribute('aria-busy','true');
    expect(api.change).toHaveBeenCalledExactlyOnceWith('agent-browser','enable',null);
    await act(async()=>finish(disabled)); // malformed success receipt
    expect(screen.getByText('开启状态未确认')).toBeVisible();
    expect(toggle()).toHaveAttribute('aria-checked','false');
    api.change.mockRejectedValueOnce(Error('合成开启失败'));
    api.list.mockRejectedValue(Error('合成读取失败'));
    fireEvent.click(toggle());
    await act(async()=>{});
    expect(screen.getAllByText('插件操作未完成').length).toBeGreaterThan(0);
    expect(screen.queryByText(/合成开启失败/)).not.toBeInTheDocument();
    expect(toggle()).toBeDisabled();
    expect(toggle()).toHaveAttribute('data-unverified','true');
    api.list.mockResolvedValue([active]);
    fireEvent.click(screen.getByRole('button',{name:'重新读取'}));
    await act(async()=>{});
    expect(toggle()).toHaveAttribute('aria-checked','true');
    expect(toggle()).toHaveAttribute('data-unverified','false');
    expect(toggle()).toBeEnabled();
  }finally{vi.useRealTimers();}
});

it('distinguishes builtin webpage reading from the installed optional extension, and never offers global Cua enable',async()=>{
  const browser={...initial,current_version:'0.45.1',enabled:false,remote_access:{builtin:true,status:'limited' as const}};
  const cua={...initial,id:'cua-driver' as const,name:'Cua Driver',current_version:'0.87.0',enabled:false,remote_access:{builtin:true,status:'limited' as const},computer_scope:{selection_supported:true,scope_label:'测试窗口'},
    enable_unavailable_reason:'电脑操作采用本机一次性窗口选择'};
  const api=fixture(browser);
  api.list.mockResolvedValue([browser,cua]);
  render(<PluginCenter api={api} networkAllowed/>);
  const browserRow=within(await screen.findByRole('article',{name:'Agent Browser'}));
  expect(browserRow.getByText('已停用')).toBeVisible();
  expect(browserRow.queryByText('内置网页读取')).toBeNull();
  expect(browserRow.getByRole('switch')).toHaveAttribute('aria-checked','false');
  const cuaRow=within(screen.getByRole('article',{name:'Cua Driver'}));
  expect(cuaRow.getByText('已选择窗口')).toBeVisible();
  // A scope label is evidence only of the selected window, not a global
  // extension enable. Without native selection APIs it cannot be toggled.
  expect(cuaRow.getByRole('switch')).toHaveAttribute('aria-checked','true');
  expect(cuaRow.getByRole('switch')).toBeDisabled();
  fireEvent.click(cuaRow.getByRole('switch'));
  expect(api.change).not.toHaveBeenCalled();
});


it('keeps a confirmed switch state when an old polling response arrives during and after the change',async()=>{
  const {act}=await import('@testing-library/react');
  vi.useFakeTimers();
  try{
    const off={...initial,current_version:'0.45.1',enabled:false};
    const api=fixture(off);
    render(<PluginCenter api={api} networkAllowed/>);
    await act(async()=>{});
    let old!:(rows:LocalPlugin[])=>void,intermediate!:(rows:LocalPlugin[])=>void;
    api.list.mockReturnValueOnce(new Promise(resolve=>old=resolve));
    await act(()=>vi.advanceTimersByTimeAsync(4000));
    api.list.mockReturnValueOnce(new Promise(resolve=>intermediate=resolve));
    const native=api.change.getMockImplementation()!;
    let finish!:()=>void;
    api.change.mockImplementationOnce(async(...args)=>{
      await new Promise<void>(resolve=>finish=resolve);
      return native(...args);
    });
    fireEvent.click(screen.getByRole('switch'));
    await act(async()=>{});
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','false');
    await act(async()=>finish());
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    await act(async()=>old([off]));
    await act(async()=>intermediate([off]));
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.getByRole('switch')).toBeEnabled();
    api.change.mockRejectedValueOnce(Error('合成停止未确认'));
    fireEvent.click(screen.getByRole('switch'));
    await act(async()=>{});
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked','true');
    expect(screen.getByText('插件操作未完成')).toBeVisible();
    expect(screen.queryByText(/合成停止未确认/)).not.toBeInTheDocument();
    expect(api.change).toHaveBeenLastCalledWith('agent-browser','disable',null);
  }finally{vi.useRealTimers();}
});


it('opens an explicit Cua window chooser from the switch, and toggles only verified selection and clear receipts',async()=>{
  const initialCua:LocalPlugin={...initial,id:'cua-driver',name:'Cua Driver',current_version:'0.87.0',available_version:'0.87.0',
    computer_scope:{selection_supported:true},enable_unavailable_reason:'电脑操作采用本机一次性窗口选择'};
  let current=initialCua;
  const base=fixture(initialCua);
  base.list.mockImplementation(async()=>[current]);
  const computerCandidates=vi.fn(async()=>({candidates:[{candidate_id:'fixture-opaque-window',scope_label:'测试窗口',expires_at_ms:Date.now()+60_000}]}));
  const computerSelect=vi.fn(async()=>{current={...current,computer_scope:{selection_supported:true,scope_label:'测试窗口'}};return {scope_label:'测试窗口',selected:true};});
  let finishClear!:()=>void;
  const computerClear=vi.fn(async()=>{await new Promise<void>(resolve=>finishClear=resolve);current=initialCua;});
  const api={...base,computerCandidates,computerSelect,computerClear};
  render(<PluginCenter api={api} networkAllowed/>);
  const toggle=await screen.findByRole('switch',{name:'Cua Driver 窗口范围'});
  expect(toggle).toBeEnabled();
  expect(toggle).toHaveAttribute('aria-checked','false');
  expect(computerCandidates).not.toHaveBeenCalled();
  fireEvent.click(toggle);
  await screen.findByRole('radio',{name:'测试窗口'});
  expect(toggle).toHaveAttribute('aria-checked','false');
  expect(computerSelect).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button',{name:/^取消$/}));
  expect(toggle).toHaveAttribute('aria-checked','false');
  expect(computerSelect).not.toHaveBeenCalled();
  fireEvent.click(toggle);
  await screen.findByRole('radio',{name:'测试窗口'});
  fireEvent.click(screen.getByRole('radio',{name:'测试窗口'}));
  fireEvent.click(screen.getByRole('button',{name:'确认本机窗口'}));
  await waitFor(()=>expect(toggle).toHaveAttribute('aria-checked','true'));
  expect(computerSelect).toHaveBeenCalledExactlyOnceWith('fixture-opaque-window');
  expect(base.change).not.toHaveBeenCalled();
  // The confirmed picker closes and the switch remains the only scope control.
  expect(screen.queryByRole('region',{name:'电脑操作窗口范围'})).toBeNull();
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute('aria-checked','true');
  expect(toggle).toBeDisabled();
  expect(toggle).toHaveAttribute('aria-busy','true');
  finishClear();
  await waitFor(()=>expect(toggle).toHaveAttribute('aria-checked','false'));
  expect(computerClear).toHaveBeenCalledTimes(1);
  expect(base.change).not.toHaveBeenCalled();
});

it('retains the Cua switch confirmed selection when clear receipt remains unknown, and never enables on rejected selection',async()=>{
  const {act}=await import('@testing-library/react');
  vi.useFakeTimers();
  try{
    const fresh:LocalPlugin={...initial,id:'cua-driver',name:'Cua Driver',current_version:'0.87.0',available_version:'0.87.0',
      computer_scope:{selection_supported:true,scope_label:null},enable_unavailable_reason:'电脑操作采用本机一次性窗口选择'};
    let current=fresh;
    const base=fixture(fresh);
    base.list.mockImplementation(async()=>[current]);
    const computerCandidates=vi.fn(async()=>({candidates:[{candidate_id:'fixture-opaque-window',scope_label:'测试窗口',expires_at_ms:Date.now()+60_000}]}));
    const computerSelect=vi.fn(async()=>({scope_label:'测试窗口',selected:true})); // success reply with missing backing catalog selection
    const computerClear=vi.fn(async()=>{}); // no visible state transition
    render(<PluginCenter api={{...base,computerCandidates,computerSelect,computerClear}} networkAllowed/>);
    await act(async()=>{});
    const toggle=screen.getByRole('switch');
    fireEvent.click(toggle);await act(async()=>{});
    fireEvent.click(screen.getByRole('radio',{name:'测试窗口'}));
    fireEvent.click(screen.getByRole('button',{name:'确认本机窗口'}));await act(async()=>{});
    expect(toggle).toHaveAttribute('aria-checked','false');
    expect(screen.getByText(/窗口选择回执未核实/)).toBeVisible();
    current={...fresh,computer_scope:{selection_supported:true,scope_label:'测试窗口'}};
    fireEvent.click(screen.getByRole('button',{name:'刷新插件'}));await act(async()=>{});
    expect(toggle).toHaveAttribute('aria-checked','true');
    fireEvent.click(toggle);await act(async()=>{});
    expect(toggle).toHaveAttribute('aria-checked','true');
    expect(screen.getByText(/窗口清除回执未核实/)).toBeVisible();
    expect(base.change).not.toHaveBeenCalled();
  }finally{vi.useRealTimers();}
});


it('routes transient plugin results into a single dismissible notification stack, without raw errors or duplicate inline notices',async()=>{
  const api=fixture({...initial,current_version:'0.45.1',enabled:false});
  api.change.mockRejectedValueOnce(new Error('https://example.invalid/private?token=synthetic-secret'));
  render(<NotificationProvider><PluginCenter api={api} networkAllowed/></NotificationProvider>);
  const row=within(await screen.findByRole('article',{name:'Agent Browser'}));
  fireEvent.click(row.getByRole('switch'));
  const stack=within(await screen.findByRole('complementary',{name:'通知'}));
  expect(stack.getByRole('alert')).toHaveTextContent('插件操作未完成');
  expect(row.queryByRole('alert')).toBeNull();
  expect(screen.queryByText(/synthetic-secret/)).toBeNull();
  const close=stack.getByRole('button',{name:/关闭提示：插件操作未完成/});
  fireEvent.click(close);
  expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
  await waitFor(()=>expect(row.getByRole('switch')).toBeEnabled());
  fireEvent.click(row.getByRole('switch'));
  await waitFor(()=>expect(row.getByRole('switch')).toHaveAttribute('aria-checked','true'));
  expect(await screen.findByText('Agent Browser：扩展已启用')).toBeVisible();
  expect(row.queryByText('Agent Browser：扩展已启用')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'关闭提示：Agent Browser：扩展已启用'}));
  expect(row.getByRole('switch')).toHaveAttribute('aria-checked','true');
  expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
});

it('keeps catalog failure actionable after toast dismissal and deduplicates repeated failing reads',async()=>{
  const {act}=await import('@testing-library/react');
  vi.useFakeTimers();
  try{
    const api=fixture({...initial,current_version:'0.45.1',enabled:false});
    render(<NotificationProvider><PluginCenter api={api} networkAllowed/></NotificationProvider>);
    await act(async()=>{});
    api.list.mockRejectedValue(new Error('secret-path=fixture-private'));
    await act(()=>vi.advanceTimersByTimeAsync(4000));
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(screen.getByText('本机插件状态待核实')).toBeVisible();
    expect(screen.queryByText(/fixture-private/)).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'关闭提示：插件操作未完成'}));
    expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'重新读取'}));await act(async()=>{});
    expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
    expect(screen.getByRole('switch')).toBeDisabled();
    expect(screen.getByRole('button',{name:'重新读取'})).toBeEnabled();
  }finally{vi.useRealTimers();}
});

it('never reads starting-page data or displays a browser scope form after removing that panel',async()=>{
  const api={...fixture({...initial,remote_access:{builtin:true,status:'limited'}}),
    browserSelection:vi.fn().mockRejectedValue(new Error('synthetic private browser URL')),
    browserSelect:vi.fn(),browserClear:vi.fn()};
  render(<NotificationProvider><PluginCenter api={api} networkAllowed/></NotificationProvider>);
  await screen.findByRole('article',{name:'Agent Browser'});
  expect(api.browserSelection).not.toHaveBeenCalled();
  expect(api.browserSelect).not.toHaveBeenCalled();
  expect(api.browserClear).not.toHaveBeenCalled();
  expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
  expect(screen.queryByRole('region',{name:'本机浏览器网页范围'})).toBeNull();
  expect(screen.queryByRole('button',{name:'更多操作'})).toBeNull();
});
it('shows short descriptions and direct management without an expandable details or browser startup form',async()=>{
  const api=fixture({...initial,current_version:'0.44.0',previous_version:'0.43.0',license:'Apache-2.0',remote_access:{status:'limited',reason:'长篇详情',operations:['检查']}});
  render(<PluginCenter api={api} networkAllowed/>);
  const row=within(await screen.findByRole('article',{name:'Agent Browser'}));
  expect(row.getByText('网页读取、搜索及受管浏览器操作。')).toBeVisible();
  expect(row.queryByRole('button',{name:'更多操作'})).toBeNull();
  expect(row.queryByRole('combobox')).toBeNull();
  expect(row.queryByText(/许可证/)).toBeNull();
  expect(row.queryByText('长篇详情')).toBeNull();
  expect(row.getByRole('button',{name:'卸载'})).toBeVisible();
  expect(row.getByRole('button',{name:'回退至 0.43.0'})).toBeVisible();
  expect(api.change).not.toHaveBeenCalled();
});

it('does not poll a hidden plugin catalog, refreshes immediately on wake and leaves plugin actions untouched',async()=>{
  vi.useFakeTimers();
  let shown=false;
  const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
  const api=fixture(),view=render(<PluginCenter api={api} networkAllowed/>);
  try{
    await act(async()=>vi.advanceTimersByTimeAsync(30000));expect(api.list).not.toHaveBeenCalled();
    await act(async()=>{shown=true;document.dispatchEvent(new Event('visibilitychange'));await Promise.resolve();});
    expect(api.list).toHaveBeenCalledTimes(1);
    act(()=>{shown=false;document.dispatchEvent(new Event('visibilitychange'));});
    await act(async()=>vi.advanceTimersByTimeAsync(30000));expect(api.list).toHaveBeenCalledTimes(1);
    await act(async()=>{shown=true;window.dispatchEvent(new Event('pageshow'));await Promise.resolve();});
    expect(api.list).toHaveBeenCalledTimes(2);expect(api.change).not.toHaveBeenCalled();
  }finally{view.unmount();visibility.mockRestore();vi.useRealTimers();}
});
