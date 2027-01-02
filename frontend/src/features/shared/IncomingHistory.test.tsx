import {act,render,screen} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import type {IncomingOperation} from '../../lib/types';
import {IncomingHistory} from './IncomingHistory';

const row:IncomingOperation={event_id:'fixture',host_connection_id:"local-grant-fixture",session_id:'session',request_id:'request',peer_device_id:'peer',peer_name:'合成设备',action:'computer_operate',outcome:'dispatched',at:new Date().toISOString()};
it('ignores stale read results when the source changed and shows truthful state',async()=>{
  let finish!:(value:IncomingOperation[])=>void;
  const slow=vi.fn(()=>new Promise<IncomingOperation[]>(res=>{finish=res;}));
  const fresh=vi.fn(async()=>[{...row,event_id:'fresh',peer_name:'新设备'}]);
  const {rerender}=render(<IncomingHistory connected read={slow}/>);
  rerender(<IncomingHistory connected read={fresh}/>);
  expect(await screen.findByText('新设备')).toBeVisible();
  expect(screen.getByText('新设备').closest('article')).toHaveAttribute('data-variant','plain');
  expect(screen.getByText('已发送输入')).toBeVisible();
  await act(async()=>finish([row]));
  expect(screen.queryByText('合成设备')).toBeNull();
  rerender(<IncomingHistory connected={false} read={fresh}/>);
  expect(screen.getByText('桌面核心未连接')).toBeVisible();
  expect(screen.queryByText('新设备')).toBeNull();
});

it('filters only the real current seven-day records and refreshes without inventing completion',async()=>{
  const {default:userEvent}=await import('@testing-library/user-event');
  const read=vi.fn(async()=>[
    {...row,event_id:'sent',request_id:'sent',action:'terminal_input' as const,outcome:'dispatched' as const},
    {...row,event_id:'done',request_id:'done',peer_name:'另一设备',outcome:'confirmed' as const},
    {...row,event_id:'failed',request_id:'failed',peer_name:'另一设备',outcome:'failed' as const},
  ]);
  const user=userEvent.setup();render(<IncomingHistory connected read={read}/>);
  await screen.findByText('已发送输入');
  await user.click(screen.getByRole('radio',{name:'已确认 (1)'}));
  expect(screen.queryByText('已发送输入')).toBeNull();
  expect(screen.getByText('另一设备')).toBeVisible();
  await user.click(screen.getByRole('radio',{name:'全部记录 (3)'}));
  await user.type(screen.getByLabelText('设备名称'),'合成设备');
  expect(screen.queryByText('另一设备')).toBeNull();
  expect(screen.getByText('已发送输入')).toBeVisible();
  await user.click(screen.getByRole('button',{name:'刷新'}));
  expect(read).toHaveBeenCalledTimes(2);
  expect(await screen.findByText('已发送输入')).toBeVisible();
});

it('pauses passive history refresh while hidden and reconciles immediately after focus',async()=>{
  vi.useFakeTimers();
  let shown=true;
  const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
  const read=vi.fn(async()=>[row]),view=render(<IncomingHistory connected read={read}/>);
  try{
    await act(async()=>{await Promise.resolve();});expect(read).toHaveBeenCalledTimes(1);
    act(()=>{shown=false;document.dispatchEvent(new Event('visibilitychange'));});
    await act(async()=>vi.advanceTimersByTimeAsync(30000));expect(read).toHaveBeenCalledTimes(1);
    await act(async()=>{shown=true;window.dispatchEvent(new Event('focus'));await Promise.resolve();});
    expect(read).toHaveBeenCalledTimes(2);
    await act(async()=>vi.advanceTimersByTimeAsync(5000));expect(read).toHaveBeenCalledTimes(3);
  }finally{view.unmount();visibility.mockRestore();vi.useRealTimers();}
});

it('shows the same confirmed file details and safe terminal byte count in the full record',async()=>{
 render(<IncomingHistory connected read={async()=>[{...row,action:'file_receive',outcome:'confirmed',detail:{object_name:'report.txt',bytes:2048}},{...row,event_id:'input',request_id:'input',action:'terminal_input',outcome:'dispatched',detail:{bytes:8}}]}/>);
 expect(await screen.findByText('report.txt · 2.0 KB')).toBeVisible();
 expect(await screen.findByText('已发送 8 B')).toBeVisible();
});
