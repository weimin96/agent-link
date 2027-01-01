import {act,render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {AssistanceCasePanel} from './AssistanceCasePanel';
import type {AssistanceCase,CaseSelection,ChangeStatus,EnvironmentBaselineOperation,EnvironmentBaselineSummary,RepairSelection} from '../../lib/types';

const current:EnvironmentBaselineSummary={id:'case',session_id:'session',target_device_id:'device',target_fingerprint:'fp',project_scope_id:'scope',project_session_only:false,request:{include_project:true,probe_tools:true},collected_at:'2026-08-01T00:00:00Z',saved_at:'2026-08-01T00:00:01Z'};
const ref={...current,id:'before',session_id:'prior',collected_at:'2026-07-31T00:00:00Z'};
const links={sessionId:'session',tasks:[{taskId:'good',requestId:'good-request',sessionId:'session',actionName:'build',state:'succeeded'},
 {taskId:'foreign',requestId:'foreign-request',sessionId:'other',actionName:'foreign',state:'succeeded'},
 {taskId:'old',requestId:'old-request',sessionId:'session',originalSessionId:'prior',readOnly:true,actionName:'historical',state:'succeeded'}],open:vi.fn()};
const change:ChangeStatus={change_id:'changed',review_sha256:'sha',baseline_scope_id:'scope',plan_sha256:'plan',base_commit:'base',state:'applied',file_count:1,validation_actions:['build'],completed_validations:[]};
const task={task_id:'good',request_id:'good-request',approved:true,started_at:'2026-08-01T00:10:00Z',completed_at:'2026-08-01T00:10:01Z',terminal_recorded_at:'2026-08-01T00:10:01Z',state:'succeeded',successful_exit:true};
function receipt(selection:CaseSelection):AssistanceCase {
 return {version:1,case_id:selection.baseline_id,target_device_id:'device',session_id:'session',symptom:selection.symptom,reference_baseline_id:selection.reference_baseline_id??null,
 after_baseline_id:null,observed_differences:[],hypotheses:[],workflow_history:null,change:null,staged_task_id:null,staged_definition_matches_now:null,task:null,criterion_fact:null,verification:'not_checked',recovery:'not_checked',cause_established:false};
}
const props=(op:(operation:EnvironmentBaselineOperation)=>Promise<unknown>)=>({bridge:{remoteEnvironmentBaseline:op},current,history:[current,ref,{...ref,id:'wrong',target_device_id:'foreign'}],sessionId:'session',deviceId:'device',taskLinks:links,changes:[change],repair:null as RepairSelection|null,disabled:false,display:String,labelItem:(v:string)=>v,onBusy:vi.fn()});
it('uses exact scoped evidence, and completed task is not called independent verification',async()=>{
 const call=vi.fn(async(op:EnvironmentBaselineOperation)=>op.kind==='assistance_case'?{...receipt(op.selection),task,guidance:{next:'list_registered_checks',tool:'checks'}}:undefined);
 render(<AssistanceCasePanel {...props(call)}/>);
 const user=userEvent.setup();await user.click(screen.getByText('故障协助单'));
 expect(within(screen.getByLabelText('核实证据（可选）')).queryByText(/foreign|historical/)).toBeNull();
 await user.selectOptions(screen.getByLabelText('故障类型'),'startup_failure');
 await user.selectOptions(screen.getByLabelText('对照基线（可选）'),'before');
 await user.selectOptions(screen.getByLabelText('核实证据（可选）'),'task:good');
 expect(call).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'核实协助单'}));
 expect(call).toHaveBeenCalledExactlyOnceWith({kind:'assistance_case',session_id:'session',selection:{baseline_id:'case',symptom:'startup_failure',reference_baseline_id:'before',evidence:{kind:'task',task_id:'good',request_id:'good-request'}}});
 const result=await screen.findByRole('region',{name:'故障协助单核实结果'});
 expect(result).toHaveTextContent('尚未独立验证');expect(result).toHaveTextContent('退出结果：成功');expect(result).toHaveTextContent('故障原因尚未确认');
 expect(result).toHaveTextContent('已注册检查选择独立验证');
});
it('shows separately verified repair and historical definition only after an exact matching repair receipt',async()=>{
 const repair:RepairSelection={validation:{before:'case',after:'after',task_id:'good',request_id:'good-request',action_name:'build'},change:{change_id:'changed',review_sha256:'sha'},change_validation_task_id:'stage',criterion:{kind:'artifact_present',artifact:'dist'}};
 const call=vi.fn(async(op:EnvironmentBaselineOperation)=>op.kind==='assistance_case'?{...receipt(op.selection),task,after_baseline_id:'after',change:{reference:repair.change,state:'applied',matches_review:true,applied_at:null},
 staged_task_id:'stage',staged_definition_matches_now:false,criterion_fact:'artifact.dist',verification:'criterion_transition_observed',recovery:'ready_at_inspection'}:undefined);
 render(<AssistanceCasePanel {...props(call)} repair={repair}/>);
 const user=userEvent.setup();await user.click(screen.getByText('故障协助单'));await user.selectOptions(screen.getByLabelText('核实证据（可选）'),'repair');await user.click(screen.getByRole('button',{name:'核实协助单'}));
 const result=await screen.findByRole('region',{name:'故障协助单核实结果'});
 expect(result).toHaveTextContent('满足已选条件（独立检查通过）');expect(result).toHaveTextContent('历史定义（已变化）');expect(result).toHaveTextContent('检查时具备恢复条件');
 expect(result).toHaveTextContent('故障原因尚未确认');
});
it('never displays a foreign receipt or an interrupted response as current proof',async()=>{
 let resolve!:(value:unknown)=>void;
 const call=vi.fn(()=>new Promise<unknown>(r=>{resolve=r}));
 const p=props(call);const view=render(<AssistanceCasePanel {...p}/>);
 const user=userEvent.setup();await user.click(screen.getByText('故障协助单'));await user.click(screen.getByRole('button',{name:'核实协助单'}));
 await act(async()=>resolve({...receipt({baseline_id:'case',symptom:'build_failure'}),session_id:'other'}));
 expect(await screen.findByRole('alert')).toHaveTextContent('回执与所选证据不符');
 await user.click(screen.getByRole('button',{name:'核实协助单'}));
 view.rerender(<AssistanceCasePanel {...p} disabled/>);
 await act(async()=>resolve(receipt({baseline_id:'case',symptom:'build_failure'})));
 expect(screen.queryByRole('region',{name:'故障协助单核实结果'})).toBeNull();
 expect(screen.getByRole('button',{name:'核实协助单'})).toBeDisabled();
});
