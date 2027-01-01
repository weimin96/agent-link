import {act,fireEvent,render,screen,within} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import {useState} from 'react';
import {Notification,NotificationProvider} from './NotificationProvider';
import {OperationNotice} from './OperationNotice';
import {ConnectionNotice} from './ConnectionNotice';
import {AppShell} from './layout/AppShell';
import type {NavTab} from '../lib/types';

function ExplicitReceipt({onDismiss,remoteAcknowledged=false}:{onDismiss:()=>void;remoteAcknowledged?:boolean}){
  return <Notification source="manual-receipt" content={{title:'需要核对的回执',tone:'success',closeLabel:'关闭核对提示',tooltip:remoteAcknowledged?'对端已确认':'本机已确认'}} onDismiss={onDismiss}/>;
}
const close=(title:string)=>screen.getByRole('button',{name:'关闭提示：'+title});
it('dismisses a stable polled notice without clearing the truth or resurrecting it on navigation',async()=>{
  const snapshot='REQUEST_CONFLICT: stop the current connection first';
  function Fixture(){
    const [tab,setTab]=useState<NavTab>('assist');
    return <AppShell toolbar={null} sessionControls={null} overlays={null} workspace={false} activeTab={tab} onNavigate={setTab}>
      <div key={tab}><p>连接状态仍待核实</p><ConnectionNotice error={snapshot} snapshot/></div>
    </AppShell>;
  }
  render(<Fixture/>);
  expect(await screen.findByText('已有协助或连接请求')).toBeVisible();
  expect(screen.getByRole('complementary',{name:'通知'})).not.toBeNull();
  expect(screen.getByRole('main')).not.toHaveTextContent('已有协助或连接请求');
  fireEvent.click(close('已有协助或连接请求'));
  expect(screen.queryByText('已有协助或连接请求')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'插件中心'}));
  expect(screen.queryByText('已有协助或连接请求')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'远程协助'}));
  expect(screen.getByText('连接状态仍待核实')).toBeVisible();
  expect(screen.queryByText('已有协助或连接请求')).toBeNull();
});
it('keeps several independent results and reissues a true new operation only after it clears',()=>{
  const {rerender}=render(<NotificationProvider>
    <OperationNotice source="one" message="文件已传输" tone="success"/>
    <OperationNotice source="two" error="NETWORK_FAILURE"/>
  </NotificationProvider>);
  const list=screen.getByRole('complementary',{name:'通知'});
  expect(within(list).getByRole('alert')).toHaveTextContent('网络连接异常');
  expect(within(list).getByRole('status')).toHaveTextContent('文件已传输');
  fireEvent.click(close('文件已传输'));
  expect(screen.queryByText('文件已传输')).toBeNull();
  expect(screen.getByText('网络连接异常')).toBeVisible();
  rerender(<NotificationProvider><OperationNotice source="one" message={null}/><OperationNotice source="two" error="NETWORK_FAILURE"/></NotificationProvider>);
  rerender(<NotificationProvider><OperationNotice source="one" message="文件已传输" tone="success"/><OperationNotice source="two" error="NETWORK_FAILURE"/></NotificationProvider>);
  expect(screen.getByText('文件已传输')).toBeVisible();
  expect(screen.getAllByText('网络连接异常')).toHaveLength(1);
});
it('does not dismiss automatically or move focus, and does not expose raw technical secrets',()=>{
  const callback=vi.fn();
  const {rerender}=render(<NotificationProvider><button>继续操作</button><ConnectionNotice error=""/></NotificationProvider>);
  const button=screen.getByRole('button',{name:'继续操作'});button.focus();
  vi.useFakeTimers();
  try{
    rerender(<NotificationProvider><button>继续操作</button>
      <ConnectionNotice error="REQUEST_CONFLICT: /secret/key?token=SYNTHETIC_SECRET"/><ExplicitReceipt onDismiss={callback}/>
    </NotificationProvider>);
    expect(button).toHaveFocus();
    expect(screen.getByText('需要核对的回执')).toBeVisible();
    expect(document.body).not.toHaveTextContent('SYNTHETIC_SECRET');
    act(()=>vi.advanceTimersByTime(60000));
    expect(callback).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button',{name:'关闭核对提示'}));
    expect(callback).toHaveBeenCalledOnce();
    expect(screen.queryByText('需要核对的回执')).toBeNull();
  }finally{vi.useRealTimers();}
});
it('updates truthful receipt acknowledgement without stacking duplicate notices',async()=>{
  const {rerender}=render(<NotificationProvider><ExplicitReceipt onDismiss={()=>{}}/></NotificationProvider>);
  rerender(<NotificationProvider><ExplicitReceipt remoteAcknowledged onDismiss={()=>{}}/></NotificationProvider>);
  expect(screen.getAllByText('需要核对的回执')).toHaveLength(1);
  const heading=screen.getByText('需要核对的回执').closest('.toast-copy')!;
  expect(heading).not.toHaveAttribute('title');
  fireEvent.focus(heading);
  expect(await screen.findByRole('tooltip')).toHaveTextContent('对端已确认');
});
it('expires ordinary success after five seconds without focus changes, but retains persistent results',()=>{
  vi.useFakeTimers();
  try {
    const {rerender}=render(<NotificationProvider><button>继续操作</button><OperationNotice source="one" message="文件已传输" tone="success"/><OperationNotice source="two" error="NETWORK_FAILURE"/><OperationNotice source="three" message="等待核实" tone="ended"/><ExplicitReceipt onDismiss={()=>{}}/></NotificationProvider>);
    const action=screen.getByRole('button',{name:'继续操作'});action.focus();
    act(()=>vi.advanceTimersByTime(4999));
    expect(screen.getByText('文件已传输')).toBeVisible();
    act(()=>vi.advanceTimersByTime(1));
    expect(screen.queryByText('文件已传输')).toBeNull();
    expect(screen.getByText('网络连接异常')).toBeVisible();
    expect(screen.getByText('等待核实')).toBeVisible();
    expect(screen.getByText('需要核对的回执')).toBeVisible();
    expect(action).toHaveFocus();
    rerender(<NotificationProvider><button>继续操作</button><OperationNotice source="one" message="文件已传输" tone="success" snapshot/></NotificationProvider>);
    expect(screen.queryByText('文件已传输')).toBeNull();
  } finally{vi.useRealTimers();}
});
it('pauses a success while hovered or focused and resumes after leaving',()=>{
  vi.useFakeTimers();
  try{
    render(<NotificationProvider><OperationNotice source="save" message="保存成功" tone="success"/><button>继续操作</button></NotificationProvider>);
    const closeButton=close('保存成功');
    const card=closeButton.closest('[data-wii-toast]')!;
    fireEvent.mouseEnter(card);
    act(()=>vi.advanceTimersByTime(10000));
    expect(closeButton).toBeVisible();
    fireEvent.mouseLeave(card);
    act(()=>closeButton.focus());
    act(()=>vi.advanceTimersByTime(10000));
    expect(closeButton).toHaveFocus();
    act(()=>screen.getByRole('button',{name:'继续操作'}).focus());
    act(()=>vi.advanceTimersByTime(4999));
    expect(closeButton).toBeVisible();
    act(()=>vi.advanceTimersByTime(1));
    expect(screen.queryByText('保存成功')).toBeNull();
  }finally{vi.useRealTimers();}
});
it('shows a count for a backlog without dropping active errors from the scrollable list',()=>{
  render(<NotificationProvider>{Array.from({length:7},(_,i)=><OperationNotice key={i} source={'error-'+i} error="NETWORK_FAILURE"/>)}</NotificationProvider>);
  const stack=screen.getByRole('complementary',{name:'通知'});
  expect(within(stack).getByText('7 条通知')).toBeVisible();
  expect(within(stack).getAllByRole('alert')).toHaveLength(7);
  fireEvent.click(within(stack).getAllByRole('button',{name:'关闭提示：网络连接异常'})[0]!);
  expect(within(stack).getByText('6 条通知')).toBeVisible();
  expect(within(stack).getAllByRole('alert')).toHaveLength(6);
});
it('expires standalone success too, without letting a previous timer dismiss a new receipt',()=>{
  vi.useFakeTimers();
  try{
    const {rerender}=render(<OperationNotice source="receipt" message="第一份文件已传输" tone="success"/>);
    act(()=>vi.advanceTimersByTime(4000));
    rerender(<OperationNotice source="receipt" message="第二份文件已传输" tone="success"/>);
    act(()=>vi.advanceTimersByTime(1000));
    expect(screen.getByText('第二份文件已传输')).toBeVisible();
    act(()=>vi.advanceTimersByTime(4000));
    expect(screen.queryByText('第二份文件已传输')).toBeNull();
  } finally{vi.useRealTimers();}
});

it('renders the real common WiUI status icon, title, description and dismissal controls for each tone',()=>{
  render(<NotificationProvider><OperationNotice source="danger" error="PERMISSION_DENIED"/><OperationNotice source="end" message="会话已结束" tone="ended"/><OperationNotice source="success" message="保存成功" tone="success"/></NotificationProvider>);
  const danger=screen.getByRole('alert');expect(danger).toHaveAttribute('data-variant','danger');
  expect(danger.querySelector('.wii-toast-icon')).not.toBeNull();expect(danger.querySelector('.wii-toast-description')).toHaveTextContent('请查看本次协助');
  expect(danger.querySelector('[data-wii-toast-dismiss]')).toBe(close('此操作未获授权'));
  expect(screen.getByText('会话已结束').closest('[data-wii-toast]')).toHaveAttribute('data-variant','warning');
  expect(screen.getByText('保存成功').closest('[data-wii-toast]')).toHaveAttribute('data-variant','success');
  expect(screen.queryByText('技术详情')).not.toBeInTheDocument();
});

it('does not treat automatic expiration as a user acknowledgement or revive a dismissed source',()=>{
  vi.useFakeTimers();
  try{
    const acknowledgement=vi.fn();
    const notice={title:'操作成功',tone:'success'} as const;
    const {rerender}=render(<NotificationProvider><Notification source="event" content={notice} onDismiss={acknowledgement}/></NotificationProvider>);
    act(()=>vi.advanceTimersByTime(5000));
    expect(acknowledgement).not.toHaveBeenCalled();
    expect(screen.queryByText('操作成功')).toBeNull();
    rerender(<NotificationProvider><Notification source="event" content={{...notice}} onDismiss={acknowledgement}/></NotificationProvider>);
    expect(screen.queryByText('操作成功')).toBeNull();
    rerender(<NotificationProvider><Notification source="event" content={null} onDismiss={acknowledgement}/></NotificationProvider>);
    rerender(<NotificationProvider><Notification source="event" content={notice} onDismiss={acknowledgement}/></NotificationProvider>);
    fireEvent.click(close('操作成功'));
    expect(acknowledgement).toHaveBeenCalledOnce();
    expect(screen.queryByText('操作成功')).toBeNull();
  }finally{vi.useRealTimers();}
});

it('uses WiUI title and summary while exposing technical detail only on deliberate expansion',()=>{
  render(<NotificationProvider><ConnectionNotice error="REQUEST_CONFLICT: stop the current connection first"/></NotificationProvider>);
  const notice=screen.getByRole('status');
  expect(notice).toHaveTextContent('如需切换');
  expect(screen.getByText(/请先查看当前协助/)).not.toHaveClass('sr-only');
  expect(screen.queryByText('技术详情')).toBeNull();
  const expand=screen.getByRole('button',{name:'查看通知详情：已有协助或连接请求'});
  expect(expand).toHaveAttribute('aria-expanded','false');
  expand.focus();
  fireEvent.click(expand);
  expect(screen.getByRole('button',{name:'收起通知详情：已有协助或连接请求'})).toHaveAttribute('aria-expanded','true');
  expect(screen.getByText(/请先查看当前协助/)).not.toHaveClass('sr-only');
  expect(screen.getByText('技术详情')).toBeVisible();
  expect(screen.getByText(/REQUEST_CONFLICT · CURRENT_CONNECTION/)).toBeVisible();
  fireEvent.click(screen.getByRole('button',{name:'收起通知详情：已有协助或连接请求'}));
  expect(screen.queryByText('技术详情')).toBeNull();
  expect(screen.getByText(/请先查看当前协助/)).not.toHaveClass('sr-only');
  expect(close('已有协助或连接请求')).toBeVisible();
});

it('keeps a long status title available on demand and short success bars free of detail controls',()=>{
  render(<NotificationProvider><OperationNotice source="long" message="此次任务的结果尚未确认，请在目标设备查看明确回执，切勿自动重复执行。"/><OperationNotice source="short" message="已保存" tone="success"/></NotificationProvider>);
  expect(screen.queryByRole('button',{name:'查看通知详情：已保存'})).toBeNull();
  const details=screen.getByRole('button',{name:/查看通知详情：此次任务/});
  fireEvent.click(details);
  expect(screen.getByText(/此次任务的结果/).closest('[data-wii-toast]')).toHaveAttribute('data-expanded','true');
  expect(screen.getByRole('button',{name:/收起通知详情：此次任务/})).toBeVisible();
});

it('resolves only the source whose fresh observation was confirmed',()=>{
  const {rerender}=render(<NotificationProvider><Notification source="read" content={{title:'连接状态待核实',tone:'status'}}/><OperationNotice source="unrelated" error="NETWORK_FAILURE"/></NotificationProvider>);
  expect(screen.getByText('连接状态待核实')).toBeVisible();
  expect(screen.getByText('网络连接异常')).toBeVisible();
  rerender(<NotificationProvider><Notification source="read" content={null} resolved/><OperationNotice source="unrelated" error="NETWORK_FAILURE"/></NotificationProvider>);
  expect(screen.queryByText('连接状态待核实')).not.toBeInTheDocument();
  expect(screen.getByText('网络连接异常')).toBeVisible();
});

it('expires ordinary status without extending an unchanged polled event; keeps uncertain and authorization results',()=>{
  vi.useFakeTimers();
  try{
    const renderNotices=()=> <NotificationProvider>
      <OperationNotice source="ordinary" snapshot message="已请求取消"/>
      <OperationNotice source="manual-status" message="请核对转发结果" permanent/>
      <OperationNotice source="unknown" error="STATE_UNKNOWN" snapshot/>
      <OperationNotice source="permission" error="PERMISSION_DENIED"/>
      <Notification source="session" content={{title:'授权已改变',tone:'ended'}}/>
    </NotificationProvider>;
    const {rerender}=render(renderNotices());
    expect(screen.getByRole('complementary',{name:'通知'})).toHaveAttribute('data-placement','bottom-end');
    act(()=>vi.advanceTimersByTime(2000));
    rerender(renderNotices());
    act(()=>vi.advanceTimersByTime(2999));
    expect(screen.getByText('已请求取消')).toBeVisible();
    act(()=>vi.advanceTimersByTime(1));
    expect(screen.queryByText('已请求取消')).toBeNull();
    rerender(renderNotices());
    act(()=>vi.advanceTimersByTime(30000));
    expect(screen.queryByText('已请求取消')).toBeNull();
    for(const title of ['请核对转发结果','操作结果待确认','此操作未获授权','授权已改变'])expect(screen.getByText(title)).toBeVisible();
  }finally{vi.useRealTimers();}
});

it('pauses an ordinary status on hover and resumes its remaining time without resetting',()=>{
  vi.useFakeTimers();
  try{
    render(<NotificationProvider><OperationNotice source="status" message="普通提示"/></NotificationProvider>);
    const card=screen.getByText('普通提示').closest('[data-wii-toast]')!;
    act(()=>vi.advanceTimersByTime(2000));
    fireEvent.mouseEnter(card);
    act(()=>vi.advanceTimersByTime(15000));
    expect(screen.getByText('普通提示')).toBeVisible();
    fireEvent.mouseLeave(card);
    act(()=>vi.advanceTimersByTime(2999));expect(screen.getByText('普通提示')).toBeVisible();
    act(()=>vi.advanceTimersByTime(1));expect(screen.queryByText('普通提示')).toBeNull();
  }finally{vi.useRealTimers();}
});
