import {afterEach,describe,expect,it,vi} from 'vitest';
import {render,screen,within,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {invoke} from '@tauri-apps/api/core';
import {App} from '../../App';
import {createTauriBridge} from '../../lib/bridge';

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn(),isTauri:()=>true}));
vi.mock('@tauri-apps/api/event',()=>({listen:vi.fn(async()=>()=>{})}));
const nativeError='UnsupportedVersion: RELAY_ASSISTANCE_UPGRADE_REQUIRED';
const id='11111111-1111-4111-8111-111111111111';
const target='22222222-2222-4222-8222-222222222222';
const appState={device_id:id,local_fingerprint:'fixture',network_policy:'auto',relay_url:'https://relay.example.test',relay_status:'connected',
 active_session:null,pending_approval:null,pending_fingerprint:null,pending_operation:null,busy:false,connection_error:null,
 resources:{project_root:null,allow_file_write:false,actions_file:null,task_db:null},tasks:[],transfers:[],audit_events:[]};
function app(rejection=nativeError){
  vi.stubGlobal('__TAURI_INTERNALS__',{});
  const mock=vi.mocked(invoke).mockImplementation(async(command,args)=>{
    if(command==='get_app_state_delta')return {epoch:'test',revision:1,changes:appState};
    if(command==='shared_sessions')return {sessions:[]};
    if(command==='shared_watch_changes')return new Promise(()=>{});
    if(command==='shared_devices')return {devices:[],manager_running:true};
    if(command==='shared_history')return {receipts:[],events:[],pending_actions:[]};
    if(command==='remembered_host'&&(args as {action?:string})?.action==='status')return {device_id:id,listening:false,enabled:false};
    if(['remembered_host','create_invite','start_shared_connect'].includes(command))throw rejection;
    return [];
  });
  render(<App bridge={createTauriBridge()}/>);
  return {mock,user:userEvent.setup()};
}
afterEach(()=>{vi.unstubAllGlobals();vi.resetAllMocks();});
describe('relay upgrade notice through native invocation',()=>{
  it('temporary code generation reports missing relay support without showing a code',async()=>{
    const {mock,user}=app();
    const generate=await screen.findByRole('button',{name:'生成一次性协助码'});
    await waitFor(()=>expect(generate).toBeEnabled());
    await user.click(generate);
    expect(await screen.findByText('中继版本需要升级')).toBeVisible();
    expect(screen.getByRole('alert')).toHaveTextContent('请让管理员升级中继');
    expect(screen.queryByTestId('invite-code-value')).toBeNull();
    expect(document.body).not.toHaveTextContent(nativeError);
    expect(mock.mock.calls.filter(([cmd])=>cmd==='create_invite')).toHaveLength(1);
  });
  it('long code enable uses the same reason, remains closed, and never reveals a secret',async()=>{
    const {mock,user}=app();
    const long=within(await screen.findByRole('region',{name:'本机长期协助码'}));
    await waitFor(()=>expect(long.getByRole('button',{name:'启用长期码'})).toBeEnabled());
    await user.click(long.getByRole('button',{name:'启用长期码'}));
    const notifications=within(await screen.findByRole('complementary',{name:'通知'}));
    expect(await notifications.findByText('中继版本需要升级')).toBeVisible();
    expect(notifications.getByRole('alert')).toHaveTextContent('请让管理员升级中继');
    await waitFor(()=>expect(long.getByText('已关闭')).toBeVisible());
    expect(long.queryByLabelText('长期协助码')).toBeNull();
    expect(document.body).not.toHaveTextContent(nativeError);
    expect(mock.mock.calls.filter(([cmd,args])=>cmd==='remembered_host'&&(args as {action:string}).action==='listen')).toHaveLength(1);
  });
  it('target claim likewise reports the relay configuration requirement before opening a workspace',async()=>{
    const {mock,user}=app();
    const button=await screen.findByRole('button',{name:'连接设备'});
    await waitFor(()=>expect(button).toBeEnabled());
    await user.type(screen.getByPlaceholderText('输入对方设备 ID'),target);
    await user.type(screen.getByPlaceholderText('输入临时或长期协助码'),'AAAA-BBBB-CCCC');
    await user.click(button);
    expect(await screen.findByText('中继版本需要升级')).toBeVisible();
    expect(mock.mock.calls.filter(([cmd])=>cmd==='start_shared_connect')).toHaveLength(1);
    expect(mock.mock.calls.some(([cmd])=>cmd==='start_connect')).toBe(false);
  });
  it.each([
    ['RequestConflict: stop the current connection first','已有协助或连接请求'],
    ['PermissionDenied: fixture-secret','此操作未获授权'],
  ])('does not mistake %s for a required relay upgrade',async(cause,title)=>{
    const {user}=app(cause);
    const generate=await screen.findByRole('button',{name:'生成一次性协助码'});
    await waitFor(()=>expect(generate).toBeEnabled());
    await user.click(generate);
    expect(await screen.findByText(title)).toBeVisible();
    expect(screen.queryByText('中继版本需要升级')).toBeNull();
    expect(document.body).not.toHaveTextContent('fixture-secret');
  });
});
