import {render,screen} from '@testing-library/react';
import {StrictMode} from 'react';
import {expect,it,vi} from 'vitest';
import {DisconnectNotice} from './DisconnectNotice';
import {NotificationProvider} from '../NotificationProvider';
it.each([false,true])('settles a confirmed normal stop once without any toast (peer acknowledgement %s)',remoteAcknowledged=>{
  const settle=vi.fn();
  const {rerender}=render(<StrictMode><NotificationProvider><DisconnectNotice onDismiss={settle} remoteAcknowledged={remoteAcknowledged}/></NotificationProvider></StrictMode>);
  expect(settle).toHaveBeenCalledOnce();
  expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
  expect(screen.queryByText('已断开连接')).toBeNull();
  const replacement=vi.fn();
  rerender(<StrictMode><NotificationProvider><DisconnectNotice onDismiss={replacement} remoteAcknowledged/></NotificationProvider></StrictMode>);
  expect(settle).toHaveBeenCalledOnce();expect(replacement).not.toHaveBeenCalled();
});
