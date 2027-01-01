import {act,render,renderHook,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,it,expect,vi,beforeEach} from 'vitest';
import {SharedWorkspaceView,useSharedSessionModel} from './SharedCliWorkspace';
import {SessionControlBar} from '../../components/layout/SessionControlBar';
import {DisconnectNotice} from '../../components/layout/DisconnectNotice';
import type {LocalBrowser} from '../../lib/localBrowser';
import type {SharedCliApi,SharedCliSession,SharedCliTask,SharedDeviceDirectory} from '../../lib/types';

// Exercise the real embedded view with the same model/stop controls as App,
 // not the retired standalone connection form.
function EmbeddedWorkspace({api,preferredSessionId,localBrowser}:{api:SharedCliApi;preferredSessionId?:string|null;localBrowser?:LocalBrowser}){
  const model=useSharedSessionModel(api,preferredSessionId);
  const stopId=model.stopFences[0]??model.current?.session_id;
  const fenced=!!stopId&&model.stopFences.includes(stopId);
  return <>
    {(model.current||fenced)&&<SessionControlBar label="当前活跃会话控制" state={fenced?'无法确认会话是否已停止':'协助进行中'}
      peer={model.current?.target_alias??model.current?.target_fingerprint}
      stopLabel={fenced?'重试停止协助':'断开连接'} stopPending={model.stopPending} onStop={stopId?()=>void model.stop(stopId):undefined}/>}
    {model.noticeKind==='unconfirmed'&&<p role="status">{model.notice}</p>}
    {model.noticeKind==='confirmed'&&<DisconnectNotice onDismiss={model.dismissConfirmedNotice}/>}
    <SharedWorkspaceView api={api} model={model} localBrowser={localBrowser}/>
  </>;
}
function fixture(){
  const session:SharedCliSession={session_id:'shared-1',target_device_id:'device',target_fingerprint:'ABCD-EF01-2222',transport_mode:'wss',granted_capabilities:['diagnostics','predefined_action']};
  const task:SharedCliTask={session_id:session.session_id,task_id:'remote-task',request_id:'request',action_name:'build-check',history_read_only:false,state:'running',exit_code:null,last_observed_ms:Date.now()};
  let sessions=[session];
  const api:SharedCliApi={
    sessions:vi.fn(async()=>({sessions})),
    tasks:vi.fn(async()=>({tasks:[task],omitted:0})),
    actions:vi.fn(async()=>[{name:'build-check',description:'build',required_capability:'predefined_action' as const,allow_extra_args:false,is_high_privilege:true}]),
    run:vi.fn(async()=>({task_id:'from-gui',state:'accepted'})),
    observe:vi.fn(async()=>({status:{task_id:task.task_id,state:'succeeded',exit_code:0},logs:{offset:0,next_offset:4,data:'done',truncated:false},latest_confirmed:true})),
    cancel:vi.fn(async()=>({task_id:task.task_id,state:'cancelled',exit_code:null})),
    stop:vi.fn(async()=>{sessions=[];return {local_stopped:true,remote_acknowledged:false};}),
  };
  return {api,session,task};
}
describe('same-user daemon workspace',()=>{
  beforeEach(()=>localStorage.clear());
  it('observes a CLI session and task, executes using an exact request ID, and validates stop',async()=>{
    const {api,session,task}=fixture();render(<EmbeddedWorkspace api={api}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'build-check'}));
    expect(await screen.findByText('done')).toBeInTheDocument();
    expect(api.observe).toHaveBeenCalledWith(session.session_id,task.task_id);
    await user.click(screen.getByRole('button',{name:'读取可用动作'}));
    await user.click(await screen.findByRole('button',{name:'申请执行'}));
    await waitFor(()=>expect(api.run).toHaveBeenCalledWith(session.session_id,expect.any(String),'build-check'));
    await user.click(screen.getByRole('button',{name:'断开连接'}));
    expect(await screen.findByText('暂无活跃协助。')).toBeInTheDocument();
    expect(screen.queryByText(/已断开连接/)).toBeNull();
  });
  it('does not replace current device names with a late snapshot from a replaced local API',async()=>{
    const first=fixture(),second=fixture();
    let late!:(value:SharedDeviceDirectory)=>void;
    const old=new Promise<SharedDeviceDirectory>(resolve=>{late=resolve;});
    const directory=(label:string):SharedDeviceDirectory=>({manager_running:true,devices:[{device_id:first.session.target_device_id,fingerprint:first.session.target_fingerprint,label,remote_alias:null,os:null,arch:null,last_seen_ms:1,bound:true,active_sessions:[first.session.session_id]}]});
    first.api.devices=vi.fn(()=>old);
    second.api.devices=vi.fn(async()=>directory('当前设备名'));
    const {result,rerender}=renderHook(({api})=>useSharedSessionModel(api,first.session.session_id),{initialProps:{api:first.api}});
    await waitFor(()=>expect(first.api.devices).toHaveBeenCalled());
    rerender({api:second.api});
    await waitFor(()=>expect(result.current.deviceLabels[first.session.target_device_id]).toBe('当前设备名'));
    await act(async()=>late(directory('历史设备名')));
    expect(result.current.deviceLabels[first.session.target_device_id]).toBe('当前设备名');
  });
  it('retains the actual remote acknowledgement in the model until confirmed stop presentation settles',async()=>{
    const {api,session}=fixture();vi.mocked(api.stop).mockImplementation(async()=>{vi.mocked(api.sessions).mockResolvedValue({sessions:[]});return {local_stopped:true,remote_acknowledged:true};});
    const {result}=renderHook(()=>useSharedSessionModel(api,session.session_id));
    await waitFor(()=>expect(result.current.current?.session_id).toBe(session.session_id));
    await act(async()=>result.current.stop(session.session_id));
    expect(result.current.noticeKind).toBe('confirmed');
    expect(result.current.stopRemoteAcknowledged).toBe(true);
    expect(result.current.sessions).toHaveLength(0);
    act(()=>result.current.dismissConfirmedNotice());
    expect(result.current.noticeKind).toBeUndefined();
  });
  it('does not carry a prior confirmed stop notice into a newly authorized session',async()=>{
    const {api,session}=fixture();const user=userEvent.setup();const {rerender}=render(<EmbeddedWorkspace api={api} preferredSessionId={session.session_id}/>);
    await user.click(await screen.findByRole('button',{name:'断开连接'}));
    expect(await screen.findByText('暂无活跃协助。')).toBeInTheDocument();
    expect(screen.queryByText(/已断开连接/)).toBeNull();
    const next={...session,session_id:'shared-new',target_fingerprint:'NEW-FINGERPRINT'};
    vi.mocked(api.sessions).mockResolvedValue({sessions:[next]});
    rerender(<EmbeddedWorkspace api={api} preferredSessionId={next.session_id}/>);
    await waitFor(()=>expect(screen.getAllByText(/NEW-FINGERPRINT|NEW-FINGERPR/).length).toBeGreaterThan(0));
    expect(screen.queryByText(/已断开连接|对端通知状态未确认/)).not.toBeInTheDocument();
  });

  it('auto-lists both authorized locations only on the file tab and retains selection across switches',async()=>{
    const {api,session}=fixture();session.granted_capabilities.push('file_read','file_write');
    const workspace=vi.fn(async(id:string,op:import('../../lib/types').SharedWorkspaceOperation)=>op.operation==='list_files'?{entries:[{relative_path:'report.txt',size_bytes:12,is_dir:false}],has_more:false,partial:false,next_cursor:null,session:id}:(op.operation==='transfers'||op.operation==='transfer_observations')?[]:{});
    api.workspace=workspace as unknown as SharedCliApi['workspace'];
    const local:LocalBrowser={defaultFolder:vi.fn(async()=>({id:'local',path:'/fixture/Desktop'})),choose:vi.fn(async()=>null),list:vi.fn(async()=>({entries:[],partial:false})),resolve:vi.fn(async(_id,relative)=>'/fixture/Desktop/'+relative),close:vi.fn(async()=>{})};
    render(<EmbeddedWorkspace api={api} localBrowser={local}/>);
    const user=userEvent.setup();
    const files=await screen.findByRole('button',{name:'文件传输'});
    expect(local.defaultFolder).not.toHaveBeenCalled();
    await user.click(files);
    const selected=await screen.findByLabelText('选择 report.txt');await user.click(selected);
    expect(workspace).toHaveBeenCalledWith(session.session_id,{operation:'list_files',body:{path:'.'}});
    expect(screen.queryByRole('button',{name:'变更审阅'})).toBeNull();
    await user.click(screen.getByRole('button',{name:'概览'}));await user.click(files);
    expect(screen.getByLabelText('选择 report.txt')).toBeChecked();
    expect(local.defaultFolder).toHaveBeenCalledOnce();
    expect(screen.getByRole('button',{name:'断开连接'})).toBeInTheDocument();
  });
  it('uses automatic checkpoint recognition only after explicit download, with no separate local receipt panel',async()=>{
    const {api,session}=fixture();session.granted_capabilities.push('file_read');
    const workspace=vi.fn(async(id:string,op:import('../../lib/types').SharedWorkspaceOperation)=>(op.operation==='transfers'||op.operation==='transfer_observations')?[]:op.operation==='list_files'?{entries:[{relative_path:'report.txt',size_bytes:12,is_dir:false}],has_more:false,partial:false,next_cursor:null}:{session:id,suspended:true,transfer_id:'retained',confirmed_offset:4,size_bytes:12});
    api.workspace=workspace as unknown as SharedCliApi['workspace'];
    const local:LocalBrowser={defaultFolder:vi.fn(async()=>({id:'local',path:'/local'})),choose:vi.fn(async()=>null),list:vi.fn(async()=>({entries:[],partial:false})),resolve:vi.fn(async(_id,relative)=>'/local/'+relative),close:vi.fn(async()=>{})};
    render(<EmbeddedWorkspace api={api} localBrowser={local}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:'文件传输'}));
    expect(screen.queryByText('共享核心的本机下载断点')).toBeNull();
    await user.click(await screen.findByLabelText('选择 report.txt'));
    expect(workspace).not.toHaveBeenCalledWith(session.session_id,expect.objectContaining({operation:'pull_auto'}));
    await user.click(screen.getByRole('button',{name:'下载到本机'}));
    expect(await screen.findByText(/已保留断点/)).toBeVisible();
    expect(workspace).toHaveBeenCalledWith(session.session_id,{operation:'pull_auto',body:{remote:'report.txt',local:'/local/report.txt'}});
    expect(workspace).not.toHaveBeenCalledWith(session.session_id,expect.objectContaining({operation:'pull_resumable'}));
  });
  it('does not claim stop or hide the live session when the daemon stop is unconfirmed',async()=>{
    const {api}=fixture();vi.mocked(api.stop).mockRejectedValueOnce(new Error('IPC lost'));
    const {unmount}=render(<EmbeddedWorkspace api={api}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(screen.getByRole('button',{name:'断开连接'}));
    expect(await screen.findByText(/无法确认共享会话已停止/)).toBeInTheDocument();
    expect(screen.getByRole('button',{name:'重试停止协助'})).toBeEnabled();
    expect(screen.queryByText(/已断开连接/)).not.toBeInTheDocument();
    expect(screen.getByRole('button',{name:'读取可用动作'})).toBeDisabled();
    await user.click(screen.getByRole('button',{name:'读取可用动作'}));
    expect(api.actions).not.toHaveBeenCalled();
    unmount();render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    expect(screen.getByRole('button',{name:'读取可用动作'})).toBeDisabled();
  });
  it('sends cancellation while a background log read is still pending',async()=>{
    const {api,session,task}=fixture();
    api.workspace=vi.fn(async()=>[]) as unknown as SharedCliApi['workspace'];
    const running={status:{task_id:task.task_id,state:'running',exit_code:null},logs:{offset:0,next_offset:4,data:'work',truncated:false},latest_confirmed:true};
    let finish!: (value:typeof running)=>void;
    vi.mocked(api.observe).mockResolvedValueOnce(running).mockImplementationOnce(()=>new Promise(resolve=>{finish=resolve;}));
    render(<EmbeddedWorkspace api={api}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:'命令行'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    expect(screen.getByRole('menuitemradio',{name:'任务'})).toHaveAttribute('aria-checked','true');
    await user.click(screen.getByRole('menuitemradio',{name:'终端'}));
    expect(screen.getByText('本次会话未授权完整命令行。')).toBeVisible();
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
    await user.click(await screen.findByRole('button',{name:'build-check'}));
    await waitFor(()=>expect(api.observe).toHaveBeenCalledTimes(2),{timeout:3000});
    await user.click(screen.getByRole('button',{name:'取消任务'}));
    await waitFor(()=>expect(api.cancel).toHaveBeenCalledWith(session.session_id,task.task_id));
    finish(running);
    await waitFor(()=>expect(screen.getByText(/已取消/)).toBeInTheDocument());
  });
  it('retains an unconfirmed request across workspace unmount and retries the same ID',async()=>{
    const {api,session}=fixture();
    vi.mocked(api.run).mockRejectedValueOnce(new Error('response lost'));
    const user=userEvent.setup();
    const {unmount}=render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'读取可用动作'}));
    await user.click(await screen.findByRole('button',{name:'申请执行'}));
    await screen.findByText(/尚未确认/);
    const original=vi.mocked(api.run).mock.calls[0]?.[1];expect(original).toBeDefined();
    unmount();render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'重试同一请求'}));
    await waitFor(()=>expect(api.run).toHaveBeenLastCalledWith(session.session_id,original,'build-check'));
  });
  it('requires explicit reconciliation of daemon pending receipts instead of creating a new request',async()=>{
    const {api,session}=fixture();
    api.history=vi.fn(async()=>({events:[],receipts:[],pending_actions:[{session_id:session.session_id,device_id:session.target_device_id,request_id:'daemon-request',action_name:'build-check',created_at_ms:Date.now(),retry_without_args:true,confirmed_task_id:null}]}));
    const user=userEvent.setup();
    render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'读取可用动作'}));
    await user.click(await screen.findByRole('button',{name:'申请执行'}));
    expect(await screen.findByText(/相同动作有未确认记录/)).toBeInTheDocument();
    expect(api.run).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button',{name:'重试原请求'}));
    expect(api.run).toHaveBeenCalledWith(session.session_id,'daemon-request','build-check');
  });
  it('acknowledges authenticated rejection without silently creating a replacement request',async()=>{
    const {api,session}=fixture();
    let rejectedId:string|null=null;
    api.history=vi.fn(async()=>({events:[],receipts:[],pending_actions:rejectedId?[{session_id:session.session_id,device_id:session.target_device_id,request_id:rejectedId,action_name:'build-check',created_at_ms:Date.now(),retry_without_args:true,confirmed_task_id:null,rejected_code:'PERMISSION_DENIED'}]:[]}));
    vi.mocked(api.run).mockImplementationOnce(async(_sid,id)=>{rejectedId=id;throw Error('target denied');});
    const user=userEvent.setup();
    render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'读取可用动作'}));
    await user.click(await screen.findByRole('button',{name:'申请执行'}));
    expect(await screen.findByText(/目标端明确拒绝/,undefined,{timeout:3500})).toBeInTheDocument();
    expect(api.run).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole('button',{name:'确认拒绝结果'}));
    expect(api.run).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole('button',{name:'申请执行'}));
    expect(api.run).toHaveBeenCalledTimes(2);
    expect(vi.mocked(api.run).mock.calls[1]?.[1]).not.toBe(rejectedId);
  });
  it('pages earlier logs by exact cursor and can jump back to latest',async()=>{
    const {api,session,task}=fixture();
    const status={task_id:task.task_id,state:'succeeded',exit_code:0};
    vi.mocked(api.observe).mockResolvedValue({status,logs:{offset:8,next_offset:12,data:'tail',truncated:false,total_output_bytes:12},latest_confirmed:true});
    api.observePage=vi.fn(async(_sid,_task,offset,limit)=>({status,logs:{offset,next_offset:offset+limit,data:'head0000',truncated:false,total_output_bytes:12},latest_confirmed:false}));
    const user=userEvent.setup();
    render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:/查看会话 /}));
    await user.click(await screen.findByRole('button',{name:'build-check'}));
    expect(await screen.findByText('tail')).toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'加载更早日志'}));
    expect(api.observePage).toHaveBeenCalledWith(session.session_id,task.task_id,0,8);
    expect(await screen.findByText('head0000')).toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'跳到最新'}));
    expect(await screen.findByText('tail')).toBeInTheDocument();
  });
  it('keeps incremental windows contiguous and cancels while a cursor read is in flight',async()=>{
    const {api,session,task}=fixture();
    api.workspace=vi.fn(async()=>[]) as unknown as SharedCliApi['workspace'];
    const status={task_id:task.task_id,state:'running',exit_code:null};
    vi.mocked(api.observe).mockResolvedValue({status,logs:{offset:0,next_offset:3,data:'abc',truncated:false,total_output_bytes:3},latest_confirmed:true});
    let finish!: (o:import('../../lib/types').SharedCliObservation)=>void;
    api.observePage=vi.fn(async()=>new Promise<import('../../lib/types').SharedCliObservation>(resolve=>{finish=resolve;}));
    const user=userEvent.setup();
    render(<EmbeddedWorkspace api={api}/>);
    await user.click(await screen.findByRole('button',{name:'命令行'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
    await user.click(await screen.findByRole('button',{name:'build-check'}));
    await waitFor(()=>expect(api.observePage).toHaveBeenCalledWith(session.session_id,task.task_id,3,4096),{timeout:3000});
    await user.click(screen.getByRole('button',{name:'取消任务'}));
    expect(api.cancel).toHaveBeenCalledWith(session.session_id,task.task_id);
    finish({status,logs:{offset:3,next_offset:6,data:'def',truncated:false,total_output_bytes:6},latest_confirmed:true});
    expect(await screen.findByText(/已取消/)).toBeInTheDocument();
    expect(screen.queryByText('abcdef')).not.toBeInTheDocument();
  });
  it('suspends background task-page capture in a hidden window while preserving the last exact receipt and resumes without overlap',async()=>{
    const {api,session,task}=fixture();
    api.workspace=vi.fn(async()=>[]) as unknown as SharedCliApi['workspace'];
    const status={task_id:task.task_id,state:'running',exit_code:null};
    vi.mocked(api.observe).mockResolvedValue({status,logs:{offset:0,next_offset:3,data:'abc',truncated:false,total_output_bytes:3},latest_confirmed:true});
    type Receipt=import('../../lib/types').SharedCliObservation;
    let finishFirst:(o:Receipt)=>void=()=>{},finishSecond:(o:Receipt)=>void=()=>{};
    api.observePage=vi.fn()
      .mockImplementationOnce(()=>new Promise<Receipt>(resolve=>{finishFirst=resolve;}))
      .mockImplementationOnce(()=>new Promise<Receipt>(resolve=>{finishSecond=resolve;}))
      .mockImplementation(async(_sid,_id,cursor)=>({status,logs:{offset:cursor,next_offset:cursor,data:'',truncated:false,total_output_bytes:6},latest_confirmed:true}));
    let shown=true;
    const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
    const toggle=(visible:boolean)=>{shown=visible;document.dispatchEvent(new Event('visibilitychange'));};
    const {unmount}=render(<EmbeddedWorkspace api={api}/>);
    try{
      const user=userEvent.setup();
      await user.click(await screen.findByRole('button',{name:'命令行'}));
      await user.click(screen.getByRole('button',{name:'命令行工具'}));
      await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
      await user.click(await screen.findByRole('button',{name:'build-check'}));
      act(()=>window.dispatchEvent(new Event('focus')));
      await waitFor(()=>expect(api.observePage).toHaveBeenCalledTimes(1));
      await act(async()=>{toggle(false);finishFirst({status,logs:{offset:3,next_offset:6,data:'def',truncated:false,total_output_bytes:9},latest_confirmed:false});await new Promise(resolve=>setTimeout(resolve,100));});
      expect(api.observePage).toHaveBeenCalledTimes(1);
      expect(screen.getByText('abcdef')).toBeInTheDocument();
      act(()=>toggle(true));
      await waitFor(()=>expect(api.observePage).toHaveBeenCalledTimes(2));
      expect(api.observePage).toHaveBeenLastCalledWith(session.session_id,task.task_id,6,4096);
      await act(async()=>{window.dispatchEvent(new Event('focus'));window.dispatchEvent(new Event('pageshow'));await new Promise(resolve=>setTimeout(resolve,40));});
      expect(api.observePage).toHaveBeenCalledTimes(2);
      await act(async()=>finishSecond({status,logs:{offset:6,next_offset:6,data:'',truncated:false,total_output_bytes:6},latest_confirmed:true}));
      await waitFor(()=>expect(api.observePage).toHaveBeenCalledTimes(3));
    }finally{unmount();visibility.mockRestore();}
  });
  it('selects the exact preferred daemon session after approval',async()=>{
    const {api,session}=fixture();
    const model=renderHook(({preferred}:{preferred:string|null})=>useSharedSessionModel(api,preferred),{ initialProps:{preferred:null as string|null} });
    await waitFor(()=>expect(model.result.current.sessions).toHaveLength(1));
    model.rerender({preferred:session.session_id});
    await waitFor(()=>expect(model.result.current.current?.session_id).toBe(session.session_id));
  });
});

it('separates output, execution evidence and receipt metadata for the selected task',async()=>{
  const {api,task}=fixture();
  const user=userEvent.setup();
  render(<EmbeddedWorkspace api={api}/>);
  await user.click(await screen.findByRole('button',{name:/查看会话 /}));
  await user.click(await screen.findByRole('button',{name:'build-check'}));
  expect(await screen.findByText('done')).toBeVisible();
  await user.click(screen.getByRole('tab',{name:'执行凭证'}));
  expect(screen.getByText(/尚未收到结构化执行凭证/)).toBeVisible();
  expect(screen.getByText('done')).not.toBeVisible();
  const info=screen.getByRole('tab',{name:'任务信息'});
  await user.click(info);
  expect(screen.getByText(task.task_id)).toBeVisible();
  expect(screen.getByText(task.request_id!)).toBeVisible();
  expect(api.observe).toHaveBeenCalledTimes(1);
  await user.keyboard('{Home}');
  expect(screen.getByRole('tab',{name:'输出日志'})).toHaveFocus();
  expect(screen.getByText('done')).toBeVisible();
});

it('does not display another task’s returned log as the selected result',async()=>{
  const {api}=fixture();
  vi.mocked(api.observe).mockResolvedValue({status:{task_id:'different-task',state:'succeeded',exit_code:0},logs:{offset:0,next_offset:3,data:'not-the-selected-log',truncated:false},latest_confirmed:true});
  render(<EmbeddedWorkspace api={api}/>);
  const user=userEvent.setup();
  await user.click(await screen.findByRole('button',{name:/查看会话 /}));
  await user.click(await screen.findByRole('button',{name:'build-check'}));
  expect(await screen.findByRole('alert')).toHaveTextContent('不属于所选任务');
  expect(screen.queryByText('not-the-selected-log')).toBeNull();
});

it('retains list intent across workspace navigation and never observes a different receipt automatically',async()=>{
  const {api,session,task}=fixture();api.workspace=vi.fn(async()=>[]) as unknown as SharedCliApi['workspace'];
  render(<EmbeddedWorkspace api={api}/>);
  const user=userEvent.setup();
  await user.click(await screen.findByRole('button',{name:'命令行'}));
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
  await user.click(await screen.findByRole('button',{name:task.action_name}));
  await screen.findByText('done');
  await user.click(screen.getByRole('button',{name:'返回任务列表'}));
  await user.click(screen.getByRole('button',{name:'返回工作台'}));
  await user.click(screen.getByRole('button',{name:'命令行'}));
  await user.click(screen.getByRole('button',{name:'命令行工具'}));
    await user.click(screen.getByRole('menuitemradio',{name:'任务'}));
  expect(screen.getByRole('button',{name:task.action_name})).toHaveAttribute('aria-pressed','true');
  expect(screen.getByLabelText('任务工作区').firstElementChild).toHaveAttribute('data-detail','false');
  expect(api.observe).toHaveBeenCalledExactlyOnceWith(session.session_id,task.task_id);
});

it('does not leak fragments from a malformed local pending record or dispatch a new request',async()=>{
  localStorage.clear();
  const {api,session}=fixture();
  localStorage.setItem('devbridge.pending-action.v1.'+session.target_device_id+'.'+session.session_id,'SYNTHETIC_SECRET_DO_NOT_DISPLAY');
  render(<EmbeddedWorkspace api={api}/>);
  const user=userEvent.setup();
  await user.click(await screen.findByRole('button',{name:/查看会话 /}));
  await user.click(await screen.findByRole('button',{name:'读取可用动作'}));
  await user.click(await screen.findByRole('button',{name:'申请执行'}));
  expect(await screen.findByRole('alert')).toHaveTextContent('本机未确认请求记录损坏');
  expect(document.body).not.toHaveTextContent('SYNTHETIC_SECRET');
  expect(api.run).not.toHaveBeenCalled();
});

it('uses native task admission instead of treating a listed shared session as fully active',async()=>{
 const {api,session}=fixture();
 session.readiness={state:'active',target_admission:'paused',operations:{'task.actions':'paused','task.submit':'paused','task.list':'requestable','task.observe':'target_check','task.cancel':'target_check','task.history':'paused'}};
 render(<EmbeddedWorkspace api={api} preferredSessionId={session.session_id}/>);
 expect(await screen.findByRole('button',{name:'读取可用动作'})).toBeDisabled();
 expect(screen.getByRole('button',{name:'刷新任务'})).toBeEnabled();
 expect(screen.getByRole('button',{name:'断开连接'})).toBeEnabled();
 expect(api.actions).not.toHaveBeenCalled();expect(api.run).not.toHaveBeenCalled();
});

it('uses the exact shared session and folder grant for a mixed directory transfer only after explicit selection',async()=>{
 const {api,session}=fixture();
 session.granted_capabilities.push('file_read','file_write');
 session.readiness={state:'active',target_admission:'open',operations:{'file.list':'requestable','file.pull':'target_check','file.push':'target_check','file.push_directory':'target_check','file.pull_directory':'target_check'}};
 const workspace=vi.fn(async(_id:string,op:import('../../lib/types').SharedWorkspaceOperation)=>(op.operation==='transfers'||op.operation==='transfer_observations')?[]:op.operation==='list_files'?{entries:[{relative_path:'public',is_dir:true,size_bytes:0}],has_more:false,partial:false,next_cursor:null}:{});
 api.workspace=workspace as unknown as SharedCliApi['workspace'];
 const directoryTransfer=vi.fn(async(_session:string,selection:import('../../lib/types').DirectoryTransferSelection)=>({entry_kind:'directory',state:'completed',completed:true,transfer_id:'directory-id',local_relative:selection.localRelative,relative_path:selection.remote,files_count:0,directories_count:1,size_bytes:0,archive_bytes:42,confirmed_offset:42,sha256:'d'.repeat(64)}));
 api.directoryTransfer=directoryTransfer;
 const local:LocalBrowser={defaultFolder:vi.fn(async()=>({id:'local-folder',path:'/local'})),choose:vi.fn(async()=>null),list:vi.fn(async()=>({entries:[{name:'src',is_dir:true,size_bytes:0,modified_ms:null}],partial:false})),resolve:vi.fn(async(_id,relative)=>'/local/'+relative),close:vi.fn(async()=>{})};
 render(<EmbeddedWorkspace api={api} localBrowser={local}/>);
 const user=userEvent.setup();
 await user.click(await screen.findByRole('button',{name:'文件传输'}));
 await user.click(await screen.findByLabelText('选择 src'));
 expect(directoryTransfer).not.toHaveBeenCalled();expect(local.resolve).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'发送到远端'}));
 expect(await screen.findByText('已确认 1 / 1 项')).toBeVisible();
 expect(directoryTransfer).toHaveBeenCalledExactlyOnceWith(session.session_id,{direction:'push',folderId:'local-folder',localRelative:'src',remote:'src'});
 await user.click(await screen.findByLabelText('选择 public'));
 await user.click(screen.getByRole('button',{name:'下载到本机'}));
 await waitFor(()=>expect(directoryTransfer).toHaveBeenLastCalledWith(session.session_id,{direction:'pull',folderId:'local-folder',localRelative:'public',remote:'public'}));
 expect(directoryTransfer).toHaveBeenCalledTimes(2);
 expect(workspace.mock.calls.every(([,operation])=>!('body'in operation)||!['push_auto','pull_auto'].includes(operation.operation))).toBe(true);
 expect(local.resolve).not.toHaveBeenCalled();
});
