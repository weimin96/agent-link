import {act,fireEvent,render,screen} from '@testing-library/react';
import {afterEach,describe,expect,it,vi} from 'vitest';
import type {SharedCliApi} from '../../lib/types';
import {HostAssistanceCode} from './SavedAssistance';
import {formatDeviceInvite} from '../../lib/deviceInvite';

const idle={device_id:'local-fixture',listening:false};
const listening={...idle,listening:true};
function deferred<T>(){
  let resolve!:(value:T)=>void;
  const promise=new Promise<T>(done=>{resolve=done;});
  return {promise,resolve};
}
afterEach(()=>vi.useRealTimers());

describe('long-term assistance authoritative status',()=>{
  it('ignores a status query that was started before a successful start or stop',async()=>{
    vi.useFakeTimers();
    const old=deferred<typeof idle>();
    let state=idle;
    let polls=0;
    const hostCode=vi.fn(async(action:string)=>{
      if(action==='status'){polls++;return polls===2?old.promise:state;}
      state=action==='listen'?listening:idle;return state;
    });
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    await act(async()=>{});
    expect(screen.getByText('已关闭')).toBeVisible();
    await act(async()=>{vi.advanceTimersByTime(2500);});
    expect(polls).toBe(2);
    fireEvent.click(screen.getByRole('button',{name:'启用长期码'}));
    await act(async()=>{});
    expect(screen.getByRole('button',{name:'关闭长期码'})).toBeVisible();
    await act(async()=>{old.resolve(idle);});
    expect(screen.getByRole('button',{name:'关闭长期码'})).toBeVisible();
    expect(polls).toBeGreaterThan(2);
    fireEvent.click(screen.getByRole('button',{name:'关闭长期码'}));
    await act(async()=>{});
    expect(screen.getByRole('button',{name:'启用长期码'})).toBeVisible();
  });
  it('distinguishes an unconfigured code from a saved but disabled code',async()=>{
    const deviceId='11111111-2222-4333-8444-555555555555';
    const code='DB2-OfficeWin_0023';let configured=false;let enabled=false;
    const hostCode=vi.fn(async(action:string)=>{
      if(action==='listen'){configured=true;enabled=true;}
      if(action==='stop')enabled=false;
      return {device_id:deviceId,listening:enabled,enabled,has_code:configured,...(action==='reveal'||action==='listen'?{code}: {})};
    });
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    expect(await screen.findByText('未设置')).toBeVisible();
    expect(screen.getByRole('button',{name:'显示协助码'})).toBeDisabled();
    expect(hostCode).not.toHaveBeenCalledWith('reveal');
    fireEvent.click(screen.getByRole('button',{name:'启用长期码'}));
    expect(await screen.findByLabelText('长期协助码')).toHaveTextContent(code);
    fireEvent.click(screen.getByRole('button',{name:'关闭长期码'}));
    expect(await screen.findByText('已关闭')).toBeVisible();
    expect(screen.getByRole('button',{name:'显示协助码'})).toBeEnabled();
    fireEvent.click(screen.getByRole('button',{name:'显示协助码'}));
    expect(await screen.findByLabelText('长期协助码')).toHaveTextContent(code);
    expect(hostCode).toHaveBeenCalledWith('reveal');
  });
  it('sets a custom reader in one action, without a prior listen, and never sends an invalid code',async()=>{
    const hostCode=vi.fn(async(action:string,input?:string)=>action==='set'?{...listening,code:input}:idle);
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    fireEvent.click(await screen.findByRole('button',{name:'自定义长期码'}));
    const field=screen.getByLabelText('自定义协助码');
    fireEvent.change(field,{target:{value:'short'}});
    expect(screen.getByRole('button',{name:'保存并启用'})).toBeDisabled();
    fireEvent.change(field,{target:{value:'A'+'1'.repeat(32)}});
    expect(screen.getByRole('button',{name:'保存并启用'})).toBeDisabled();
    fireEvent.change(field,{target:{value:'A1_bcD'}});
    fireEvent.click(screen.getByRole('button',{name:'保存并启用'}));
    expect(await screen.findByLabelText('长期协助码')).toHaveTextContent('DB2-A1_bcD');
    expect(hostCode).toHaveBeenCalledWith('set','DB2-A1_bcD');
    expect(hostCode).not.toHaveBeenCalledWith('listen');
  });
  it('copies both device ID and long code together',async()=>{
    const deviceId='11111111-2222-4333-8444-555555555555';const code='DB2-OfficeWin_0023';
    const hostCode=vi.fn(async(action:string)=>action==='reveal'?{device_id:deviceId,listening:true,code}:{device_id:deviceId,listening:true});
    const writeText=vi.fn(async()=>{});Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText}});
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    fireEvent.click(await screen.findByRole('button',{name:'显示协助码'}));
    fireEvent.click(await screen.findByRole('button',{name:'复制长期连接信息'}));
    await act(async()=>{});expect(writeText).toHaveBeenCalledWith(formatDeviceInvite(deviceId,code));
  });
  it('allows copying a masked saved code and keeps destructive controls in an explicit management area',async()=>{
    const deviceId='11111111-2222-4333-8444-555555555555',code='DB2-OfficeWin_0023';
    const status={device_id:deviceId,listening:false,enabled:false,has_code:true};
    const hostCode=vi.fn(async(action:string)=>action==='reveal'?{...status,code}:status);
    const writeText=vi.fn(async()=>{});Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText}});
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    await screen.findByText('已关闭');
    expect(screen.queryByRole('button',{name:'删除协助码'})).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'复制长期连接信息'}));
    await act(async()=>{});expect(writeText).toHaveBeenCalledWith(formatDeviceInvite(deviceId,code));
    expect(screen.queryByText(code)).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'管理协助码'}));
    expect(screen.getByRole('button',{name:'删除协助码'})).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'删除协助码'}));
    expect(hostCode).not.toHaveBeenCalledWith('forget');
    expect(screen.getByRole('button',{name:'确认删除'})).toBeVisible();
  });
  it('does not accumulate status requests while the existing read is pending',async()=>{
    vi.useFakeTimers();
    const delayed=deferred<typeof idle>();
    const hostCode=vi.fn(()=>delayed.promise);
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    await act(async()=>{vi.advanceTimersByTime(10000);});
    expect(hostCode).toHaveBeenCalledTimes(1);
    await act(async()=>{delayed.resolve(idle);});
    expect(screen.getByRole('button',{name:'启用长期码'})).toBeEnabled();
  });
});

it('keeps at most two status reads and never exposes an old API response after switching contexts',async()=>{
 vi.useFakeTimers();
 const oldest=deferred<typeof idle>(),next=deferred<typeof idle>(),newest=deferred<typeof idle>();
 let count=0, state=idle;
 const hostCode=vi.fn(async(action:string)=>{
   if(action==='status'){++count;return count===1?idle:count===2?oldest.promise:count===3?next.promise:newest.promise;}
   state=action==='listen'?listening:idle;return state;
 });
 const api={hostCode} as unknown as SharedCliApi;
 const view=render(<HostAssistanceCode api={api}/>);
 await act(async()=>{});
 await act(async()=>vi.advanceTimersByTime(2500));
 expect(count).toBe(2);
 fireEvent.click(screen.getByRole('button',{name:'启用长期码'}));
 await act(async()=>{});
 expect(count).toBe(3);
 fireEvent.click(screen.getByRole('button',{name:'关闭长期码'}));
 await act(async()=>{});
 expect(count).toBe(3);
 await act(async()=>next.resolve(listening));expect(count).toBe(4);
 expect(screen.getByRole('button',{name:'启用长期码'})).toBeEnabled();
 const freshCode=vi.fn(async()=>idle);
 view.rerender(<HostAssistanceCode api={{hostCode:freshCode} as unknown as SharedCliApi}/>);
 await act(async()=>{});await act(async()=>{oldest.resolve(listening);newest.resolve(listening);});
 expect(screen.getByRole('button',{name:'启用长期码'})).toBeEnabled();expect(screen.queryByRole('button',{name:'关闭长期码'})).toBeNull();
});
