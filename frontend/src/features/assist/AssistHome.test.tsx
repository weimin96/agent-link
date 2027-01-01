import {act,render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,it,expect,vi} from 'vitest';
import {AssistHome} from './AssistHome';
const defaults={runtimeConnected:true,relayStatus:'connected' as const,invite:null,remainingSeconds:0,actionError:null,onGenerateInvite:vi.fn(),onCopyInvite:vi.fn(),onConnectCode:vi.fn()};
describe('assistance launcher',()=>{
  it('shows a stable local device ID and both code types separately from partner access', async()=>{
    const stop=vi.fn();const own='11111111-1111-4111-8111-111111111111';
    const {rerender}=render(<AssistHome {...defaults} localDeviceId={own} longTermControl={<section aria-label="长期协助码"><button>启用长期码</button></section>} />);
    expect(screen.getByRole('heading',{name:'本机设备 ID'})).toBeVisible();
    expect(screen.getByRole('article',{name:'本机设备和协助码'})).toHaveAttribute('data-variant','plain');
    expect(screen.getByRole('article',{name:'连接伙伴设备'})).toHaveAttribute('data-variant','plain');
    const header=screen.getByRole('heading',{name:'本机设备 ID'}).closest('section')!;
    expect(within(header).getByText(own)).toBeVisible();expect(within(header).getByRole('button',{name:'复制 ID'})).toHaveAttribute('data-size','xs');expect(screen.getByRole('button',{name:'启用长期码'})).toBeVisible();
    expect(screen.getByRole('heading',{name:'连接伙伴设备'})).toBeVisible();
    expect(screen.queryByRole('button',{name:'停止全部接收'})).toBeNull();
    rerender(<AssistHome {...defaults} localDeviceId={own} busy canEditHostInvite onStopWaiting={stop}/>);
    const stopButton=screen.getByRole('button',{name:'停止全部接收'});expect(stopButton).toHaveAttribute('data-variant','outline');expect(stopButton).toHaveAttribute('data-size','md');
    await userEvent.setup().click(stopButton);expect(stop).toHaveBeenCalledOnce();
    expect(screen.getByRole('button',{name:'生成一次性协助码'})).toBeEnabled();
    expect(screen.getByRole('button',{name:'生成一次性协助码'})).toHaveAttribute('data-size','xs');
    expect(screen.getByRole('button',{name:'连接设备'})).toHaveAttribute('data-size','lg');
  });
  it('generates only random temporary codes without stopping the host listener',async()=>{
    const generate=vi.fn();render(<AssistHome {...defaults} busy canEditHostInvite onGenerateInvite={generate}/>);
    const u=userEvent.setup();expect(screen.queryByText('自定义临时码')).toBeNull();expect(screen.queryByLabelText('临时码（12 位数字或 A–F）')).toBeNull();
    await u.click(screen.getByRole('button',{name:'生成一次性协助码'}));
    expect(generate).toHaveBeenCalledExactlyOnceWith();
  });
  it('explains a session deadline with an actionable localized status',()=>{
    render(<AssistHome {...defaults} actionError="SessionExpired: target session authorization expired; start a new approved session"/>);
    expect(screen.getByText('协助授权已到期')).toBeVisible();
    expect(screen.getByText(/重新生成协助码或使用长期协助码/)).toBeVisible();
    expect(screen.queryByText(/SessionExpired/)).not.toBeInTheDocument();
  });

  it.each([
    ['SessionExpired: peer presence expired; new approval required','协助连接已失联','status'],
    ['SESSION_EXPIRED: target idle authorization expired','协助因长时间空闲而结束','status'],
    ['SessionRevoked: local revoke','协助已结束','status'],
    ['NetworkFailure: WebSocket read failed','网络连接异常','alert'],
  ])('localizes connection outcomes without exposing raw backend messages', (error,title,role)=>{
    render(<AssistHome {...defaults} actionError={error}/>);
    expect(screen.getByRole(role)).toHaveTextContent(title);
    expect(screen.queryByText(error)).not.toBeInTheDocument();
  });
  it('holds both actions while the invite request is pending and never fabricates a code',async()=>{
    let done!:()=>void;
    const issue=vi.fn(()=>new Promise<void>(resolve=>{done=resolve;}));
    render(<AssistHome {...defaults} onGenerateInvite={issue}/>);
    const u=userEvent.setup();
    await u.click(screen.getByRole('button',{name:'生成一次性协助码'}));
    const pending=screen.getByRole('button',{name:'正在生成'});
    expect(pending).toBeDisabled();expect(pending).toHaveAttribute('data-loading');expect(screen.getByRole('button',{name:'连接设备'})).toBeDisabled();
    await u.click(pending);expect(issue).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('invite-code-value')).toBeNull();
    await act(async()=>done());
    expect(screen.getByRole('button',{name:'生成一次性协助码'})).toBeEnabled();
  });
  it('hides expired codes, disables copy, keeps navigation to the long-term code',async()=>{
    const manage=vi.fn();const invite={deviceId:'11111111-2222-4333-8444-555555555555',code:'ABCD-EFGH-IJKL',copied:false,expiresAt:'2026-12-27T10:00:00Z',localFingerprint:'fixture'};
    const {rerender}=render(<AssistHome {...defaults} invite={invite} remainingSeconds={3} onManageLongTermCode={manage}/>);
    expect(screen.getByTestId('invite-code-value')).toHaveTextContent(invite.code);
    const u=userEvent.setup();await u.click(screen.getByRole('button',{name:'隐藏临时协助码'}));
    expect(screen.queryByTestId('invite-code-value')).toBeNull();expect(screen.getByRole('button',{name:'复制临时连接信息'})).toBeEnabled();
    await u.click(screen.getByRole('button',{name:'显示临时协助码'}));expect(screen.getByTestId('invite-code-value')).toHaveTextContent(invite.code);
    rerender(<AssistHome {...defaults} invite={invite} remainingSeconds={0} onManageLongTermCode={manage}/>);
    expect(screen.queryByText(invite.code)).toBeNull();expect(screen.getByRole('button',{name:'复制临时连接信息'})).toBeDisabled();
    await userEvent.setup().click(screen.getByRole('button',{name:'管理长期协助码'}));expect(manage).toHaveBeenCalledOnce();
  });
  it('requests all capabilities on explicit connect without redundant controls',async()=>{
    const connect=vi.fn();render(<AssistHome {...defaults} onConnectCode={connect}/>);
    const u=userEvent.setup();
    expect(screen.queryByText('高级权限')).toBeNull();
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(connect).not.toHaveBeenCalled();
    await u.type(screen.getByLabelText('对方设备 ID'),'11111111-2222-4333-8444-555555555555');
    await u.type(screen.getByLabelText('对方协助码'),'fixture-code');
    await u.click(screen.getByRole('button',{name:'连接设备'}));
    expect(connect).toHaveBeenCalledWith({deviceId:'11111111-2222-4333-8444-555555555555',inviteCode:'fixture-code',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']});
    expect(screen.getByLabelText('对方协助码')).toHaveValue('fixture-code');
    expect(screen.getByLabelText('对方协助码')).toHaveAttribute('type','password');
  });
  it('keeps both typed fields after a rejected request, remasks the code, and retries it',async()=>{
    const connect=vi.fn().mockRejectedValueOnce(Error('PERMISSION_DENIED')).mockResolvedValueOnce(undefined);
    render(<AssistHome {...defaults} onConnectCode={connect}/>);
    const u=userEvent.setup(),id=screen.getByLabelText('对方设备 ID'),code=screen.getByLabelText('对方协助码'),submit=screen.getByRole('button',{name:'连接设备'});
    await u.type(id,'123456789');await u.type(code,'654321');await u.click(screen.getByRole('button',{name:'显示对方协助码'}));
    expect(code).toHaveAttribute('type','text');await u.click(submit);
    expect(id).toHaveValue('123456789');expect(code).toHaveValue('654321');expect(code).toHaveAttribute('type','password');
    await u.click(submit);expect(connect).toHaveBeenCalledTimes(2);expect(connect.mock.calls[1]?.[0]).toMatchObject({deviceId:'123456789',inviteCode:'654321'});
  });
  it('pastes both fields without starting a connection or granting capabilities',async()=>{
    const connect=vi.fn();
    render(<AssistHome {...defaults} onConnectCode={connect}/>);
    const u=userEvent.setup();
    await u.click(screen.getByLabelText('对方设备 ID'));
    await u.paste('设备 ID：11111111-2222-4333-8444-555555555555\n协助码：ABCD-EF01-2345');
    expect(screen.getByLabelText('对方协助码')).toHaveValue('ABCD-EF01-2345');
    expect(connect).not.toHaveBeenCalled();
    await u.click(screen.getByRole('button',{name:'连接设备'}));
    expect(connect).toHaveBeenCalledWith({deviceId:'11111111-2222-4333-8444-555555555555',inviteCode:'ABCD-EF01-2345',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']});
  });
  it('recovers from empty submit via keyboard and only requests on valid submission',async()=>{
    const connect=vi.fn();render(<AssistHome {...defaults} onConnectCode={connect}/>);
    const input=screen.getByLabelText('对方协助码');const u=userEvent.setup();
    await u.click(input);await u.keyboard('{Enter}');expect(input).toHaveFocus();expect(input).toHaveAttribute('aria-invalid','true');
    await u.type(input,' secret-code ');expect(input).toHaveAttribute('aria-invalid','false');
    await u.keyboard('{Enter}');expect(connect).not.toHaveBeenCalled();const id=screen.getByLabelText('对方设备 ID');expect(id).toHaveFocus();await u.type(id,'11111111-2222-4333-8444-555555555555');await u.keyboard('{Enter}');expect(connect).toHaveBeenCalledWith({deviceId:'11111111-2222-4333-8444-555555555555',inviteCode:'secret-code',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']});expect(input).toHaveValue(' secret-code ');
  });
});

it('accepts grouped nine-digit IDs and six-digit temporary codes without the obsolete homepage favorite action',async()=>{
  const connect=vi.fn();
  render(<AssistHome {...defaults} publicAddress="456789123" localDeviceId="11111111-2222-4333-8444-555555555555" onConnectCode={connect}/>);
  const u=userEvent.setup();
  expect(screen.getByLabelText('本设备 ID')).toHaveTextContent('456 789 123');
  expect(screen.queryByText('单次 · 10 分钟')).toBeNull();
  await u.click(screen.getByLabelText('对方设备 ID'));
  await u.paste('设备 ID：123 456 789\n协助码：001234');
  expect(screen.queryByRole('button',{name:'收藏设备'})).toBeNull();
  await u.click(screen.getByRole('button',{name:'连接设备'}));
  expect(connect).toHaveBeenCalledWith({deviceId:'123456789',inviteCode:'001234',requestFullTerminal:true,requestedTools:['browser','network_forward','computer']});

});

it('groups only an actual six-digit temporary code visually, keeping the copy action unchanged',async()=>{
 const user=userEvent.setup(),copy=vi.fn();
 const invite={deviceId:'11111111-2222-4333-8444-555555555555',code:'001234',copied:false,expiresAt:'2026-12-27T10:00:00Z',localFingerprint:'fixture'};
 render(<AssistHome {...defaults} invite={invite} remainingSeconds={30} onCopyInvite={copy}/>);
 expect(screen.getByTestId('invite-code-value')).toHaveTextContent('001 234');
 await user.click(screen.getByRole('button',{name:'复制临时连接信息'}));
 expect(copy).toHaveBeenCalledExactlyOnceWith();
});

it('offers the real full device ID when a short numeric address is unavailable',async()=>{
 const device='11111111-2222-4333-8444-555555555555';
 const user=userEvent.setup();
 const write=vi.spyOn(navigator.clipboard,'writeText').mockResolvedValue(undefined);
 render(<AssistHome {...defaults} localDeviceId={device} numericAddressSupported/>);
 const id=screen.getByLabelText('本设备 ID');
 expect(id).toHaveTextContent(device);
 expect(id).not.toHaveAttribute('title');
 id.focus();
 expect(await screen.findByRole('tooltip')).toHaveTextContent(device);
 expect(id).toHaveAttribute('data-full-id','true');
 await user.click(screen.getByRole('button',{name:'复制 ID'}));
 expect(write).toHaveBeenCalledExactlyOnceWith(device);
 write.mockRestore();
});

it('offers one feedback glyph for an existing temporary code and does not delay a completed request',async()=>{
 const issue=vi.fn(async()=>{});
 const invite={deviceId:'peer',code:'123456',copied:false,expiresAt:'2027-01-01T12:00:00Z',localFingerprint:'fixture'};
 render(<AssistHome {...defaults} invite={invite} remainingSeconds={30} onGenerateInvite={issue}/>);
 const change=screen.getByRole('button',{name:'重新生成协助码'});
 expect(change.querySelectorAll('[data-wii-feedback-icon]')).toHaveLength(1);
 await userEvent.setup().click(change);
 expect(issue).toHaveBeenCalledOnce();
 expect(change).toBeEnabled();
 expect(change).not.toHaveAttribute('aria-busy');
});
