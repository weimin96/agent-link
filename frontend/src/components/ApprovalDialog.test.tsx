import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect,vi} from 'vitest';
import {ApprovalDialog} from './ApprovalDialog';
function Fixture({open=true,onDeny=()=>{}}:{open?:boolean;onDeny?:()=>void}){
  return <><button>Background</button>{open&&<ApprovalDialog requestKey="request" title="审批" onDeny={onDeny} onStop={()=>{}} footer={<button data-default-deny>拒绝</button>}>
    <details><summary>详情</summary><button>隐藏详情操作</button></details><button hidden>隐藏</button><button disabled>不可用</button>
  </ApprovalDialog>}</>;
}
it('excludes closed details and hidden controls and makes the background inert',async()=>{
  const {rerender}=render(<Fixture open={false}/>);
  const background=screen.getByText('Background');background.focus();
  rerender(<Fixture/>);
  const user=userEvent.setup();
  expect(background.closest('[inert]')).not.toBeNull();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
  // jsdom permits programmatic focus in collapsed details unlike a browser.
  // Simulate stale focus on that node: the trap must exclude it and recover
  // to the visible last action, then wrap without reaching the background.
  screen.getByText('隐藏详情操作').focus();
  await user.tab({shift:true});
  expect(screen.getByRole('button',{name:'立即停止整个协助'})).toHaveFocus();
  await user.tab();
  expect(screen.getByRole('button',{name:'关闭授权窗口并拒绝'})).toHaveFocus();
  await user.tab({shift:true});
  expect(screen.getByRole('button',{name:'立即停止整个协助'})).toHaveFocus();
  rerender(<Fixture open={false}/>);
  expect(background.closest('[inert]')).toBeNull();
  expect(background).toHaveFocus();
});
it('Escape denies only the current request and keyboard nav is not stolen by polling',async()=>{
  const onDeny=vi.fn();const {rerender}=render(<Fixture onDeny={onDeny}/>);
  const close=screen.getByRole('button',{name:'关闭授权窗口并拒绝'});close.focus();
  rerender(<Fixture onDeny={onDeny}/>);expect(close).toHaveFocus();
  await userEvent.setup().keyboard('{Escape}');
  expect(onDeny).toHaveBeenCalledTimes(1);
});

it('keeps emergency stop independent of a pending decision and retryable after uncertainty',async()=>{
  const onStop=vi.fn(),onDeny=vi.fn();
  const props={requestKey:'pending',title:'审批',onStop,onDeny,submitting:true,footer:<button data-default-deny disabled>拒绝</button>};
  const {rerender}=render(<ApprovalDialog {...props}>固定动作</ApprovalDialog>);
  const user=userEvent.setup();
  await user.keyboard('{Escape}');
  expect(onDeny).not.toHaveBeenCalled();
  const stop=screen.getByRole('button',{name:'立即停止整个协助'});expect(stop).toHaveAttribute('data-variant','danger');expect(stop).toHaveAttribute('data-size','md');
  await user.click(stop);
  expect(onStop).toHaveBeenCalledTimes(1);
  rerender(<ApprovalDialog {...props} stopping>固定动作</ApprovalDialog>);
  expect(screen.getByRole('button',{name:'正在停止协助…'})).toBeDisabled();
  rerender(<ApprovalDialog {...props} stopUnconfirmed>固定动作</ApprovalDialog>);
  expect(screen.getByRole('alert')).toHaveTextContent('无法确认会话是否已停止');
  await user.click(screen.getByRole('button',{name:'重试停止整个协助'}));
  expect(onStop).toHaveBeenCalledTimes(2);
});
