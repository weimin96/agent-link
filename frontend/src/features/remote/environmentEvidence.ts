import type {EnvironmentBaselineSummary,EnvironmentBaselineComparison,EnvironmentValidationSelection,EnvironmentObservedValidation} from '../../lib/types';
export function summary(value:unknown):EnvironmentBaselineSummary{
 const s=value as EnvironmentBaselineSummary;
 if(!s||typeof s.id!=='string'||!s.id||typeof s.session_id!=='string'||typeof s.target_device_id!=='string'||typeof s.target_fingerprint!=='string'||!s.request||typeof s.request.probe_tools!=='boolean'||typeof s.request.include_project!=='boolean'||(s.request.loopback_ports!==undefined&&(!Array.isArray(s.request.loopback_ports)||s.request.loopback_ports.some(p=>!Number.isInteger(p)||p<1||p>65535)))||!Number.isFinite(Date.parse(s.collected_at)))throw Error('基线身份无法核实');
 return s;
}
export function comparison(value:unknown,before:string,after:string):EnvironmentBaselineComparison{
 const c=value as EnvironmentBaselineComparison;
 if(!c||summary(c.before).id!==before||summary(c.after).id!==after||!Array.isArray(c.observed_differences)||!Array.isArray(c.hypotheses)||c.observed_differences.some(d=>!d||typeof d.item!=='string')||c.hypotheses.some(h=>!h||typeof h.fact_id!=='string'||typeof h.possible_explanation!=='string'))throw Error('返回的观察与所选基线不符');
 return c;
}
export function matchesValidation(value:unknown,sessionId:string,deviceId:string,selection:EnvironmentValidationSelection):EnvironmentObservedValidation {
 const v=value as EnvironmentObservedValidation;
 if(!v||v.session_id!==sessionId||!v.validation_task||v.validation_task.task_id!==selection.task_id||v.validation_task.evidence?.request_id!==selection.request_id||v.validation_task.evidence?.action_name!==selection.action_name||!['checked_action_succeeded_cause_not_established','checked_action_failed_cause_not_established'].includes(v.conclusion))throw Error('检查任务身份或回执不符');
 const compared=comparison(v.observations,selection.before,selection.after);
 const task=v.validation_task,proof=task.evidence;
 const start=Date.parse(proof?.process_started_at??''),end=Date.parse(proof?.terminal_recorded_at??'');
 const successful=task.state==='succeeded'&&task.exit_code===0&&proof?.successful_exit===true&&v.conclusion==='checked_action_succeeded_cause_not_established';
 const failed=task.state==='failed'&&typeof task.exit_code==='number'&&task.exit_code!==0&&proof?.successful_exit===false&&v.conclusion==='checked_action_failed_cause_not_established';
 if([compared.before,compared.after].some(b=>b.session_id!==sessionId||b.target_device_id!==deviceId)||proof?.approval_confirmed!==true||!proof.state_matches_persisted||!Number.isFinite(start)||!Number.isFinite(end)||start<Date.parse(compared.before.collected_at)||end<start||end>Date.parse(compared.after.collected_at)||!successful&&!failed)throw Error('核对的任务结果与基线范围或执行证据不符');
 return v;
}
