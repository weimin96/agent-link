import {act,render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,it,expect,vi} from 'vitest';
import {BindCurrentDevice} from './DeviceDirectory';
import type {SharedCliApi,SharedDevice} from '../../lib/types';
const row:SharedDevice={device_id:'device',fingerprint:'ABCD-EF01-2345-6789',label:null,remote_alias:null,os:null,arch:null,last_seen_ms:Date.now(),bound:false,active_sessions:[]};
describe('actual active-device binding',()=>{
  it('binds the exact active session, never inventing a target OS or authorization',async()=>{
    let actual:SharedDevice={...row,active_sessions:['session']};
    const api={devices:vi.fn(async()=>({devices:[actual],manager_running:true})),bindDevice:vi.fn(async(id:string,label:string)=>{if(id==='session')actual={...actual,label,bound:true};})} as unknown as SharedCliApi;
    render(<BindCurrentDevice api={api} deviceId="device" sessionId="session" disabled={false}/>);
    const user=userEvent.setup();await user.type(screen.getByLabelText('本机设备名称（可选）'),'工作站');
    await user.click(screen.getByRole('button',{name:'确认绑定当前设备'}));
    await waitFor(()=>expect(api.bindDevice).toHaveBeenCalledWith('session','工作站'));
    expect(await screen.findByText(/以后仍需重新授权/)).toBeInTheDocument();
  });
  it('does not let a pending initial directory response undo a confirmed binding',async()=>{
    let resolveInitial!:(value:{devices:SharedDevice[];manager_running:boolean})=>void;
    const initial=new Promise<{devices:SharedDevice[];manager_running:boolean}>(resolve=>{resolveInitial=resolve;});
    const actual={...row,active_sessions:['session'],bound:true,label:'新的绑定'};
    const devices=vi.fn().mockReturnValueOnce(initial).mockResolvedValue({devices:[actual],manager_running:true});
    const api={devices,bindDevice:vi.fn(async()=>{})} as unknown as SharedCliApi;
    render(<BindCurrentDevice api={api} deviceId="device" sessionId="session" disabled={false}/>);
    await userEvent.setup().click(screen.getByRole('button',{name:'确认绑定当前设备'}));
    expect(await screen.findByText(/以后仍需重新授权/)).toBeVisible();
    await act(async()=>{resolveInitial({devices:[row],manager_running:true});});
    expect(screen.getByRole('button',{name:'保存设备名称'})).toBeVisible();
  });
});
