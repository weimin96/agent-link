import type {HandoffTaskResult,WorkflowEvidenceBoundary,WorkflowEvidenceState,WorkflowHandoff,WorkflowHandoffStep,WorkflowPlan,WorkflowStep} from '../../lib/types';

const states:Record<WorkflowEvidenceState,string>={
 dispatch_intent:'存在提交意图，结果待核实',
 accepted:'已受理，结果待核实',
 succeeded:'有成功执行记录',
 failed:'有失败执行记录',
 rejected:'有明确拒绝记录',
 confirmed_undispatched:'确认未派发',
 unknown:'是否执行未知',
};
export function reliableBoundary(view:WorkflowEvidenceBoundary|null|undefined){
 return view?.verification_state==='verified'&&view.journal_path_matches===true&&
  (view.handoff_boundary==='stopped_after_current'||view.handoff_boundary==='budget_exhausted');
}
export function evidenceState(step:WorkflowHandoffStep|undefined,view:WorkflowEvidenceBoundary|null|undefined):WorkflowEvidenceState {
 const state=step?.evidence_state;
 // Legacy, truncated or contradictory status never turns absence of an event
 // into non-execution. Only canonical core evidence can establish it.
 if(!state||!Object.hasOwn(states,state)||!view?.verification_state||view.verification_state==='invalid')return 'unknown';
 if(state==='confirmed_undispatched'&&!reliableBoundary(view))return 'unknown';
 return state;
}
export const evidenceLabel=(step:WorkflowHandoffStep|undefined,view:WorkflowEvidenceBoundary|null|undefined)=>states[evidenceState(step,view)];
const sameStep=(a:WorkflowStep,b:WorkflowStep)=>a.request_id===b.request_id&&a.action_name===b.action_name&&a.wait_seconds===b.wait_seconds;
export function matchingStep(rows:WorkflowHandoffStep[]|undefined,step:WorkflowStep) {
 if(!Array.isArray(rows))return undefined;
 const matches=rows.filter(s=>s?.step&&s.step.request_id===step.request_id);
 return matches.length===1&&sameStep(matches[0]!.step,step)?matches[0]:undefined;
}
export function matchesHistoricalResult(preview:WorkflowHandoff,row:WorkflowHandoffStep,result:HandoffTaskResult|undefined){
 const status=result?.status,proof=status?.evidence;
 return !!result&&result.original_session_id===preview.original_session_id&&result.current_session_id===preview.current_session_id&&result.request_id===row.step.request_id&&
  !!status?.task_id&&(!row.known_task_id||row.known_task_id===status.task_id)&&!!proof&&proof.request_id===row.step.request_id&&proof.action_name===row.step.action_name;
}
export function freshSuccessful(preview:WorkflowHandoff,row:WorkflowHandoffStep,result:HandoffTaskResult|undefined){
 const status=result?.status,e=status?.evidence;
 return matchesHistoricalResult(preview,row,result)&&status?.state==='succeeded'&&status.exit_code===0&&e?.successful_exit===true&&e.approval_confirmed===true&&e.state_matches_persisted===true&&
  !!e.process_started_at&&!!e.terminal_recorded_at&&Number.isFinite(Date.parse(e.process_started_at))&&Date.parse(e.terminal_recorded_at)>=Date.parse(e.process_started_at);
}
export function remainingEligibility(preview:WorkflowHandoff|null,results:Record<string,HandoffTaskResult>){
 if(!preview||preview.can_prepare_remaining!==true||!reliableBoundary(preview))return {suffix:[],ready:false,reason:'没有可信的原始停止边界，禁止生成剩余步骤。可逐项申请只读核实。'} as const;
 if(!Array.isArray(preview.steps)||!preview.steps.length||new Set(preview.steps.map(s=>s.step.request_id)).size!==preview.steps.length)return {suffix:[],ready:false,reason:'原步骤身份无法核实。'} as const;
 const first=preview.steps.findIndex(s=>evidenceState(s,preview)==='confirmed_undispatched');
 if(first<0)return {suffix:[],ready:false,reason:'不存在核心确认未派发的后续步骤。'} as const;
 const prefix=preview.steps.slice(0,first),suffix=preview.steps.slice(first);
 if(!prefix.every(s=>evidenceState(s,preview)==='succeeded')||!suffix.every(s=>evidenceState(s,preview)==='confirmed_undispatched'))return {suffix:[],ready:false,reason:'原步骤状态不完整或不连续，禁止继续。'} as const;
 const ready=prefix.every(s=>freshSuccessful(preview,s,results[s.step.request_id]));
 return {suffix,ready,reason:ready?'已核对前置任务；生成草案时还需核心重新核实。':'需要逐项重新取得并核对先前任务的成功执行凭证。'};
}
export function exactRemainingPlan(preview:WorkflowHandoff,plan:WorkflowPlan,suffix:readonly WorkflowHandoffStep[]){
 if(!plan?.plan_id||plan.plan_id===preview.plan_id||!Array.isArray(plan.steps)||plan.steps.length!==suffix.length||new Set(plan.steps.map(s=>s.request_id)).size!==plan.steps.length)return false;
 const original=new Set(preview.steps.map(s=>s.step.request_id));
 return plan.steps.every((step,i)=>!!step.request_id&&!original.has(step.request_id)&&step.action_name===suffix[i]!.step.action_name&&step.wait_seconds===suffix[i]!.step.wait_seconds);
}
