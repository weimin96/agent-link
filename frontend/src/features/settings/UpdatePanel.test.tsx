import {act,render,screen,fireEvent,waitFor,within} from '@testing-library/react';
import {StrictMode} from 'react';
import {afterEach,describe,it,expect,vi} from 'vitest';
import type {NetworkPolicy} from '../../lib/types';
import type {UpdateProgress} from '../../lib/bridge';
import {UpdatePanel} from './UpdatePanel';
import {UpdateBadge} from './UpdateBadge';
import {useOnlineUpdate,type OnlineUpdate} from './useOnlineUpdate';

function Panel({bridge,busy=false,policy='auto'}:{bridge:Parameters<typeof useOnlineUpdate>[0],busy?:boolean,policy?:NetworkPolicy}) {
  const update=useOnlineUpdate(bridge,policy!=='offline'&&policy!=='relay-only');
  return <><nav><UpdateBadge update={update} installBlocked={busy}/></nav><UpdatePanel update={update} disabled={busy} policy={policy}/></>;
}
const release={status:'available' as const,current_version:'0.1.9',latest_version:'0.2.0',notes:null,token:'exact'};
const nav=()=>within(screen.getByRole('navigation'));
function pending<T>() { let resolve!:(v:T)=>void,reject!:(err:Error)=>void;const promise=new Promise<T>((ok,no)=>{resolve=ok;reject=no;});return {promise,resolve,reject}; }
afterEach(()=>vi.useRealTimers());
describe('online updates',()=>{
  it('checks once at launch/hour incl. StrictMode, coalesces wake and manual requests, stops on unmount',async()=>{
    vi.useFakeTimers();
    const delayed=pending<typeof release>();
    const checkUpdate=vi.fn().mockResolvedValueOnce(release).mockReturnValueOnce(delayed.promise).mockResolvedValue(release);
    const {unmount}=render(<StrictMode><Panel bridge={{checkUpdate}}/></StrictMode>);
    await act(()=>vi.advanceTimersByTimeAsync(1));
    expect(checkUpdate).toHaveBeenCalledTimes(1);
    await act(()=>vi.advanceTimersByTimeAsync(3_600_000));
    expect(checkUpdate).toHaveBeenCalledTimes(2);
    fireEvent.focus(window);fireEvent.click(screen.getByText('检查中…'));
    expect(checkUpdate).toHaveBeenCalledTimes(2);
    await act(async()=>delayed.resolve(release));
    unmount();
    await act(()=>vi.advanceTimersByTimeAsync(7_200_000));
    expect(checkUpdate).toHaveBeenCalledTimes(2);
  });
  it('checks once after a long sleep, stays quiet on a feed failure and retries after one hour',async()=>{
    vi.useFakeTimers();
    const checkUpdate=vi.fn().mockResolvedValueOnce({...release,status:'up_to_date',token:null})
      .mockRejectedValueOnce(Error('temporary outage')).mockResolvedValue(release);
    render(<Panel bridge={{checkUpdate}}/>);
    await act(()=>vi.advanceTimersByTimeAsync(1));
    expect(nav().queryByRole('button')).toBeNull();
    vi.setSystemTime(Date.now()+6*3_600_000);
    await act(async()=>{fireEvent.focus(window);fireEvent.focus(window);});
    expect(checkUpdate).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('alert')).toBeNull();
    await act(()=>vi.advanceTimersByTimeAsync(3_599_999));
    expect(checkUpdate).toHaveBeenCalledTimes(2);
    await act(()=>vi.advanceTimersByTimeAsync(1));
    expect(checkUpdate).toHaveBeenCalledTimes(3);
    expect(nav().getByRole('button',{name:/下载新版本/})).toBeEnabled();
  });
  it('stages once during assistance, no full circle before verified receipt, shares ready/install state',async()=>{
    const staged=pending<void>();let report!: (u:UpdateProgress)=>void;
    const stop=vi.fn(),downloadUpdate=vi.fn(()=>staged.promise),installUpdate=vi.fn(async()=>{});
    const bridge={checkUpdate:vi.fn(async()=>release),downloadUpdate,installUpdate,
      subscribeUpdateProgress:async(cb:typeof report)=>{report=cb;return stop;}};
    const {rerender}=render(<Panel bridge={bridge} busy/>);
    fireEvent.click(await nav().findByRole('button',{name:/下载新版本/}));
    await waitFor(()=>expect(downloadUpdate).toHaveBeenCalledExactlyOnceWith('exact'));
    act(()=>report({received:1024,total:null}));
    expect(nav().getByRole('progressbar')).not.toHaveAttribute('aria-valuenow');
    expect(nav().getByText('下载中',{exact:true})).toBeInTheDocument();
    expect(nav().queryByText('新版本',{exact:true})).toBeNull();
    expect(nav().getByRole('button',{name:/下载中/})).toBeDisabled();
    act(()=>report({received:1024,total:2048}));
    expect(nav().getByRole('progressbar')).toHaveAttribute('aria-valuenow','50');
    act(()=>report({received:2048,total:2048}));
    expect(nav().getByRole('progressbar')).toHaveAttribute('aria-valuenow','99');
    expect(installUpdate).not.toHaveBeenCalled();
    await act(async()=>staged.resolve());
    expect(stop).toHaveBeenCalledOnce();
    expect(nav().getByRole('progressbar')).toHaveAttribute('aria-valuenow','100');
    expect(nav().getByRole('button',{name:/安装并重启/})).toBeDisabled();
    rerender(<Panel bridge={bridge}/>);
    fireEvent.click(screen.getByRole('button',{name:'安装并重启'}));
    await waitFor(()=>expect(installUpdate).toHaveBeenCalledExactlyOnceWith('exact'));
    expect(downloadUpdate).toHaveBeenCalledTimes(1);
  });
  it('skips restricted modes and never notifies when unavailable or up to date',async()=>{
    const bridge={checkUpdate:vi.fn(async()=>({...release,status:'not_configured' as const,token:null}))};
    const {rerender}=render(<Panel bridge={bridge} policy="offline"/>);
    rerender(<Panel bridge={bridge} policy="relay-only"/>);
    expect(bridge.checkUpdate).not.toHaveBeenCalled();
    rerender(<Panel bridge={bridge}/>);
    await screen.findByText(/未配置在线更新/);
    expect(nav().queryByRole('button')).toBeNull();
    expect(screen.queryByText(/上次检查/)).toBeNull();
  });
  it('recovers cleanly from signature failure without completing or starting installation',async()=>{
    const bridge={checkUpdate:vi.fn(async()=>release),downloadUpdate:vi.fn().mockRejectedValueOnce(Error('PermissionDenied: update signature verification failed')).mockResolvedValue(undefined),installUpdate:vi.fn()};
    render(<Panel bridge={bridge}/>);
    fireEvent.click(await nav().findByRole('button',{name:/下载新版本/}));
    expect(await screen.findByRole('alert')).toHaveTextContent('安装包校验未通过');
    expect(nav().queryByRole('progressbar')).toBeNull();
    fireEvent.click(nav().getByRole('button',{name:/重试下载/}));
    await nav().findByRole('button',{name:/安装并重启/});
    expect(bridge.installUpdate).not.toHaveBeenCalled();
  });
});

it('uses concise rail text without changing full accessible update status and actions',()=>{
 const download=vi.fn(async()=>{}),install=vi.fn(async()=>{});
 const baseline:OnlineUpdate={enabled:true,result:release,phase:'idle',error:'',checkedAt:null,progress:null,percent:null,check:vi.fn(async()=>{}),download,install};
 const view=render(<UpdateBadge update={baseline} installBlocked={false}/>);
 const cases=[
  {update:baseline,blocked:false,name:'下载新版本 0.2.0',compact:'新版本',disabled:false},
  {update:{...baseline,phase:'downloading',percent:45},blocked:false,name:'下载中 0.2.0',compact:'下载中',disabled:true},
  {update:{...baseline,phase:'ready',percent:100},blocked:false,name:'安装并重启 0.2.0',compact:'已下载',disabled:false},
  {update:{...baseline,phase:'installing',percent:100},blocked:false,name:'正在安装 0.2.0',compact:'安装中',disabled:true},
  {update:{...baseline,error:'下载失败'},blocked:false,name:'重试下载 0.2.0',compact:'重试',disabled:false},
  {update:{...baseline,phase:'ready',percent:100},blocked:true,name:'协助结束后安装并重启 0.2.0',compact:'已下载',disabled:true},
 ] as const;
 for(const item of cases){
  view.rerender(<UpdateBadge update={item.update} installBlocked={item.blocked}/>);
  const button=screen.getByRole('button',{name:item.name});
  expect(button.querySelector('.desk-update-compact')).toHaveTextContent(item.compact);
  if(item.disabled)expect(button).toBeDisabled();else expect(button).toBeEnabled();
  if(item.update.phase!=='idle')expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow',String(item.update.percent));
 }
 expect(download).not.toHaveBeenCalled();expect(install).not.toHaveBeenCalled();
});

it('places the up-to-date status beside the current version and hides internal channel metadata',async()=>{
 const bridge={checkUpdate:vi.fn(async()=>({...release,status:'up_to_date' as const,channel:'internal-update' as const,token:null}))};
 render(<Panel bridge={bridge}/>);
 const status=await screen.findByText('当前已是最新版本');
 const version=screen.getByText('AgentLink · 0.1.9');
 expect(version.parentElement).toContainElement(status);
 expect(screen.queryByText(/内部更新渠道/)).toBeNull();
 expect(screen.getByText(/上次检查/)).toBeVisible();
 expect(screen.getByRole('button',{name:'检查更新'})).toBeEnabled();
});

it('shows pending release notes and allows reviewing the installed version changelog',async()=>{
  const {version}=await import('../../../package.json');
  const bridge={checkUpdate:vi.fn(async()=>({...release,current_version:version,latest_version:'0.2.4',notes:'### 新增特性\n- 待发布功能'}))};
  render(<Panel bridge={bridge}/>);
  expect(await screen.findByRole('heading',{name:'新增特性'})).toBeVisible();
  expect(screen.getByText('待发布功能')).toBeVisible();
  fireEvent.click(screen.getByRole('button',{name:'更新日志'}));
  const dialog=screen.getByRole('dialog',{name:'AgentLink '+version+' 更新日志'});
  expect(within(dialog).getByRole('heading',{name:'问题修复'})).toBeVisible();
  expect(within(dialog).queryByText('待发布功能')).toBeNull();
});
