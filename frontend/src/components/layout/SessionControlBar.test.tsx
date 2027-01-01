import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {SessionControlBar} from './SessionControlBar';
it('exposes full grant in a keyboard-dismissible disclosure while stop is always accessible',async()=>{
 const stop=vi.fn();
 render(<SessionControlBar label="当前活跃会话控制" state="已暂停新操作" peer="很长的目标设备名称" remaining={1742} capabilities={['只读诊断','完整用户终端']} warning="本次命令免重复审批" onStop={stop}/>);
 const bar=screen.getByRole('region',{name:'当前活跃会话控制'});
 const user=userEvent.setup();const summary=within(bar).getByLabelText('本次授权范围');
 await user.click(summary);
 const grant=screen.getByRole('dialog',{name:'当前协助信息'});
 expect(within(grant).getByText(/只读诊断、完整用户终端/)).toBeVisible();
 expect(within(grant).getByText('本次命令免重复审批')).toBeVisible();
 await user.keyboard('{Escape}');
 expect(summary).toHaveAttribute('aria-expanded','false');
 expect(summary).toHaveFocus();
 expect(screen.queryByRole('dialog',{name:'当前协助信息'})).toBeNull();
 const stopButton=within(bar).getByRole('button',{name:'断开连接'});
 const compactLabel=stopButton.querySelector('.session-stop-label');
 const icon=stopButton.querySelector('svg');
 expect(compactLabel).toHaveTextContent('断开连接');
 expect(icon).not.toBeNull();
 expect(compactLabel?.contains(icon)).toBe(false);
 await user.click(stopButton);
 expect(stop).toHaveBeenCalledOnce();
});

it('lets a keyboard user enter and scroll the full grant and return to its trigger',async()=>{
  render(<SessionControlBar label="目标端会话" state="协助中" remaining={60} capabilities={['文件只读']} onStop={()=>{}}/>);
  const user=userEvent.setup();
  const trigger=screen.getByLabelText('本次授权范围');
  await user.click(trigger); expect(trigger).toHaveAttribute('aria-expanded','true'); await user.tab();
  expect(screen.getByRole('dialog',{name:'当前协助信息'})).toHaveFocus();
  await user.keyboard('{Escape}');
  expect(trigger).toHaveFocus(); expect(trigger).toHaveAttribute('aria-expanded','false');
});

it('keeps stop independent of the open grant and does not refocus after an outside action',async()=>{
 const user=userEvent.setup(),stop=vi.fn(),pause=vi.fn();
 render(<SessionControlBar label="会话控制" state="协助中" untilDisconnect capabilities={['文件只读']} onStop={stop} actions={<button type="button" onClick={pause}>暂停</button>}/>);
 const trigger=screen.getByLabelText('本次授权范围');
 await user.click(trigger);
 expect(screen.getByRole('dialog',{name:'当前协助信息'})).toBeVisible();
 await user.click(screen.getByRole('button',{name:'断开连接'}));
 expect(stop).toHaveBeenCalledExactlyOnceWith();
 expect(pause).not.toHaveBeenCalled();
 expect(trigger).toHaveAttribute('aria-expanded','false');
});
