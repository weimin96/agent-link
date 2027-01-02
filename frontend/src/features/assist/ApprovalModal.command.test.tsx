import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApprovalModal } from './ApprovalModal';
import type { PendingApprovalRequest } from '../../lib/types';

const request: PendingApprovalRequest = {
  sessionId:'fixture-owner',peerAlias:'fixture',peerDeviceId:'fixture-peer',
  peerFingerprint:'1234-5678',localFingerprint:'ABCD-EF01',directory:'~/project',
  requestedCapabilities:['diagnostics','file_read','full_terminal','file_write'],
  ttlSeconds:600,dataDestination:'主控端',
};

describe('target-local session operation policy',()=>{
  it('authorizes selected command capability once, with no extra option; resets in a new session',async()=>{
    const user=userEvent.setup();const approve=vi.fn();
    const {rerender}=render(<ApprovalModal request={request} onApprove={approve} onDeny={vi.fn()}/>);
    const terminal=()=>screen.getByLabelText(/完整用户终端（高风险）/);
    expect(terminal()).not.toBeChecked();
    expect(screen.queryByRole('checkbox',{name:/本次会话允许执行全部已授权命令/})).toBeNull();
    await user.click(terminal());
    await user.click(screen.getByRole('button',{name:'批准本次协助'}));
    expect(approve).toHaveBeenCalledWith({capabilities:['file_read','full_terminal'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
    rerender(<ApprovalModal request={{...request,sessionId:'fresh'}} onApprove={approve} onDeny={vi.fn()}/>);
    expect(terminal()).not.toBeChecked();
    await user.click(screen.getByRole('button',{name:'批准本次协助'}));
    expect(approve).toHaveBeenLastCalledWith({capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
  });
});

it('leaves execution, navigation and write grants off until explicitly selected', () => {
  render(<ApprovalModal request={{...request,pluginBlocks:{},requestedCapabilities:['diagnostics','file_read','predefined_action','file_write','full_terminal','browser','computer','network_forward']}} onApprove={vi.fn()} onDeny={vi.fn()}/>);
  expect(screen.queryByLabelText('只读诊断')).toBeNull();
  expect(screen.getByLabelText('文件只读')).toBeChecked();
  for (const label of [/预定义运维构建/, /文件写入/, /完整用户终端/, /浏览器协助/, /电脑操作/, /网络转发/]) {
    expect(screen.getByRole('checkbox', {name:label})).not.toBeChecked();
  }
});

it('requires a fresh identity check if the reviewed scope changes, even on the same session', async () => {
  const user=userEvent.setup();
  const props={onApprove:vi.fn(),onDeny:vi.fn()};
  const {rerender}=render(<ApprovalModal {...props} request={request}/>);
  await user.click(screen.getByRole('checkbox',{name:/文件写入/}));
  expect(screen.getByRole('checkbox',{name:/文件写入/})).toBeChecked();
  rerender(<ApprovalModal {...props} request={{...request,directory:'/different-fixture'}}/>);
  expect(screen.getByRole('checkbox',{name:/文件写入/})).not.toBeChecked();
  expect(props.onApprove).not.toHaveBeenCalled();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
});

it('removes the visible permission summary while preserving accessible grant details and scoped decisions',async()=>{
  const user=userEvent.setup(); const approve=vi.fn();
  render(<ApprovalModal request={{...request,requestedCapabilities:['diagnostics','file_read','file_write','full_terminal']}} onApprove={approve} onDeny={vi.fn()}/>);
  const approveButton=screen.getByRole('button',{name:'批准本次协助'});
  expect(screen.queryByRole('region',{name:'本次允许'})).toBeNull();
  expect(approveButton.closest('footer')?.textContent).toBe('拒绝批准本次协助');
  expect(approveButton).toHaveAccessibleDescription(/文件只读/);
  await user.click(screen.getByRole('checkbox',{name:/完整用户终端/}));
  await user.click(screen.getByRole('checkbox',{name:/文件写入/}));
  expect(approveButton).toHaveAccessibleDescription(/完整用户终端.*高风险.*文件写入.*含覆盖.*本次连接无需重复批准/);
  await user.click(screen.getByRole('checkbox',{name:/完整用户终端/}));
  expect(approveButton).not.toHaveAccessibleDescription(/完整用户终端/);
  expect(approveButton).toBeEnabled();
});
it('defaults only a capable peer to until-disconnect and lets the owner shorten it before approval',async()=>{
  const user=userEvent.setup(); const approve=vi.fn();
  render(<ApprovalModal request={{...request,supportsConnectedLifetime:true}} onApprove={approve} onDeny={vi.fn()}/>);
  const mode=screen.getByRole('combobox',{name:'会话时长'});
  expect(mode).toHaveValue('connected');
  expect(screen.queryByRole('region',{name:'本次允许'})).toBeNull();
  expect(screen.getByRole('button',{name:'批准本次协助'})).toBeEnabled();
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenLastCalledWith({capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:true,sessionOperationsPreauthorized:true});
  await user.selectOptions(mode,'fixed');
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenLastCalledWith({capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
});

it('clearly includes regular overwrite in an explicitly selected file-write capability',async()=>{
  const user=userEvent.setup();const approve=vi.fn();
  render(<ApprovalModal request={request} onApprove={approve} onDeny={vi.fn()}/>);
  const write=screen.getByRole('checkbox',{name:/文件写入/});
  expect(write).not.toBeChecked();
  expect(write).toHaveAccessibleDescription(/授权目录内新建及覆盖普通文件.*受保护路径禁止写入/);
  await user.click(write);
  expect(screen.queryByRole('checkbox',{name:'授权目录内新建文件免逐次确认'})).toBeNull();
  expect(screen.getByRole('button',{name:'批准本次协助'})).toHaveAccessibleDescription(/文件写入（含覆盖）/);
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenLastCalledWith({capabilities:['file_read','file_write'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
  await user.click(write);
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenLastCalledWith({capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
});

it('network-only connection grants request eligibility, not session operation consent',async()=>{
  const user=userEvent.setup();const approve=vi.fn();
  render(<ApprovalModal request={{...request,requestedCapabilities:['network_forward']}} onApprove={approve} onDeny={vi.fn()}/>);
  const network=screen.getByRole('checkbox',{name:/网络转发/});
  expect(network).toHaveAccessibleDescription(/仅可提出申请.*另行确认/);
  expect(network).not.toBeChecked();
  await user.click(network);
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenCalledExactlyOnceWith({capabilities:['network_forward'],commandPreauthorized:false,untilDisconnect:false});
});

it('requires fresh permission but no fingerprint confirmation for a natively pinned controller',async()=>{
  const approve=vi.fn();
  render(<ApprovalModal request={{...request,knownPeer:true}} onApprove={approve} onDeny={vi.fn()}/>);
  expect(screen.queryByLabelText(/我已通过可信渠道/)).toBeNull();
  expect(screen.queryByText(request.peerFingerprint)).toBeNull();
  expect(approve).not.toHaveBeenCalled();
  await userEvent.setup().click(screen.getByRole('button',{name:'批准本次协助'}));expect(approve).toHaveBeenCalledTimes(1);
});


it('disables unavailable local plugins without preventing normal file approval',async()=>{
  const user=userEvent.setup(),approve=vi.fn();
  const incoming:PendingApprovalRequest={...request,requestedCapabilities:['file_read','browser','computer'],pluginBlocks:{browser:'not_enabled',computer:'not_installed'}};
  render(<ApprovalModal request={incoming} onApprove={approve} onDeny={vi.fn()}/>);
  const browser=screen.getByRole('checkbox',{name:'浏览器协助'});
  const computer=screen.getByRole('checkbox',{name:/电脑操作/});
  expect(browser).toBeDisabled();expect(computer).toBeDisabled();
  expect(browser).toHaveAccessibleDescription('Agent Browser 未启用');
  expect(computer).toHaveAccessibleDescription('Cua Driver 未安装');
  await user.click(browser);await user.click(computer);
  expect(browser).not.toBeChecked();expect(computer).not.toBeChecked();
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenCalledWith({capabilities:['file_read'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
});

it('allows ready plugins to be selected and removes a revoked selection without resetting ordinary controls',async()=>{
  const user=userEvent.setup(),approve=vi.fn(),deny=vi.fn();
  const incoming:PendingApprovalRequest={...request,requestedCapabilities:['file_read','browser','computer'],pluginBlocks:{}};
  const {rerender}=render(<ApprovalModal request={incoming} onApprove={approve} onDeny={deny}/>);
  const browser=screen.getByRole('checkbox',{name:'浏览器协助'}), computer=screen.getByRole('checkbox',{name:/电脑操作/});
  expect(browser).toBeEnabled();expect(computer).toBeEnabled();
  await user.click(browser);await user.click(computer);
  rerender(<ApprovalModal request={{...incoming,pluginBlocks:{browser:'not_enabled'}}} onApprove={approve} onDeny={deny}/>);
  expect(browser).toBeDisabled();expect(browser).not.toBeChecked();expect(computer).toBeChecked();
  await user.click(screen.getByRole('button',{name:'批准本次协助'}));
  expect(approve).toHaveBeenCalledWith({capabilities:['file_read','computer'],commandPreauthorized:false,untilDisconnect:false,sessionOperationsPreauthorized:true});
});

it('does not permit plugin-only approval when local plugin readiness is unknown',()=>{
  render(<ApprovalModal request={{...request,requestedCapabilities:['browser','computer']}} onApprove={vi.fn()} onDeny={vi.fn()}/>);
  expect(screen.getByRole('checkbox',{name:'浏览器协助'})).toBeDisabled();
  expect(screen.getByRole('button',{name:'批准本次协助'})).toBeDisabled();
});


it('treats an installed CUA driver without a selected scope as not enabled',()=>{
  render(<ApprovalModal request={{...request,requestedCapabilities:['file_read','computer'],pluginBlocks:{computer:'window_not_selected'}}} onApprove={vi.fn()} onDeny={vi.fn()}/>);
  const computer=screen.getByRole('checkbox',{name:/电脑操作/});
  expect(computer).toBeDisabled();
  expect(computer).toHaveAccessibleDescription('Cua Driver 未启用（未选择窗口）');
});
