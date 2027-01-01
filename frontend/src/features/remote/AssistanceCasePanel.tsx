import '../../components/filled-field.css';
import './remote-tools.css';
import {Description} from '@weimin96/wiui';
import {Disclosure} from '../../components/Disclosure';
import {useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Button,Input,Select} from '../../components/ui';
import {describeDesktopError,desktopMessage} from '../../lib/desktopFeedback';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {AssistanceCase,CaseEvidenceSelection,CaseSelection,CaseSymptom,ChangeStatus,EnvironmentBaselineSummary,RepairSelection} from '../../lib/types';
import {LinkedTask,type TaskLinks} from '../tasks/LinkedTask';
import {ReadLifecycle} from '../shared/readLifecycle';

const symptoms:Record<CaseSymptom,string>={build_failure:'构建失败',startup_failure:'启动失败',service_unavailable:'服务不可用',environment_mismatch:'环境差异',other:'其他'};
const verified:Record<AssistanceCase['verification'],string>={not_checked:'尚未独立验证',criterion_transition_observed:'满足已选条件（独立检查通过）',already_satisfied_before:'变更前已满足条件',criterion_not_satisfied:'已选条件仍未满足',independent_check_failed:'独立检查未通过',reviewed_files_changed:'受审文件已变化',incomplete:'证据不足'};
const recovery:Record<AssistanceCase['recovery'],string>={not_checked:'尚未检查',ready_at_inspection:'检查时具备恢复条件',blocked:'当前恢复条件不满足',unknown:'待核实',not_applicable:'不适用'};
const guidance:Record<string,string>={review_workflow_receipts:'核对原计划历史回执',reconcile_original_task:'核实原任务，不重复派发',inspect_reviewed_change:'核对受审变更',list_registered_checks:'从已注册检查选择独立验证',compare_approved_observations:'核对已批准的前后观测',present_verified_criterion:'展示已核实条件',stop_for_owner_review:'请目标端进一步核实'};
const taskState:Record<string,string>={pending:'待处理',awaiting_approval:'待批准',accepted:'已受理',running:'运行中',succeeded:'已完成',failed:'失败',cancelled:'已取消',rejected:'已拒绝',unknown:'待核实'};
const evidenceState:Record<string,string>={dispatch_intent:'曾请求派发',accepted:'已受理',succeeded:'有历史成功回执',failed:'有历史失败回执',rejected:'已有拒绝回执',confirmed_undispatched:'确认未派发',unknown:'待核实'};
const stepReview:Record<string,string>={reconcile_original_receipt:'核实原回执',historical_receipt_only:'仅历史回执',review_fresh_suffix:'另行审阅剩余步骤',do_not_retry:'勿重试'};
const changeState:Record<string,string>={prepared:'已准备独立工作区',validating:'验证中',applying:'应用中',applied:'已应用',restoring:'恢复中',restored:'已恢复',discarded:'已清理',unknown:'待核实'};
const field='block w-full filled-field';
const tri=(v:boolean|null)=>v===true?'已核实':v===false?'否':'未核实';
const date=(value:string)=>new Date(value).toLocaleString();
type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'>;current:EnvironmentBaselineSummary;history:EnvironmentBaselineSummary[];
 sessionId:string;deviceId:string;taskLinks?:TaskLinks;changes:ChangeStatus[];repair:RepairSelection|null;disabled:boolean;
 display:(value:unknown)=>string;labelItem:(key:string)=>string;onBusy:(busy:boolean)=>void};

function sameChange(a:AssistanceCase['change'],b:{change_id:string;review_sha256:string}){
 return a?.reference?.change_id===b.change_id&&a.reference.review_sha256===b.review_sha256;
}
function matches(raw:unknown,selection:CaseSelection,sessionId:string,deviceId:string):AssistanceCase{
 const c=raw as AssistanceCase;
 if(!c||c.version!==1||c.case_id!==selection.baseline_id||c.session_id!==sessionId||c.target_device_id!==deviceId||
   c.symptom!==selection.symptom||(c.reference_baseline_id??undefined)!==selection.reference_baseline_id||c.cause_established!==false||
   !Object.hasOwn(verified,c.verification)||!Object.hasOwn(recovery,c.recovery)||!Array.isArray(c.observed_differences)||!Array.isArray(c.hypotheses)||c.observed_differences.some(d=>!d||typeof d.item!=='string')||c.hypotheses.some(h=>!h||typeof h.possible_explanation!=='string')||
   (c.workflow_history?.plan_id??undefined)!==selection.workflow_plan_id||
   c.workflow_history&&(!selection.workflow_plan_id||!Array.isArray(c.workflow_history.steps)))throw Error('协助单回执与所选证据不符');
 const evidence=selection.evidence;
 const task=(id:string,request:string)=>c.task?.task_id===id&&c.task.request_id===request;
 if(evidence?.kind==='task'&&!task(evidence.task_id,evidence.request_id)||
    evidence?.kind==='change'&&!sameChange(c.change,evidence.reference)||
    evidence?.kind==='repair'&&(!sameChange(c.change,evidence.selection.change)||!task(evidence.selection.validation.task_id,evidence.selection.validation.request_id)||
      c.after_baseline_id!==evidence.selection.validation.after||c.staged_task_id!==evidence.selection.change_validation_task_id)||
    evidence?.kind!=='repair'&&c.verification!=='not_checked'||!evidence&&(c.task||c.change||c.staged_task_id)||evidence?.kind==='task'&&c.change||evidence?.kind==='change'&&c.task)throw Error('协助单证据与原选择不符');
 return c;
}

export function AssistanceCasePanel({bridge,current,history,sessionId,deviceId,taskLinks,changes,repair,disabled,display,labelItem,onBusy}:Props){
 const [symptom,setSymptom]=useState<CaseSymptom>('build_failure');
 const [reference,setReference]=useState(''),[wanted,setWanted]=useState(''),[workflow,setWorkflow]=useState('');
 const [report,setReport]=useState<AssistanceCase|null>(null),[error,setError]=useState(''),[busy,setBusy]=useState(false);
 const owner=useMemo(()=>({bridge,sessionId,deviceId,baseline:current.id,reads:new ReadLifecycle(),alive:false}),[bridge,sessionId,deviceId,current.id]);
 const busyRef=useRef(false);
 useLayoutEffect(()=>{
  owner.alive=true;busyRef.current=false;setBusy(false);
  return ()=>{owner.alive=false;owner.reads.invalidate();};
 },[owner]);
 useLayoutEffect(()=>{
  if(disabled){owner.reads.invalidate();setReport(null);}
 },[disabled,owner]);
 const references=history.filter(b=>b.id!==current.id&&b.target_device_id===deviceId&&b.target_fingerprint===current.target_fingerprint&&
   (!b.project_session_only||b.session_id===sessionId)&&b.project_scope_id===current.project_scope_id&&Date.parse(b.collected_at)<Date.parse(current.collected_at)&&
   b.request.probe_tools===current.request.probe_tools&&b.request.include_project===current.request.include_project&&
   JSON.stringify(b.request.loopback_ports??null)===JSON.stringify(current.request.loopback_ports??null));
 const evidenceOptions:{id:string;label:string;selection:CaseEvidenceSelection}[]=[];
 if(taskLinks?.sessionId===sessionId)for(const t of taskLinks.tasks.filter(t=>t.sessionId===sessionId&&!t.readOnly&&(!t.originalSessionId||t.originalSessionId===sessionId)&&!!t.requestId)){
  evidenceOptions.push({id:'task:'+t.taskId,label:'任务 · '+(t.actionName??t.taskId),selection:{kind:'task',task_id:t.taskId,request_id:t.requestId!}});
 }
 if(current.project_scope_id)for(const c of changes.filter(c=>c.baseline_scope_id===current.project_scope_id&&!!c.review_sha256)){
  evidenceOptions.push({id:'change:'+c.change_id,label:'变更 · '+c.file_count+' 个文件（'+c.change_id.slice(0,8)+'）',selection:{kind:'change',reference:{change_id:c.change_id,review_sha256:c.review_sha256}}});
 }
 if(repair?.validation.before===current.id)evidenceOptions.push({id:'repair',label:'修复与独立验证',selection:{kind:'repair',selection:repair}});
 const validWorkflow=!workflow||/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(workflow);
 const selectedEvidence=evidenceOptions.find(option=>option.id===wanted);
 const valid=(!wanted||!!selectedEvidence)&&(!reference||references.some(r=>r.id===reference))&&validWorkflow;
 const invalidate=()=>{owner.reads.invalidate();setReport(null);setError('');};
 const choices={baseline_id:current.id,symptom,...reference&&{reference_baseline_id:reference},...workflow&&{workflow_plan_id:workflow},
   ...selectedEvidence&&{evidence:selectedEvidence.selection}} satisfies CaseSelection;
 const selectionKey=JSON.stringify(choices);
 useLayoutEffect(()=>{
   setReport(null);setError('');
   return ()=>owner.reads.invalidate();
 },[owner,selectionKey]);
 const inspect=async()=>{
  if(disabled||busyRef.current||!valid||current.session_id!==sessionId||current.target_device_id!==deviceId||!bridge.remoteEnvironmentBaseline)return;
  invalidate();busyRef.current=true;setBusy(true);onBusy(true);
  try{
   await owner.reads.read('case',async()=>matches(await bridge.remoteEnvironmentBaseline!({kind:'assistance_case',session_id:sessionId,selection:choices}),choices,sessionId,deviceId),
    value=>{if(owner.alive)setReport(value);},
    cause=>{if(owner.alive)setError(cause instanceof Error&&cause.message.startsWith('协助单')?cause.message:desktopMessage(describeDesktopError(cause,'workspace')));});
  }finally{if(owner.alive){busyRef.current=false;setBusy(false);onBusy(false);}}
 };
 return <Disclosure className="remote-tool-slice" label="故障协助单">
  <fieldset disabled={disabled||busy} className="grid gap-2">
   <label className="text-sm">故障类型<Select className={field} value={symptom} onChange={event=>setSymptom(event.target.value as CaseSymptom)}>
    {Object.entries(symptoms).map(([key,label])=><option key={key} value={key}>{label}</option>)}</Select></label>
   <label className="text-sm">对照基线（可选）<Select className={field} value={reference} onChange={e=>setReference(e.target.value)}>
     <option value="">不比较</option>{references.map(r=><option key={r.id} value={r.id}>{date(r.collected_at)}{r.session_id!==sessionId?' · 历史会话':''}</option>)}</Select></label>
   <label className="text-sm">核实证据（可选）<Select className={field} value={wanted} onChange={e=>setWanted(e.target.value)}>
     <option value="">仅检查基线</option>{evidenceOptions.map(o=><option key={o.id} value={o.id}>{o.label}</option>)}</Select></label>
   <Disclosure label="关联历史操作计划"><label className="text-sm">原计划 ID<Input value={workflow} className={field} placeholder="仅同会话的受管计划" onChange={e=>setWorkflow(e.target.value.trim())}/></label>
    {!validWorkflow&&<p role="status" className="text-sm">请输入完整计划 ID。</p>}</Disclosure>
   <div><Button size="md" variant="primary" disabled={!valid||disabled||busy} onClick={()=>void inspect()}>{busy?'正在核实…':'核实协助单'}</Button></div>
  </fieldset>
  {error&&<p role="alert" className="text-sm">{error}</p>}
  {report&&!disabled&&<section aria-label="故障协助单核实结果" className="space-y-2 text-sm">
    <Description items={[
      {key:'verification',label:'独立验证',value:verified[report.verification]},
      {key:'recovery',label:'恢复状态',value:recovery[report.recovery]},
      {key:'cause',label:'故障原因',value:'尚未确认'},
      ...(report.criterion_fact?[{key:'criterion',label:'已核实条件',value:labelItem(report.criterion_fact)}]:[])
    ]}/>
    {report.task&&<div className="rounded border p-2 space-y-1"><strong>目标任务 · {taskState[report.task.state]??'待核实'}</strong>
      <p>批准：{tri(report.task.approved)} · 已启动：{report.task.started_at?'是':'未确认'} · 已结束：{report.task.completed_at?'是':'未确认'} · 退出结果：{report.task.successful_exit===true?'成功':report.task.successful_exit===false?'未成功':'待核实'}</p>
      <LinkedTask links={taskLinks} reference={{taskId:report.task.task_id,requestId:report.task.request_id,sourceSessionId:sessionId}} disabled={disabled}/>
    </div>}
    {report.change&&<div className="rounded border p-2"><strong>受审变更 · {changeState[report.change.state]??'待核实'}</strong>
      <p>当前文件匹配受审结果：{tri(report.change.matches_review)}</p>
      {report.staged_task_id&&<p>隔离验证定义：{report.staged_definition_matches_now===true?'已核实当前定义':report.staged_definition_matches_now===false?'历史定义（已变化）':'当前定义待核实'}</p>}
    </div>}
    {report.observed_differences.length>0&&<Disclosure label={<>观察差异 · {report.observed_differences.length} 项</>}><ul>
     {report.observed_differences.map((d,i)=><li key={i}>{labelItem(d.item)}：{display(d.left)} → {display(d.right)}</li>)}</ul></Disclosure>}
    {report.hypotheses.length>0&&<Disclosure label={<>待验证假设 · {report.hypotheses.length} 项</>}><ul>{report.hypotheses.map((h,i)=><li key={i}>{h.possible_explanation}</li>)}</ul></Disclosure>}
    {report.workflow_history&&<Disclosure label={<>历史计划回执 · {report.workflow_history.consistency==='verified'?'日志链已核实':'日志链待核实'}</>}>
     <ul>{report.workflow_history.steps.map((step,i)=>{
      const state=Array.isArray(step)?step[1]:step.historical_evidence;
      return <li key={i}>步骤 {i+1}：{evidenceState[state]??'历史状态待核实'}{!Array.isArray(step)&&stepReview[step.next_review]?' · '+stepReview[step.next_review]:''}</li>;
     })}</ul></Disclosure>}
    {report.guidance&&guidance[report.guidance.next]&&<p>下一步：{guidance[report.guidance.next]}</p>}
  </section>}
 </Disclosure>;
}
