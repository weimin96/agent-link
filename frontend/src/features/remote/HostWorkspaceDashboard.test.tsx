import {act,fireEvent,render,screen,within} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import type {ActiveSession,IncomingOperation} from '../../lib/types';
import {HostWorkspaceDashboard} from './HostWorkspaceDashboard';

const host:ActiveSession={role:'host',sessionId:'session',peerDeviceId:'peer',peerAlias:'测试设备',state:'active',capabilities:['file_read'],expiresAt:'',untilDisconnect:true};
const receipt:IncomingOperation={event_id:'one',host_connection_id:'incoming',session_id:'session',request_id:'request',peer_device_id:'peer',peer_name:'测试设备',action:'file_send',outcome:'confirmed',at:new Date(Date.now()-2000).toISOString()};
it('shows only the exact peer and session, de-duplicates receipts and preserves uncertain outcomes',async()=>{
  const read=vi.fn(async()=>[receipt,{...receipt,event_id:'latest',outcome:'unconfirmed' as const,at:new Date(Date.now()-1000).toISOString()},
    {...receipt,peer_device_id:'other',action:'terminal_open' as const},{...receipt,session_id:'old',action:'network_forward' as const},
    {...receipt,action:'task_start' as const,at:new Date(Date.now()-10*86400e3).toISOString()}]);
  const history=vi.fn();render(<HostWorkspaceDashboard session={host} directory="/Work" connected read={read} onViewHistory={history}/>);
  expect(await screen.findByText('结果待核实')).toBeVisible();
  const recent=within(screen.getByRole('region',{name:'对方最近操作'}));
  expect(recent.getAllByRole('listitem')).toHaveLength(1);expect(recent.getByText('读取文件')).toBeVisible();
  expect(screen.getByText('/Work')).toBeVisible();expect(screen.getByText('文件只读')).toBeVisible();
  expect(screen.queryByText('打开命令行')).toBeNull();expect(screen.queryByText('文件写入')).toBeNull();
  fireEvent.click(recent.getByRole('button',{name:'全部记录'}));expect(history).toHaveBeenCalledOnce();
});
it('discards in-flight results across session, peer, disconnect and controller transitions',async()=>{
  let finish!:(r:IncomingOperation[])=>void;
  const slow=vi.fn(()=>new Promise<IncomingOperation[]>(r=>{finish=r;}));
  const fresh=vi.fn(async()=>[{...receipt,peer_device_id:'other',session_id:'new',action:'file_receive' as const}]);
  const {rerender}=render(<HostWorkspaceDashboard session={host} connected read={slow}/>);
  expect(screen.getByText('正在读取操作记录…')).toBeVisible();
  rerender(<HostWorkspaceDashboard session={{...host,sessionId:'new',peerDeviceId:'other'}} connected read={fresh}/>);
  expect(await screen.findByText('接收文件')).toBeVisible();
  await act(async()=>finish([receipt]));expect(screen.queryByText('读取文件')).toBeNull();
  rerender(<HostWorkspaceDashboard session={host} connected={false} read={fresh}/>);
  expect(screen.getByText('桌面核心未连接')).toBeVisible();expect(screen.queryByText('接收文件')).toBeNull();
  rerender(<HostWorkspaceDashboard session={{...host,role:'controller'}} connected read={fresh}/>);
  expect(screen.queryByRole('region',{name:'被协助端会话概况'})).toBeNull();expect(fresh).toHaveBeenCalledOnce();
});
it('distinguishes empty, failed and unavailable history from an unknown or paused admission',async()=>{
  const paused={...host,newOperationsPaused:true,capabilities:[]};
  const {rerender}=render(<HostWorkspaceDashboard session={paused} connected read={async()=>[]} directory="/not-granted"/>);
  expect(await screen.findByText('本次会话暂无操作记录')).toBeVisible();
  expect(screen.getByText('已暂停')).toBeVisible();expect(screen.queryByText('/not-granted')).toBeNull();
  rerender(<HostWorkspaceDashboard session={{...host,readiness:{state:'active',target_admission:'unknown',operations:{}}}} connected read={async()=>{throw Error('local read failed')}}/>);
  expect(await screen.findByText('操作记录暂时无法读取')).toBeVisible();
  expect(screen.getByText('待确认')).toBeVisible();expect(screen.queryByText('可申请')).toBeNull();
  rerender(<HostWorkspaceDashboard session={host} connected/>);
  expect(screen.getByText('当前客户端不支持操作记录')).toBeVisible();
});
it('does not poll while hidden, discards hidden in-flight results, and stops when unmounted',async()=>{
  vi.useFakeTimers();let visible=true;
  const spy=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>visible?'visible':'hidden');
  let finish!:(r:IncomingOperation[])=>void;
  const read=vi.fn<()=>Promise<IncomingOperation[]>>().mockImplementationOnce(()=>new Promise(r=>{finish=r;})).mockResolvedValue([]);
  const {unmount}=render(<HostWorkspaceDashboard session={host} connected read={read}/>);
  try{
    expect(read).toHaveBeenCalledTimes(1);
    act(()=>{visible=false;document.dispatchEvent(new Event('visibilitychange'));});
    await act(async()=>finish([receipt]));
    expect(screen.queryByText('读取文件')).toBeNull();
    await act(async()=>vi.advanceTimersByTimeAsync(30000));expect(read).toHaveBeenCalledTimes(1);
    await act(async()=>{visible=true;document.dispatchEvent(new Event('visibilitychange'));});
    expect(screen.getByText('本次会话暂无操作记录')).toBeVisible();expect(read).toHaveBeenCalledTimes(2);
    await act(async()=>vi.advanceTimersByTimeAsync(5000));expect(read).toHaveBeenCalledTimes(3);
    unmount();await vi.advanceTimersByTimeAsync(10000);expect(read).toHaveBeenCalledTimes(3);
  }finally{unmount();spy.mockRestore();vi.useRealTimers();}
});

it('shows confirmed file details alongside status and time',async()=>{
 render(<HostWorkspaceDashboard session={host} connected read={async()=>[{...receipt,detail:{object_name:'report.txt',bytes:2048}}]}/>);
 expect(await screen.findByText('report.txt · 2.0 KB')).toBeVisible();
});
