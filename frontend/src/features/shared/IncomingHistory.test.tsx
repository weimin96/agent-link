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
  expect(screen.getByText('已发送输入')).toBeVisible();
  await act(async()=>finish([row]));
  expect(screen.queryByText('合成设备')).toBeNull();
  rerender(<IncomingHistory connected={false} read={fresh}/>);
  expect(screen.getByText('桌面核心未连接')).toBeVisible();
  expect(screen.queryByText('新设备')).toBeNull();
});
