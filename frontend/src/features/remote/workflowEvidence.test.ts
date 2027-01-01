import {expect,it} from 'vitest';
import {evidenceLabel,exactRemainingPlan,remainingEligibility} from './workflowEvidence';
import type {WorkflowHandoff,WorkflowHandoffStep,HandoffTaskResult} from '../../lib/types';

const row=(id:string,state:WorkflowHandoffStep['evidence_state']):WorkflowHandoffStep=>({step:{request_id:id,action_name:'build',wait_seconds:30},known_task_id:state==='succeeded'?'task-'+id:null,historical_phase:'unknown',dispatched:state==='succeeded',evidence_state:state});
const preview:WorkflowHandoff={original_session_id:'old',current_session_id:'new',target_device_id:'target',target_fingerprint:'fingerprint',plan_id:'plan',plan_title:'workflow',verification_state:'verified',handoff_boundary:'stopped_after_current',journal_path_matches:true,can_prepare_remaining:true,steps:[row('a','succeeded'),row('b','confirmed_undispatched')]};
const result:HandoffTaskResult={original_session_id:'old',current_session_id:'new',request_id:'a',status:{task_id:'task-a',state:'succeeded',exit_code:0,evidence:{request_id:'a',action_name:'build',approval_confirmed:true,process_started_at:'2026-01-01T00:00:00Z',state_matches_persisted:true,terminal_recorded_at:'2026-01-01T00:00:01Z',successful_exit:true,saved_output_bytes:0,output_truncated:false}}};
it('does not use dispatched=false or a copied snapshot as proof of non-dispatch',()=>{
 expect(evidenceLabel(row('a',undefined),preview)).toBe('是否执行未知');
 expect(evidenceLabel(row('a','confirmed_undispatched'),{...preview,journal_path_matches:false})).toBe('是否执行未知');
 expect(remainingEligibility({...preview,verification_state:'incomplete'}, {a:result}).ready).toBe(false);
 expect(remainingEligibility({...preview,journal_path_matches:false}, {a:result}).ready).toBe(false);
 expect(remainingEligibility({...preview,can_prepare_remaining:false}, {a:result}).ready).toBe(false);
});
it('requires canonical boundary, continuous suffix and fresh successful prefix on exact identities',()=>{
 expect(remainingEligibility(preview,{}).ready).toBe(false);
 expect(remainingEligibility(preview,{a:{...result,current_session_id:'elsewhere'}}).ready).toBe(false);
 expect(remainingEligibility(preview,{a:{...result,status:{...result.status,evidence:undefined}}}).ready).toBe(false);
 const eligible=remainingEligibility(preview,{a:result});
 expect(eligible.ready).toBe(true);
 expect(eligible.suffix.map(s=>s.step.request_id)).toEqual(['b']);
 expect(exactRemainingPlan(preview,{plan_id:'fresh',title:'only suffix',steps:[{...preview.steps[1]!.step,request_id:'fresh-b'}]},eligible.suffix)).toBe(true);
 expect(exactRemainingPlan(preview,{plan_id:'fresh',title:'duplicate original',steps:[preview.steps[0]!.step]},eligible.suffix)).toBe(false);
 expect(remainingEligibility({...preview,steps:[...preview.steps,row('c','unknown')]},{a:result}).ready).toBe(false);
});
