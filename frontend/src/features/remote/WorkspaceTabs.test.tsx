import {act,render,screen,within} from '@testing-library/react';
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
 const sub=screen.getByRole('navigation',{name:'命令行功能'});
 await user.click(within(sub).getByRole('button',{name:'自动化'}));expect(navigate).toHaveBeenCalledWith('automation');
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

it('reveals additional destinations by scrolling, without switching the active workspace',async()=>{
 const onSelect=vi.fn();
 render(<WorkspaceTabs capabilities={['diagnostics','file_write','full_terminal']} section="overview" onSelect={onSelect}/>);
 const nav=screen.getByRole('navigation',{name:'会话工作区'});
 const shell=nav.parentElement!;
 Object.defineProperty(shell,'clientWidth',{configurable:true,value:200});
 Object.defineProperty(nav,'clientWidth',{configurable:true,value:136});
 Object.defineProperty(nav,'scrollWidth',{configurable:true,value:510});
 const scrollBy=vi.fn();nav.scrollBy=scrollBy;
 await act(async()=>window.dispatchEvent(new Event('resize')));
 const next=screen.getByRole('button',{name:'向后滚动工作区导航'});
 expect(next).toBeEnabled();
 expect(screen.getByRole('button',{name:'向前滚动工作区导航'})).toBeDisabled();
 await userEvent.setup().click(next);
 expect(scrollBy).toHaveBeenCalledOnce();
 expect(onSelect).not.toHaveBeenCalled();
 await act(async()=>{nav.scrollLeft=374;nav.dispatchEvent(new Event('scroll'));});
 expect(next).toBeDisabled();
 expect(within(nav).getByRole('button',{name:'概览'})).toHaveAttribute('aria-current','page');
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
