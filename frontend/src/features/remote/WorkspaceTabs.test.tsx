import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {WorkspaceTabs} from './WorkspaceTabs';
import {WorkspaceOverview} from './WorkspaceOverview';
it('shows exactly four primary destinations and groups command tools',async()=>{
 const navigate=vi.fn();const capabilities:import('../../lib/types').Capability[]=['predefined_action','diagnostics','file_write','full_terminal','network_forward'];
 const {rerender}=render(<WorkspaceTabs capabilities={capabilities} section="overview" onSelect={navigate}/>);
 const nav=screen.getByRole('navigation',{name:'会话工作区'});
 expect(within(nav).getAllByRole('button').map(b=>b.textContent)).toEqual(['概览','文件传输','命令行','网络转发']);
 const user=userEvent.setup();within(nav).getByRole('button',{name:'概览'}).focus();await user.keyboard('{End}{Enter}');
 expect(navigate).toHaveBeenCalledWith('network');
 await user.click(within(nav).getByRole('button',{name:'命令行'}));expect(navigate).toHaveBeenCalledWith('terminal');
 rerender(<WorkspaceTabs capabilities={capabilities} section="terminal" onSelect={navigate}/>);
 expect(screen.queryByRole('navigation',{name:'命令行功能'})).toBeNull();
 await user.click(screen.getByRole('button',{name:'命令行工具'}));
 const menu=screen.getByRole('menu',{name:'命令行工具'});
 expect(within(menu).getByRole('menuitemradio',{name:'终端'})).toHaveAttribute('aria-checked','true');
 for(const label of ['终端','任务','自动化','环境诊断'])expect(within(menu).getByRole('menuitemradio',{name:label})).toBeEnabled();
 expect(within(menu).getAllByRole('menuitemradio')).toHaveLength(4);
 await user.click(within(menu).getByRole('menuitemradio',{name:'自动化'}));expect(navigate).toHaveBeenCalledWith('automation');
 expect(screen.queryByRole('menu',{name:'命令行工具'})).toBeNull();
 rerender(<WorkspaceTabs capabilities={capabilities} section="tasks" onSelect={navigate}/>);
 expect(within(nav).getByRole('button',{name:'命令行'})).toHaveAttribute('aria-current','page');
});
it('overview only shows the target name and real elapsed connection time',()=>{
 const start='2026-12-31T12:00:00Z';
 const session:import('../../lib/types').ActiveSession={sessionId:'live',peerDeviceId:'target',peerAlias:'Target',state:'active',capabilities:['diagnostics'],expiresAt:'',connectedAt:start};
 const {rerender}=render(<WorkspaceOverview session={session} nowMs={Date.parse(start)+65_000}/>);
 const overview=screen.getByRole('region',{name:'工程协助概览'});
 expect(overview).toHaveTextContent('Target');expect(within(overview).getByLabelText('连接时长')).toHaveTextContent('00:01:05');
 expect(overview.querySelectorAll('dt')).toHaveLength(2);expect(within(overview).queryByRole('button')).toBeNull();
 rerender(<WorkspaceOverview session={{...session,connectedAt:undefined}} nowMs={Date.parse(start)+65_000}/>);
 expect(within(overview).getByLabelText('连接时长')).toHaveTextContent('待核实');
});

it('moves focus through pages without selection and keeps trailing controls independently accessible',async()=>{
 const onSelect=vi.fn();
 render(<WorkspaceTabs capabilities={['diagnostics','file_write','full_terminal']} section="overview" onSelect={onSelect} endContent={<button type="button">独立控制</button>}/>);
 const nav=screen.getByRole('navigation',{name:'会话工作区'});
 const user=userEvent.setup();
 const overview=within(nav).getByRole('button',{name:'概览'});
 overview.focus();
 await user.keyboard('{End}');
 expect(within(nav).getByRole('button',{name:'网络转发'})).toHaveFocus();
 expect(overview).toHaveAttribute('aria-current','page');
 expect(onSelect).not.toHaveBeenCalled();
 await user.keyboard('{Enter}');
 expect(onSelect).toHaveBeenCalledExactlyOnceWith('network');
 expect(screen.getByRole('button',{name:'独立控制'})).toBeEnabled();
});

it('keeps four primary tabs with restricted grants and does not duplicate file-transfer navigation',async()=>{
  const onSelect=vi.fn();const user=userEvent.setup();
  const {rerender}=render(<WorkspaceTabs capabilities={['file_read']} section="overview" onSelect={onSelect}/>);
  const nav=screen.getByRole('navigation',{name:'会话工作区'});
  expect(within(nav).getAllByRole('button')).toHaveLength(4);
  await user.click(within(nav).getByRole('button',{name:'文件传输'}));expect(onSelect).toHaveBeenCalledWith('transfers');
  rerender(<WorkspaceTabs capabilities={['file_write']} section="transfers" onSelect={onSelect}/>);
  expect(within(nav).getByRole('button',{name:'文件传输'})).toHaveAttribute('aria-current','page');
  expect(screen.queryByRole('navigation',{name:'文件传输功能'})).toBeNull();expect(screen.queryByRole('button',{name:'变更审阅'})).toBeNull();
});

it('keeps all granted related tools in one menu and preserves restricted access/navigation',async()=>{
  const onSelect=vi.fn(),user=userEvent.setup();
  const {rerender}=render(<WorkspaceTabs capabilities={['diagnostics','predefined_action','browser','computer']} section="terminal" onSelect={onSelect} historyAvailable/>);
  const trigger=screen.getByRole('button',{name:'命令行工具'});
  await user.click(trigger);
  let menu=screen.getByRole('menu',{name:'命令行工具'});
  for(const label of ['终端','任务','自动化','环境诊断','浏览器','电脑操作','会话记录'])expect(within(menu).getByRole('menuitemradio',{name:label})).toBeEnabled();
  expect(menu.querySelectorAll('[role=menuitemradio]')).toHaveLength(7);
  await user.keyboard('{Escape}');
  expect(screen.queryByRole('menu',{name:'命令行工具'})).toBeNull();
  await user.click(trigger);
  await user.click(screen.getByRole('menuitemradio',{name:'电脑操作'}));
  expect(onSelect).toHaveBeenLastCalledWith('computer');
  rerender(<WorkspaceTabs capabilities={['diagnostics','computer']} section="computer" onSelect={onSelect}/>);
  await user.click(trigger);menu=screen.getByRole('menu',{name:'命令行工具'});
  expect(within(menu).getByRole('menuitemradio',{name:'电脑操作'})).toHaveAttribute('aria-checked','true');
  for(const label of ['自动化','浏览器','会话记录'])expect(within(menu).queryByRole('menuitemradio',{name:label})).toBeNull();
  await user.click(within(menu).getByRole('menuitemradio',{name:'终端'}));
  expect(onSelect).toHaveBeenLastCalledWith('terminal');
  rerender(<WorkspaceTabs capabilities={['file_read']} section="terminal" onSelect={onSelect}/>);
  await user.click(trigger);
  expect(screen.getAllByRole('menuitemradio').map(row=>row.getAttribute('aria-checked'))).toEqual(['true','false']);
});
