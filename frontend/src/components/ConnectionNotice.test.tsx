import {render,screen} from '@testing-library/react';
import {afterEach,expect,it,vi} from 'vitest';
import {ConnectionNotice} from './ConnectionNotice';
import {createTauriBridge} from '../lib/bridge';
import {invoke} from '@tauri-apps/api/core';

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}));
afterEach(()=>vi.unstubAllGlobals());

it('explains an occupied connection from the real IPC bridge without retrying or stopping it',async()=>{
  vi.mocked(invoke).mockRejectedValueOnce('RequestConflict: stop the current connection first');
  vi.stubGlobal('__TAURI_INTERNALS__',{});
  const error=await createTauriBridge().createInvite().catch((cause:Error)=>cause);
  expect(error).toBeInstanceOf(Error);
  expect(error).toMatchObject({code:'REQUEST_CONFLICT'});
  render(<ConnectionNotice error={String(error)}/>);
  const notice=screen.getByRole('status');
  expect(notice).toHaveTextContent('已有协助或连接请求');
  expect(notice).toHaveTextContent('如需切换');
  expect(screen.getByRole('button',{name:/关闭提示/})).toBeVisible();
  expect(invoke).toHaveBeenCalledTimes(1);
});

it.each(['UnsupportedVendorCode: /private/key?token=SYNTHETIC_SECRET','读取消息失败：SYNTHETIC_SECRET', 'RequestConflict: SYNTHETIC_SECRET'])('does not display arbitrary error text in technical details',error=>{
  render(<ConnectionNotice error={error}/>);
  expect(document.body).not.toHaveTextContent('SYNTHETIC_SECRET');
});
