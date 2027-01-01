import './remote-tools.css';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import {Progress} from '@weimin96/wiui';
import {evidenceLabel,evidenceState,matchingStep,reliableBoundary} from './workflowEvidence';
import {useState,useRef} from 'react';
import {LinkedTask,type TaskLinks,type TaskReference} from '../tasks/LinkedTask';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import {Button} from '../../components/ui';
import {TaskEvidence} from '../tasks/TaskEvidence';
import type {WorkflowJournal} from '../../lib/types';
import type {Observation,RunBinding} from './useWorkflowObservation';

const events:Record<string,string>={review_pending:'等待目标端审批计划',review_confirmed:'目标端已批准计划',dispatch_intent:'已登记提交意图，受理未确认',accepted:'目标端已受理，等待任务结果',step_completed:'已记录成功回执',failed:'失败，后续步骤已停止',step_rejected:'本步被拒绝，后续步骤已停止',review_denied:'计划被拒绝',unknown:'结果待核实',stopped_after_current:'已确认停止后续步骤',budget_exhausted:'已达到执行预算，后续步骤停止'};
export function verifiedSummary(journal:WorkflowJournal) {
 if(journal.verification_state==='verified'&&journal.state==='completed'&&journal.plan_id&&journal.session_id&&journal.expected_steps!==null&&Number.isInteger(journal.expected_steps)&&journal.expected_steps>0&&journal.confirmed_steps===journal.expected_steps&&Array.isArray(journal.steps)&&journal.steps.length===journal.expected_steps&&new Set(journal.steps.map(row=>row.step?.request_id)).size===journal.expected_steps&&journal.steps.every(row=>evidenceState(row,journal)==='succeeded'))return '全部步骤已确认完成';
 if(journal.state==='stopped_after_current'||journal.state==='budget_exhausted')return reliableBoundary(journal)?events[journal.state]!:journal.verification_state==='verified'?'历史日志记录了停止边界，原始日志未核实':'结果待核实';
 if(journal.verification_state==='verified'&&events[journal.state])return events[journal.state];
 return '结果待核实';
}
function boundReference(binding:RunBinding,journal:WorkflowJournal|null,requestId:string):TaskReference|null {
 if(!journal||journal.plan_id!==binding.plan.plan_id||journal.session_id!==binding.sessionId)return null;
 const matches=journal.events.filter(e=>e.request_id===requestId);
 const accepted=matches.filter(e=>e.state==='accepted');
 if(accepted.length!==1||!accepted[0]?.task_id)return null;
 const taskId=accepted[0].task_id;
 const step=binding.plan.steps.find(s=>s.request_id===requestId),row=step&&matchingStep(journal.steps,step);
 if(!row||row.known_task_id!==taskId||evidenceState(row,journal)==='confirmed_undispatched')return null;
 if(matches.some(e=>(e.task_id&&e.task_id!==taskId)||(e.receipt&&(e.receipt.task_id!==taskId||e.receipt.evidence&&e.receipt.evidence.request_id!==requestId))))return null;
 return {taskId,requestId,sourceSessionId:binding.sessionId};
}
function WorkflowControls({binding,view,bridge,retry,disabled}:{binding:RunBinding;view:Observation;bridge:RemoteWorkspaceBridge;retry:()=>void;disabled:boolean}){
 const [intent,setIntent]=useState<{kind:'stop'|'cancel';taskId?:string}|null>(null);
 const [pending,setPending]=useState(false),[notice,setNotice]=useState(''),[stopAccepted,setStopAccepted]=useState(false);
 const lock=useRef(false);
 const journal=view.issue?null:view.snapshot;
 const terminal=journal?.verification_state==='verified';
 const lastStep=journal?.events.filter(e=>e.request_id).at(-1);
 const currentRef=lastStep?.request_id&&['accepted','unknown'].includes(lastStep.state)?boundReference(binding,journal,lastStep.request_id):null;
 const activeTask=currentRef&&!lastStep?.receipt&&(!terminal||journal?.state==='unknown')?currentRef:null;
 if(!bridge.remoteStopWorkflowAfterCurrent&&!bridge.remoteCancelWorkflowCurrentTask)return null;
 const submit=async()=>{
  if(lock.current||disabled||!intent)return;
  lock.current=true;setPending(true);setNotice('');
  try{
   if(intent.kind==='stop'){
    const response=await bridge.remoteStopWorkflowAfterCurrent!(binding.journal,binding.plan.plan_id);
    if(response.plan_id!==binding.plan.plan_id||response.session_id!==binding.sessionId||!['stop_requested','already_terminal'].includes(response.state))throw Error('停止回执与本次计划不符');
    setStopAccepted(true);
    setNotice(response.state==='stop_requested'?'停止后续请求已登记；当前任务不自动取消，等待边界确认。':'核心报告手册已经结束，请查询最终记录。');
   }else{
    if(!activeTask||intent.taskId!==activeTask.taskId)throw Error('当前任务已变化，请重新核对');
    await bridge.remoteCancelWorkflowCurrentTask!(binding.journal,binding.plan.plan_id,activeTask.taskId);
    setNotice('已收到取消调用响应。任务最终状态与后续结果仍以实际回执为准。');
   }
  }catch(e){setNotice('操作结果待核实：'+String(e))}
  finally{lock.current=false;setPending(false);setIntent(null);retry()}
 };
 return <div className="space-y-2 text-xs">
  <div className="flex gap-2 flex-wrap">
   {bridge.remoteStopWorkflowAfterCurrent&&!terminal&&<Button size="md" variant="danger" disabled={disabled||pending||stopAccepted} onClick={()=>setIntent({kind:'stop'})}>停止后续步骤</Button>}
   {bridge.remoteCancelWorkflowCurrentTask&&activeTask&&<Button size="md" variant="danger" disabled={disabled||pending} onClick={()=>setIntent({kind:'cancel',taskId:activeTask.taskId})}>取消当前任务</Button>}
  </div>
  {intent&&<div className="border rounded p-2 space-y-1"><p>{intent.kind==='stop'?'只停止派发后续步骤；已经派发的当前任务仍可能继续。':'向本次已确认的当前任务发出取消请求，不会直接撤销整个协助或改变已完成任务。'}</p>
   <Button size="md" variant="danger" disabled={disabled||pending||(intent.kind==='cancel'&&activeTask?.taskId!==intent.taskId)} onClick={()=>void submit()}>{intent.kind==='stop'?'确认停止后续步骤':'确认取消当前任务'}</Button><Button size="md" variant="secondary" disabled={pending} onClick={()=>setIntent(null)}>返回</Button>
  </div>}
  {notice&&<p role="status" className="break-all">{notice}</p>}
  {(!terminal||activeTask)&&<p className="text-[var(--text-secondary)]">立即停止整个协助在顶部会话控制栏，撤销整个会话授权。</p>}
 </div>;
}
export function WorkflowObservation({binding,view,busy,retry,bridge,disabled,taskLinks}:{binding:RunBinding;view:Observation;busy:boolean;retry:()=>void;bridge:RemoteWorkspaceBridge;disabled:boolean;taskLinks?:TaskLinks}){
 const {snapshot,issue}=view;
 const counted=snapshot?.steps?.filter(row=>evidenceState(row,snapshot)==='succeeded').length??0;
 const last=view.lastRead==null?null:new Date(view.lastRead).toLocaleTimeString();
 const issueLabel=issue==='foreign'?'日志属于其他计划或会话，不是本次运行的结果。':
  issue==='invalid'||issue==='missing_identity'?'日志缺少可核验的身份或执行记录，结果待核实。':
  issue==='stale'?'日志无法读取，本次结果待核实。':
  issue==='temporary'?'状态更新暂时不可用，尚未取得新的日志记录。':
  issue==='delayed'?'日志查询未返回，当前状态待核实。':
  issue==='waiting'?'等待本次计划的第一条日志。':null;
 return <section aria-label="本次手册进度" className="remote-tool-slice space-y-2">
  <h4 className="font-semibold">本次运行 · {binding.plan.title}</h4>
  <p role="status" className="text-sm">{issueLabel??(snapshot&&(busy&&snapshot.verification_state==='incomplete'?(events[snapshot.recorded_state??'']??'等待后续回执'):verifiedSummary(snapshot)))}</p>
  {snapshot?.steps&&<div className="space-y-1"><p className="text-xs">日志中成功记录 {counted} / {binding.plan.steps.length}</p><Progress label="日志中成功记录的步骤" value={counted} max={binding.plan.steps.length} className="w-full"/></div>}
  {!snapshot?.steps&&<p className="text-xs text-[var(--text-secondary)]">尚无逐项可信状态；是否执行仍待核实。</p>}
  {last&&<p className="text-xs">最近读取：{last}{snapshot?.last_confirmed_at&&Number.isFinite(Date.parse(snapshot.last_confirmed_at))?' · 最近确认记录：'+new Date(snapshot.last_confirmed_at).toLocaleString():''}</p>}
  {view.detail&&<Disclosure className="text-xs break-all" label="查询详情" keepMounted={false}>{view.detail}</Disclosure>}
  {issue&&<Button size="md" variant="secondary" onClick={retry}>重新查询（不重新执行）</Button>}
  {snapshot&&issue&&<p className="text-xs">以下为上次读到的记录，不代表当前进度。</p>}
  <ol aria-label="步骤时间轴" className="space-y-2">{binding.plan.steps.map((step,i)=>{
   const related=snapshot?.events.filter(e=>e.request_id===step.request_id)??[];
   const event=related[related.length-1],receipt=event?.receipt;
   const reference=boundReference(binding,issue?null:snapshot,step.request_id);
   const row=matchingStep(snapshot?.steps,step),state=evidenceState(row,snapshot);
   const review=snapshot?.events.find(e=>e.state==='review_confirmed')?.review?.steps?.find(r=>r.request_id===step.request_id&&r.action_name===step.action_name);
   const started=receipt?.evidence?.process_started_at,ended=receipt?.evidence?.terminal_recorded_at;
   const elapsed=started&&ended?(Date.parse(ended)-Date.parse(started))/1000:NaN;
   const tone=state==='succeeded'?'bg-[var(--success-bg)] text-[var(--success-text)]':state==='failed'||state==='rejected'?'bg-[var(--warning-bg)] text-[var(--danger-ink)]':state==='accepted'||state==='dispatch_intent'?'bg-[var(--warning-bg)] text-[var(--warning-text)]':'bg-[var(--bg-subtle)] text-[var(--text-secondary)]';
   const glyph=state==='succeeded'?'✓':state==='failed'||state==='rejected'?'!':state==='accepted'||state==='dispatch_intent'?'…':state==='confirmed_undispatched'?'○':'?';
   return <li key={step.request_id} className="relative flex gap-2 items-start min-w-0">
    <span aria-hidden="true" className={'flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-xs font-semibold '+tone}>{glyph}</span>
    <div className="min-w-0 flex-1 border-b border-[var(--border-default)] pb-2 space-y-1"><div className="flex flex-wrap items-center justify-between gap-1"><strong className="text-sm break-all">{i+1}. {step.action_name}</strong>
    {Number.isFinite(elapsed)&&elapsed>=0&&<span className="text-xs tabular-nums">{elapsed.toFixed(1)} 秒</span>}</div>
    <p className="text-xs">{evidenceLabel(row,snapshot)}{issue?'（上次记录）':''}</p>
    <Disclosure className="text-xs" label="时限及执行信息" keepMounted={false}>目标运行时限：{review?.runtime_timeout_seconds??'未取得目标端定义'}{review?' 秒':''}；本机观察时限：{step.wait_seconds} 秒。{event&&<p>日志事件：{events[event.state]??event.state}</p>}</Disclosure>
    {receipt&&<Disclosure className="text-xs" label={<>本步执行凭证{receipt.exit_code!=null?' · 退出码 '+receipt.exit_code:''}</>}><TaskEvidence evidence={receipt.evidence}/></Disclosure>}
    {reference&&<LinkedTask links={taskLinks} reference={reference} disabled={disabled}/>}
    </div>
   </li>;
  })}</ol>
  <WorkflowControls binding={binding} view={view} bridge={bridge} retry={retry} disabled={disabled}/>
  {snapshot&&<Disclosure className="text-xs" keepMounted={false} label="高级：日志记录与回执"><EvidenceCode value={snapshot}/></Disclosure>}
 </section>;
}
