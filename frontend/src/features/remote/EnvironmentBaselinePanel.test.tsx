import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {EnvironmentBaselinePanel} from './EnvironmentBaselinePanel';
import {EnvironmentCompare} from './EnvironmentCompare';
import {workspaceBridge} from '../shared/sharedWorkspaceBridge';
import type {ChangeStatus,EnvironmentBaselineOperation,EnvironmentBaselineSummary,EnvironmentBaselineComparison,EnvironmentObservedValidation,RepairReport} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';

const request={probe_tools:true,include_project:true,loopback_ports:[8080]};
const older:EnvironmentBaselineSummary={id:'old',target_device_id:'device',target_fingerprint:'fixture',session_id:'session',request,collected_at:'2026-12-27T00:00:00Z',saved_at:'2026-12-27T00:00:01Z',project_scope_id:'scope',project_session_only:false};
const newer={...older,id:'new',collected_at:'2026-12-27T01:00:00Z',saved_at:'2026-12-27T01:00:01Z'};
const observations:EnvironmentBaselineComparison={before:older,after:newer,observed_differences:[{item:'artifact.dist',left:{status:'missing'},right:{status:'present'}}],hypotheses:[{fact_id:'artifact.dist',possible_explanation:'configuration_or_artifact'}]};
const evidence={request_id:'check-request',action_name:'check',approval_confirmed:true,process_started_at:'2026-12-27T00:05:00Z',state_matches_persisted:true,terminal_recorded_at:'2026-12-27T00:05:01Z',successful_exit:true,saved_output_bytes:0,output_truncated:false};
const validation:EnvironmentObservedValidation={observations,session_id:'session',validation_task:{task_id:'check-task',state:'succeeded',exit_code:0,evidence},conclusion:'checked_action_succeeded_cause_not_established'};
const proof={task_id:'staged-test',action_name:'build',definition_sha256:'a',result_sha256:'b',verified_at:'2026-12-27T00:04:00Z',matches_current_definition:true};
const change:ChangeStatus={change_id:'change',review_sha256:'review',plan_sha256:'plan',base_commit:'commit',file_count:1,state:'applied',validation_actions:['build'],completed_validations:['build'],validation_evidence:[proof],application_recorded_at:'2026-12-27T00:04:10Z',original_matches_review:true};
const repair:RepairReport={version:1,session_id:'session',criterion:{criterion:{kind:'artifact_present',artifact:'dist'},fact_id:'artifact.dist',before:{status:'missing'},after:{status:'present'},transition:'confirmed_transition'},current_change:change,current_change_observation:'applied_and_reviewed_files_match',staged_validation:proof,staged_validation_task:{task_id:proof.task_id,state:'succeeded',exit_code:0},independent_check:validation,application_timeline:'recorded_before_independent_check',cause_established:false};
const selected={before:'old',after:'new',task_id:'check-task',request_id:'check-request',action_name:'check'};
const opts={session_id:'session',registered_fixed_actions:['check'],high_privilege_actions:['check'],requires_target_approval:true};
const taskLinks={sessionId:'session',tasks:[{taskId:'check-task',sessionId:'session',requestId:'check-request',actionName:'check',state:'succeeded'},{taskId:'foreign',sessionId:'wrong',requestId:'check-request',actionName:'check',state:'succeeded'},{taskId:'readonly',sessionId:'session',originalSessionId:'old-session',readOnly:true,requestId:'old-request',actionName:'check',state:'succeeded'}],open:vi.fn()};
const display=(v:unknown)=>JSON.stringify(v),labelItem=(v:string)=>v;
async function choosePair(){
 const user=userEvent.setup();await user.click(screen.getByText('项目环境历史基线与修复验证'));await user.click(screen.getByRole('button',{name:'加载目标设备基线'}));
 await user.selectOptions(await screen.findByLabelText('旧基线'),'old');await user.selectOptions(screen.getByLabelText('新基线'),'new');await user.click(screen.getByRole('button',{name:'对比所选历史基线'}));return user;
}
it('captures only explicit retention and never substitutes ordinary diagnosis on denial',async()=>{
 const baseline=vi.fn(async()=>{throw Error('retention denied')});const compare=vi.fn();
 render(<EnvironmentCompare bridge={{remoteEnvironmentBaseline:baseline,remoteCompareEnvironment:compare}} canProject disabled={false} sessionId="session" deviceId="device"/>);
 const user=userEvent.setup();await user.click(screen.getByRole('checkbox',{name:/对比固定/}));await user.click(screen.getByRole('checkbox',{name:/读取已授权/}));
 await user.type(screen.getByLabelText('回环端口'),'8080');await user.click(screen.getByText('项目环境历史基线与修复验证'));
 await user.click(screen.getByRole('button',{name:'申请采集并留存历史基线'}));expect(baseline).toHaveBeenCalledExactlyOnceWith({kind:'capture',session_id:'session',request});
 expect(await screen.findByText(/retention denied/)).toBeInTheDocument();expect(compare).not.toHaveBeenCalled();
});
it('uses exact scoped histories, task request and reviewed change evidence; never asserts a root cause',async()=>{
 const api=vi.fn(async(op:EnvironmentBaselineOperation)=>{
  switch(op.kind){
   case 'list':return [newer,older,{...older,id:'other',target_device_id:'foreign-device'}];
   case 'compare':return observations;
   case 'options':return opts;
   case 'verify':return validation;
   case 'repair_report':return repair;
   default:return older
  }
 });
 render(<EnvironmentBaselinePanel bridge={{remoteEnvironmentBaseline:api}} sessionId="session" deviceId="device" request={request} requestValid disabled={false} taskLinks={taskLinks} changes={[change]} display={display} labelItem={labelItem}/>);
 const user=await choosePair();expect(within(screen.getByLabelText('旧基线')).getAllByRole('option')).toHaveLength(3);
 expect(await screen.findByText(/待核实的可能解释（非根因）/)).toBeInTheDocument();
 await user.click(screen.getByRole('button',{name:'读取可用于验证的固定动作'}));
 const tasks=await screen.findByLabelText('验证任务');expect(within(tasks).getAllByRole('option')).toHaveLength(2);
 await user.selectOptions(tasks,'check-task');await user.click(screen.getByRole('button',{name:'核对检查任务凭证'}));expect(api).toHaveBeenCalledWith({kind:'verify',session_id:'session',selection:selected});
 expect(await screen.findByText(/实际检查成功，故障原因与业务恢复仍未建立/)).toBeInTheDocument();
 expect(screen.getByRole('button',{name:'核对修复证据'})).toBeDisabled();
 await user.selectOptions(screen.getByLabelText('修复变更'),'change');await user.selectOptions(screen.getByLabelText('变更验证任务'),'staged-test');
 await user.selectOptions(screen.getByLabelText('修复观察条件'),JSON.stringify(repair.criterion.criterion));
 await user.click(screen.getByRole('button',{name:'核对修复证据'}));
 expect(api).toHaveBeenLastCalledWith({kind:'repair_report',session_id:'session',selection:{validation:selected,change:{change_id:'change',review_sha256:'review'},change_validation_task_id:'staged-test',criterion:repair.criterion.criterion}});
 expect(await screen.findByText(/观察到条件由不满足变为满足/)).toBeInTheDocument();
 expect(screen.getByText(/不是精确应用时刻/)).toBeInTheDocument();expect(screen.getByText(/故障原因尚未建立/)).toBeInTheDocument();
});
it('does not allow historical snapshots to confer current task verification or repair authority',async()=>{
 const a={...older,session_id:'old-session'},b={...newer,session_id:'old-session'};
 const api=vi.fn(async(op:EnvironmentBaselineOperation)=>op.kind==='list'?[b,a]:{...observations,before:a,after:b});
 render(<EnvironmentBaselinePanel bridge={{remoteEnvironmentBaseline:api}} sessionId="session" deviceId="device" request={request} requestValid disabled={false} taskLinks={taskLinks} changes={[change]} display={display} labelItem={labelItem}/>);
 await choosePair();expect(await screen.findByText(/跨会话记录只用于历史观察/)).toBeInTheDocument();
 expect(screen.queryByRole('button',{name:'读取可用于验证的固定动作'})).toBeNull();
});
it('routes only actual typed template and baseline operations through the workspace bridge',async()=>{
 const call=vi.fn();const bridge=workspaceBridge(call) as RemoteWorkspaceBridge;
 await bridge.remoteEnvironmentBaseline!({kind:'compare',before:'old',after:'new'});await bridge.remoteWorkflowTemplate!({kind:'read',template_id:'template',revision:1});
 expect(call.mock.calls).toEqual([[{operation:'environment_baseline',body:{kind:'compare',before:'old',after:'new'}}],[{operation:'workflow_template',body:{kind:'read',template_id:'template',revision:1}}]]);
});
it('rejects a fabricated check result with mismatched execution identity or an impossible time interval',async()=>{
 const api=vi.fn(async(op:EnvironmentBaselineOperation)=>op.kind==='list'?[newer,older]:op.kind==='compare'?observations:op.kind==='options'?opts:{...validation,validation_task:{...validation.validation_task,evidence:{...evidence,terminal_recorded_at:'2026-12-27T02:00:00Z'}}});
 render(<EnvironmentBaselinePanel bridge={{remoteEnvironmentBaseline:api}} sessionId="session" deviceId="device" request={request} requestValid disabled={false} taskLinks={taskLinks} display={display} labelItem={labelItem}/>);
 const user=await choosePair();await user.click(screen.getByRole('button',{name:'读取可用于验证的固定动作'}));await user.selectOptions(await screen.findByLabelText('验证任务'),'check-task');await user.click(screen.getByRole('button',{name:'核对检查任务凭证'}));
 expect(await screen.findByText(/任务结果与基线范围或执行证据不符/)).toBeInTheDocument();expect(screen.queryByRole('region',{name:'独立检查结果'})).toBeNull();expect(screen.queryByRole('button',{name:'核对修复证据'})).toBeNull();
});
