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
 expect(within(bar).getByText(/只读诊断、完整用户终端/)).toBeVisible();
 expect(within(bar).getByText('本次命令免重复审批')).toBeVisible();
 await user.keyboard('{Escape}');
 expect(summary.closest('details')).not.toHaveAttribute('open');
 expect(within(bar).getByText('本次命令免重复审批')).not.toBeVisible();
 await user.click(within(bar).getByRole('button',{name:'断开连接'}));
 expect(stop).toHaveBeenCalledOnce();
});

it('lets a keyboard user enter and scroll the full grant and return to its trigger',async()=>{
  render(<SessionControlBar label="目标端会话" state="协助中" remaining={60} capabilities={['文件只读']} onStop={()=>{}}/>);
  const user=userEvent.setup();
  const trigger=screen.getByLabelText('本次授权范围');
  await user.click(trigger); expect(trigger.closest('details')).toHaveAttribute('open'); await user.tab();
  expect(screen.getByRole('region',{name:'当前协助信息'})).toHaveFocus();
  await user.keyboard('{Escape}');
  expect(trigger).toHaveFocus(); expect(trigger.closest('details')).not.toHaveAttribute('open');
});
