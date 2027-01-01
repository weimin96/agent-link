import {act,fireEvent,render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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
    // Disconnected/unsubscribed status uses the shared 60s calibration clock.
    await act(async()=>{vi.advanceTimersByTime(60500);});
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
  it('edits the code in place, validates before any mutation, and enables a new reader only after explicit save',async()=>{
    let current={...idle,has_code:false};let saved='';
    const hostCode=vi.fn(async(action:string,input?:string)=>{
      if(action==='set'){saved=input!;current={...listening,has_code:true};return {...current,code:saved};}
      return action==='reveal'?{...current,code:saved}:current;
    });
    const user=userEvent.setup();render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    await user.click(await screen.findByRole('button',{name:'编辑长期协助码'}));
    const field=screen.getByLabelText('新长期协助码');expect(field).toHaveFocus();expect(field).toHaveAttribute('type','password');
    expect(field).toHaveValue('');
    fireEvent.change(field,{target:{value:'short'}});
    expect(screen.getByRole('button',{name:'保存并启用'})).toBeDisabled();
    fireEvent.change(field,{target:{value:'A'+'1'.repeat(32)}});
    expect(screen.getByRole('button',{name:'保存并启用'})).toBeDisabled();
    fireEvent.change(field,{target:{value:'A1_bcD'}});
    expect(hostCode).not.toHaveBeenCalledWith('set',expect.anything());
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('button',{name:'关闭长期码'})).toBeVisible();
    expect(screen.queryByText('DB2-A1_bcD')).toBeNull();
    expect(hostCode.mock.calls.filter(([action])=>action==='set')).toEqual([['set','DB2-A1_bcD']]);
    expect(hostCode).not.toHaveBeenCalledWith('listen');
    await user.click(screen.getByRole('button',{name:'显示协助码'}));
    expect(await screen.findByLabelText('长期协助码')).toHaveTextContent('DB2-A1_bcD');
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
  it('copies a masked saved code but never exposes the old code during inline edit, cancel or replacement',async()=>{
    const deviceId='11111111-2222-4333-8444-555555555555',code='DB2-OfficeWin_0023';
    let status={device_id:deviceId,listening:true,enabled:true,has_code:true};let current=code;
    const hostCode=vi.fn(async(action:string,input?:string)=>{
      if(action==='set'){current=input!;status={...status,listening:true,enabled:true};return {...status,code:current};}
      return action==='reveal'?{...status,code:current}:status;
    });
    const user=userEvent.setup();
    const writeText=vi.fn(async()=>{});Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText}});
    render(<HostAssistanceCode api={{hostCode} as unknown as SharedCliApi}/>);
    await screen.findByText('已开启');
    expect(screen.queryByRole('button',{name:'删除协助码'})).toBeNull();
    await user.click(screen.getByRole('button',{name:'复制长期连接信息'}));
    expect(writeText).toHaveBeenCalledWith(formatDeviceInvite(deviceId,code));
    expect(screen.queryByText(code)).toBeNull();
    await user.click(screen.getByRole('button',{name:'编辑长期协助码'}));
    expect(screen.getByLabelText('新长期协助码')).toHaveValue('');
    expect(screen.queryByRole('button',{name:'更换协助码'})).toBeNull();
    await user.type(screen.getByLabelText('新长期协助码'),'Another23');
    await user.click(screen.getByRole('button',{name:'显示新协助码'}));
    expect(screen.getByLabelText('新长期协助码')).toHaveAttribute('type','text');
    await user.click(screen.getByLabelText('新长期协助码'));await user.keyboard('{Escape}');
    expect(screen.queryByLabelText('新长期协助码')).toBeNull();
    expect(screen.getByRole('button',{name:'编辑长期协助码'})).toHaveFocus();
    expect(hostCode.mock.calls.filter(([action])=>action==='set')).toHaveLength(0);
    await user.click(screen.getByRole('button',{name:'编辑长期协助码'}));
    expect(screen.getByLabelText('新长期协助码')).toHaveValue('');expect(screen.getByLabelText('新长期协助码')).toHaveAttribute('type','password');
    await user.type(screen.getByLabelText('新长期协助码'),'Another23');
    await user.click(screen.getByRole('button',{name:'保存长期协助码'}));
    expect(await screen.findByRole('button',{name:'编辑长期协助码'})).toBeVisible();
    expect(hostCode.mock.calls.filter(([action])=>action==='set')).toEqual([['set','DB2-Another23']]);
    expect(screen.queryByText('DB2-Another23')).toBeNull();
    expect(hostCode.mock.calls.map(([action])=>action)).not.toContain('forget');
    expect(hostCode.mock.calls.map(([action])=>action)).not.toContain('rotate');
  });
  it('retains a draft without submitting it when the connection becomes blocked',async()=>{
    const status={...listening,enabled:true,has_code:true};
    const hostCode=vi.fn(async(action:string)=>{expect(action).toBe('status');return status;});const api={hostCode} as unknown as SharedCliApi;
    const user=userEvent.setup();const view=render(<HostAssistanceCode api={api}/>);
    await user.click(await screen.findByRole('button',{name:'编辑长期协助码'}));
    await user.type(screen.getByLabelText('新长期协助码'),'Another23');
    view.rerender(<HostAssistanceCode api={api} disabled/>);
    expect(screen.getByLabelText('新长期协助码')).toBeDisabled();
    expect(screen.getByRole('button',{name:'保存长期协助码'})).toBeDisabled();
    fireEvent.submit(screen.getByLabelText('新长期协助码').closest('form')!);
    expect(hostCode.mock.calls.map(([action])=>action)).not.toContain('set');
    await user.click(screen.getByRole('button',{name:'取消'}));expect(screen.queryByLabelText('新长期协助码')).toBeNull();
    expect(screen.getByRole('button',{name:'编辑长期协助码'})).toBeDisabled();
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
 await act(async()=>vi.advanceTimersByTime(60500));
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
