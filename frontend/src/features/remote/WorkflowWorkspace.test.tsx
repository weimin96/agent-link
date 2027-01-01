import {act,render,renderHook,screen,within,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect,vi} from 'vitest';
import {useWorkflowObservation} from './useWorkflowObservation';
import {workspaceBridge} from '../shared/sharedWorkspaceBridge';
import {WorkflowWorkspace} from './WorkflowWorkspace';
import type {WorkflowPlan,WorkflowJournal} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
it('constructs an explicit bounded fixed-action plan and never replays the same journal',async()=>{
 let current:WorkflowPlan;
 const run=vi.fn(async(plan:WorkflowPlan,journal:string)=>{current=plan;return {state:'completed',plan_id:plan.plan_id,journal};});
 const bridge={remoteRunWorkflow:run,remoteInspectWorkflow:vi.fn(async()=>journalFor(current)),pickLocalPath:vi.fn(async()=>'/fixture/journal.jsonl'),remoteActions:vi.fn(async()=>[{name:'build',description:'fixture',required_capability:'predefined_action',allow_extra_args:false}])} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowWorkspace sessionId="session-b" bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();
 await user.type(screen.getByLabelText('手册名称'),'测试手册');
 await user.click(screen.getByRole('button',{name:'读取已注册动作'}));
 await screen.findByRole('combobox',{name:'手册动作'});
 await user.click(screen.getByRole('button',{name:'添加步骤'}));
 await user.click(screen.getByRole('button',{name:'添加步骤'}));
 await user.click(screen.getByRole('button',{name:'选择新的手册日志'}));
 await user.click(screen.getByRole('button',{name:'提交计划并运行'}));
 await screen.findAllByText('全部步骤已确认完成');
 const plan=run.mock.calls[0]![0];
 expect(plan.steps).toHaveLength(2);
 expect(plan.steps[0]!.request_id).not.toBe(plan.steps[1]!.request_id);
 expect(plan.steps.every(s=>s.action_name==='build')).toBe(true);
 expect(run.mock.calls[0]?.[1]).toBe('/fixture/journal.jsonl');
 expect(screen.getByRole('button',{name:'提交计划并运行'})).toBeDisabled();
});

it('handoff exposes history only, requests a new read-only approval and drafts without executing',async()=>{
 const run=vi.fn(async()=>({}));
 const recovered={original_session_id:'old',current_session_id:'session-b',request_id:'request-a',status:{task_id:'task-a',state:'succeeded',exit_code:0,evidence:{request_id:'request-a',action_name:'build',approval_confirmed:true,state_matches_persisted:true,successful_exit:true,process_started_at:'2026-01-01T00:00:00Z',terminal_recorded_at:'2026-01-01T00:00:01Z',saved_output_bytes:4,output_truncated:false}}};
 const plan={plan_id:'fresh-plan',title:'新计划',steps:[{request_id:'fresh-b',action_name:'test',wait_seconds:60}]};
 const handoff={original_session_id:'old',current_session_id:'session-b',verification_state:'verified',handoff_boundary:'stopped_after_current',can_prepare_remaining:true,journal_path_matches:true,target_device_id:'peer',target_fingerprint:'verified',plan_id:'old-plan',plan_title:'旧手册',steps:[
  {step:{request_id:'request-a',action_name:'build',wait_seconds:60},historical_phase:'step_completed',known_task_id:'task-a',dispatched:true,evidence_state:'succeeded'},
  {step:{request_id:'request-b',action_name:'test',wait_seconds:60},historical_phase:'not_dispatched',known_task_id:null,dispatched:false,evidence_state:'confirmed_undispatched'}
 ]};
 const recover=vi.fn(async(_journal:string,id?:string,remaining?:string)=>id?recovered:remaining?plan:handoff);
 const bridge={remoteRunWorkflow:run,remoteInspectWorkflow:vi.fn(),remoteWorkflowHandoff:recover,pickLocalPath:vi.fn(async(kind:string)=>kind==='file'?'/fixture/old.jsonl':'/fixture/new.json')} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowWorkspace sessionId="session-b" bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();
 await user.click(screen.getByText('历史记录与跨会话交接'));
 await user.click(screen.getByText('跨会话交接 · 恢复手册'));
 await user.click(screen.getByRole('button',{name:'选择原手册日志'}));
 await user.click(screen.getByRole('button',{name:'核对交接记录'}));
 expect(await screen.findByText('旧手册')).toBeTruthy();
 expect(run).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'重新申请只读核实'}));
 expect(await screen.findByText('目标实际状态：成功 · 退出码 0')).toBeTruthy();
 await user.click(screen.getByRole('button',{name:'新建剩余步骤计划（重新核实）'}));
 expect(await screen.findByText(/已生成尚未授权的新计划/)).toBeTruthy();
 expect(run).not.toHaveBeenCalled();
 expect(recover).toHaveBeenCalledWith('/fixture/old.jsonl','request-a');
 expect(recover).toHaveBeenCalledWith('/fixture/old.jsonl',undefined,'/fixture/new.json');
 expect((screen.getByLabelText('手册名称') as HTMLInputElement).value).toBe('新计划');
});

function journalFor(plan:WorkflowPlan, session='session-b'):WorkflowJournal {
 return {state:'completed',recorded_state:'completed',verification_state:'verified',plan_id:plan.plan_id,
 session_id:session,target_device_id:'device',target_fingerprint:'verified-device',confirmed_steps:plan.steps.length,expected_steps:plan.steps.length,
 last_confirmed_at:'2026-01-01T12:00:00Z',steps:plan.steps.map(step=>({step,historical_phase:'step_completed',known_task_id:'task-'+step.request_id,dispatched:true,evidence_state:'succeeded'})),handoff_boundary:null,can_prepare_remaining:false,journal_path_matches:true,events:[{state:'completed'}],notice:'synthetic verification envelope'};
}
async function submitFixture(bridge:RemoteWorkspaceBridge,manual=true) {
 render(<WorkflowWorkspace sessionId="session-b" bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();
 await user.type(screen.getByLabelText('手册名称'),'当前计划');
 await user.click(screen.getByRole('button',{name:'读取已注册动作'}));
 await screen.findByRole('combobox',{name:'手册动作'});
 await user.click(screen.getByRole('button',{name:'添加步骤'}));
 if(manual)await user.click(screen.getByRole('button',{name:'选择新的手册日志'}));
 await user.click(screen.getByRole('button',{name:'提交计划并运行'}));
 return user;
}
function fixtures(run:(plan:WorkflowPlan)=>Promise<unknown>,read:()=>Promise<unknown>):RemoteWorkspaceBridge {
 return {remoteRunWorkflow:run,remoteInspectWorkflow:read,pickLocalPath:async()=>'/fixture/log.jsonl',remoteActions:async()=>[{name:'build'}]} as unknown as RemoteWorkspaceBridge;
}
it('never attributes a previous successful plan to a failed attempt on an existing file',async()=>{
 const old=journalFor({plan_id:'other-plan',title:'旧手册',steps:[]});
 const run=vi.fn(async()=>{throw Error('existing journal')});
 const user=await submitFixture(fixtures(run,async()=>old));
 expect(await screen.findByText(/日志属于其他计划或会话/)).toBeTruthy();
 expect(screen.queryByText('全部步骤已确认完成')).toBeNull();
 await user.click(screen.getByText('历史记录与跨会话交接'));
 await user.click(screen.getByRole('button',{name:'打开历史日志'}));
 const history=await screen.findByRole('region',{name:'历史日志结果'});
 expect(within(history).getByRole('heading',{name:/历史记录/})).toBeTruthy();
 expect(within(screen.getByRole('region',{name:'本次手册进度'})).queryByText('全部步骤已确认完成')).toBeNull();
 expect(run).toHaveBeenCalledTimes(1);
});
it.each(['same-id-other-session','unverified-terminal','legacy'])('does not confirm terminal success without an exact verified chain: %s',async(mode)=>{
 let plan:WorkflowPlan;
 await submitFixture(fixtures(async p=>{plan=p},async()=>{
  const j=journalFor(plan,mode==='same-id-other-session'?'old-session':'session-b');
  return mode==='legacy'?{state:'completed',events:[{state:'completed'}]}:mode==='unverified-terminal'?{...j,state:'unknown',verification_state:'incomplete'}:j;
 }));
 await waitFor(()=>expect(screen.getByRole('region',{name:'本次手册进度'})).toHaveTextContent(/待核实|日志属于其他计划或会话/));
 expect(screen.queryByText('全部步骤已确认完成')).toBeNull();
});
it('allocates and runs the same fresh plan once, without a user path, and lists local history separately',async()=>{
 let current:WorkflowPlan;
 const run=vi.fn(async(plan:WorkflowPlan)=>{current=plan});
 const allocate=vi.fn(async(id:string)=>'/private/'+id+'.jsonl');
 const list=vi.fn(async()=>({entries:[{journal:'/old',plan_id:'old',title:'以前的项目',modified_ms:null}],truncated:false}));
 const bridge={...fixtures(run,async()=>journalFor(current)),remoteAllocateWorkflowJournal:allocate,remoteListWorkflowJournals:list};
 const user=await submitFixture(bridge,false);
 await screen.findByText('全部步骤已确认完成');
 const id=current!.plan_id;
 expect(allocate).toHaveBeenCalledExactlyOnceWith(id);
 expect(run).toHaveBeenCalledWith(current!,'/private/'+id+'.jsonl');
 await user.click(screen.getByText('历史记录与跨会话交接'));
 await user.click(screen.getByRole('button',{name:'加载本机手册历史'}));
 await user.click(await screen.findByRole('button',{name:/以前的项目/}));
 expect(await screen.findByText(/所选日志已变化/)).toBeTruthy();
 expect(screen.queryByRole('region',{name:'历史日志结果'})).toBeNull();
 expect(run).toHaveBeenCalledTimes(1);
});
it('never dispatches when automatic log allocation fails',async()=>{
 const run=vi.fn(),inspect=vi.fn();
 await submitFixture({...fixtures(run,inspect),remoteAllocateWorkflowJournal:async()=>{throw Error('storage unavailable')}},false);
 expect(await screen.findByText(/本次尚未提交/)).toBeTruthy();
 expect(run).not.toHaveBeenCalled();expect(inspect).not.toHaveBeenCalled();
});
it('sends managed log operations locally through the existing workspace adapter',async()=>{
 const call=vi.fn();
 const bridge=workspaceBridge(call);
 await bridge.remoteAllocateWorkflowJournal!('generated-plan');
 await bridge.remoteListWorkflowJournals!();
 expect(call.mock.calls).toEqual([[{operation:'allocate_workflow_journal',body:{plan_id:'generated-plan'}}],[{operation:'list_workflow_journals'}]]);
});
it('makes transient and sustained read failures visible, preserves last read time and recovers without dispatch',async()=>{
 vi.useFakeTimers();
 try{
 const plan:WorkflowPlan={plan_id:'running',title:'手册',steps:[{request_id:'req',action_name:'build',wait_seconds:20}]};
 const binding={plan,sessionId:'session-b',journal:'a'};
 const initial={...journalFor(plan),state:'unknown',verification_state:'incomplete' as const,recorded_state:'accepted',confirmed_steps:0};
 const read=vi.fn().mockResolvedValueOnce(initial).mockRejectedValueOnce(Error('io')).mockRejectedValueOnce(Error('io')).mockRejectedValueOnce(Error('io')).mockResolvedValue(journalFor(plan));
 const {result,unmount}=renderHook(()=>useWorkflowObservation(binding,true,read));
 await act(async()=>{});const firstRead=result.current.view.lastRead;
 expect(firstRead).not.toBeNull();
 await act(()=>vi.advanceTimersByTimeAsync(1000));
 expect(result.current.view.issue).toBe('temporary');expect(result.current.view.lastRead).toBe(firstRead);
 await act(()=>vi.advanceTimersByTimeAsync(2000));
 expect(result.current.view.issue).toBe('stale');expect(result.current.view.snapshot?.confirmed_steps).toBe(0);
 await act(async()=>{result.current.retry()});
 expect(result.current.view.issue).toBeNull();expect(result.current.view.snapshot?.state).toBe('completed');unmount();
 }finally{vi.useRealTimers()}
});
it('ignores an older pending read after the run or bound journal changes',async()=>{
 const plan:WorkflowPlan={plan_id:'new',title:'手册',steps:[{request_id:'req',action_name:'build',wait_seconds:20}]};
 const old={plan:{...plan,plan_id:'old'},sessionId:'old-session',journal:'old'};
 const next={plan,sessionId:'session-b',journal:'new'};
 let resolve!:(v:WorkflowJournal)=>void;
 const inspect=vi.fn((p:string)=>p==='old'?new Promise<WorkflowJournal>(r=>{resolve=r}):Promise.resolve(journalFor(plan)));
 const {result,rerender}=renderHook(({binding})=>useWorkflowObservation(binding,false,inspect),{initialProps:{binding:old}});
 await waitFor(()=>expect(inspect).toHaveBeenCalledExactlyOnceWith(old.journal));
 rerender({binding:next});
 await waitFor(()=>expect(result.current.view.snapshot?.plan_id).toBe('new'));
 await act(async()=>resolve(journalFor(old.plan,'old-session')));
 expect(result.current.view.snapshot?.plan_id).toBe('new');
});

it('routes explicit stop and cancellation independently for the exact current workflow, and only records pending stop',async()=>{
 const {WorkflowObservation}=await import('./WorkflowObservation');
 const plan:WorkflowPlan={plan_id:'plan',title:'手册',steps:[{request_id:'req-1',action_name:'build',wait_seconds:60},{request_id:'req-2',action_name:'test',wait_seconds:60}]};
 const binding={plan,sessionId:'session-b',journal:'/fixture/log'};
 const snapshot:WorkflowJournal={...journalFor(plan),state:'unknown',verification_state:'incomplete',recorded_state:'accepted',confirmed_steps:0,steps:plan.steps.map((step,i)=>({step,historical_phase:i===0?'accepted':'unknown',known_task_id:i===0?'task-1':null,dispatched:i===0,evidence_state:i===0?'accepted':'unknown'})),events:[{state:'accepted',request_id:'req-1',task_id:'task-1'}]};
 const observation={binding,snapshot,lastRead:Date.now(),issue:null};
 const stop=vi.fn(async()=>({state:'stop_requested' as const,plan_id:'plan',session_id:'session-b'})),cancel=vi.fn(async()=>({state:'cancelling'})),open=vi.fn(async()=>{});
 const bridge={remoteStopWorkflowAfterCurrent:stop,remoteCancelWorkflowCurrentTask:cancel} as unknown as RemoteWorkspaceBridge;
 const taskLinks={sessionId:'session-b',tasks:[],open};
 const retry=vi.fn();
 const {rerender}=render(<WorkflowObservation binding={binding} view={observation} busy retry={retry} bridge={bridge} taskLinks={taskLinks} disabled={false}/>);
 const user=userEvent.setup();
 await user.click(screen.getByRole('button',{name:'申请只读查看关联任务'}));
 expect(open).toHaveBeenCalledExactlyOnceWith({taskId:'task-1',requestId:'req-1',sourceSessionId:'session-b'});
 await user.click(screen.getByRole('button',{name:'停止后续步骤'}));expect(stop).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'确认停止后续步骤'}));
 expect(stop).toHaveBeenCalledExactlyOnceWith('/fixture/log','plan');
 expect(cancel).not.toHaveBeenCalled();expect(await screen.findByText(/停止后续请求已登记/)).toBeInTheDocument();
 expect(screen.queryByText('已确认停止后续步骤')).toBeNull();
 await user.click(screen.getByRole('button',{name:'取消当前任务'}));
 // While confirming, the original task finishes and another is accepted.
 rerender(<WorkflowObservation binding={binding} view={{...observation,snapshot:{...snapshot,steps:plan.steps.map((step,i)=>({step,historical_phase:i===1?'accepted':'step_completed',known_task_id:i===1?'task-2':'task-1',dispatched:true,evidence_state:i===1?'accepted':'succeeded'})),events:[{state:'accepted',request_id:'req-2',task_id:'task-2'}]}}} busy retry={retry} bridge={bridge} disabled={false}/>);
 expect(screen.getByRole('button',{name:'确认取消当前任务'})).toBeDisabled();
 expect(cancel).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'返回'}));
 await user.click(screen.getByRole('button',{name:'取消当前任务'}));
 await user.click(screen.getByRole('button',{name:'确认取消当前任务'}));
 expect(cancel).toHaveBeenCalledExactlyOnceWith('/fixture/log','plan','task-2');
 rerender(<WorkflowObservation binding={binding} view={{...observation,snapshot:{...snapshot,verification_state:'verified',state:'stopped_after_current',handoff_boundary:'stopped_after_current'}}} busy={false} retry={retry} bridge={bridge} disabled={false}/>);
 expect(await screen.findByText('已确认停止后续步骤')).toBeInTheDocument();
 expect(screen.queryByRole('button',{name:'取消当前任务'})).toBeNull();
});
it('constructs explicit bounded optional workflow budgets; a budget exhausted terminal is not success',async()=>{
 const {verifiedSummary}=await import('./WorkflowObservation');
 const plan:WorkflowPlan={plan_id:'p',title:'p',steps:[{request_id:'r',action_name:'build',wait_seconds:60}]};
 expect(verifiedSummary({...journalFor(plan),state:'budget_exhausted',handoff_boundary:'budget_exhausted'})).toMatch(/达到执行预算/);
 const call=vi.fn();
 const bridge=workspaceBridge(call);
 await bridge.remoteRunWorkflow!(plan,'path',{max_actions:1,max_elapsed_seconds:60});
 expect(call).toHaveBeenCalledExactlyOnceWith({operation:'run_budgeted_workflow',body:{plan,journal:'path',budget:{max_actions:1,max_elapsed_seconds:60}}});
});
it('distinguishes explicit target consent to retain sanitized environmental baseline',async()=>{
 const {OperationDialog}=await import('./RemoteWorkspace');
 const decision=vi.fn(async()=>{});
 const operation={id:'approval',kind:'environment',details:{retain_baseline:true,request:{probe_tools:false,include_project:false}}};
 const {rerender}=render(<OperationDialog operation={operation} onDecision={decision}/>);
 expect(screen.getByText(/允许对端把脱敏快照留存/)).toBeInTheDocument();
 rerender(<OperationDialog operation={{...operation,details:{...operation.details,retain_baseline:false}}} onDecision={decision}/>);
 expect(screen.getByText(/不允许保存为历史基线/)).toBeInTheDocument();
 expect(decision).not.toHaveBeenCalled();
});

it.each([false,true])('F01/F02: complete-line truncated prefix cannot produce a continuation even after explicit history lookup (path match=%s)',async(pathMatches)=>{
 const run=vi.fn();
 const oldStep={request_id:'original-build',action_name:'build',wait_seconds:60};
 const handoff={original_session_id:'old',current_session_id:'session-b',target_device_id:'peer',target_fingerprint:'verified',plan_id:'old-plan',plan_title:'已截短的原日志',verification_state:'incomplete',handoff_boundary:null,can_prepare_remaining:false,journal_path_matches:pathMatches,steps:[{step:oldStep,historical_phase:'unknown',known_task_id:null,dispatched:false,evidence_state:'unknown'}]};
 const result={original_session_id:'old',current_session_id:'session-b',request_id:oldStep.request_id,status:{task_id:'actual-id',state:'succeeded',exit_code:0,evidence:{request_id:oldStep.request_id,action_name:oldStep.action_name,approval_confirmed:true,state_matches_persisted:true,successful_exit:true,process_started_at:'2026-01-01T00:00:00Z',terminal_recorded_at:'2026-01-01T00:00:01Z',saved_output_bytes:0,output_truncated:false}}};
 const lookup=vi.fn(async(_journal:string,id?:string,remaining?:string)=>remaining?({plan_id:'bad-duplicate',title:'wrong',steps:[{...oldStep,request_id:'new-id'}]}):id?result:handoff);
 const bridge={remoteRunWorkflow:run,remoteInspectWorkflow:vi.fn(),remoteWorkflowHandoff:lookup,pickLocalPath:vi.fn(async()=>'/fixture/truncated.jsonl')} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowWorkspace sessionId="session-b" bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();
 await user.click(screen.getByText('历史记录与跨会话交接'));await user.click(screen.getByText('跨会话交接 · 恢复手册'));
 await user.click(screen.getByRole('button',{name:'选择原手册日志'}));await user.click(screen.getByRole('button',{name:'核对交接记录'}));
 expect(await screen.findByText(/是否执行未知（本机历史记录）/)).toBeInTheDocument();
 expect(screen.queryByText(/尚未提交|确认未派发/)).toBeNull();
 const draft=screen.getByRole('button',{name:'新建剩余步骤计划（重新核实）'});expect(draft).toBeDisabled();
 await user.click(screen.getByRole('button',{name:'重新申请只读核实'}));expect(await screen.findByText('目标实际状态：成功 · 退出码 0')).toBeInTheDocument();
 expect(draft).toBeDisabled();expect(lookup).toHaveBeenCalledTimes(2);expect(run).not.toHaveBeenCalled();
});

it('reports delayed reads without duplicate IPC; manual retry retires only one stale inspection',async()=>{
 vi.useFakeTimers();
 try{
 const plan:WorkflowPlan={plan_id:'retry',title:'journal',steps:[{request_id:'req',action_name:'build',wait_seconds:20}]};
 const binding={plan,sessionId:'session-b',journal:'retry'};
 let resolve!:(v:WorkflowJournal)=>void;
 const inspect=vi.fn(()=>new Promise<WorkflowJournal>(r=>{resolve=r;}));
 const {result,unmount}=renderHook(()=>useWorkflowObservation(binding,true,inspect));
 await act(async()=>{});const oldest=resolve;
 await act(()=>vi.advanceTimersByTimeAsync(10000));
 expect(result.current.view.issue).toBe('delayed');expect(inspect).toHaveBeenCalledTimes(1);
 await act(async()=>result.current.retry());expect(inspect).toHaveBeenCalledTimes(2);const second=resolve;
 for(let i=0;i<3;i++)await act(async()=>result.current.retry());
 expect(inspect).toHaveBeenCalledTimes(2);
 await act(async()=>second(journalFor(plan)));expect(inspect).toHaveBeenCalledTimes(3);
 await act(async()=>resolve(journalFor(plan)));expect(result.current.view.snapshot?.plan_id).toBe(plan.plan_id);
 await act(async()=>oldest(journalFor({...plan,plan_id:'old'})));expect(result.current.view.snapshot?.plan_id).toBe(plan.plan_id);
 unmount();
 }finally{vi.useRealTimers()}
});
