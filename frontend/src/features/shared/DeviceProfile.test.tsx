import {act,render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,it,expect,vi} from 'vitest';
import {DeviceNameEditor,RememberController} from './DeviceProfile';
import {isLongTermReaderCode} from '../../lib/assistanceCode';
describe('owner device profile',()=>{
  it('edits the visible name without changing identity or disconnecting',async()=>{
    const save=vi.fn(async(value:string)=>value);render(<DeviceNameEditor name="旧名称" fingerprint="AAAA-BBBB-CCCC-DDDD" onSave={save}/>);
    const user=userEvent.setup();
    expect(screen.getByRole('group',{name:'本机设备名'})).toContainElement(screen.getByRole('button',{name:'编辑设备名'}));
    expect(screen.getByRole('group',{name:'本机设备指纹'})).toHaveTextContent('AAAA-BBBB-CCCC-DDDD');
    await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    const input=screen.getByLabelText('新设备名');
    expect(screen.getByText('本机设备名',{selector:'label'})).toHaveAttribute('for',input.id);
    expect(screen.getByRole('region',{name:'本机身份信息'})).toHaveTextContent('AAAA-BBBB-CCCC-DDDD');
    expect(screen.getByLabelText('新设备名')).toHaveFocus();
    await user.clear(screen.getByLabelText('新设备名'));expect(screen.getByLabelText('新设备名')).toHaveAttribute('aria-invalid','true');await user.keyboard('{Enter}');expect(save).not.toHaveBeenCalled();
    await user.type(screen.getByLabelText('新设备名'),' 工作站 ');await user.keyboard('{Enter}');
    expect(save).toHaveBeenCalledExactlyOnceWith('工作站');expect(await screen.findByText('工作站',{exact:true})).toBeVisible();expect(screen.queryByText('设备名称已保存。')).toBeNull();
  });
  it('keeps the edited name and offers retry on a native save failure',async()=>{
    const save=vi.fn(async()=>{throw Error('设备名称未保存，请重试。');});
    render(<DeviceNameEditor name="old" onSave={save}/>);
    const user=userEvent.setup();await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    expect(save).not.toHaveBeenCalled();
    const field=screen.getByLabelText('新设备名');await user.clear(field);await user.type(field,'studio-mac');
    await user.keyboard('{Enter}');
    expect(save).toHaveBeenCalledExactlyOnceWith('studio-mac');expect(field).toHaveValue('studio-mac');
    expect(screen.getByRole('alert')).toHaveTextContent('设备名称保存未确认');
    expect(field).toBeEnabled();await user.keyboard('{Enter}');expect(save).toHaveBeenCalledTimes(2);
  });
  it('remembers the verified controller only on local explicit action',async()=>{
    const remember=vi.fn(async()=>{});render(<RememberController sessionId="approved-session" known={false} onRemember={remember}/>);
    expect(remember).not.toHaveBeenCalled();await userEvent.setup().click(screen.getByRole('button',{name:'记住这台协助设备'}));
    expect(remember).toHaveBeenCalledExactlyOnceWith('approved-session');expect(await screen.findByRole('status')).toHaveTextContent('仍需你批准');
  });
  it('does not treat short invites or weak passwords as long-term codes',()=>{
    expect(isLongTermReaderCode('ABCD-1234-5678')).toBe(false);expect(isLongTermReaderCode('DB2-onlyletterslong')).toBe(false);
    expect(isLongTermReaderCode('DB2-Define-one_2026')).toBe(true);expect(isLongTermReaderCode('DB1-'+'f0'.repeat(16))).toBe(true);
  });
});

describe('automatic local identity edits',()=>{
  it('uses the confirmed native receipt, suppressing repeated blur or Enter while the save is in flight',async()=>{
    let release!:(value:string)=>void;
    const save=vi.fn(()=>new Promise<string>(resolve=>{release=resolve;}));
    render(<><DeviceNameEditor name="旧名称" onSave={save}/><button>其他设置</button></>);
    const user=userEvent.setup();await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    const field=screen.getByLabelText('新设备名');await user.clear(field);await user.type(field,'输入名称');
    await user.keyboard('{Enter}');expect(save).toHaveBeenCalledExactlyOnceWith('输入名称');
    await user.click(screen.getByRole('button',{name:'其他设置'}));
    expect(save).toHaveBeenCalledTimes(1);
    await act(async()=>release('实际规范化名称'));
    expect(screen.getByText('实际规范化名称',{exact:true})).toBeVisible();
    expect(screen.queryByText('设备名称已保存。')).toBeNull();
  });

  it('saves exactly once on intentional blur and never on individual keystrokes',async()=>{
    const save=vi.fn(async(value:string)=>value);
    render(<><DeviceNameEditor name="旧名称" onSave={save}/><button>其他设置</button></>);
    const user=userEvent.setup();await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    const field=screen.getByLabelText('新设备名');
    await user.clear(field);await user.type(field,'新的工作站');
    expect(save).not.toHaveBeenCalled();
    expect(screen.queryByRole('button',{name:'保存名称'})).toBeNull();
    await user.click(screen.getByRole('button',{name:'其他设置'}));
    expect(save).toHaveBeenCalledExactlyOnceWith('新的工作站');
    expect(await screen.findByText('新的工作站',{exact:true})).toBeVisible();
  });

  it('does not turn a cancellation click, Escape or an untouched stale draft into a save',async()=>{
    const save=vi.fn(async(value:string)=>value);
    const {rerender}=render(<><DeviceNameEditor name="旧名称" onSave={save}/><button>其他设置</button></>);
    const user=userEvent.setup();await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    await user.clear(screen.getByLabelText('新设备名'));await user.type(screen.getByLabelText('新设备名'),'不应保存');
    await user.click(screen.getByRole('button',{name:'取消'}));
    expect(save).not.toHaveBeenCalled();expect(screen.getByText('旧名称',{exact:true})).toBeVisible();
    await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    await user.clear(screen.getByLabelText('新设备名'));await user.type(screen.getByLabelText('新设备名'),'也不应保存');
    await user.keyboard('{Escape}');
    expect(save).not.toHaveBeenCalled();expect(screen.getByText('旧名称',{exact:true})).toBeVisible();
    await user.click(screen.getByRole('button',{name:'编辑设备名'}));
    rerender(<><DeviceNameEditor name="后台新名称" onSave={save}/><button>其他设置</button></>);
    await user.click(screen.getByRole('button',{name:'其他设置'}));
    expect(save).not.toHaveBeenCalled();expect(screen.getByText('后台新名称',{exact:true})).toBeVisible();
  });
});
