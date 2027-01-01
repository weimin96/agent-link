import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {LinkedTask,type TaskLinks} from '../tasks/LinkedTask';
import {useRef,useState} from 'react';
import {Button} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {WorkflowHandoff,WorkflowPlan,HandoffTaskResult,WorkflowHandoffStep} from '../../lib/types';
import {TaskEvidence} from '../tasks/TaskEvidence';
import {evidenceLabel,evidenceState,exactRemainingPlan,freshSuccessful,matchesHistoricalResult,remainingEligibility} from './workflowEvidence';

const resultLabel=(state:string)=>({succeeded:'成功',failed:'失败',denied:'拒绝',cancelled:'已取消',running:'运行中',accepted:'已受理',unknown:'待核实'}[state]??'待核实');
export function WorkflowHandoffPanel({bridge,disabled,onDraft,sessionId,initialJournal='',taskLinks}:{sessionId:string;taskLinks?:TaskLinks;initialJournal?:string;bridge:RemoteWorkspaceBridge;disabled:boolean;onDraft:(plan:WorkflowPlan)=>void}){
 const [journal,setJournal]=useState(initialJournal);
 const [preview,setPreview]=useState<WorkflowHandoff|null>(null);
 const [results,setResults]=useState<Record<string,HandoffTaskResult>>({});
 const [lookupErrors,setLookupErrors]=useState<Record<string,string>>({});
 const [busy,setBusy]=useState(false);
 const [notice,setNotice]=useState('');
 const lock=useRef(false);
 if(!bridge.remoteWorkflowHandoff||!bridge.pickLocalPath)return null;
 const operation=async(fn:()=>Promise<void>)=>{
  if(disabled||lock.current)return;
  lock.current=true;setBusy(true);setNotice('');
  try{await fn()}catch(e){setNotice('操作未确认：'+String(e))}
  finally{lock.current=false;setBusy(false)}
 };
 const clear=()=>{setPreview(null);setResults({});setLookupErrors({});setNotice('')};
 const pick=async()=>{const path=await bridge.pickLocalPath!('file');if(path){setJournal(path);clear()}};
 const load=()=>operation(async()=>{
  clear();
  const result=await bridge.remoteWorkflowHandoff!(journal);
  if(!result||!('original_session_id'in result)||!('steps'in result)||result.current_session_id!==sessionId||result.original_session_id===sessionId||!result.original_session_id||!result.plan_id||!Array.isArray(result.steps)||!result.steps.length||result.steps.some(r=>!r.step?.request_id||!r.step.action_name)||new Set(result.steps.map(r=>r.step.request_id)).size!==result.steps.length)throw Error('历史身份无法核实，禁止生成草案');
  setPreview(result)
 });
 const recover=(row:WorkflowHandoffStep)=>operation(async()=>{
  if(!preview)return;
  const id=row.step.request_id;
  setResults(old=>{const next={...old};delete next[id];return next});
  setLookupErrors(old=>({...old,[id]:''}));
  try{
   const result=await bridge.remoteWorkflowHandoff!(journal,id);
   if(!result||!('status'in result)||!matchesHistoricalResult(preview,row,result))throw Error('目标回执身份或执行凭证无法核实');
   setResults(old=>({...old,[id]:result}))
  }catch(e){setLookupErrors(old=>({...old,[id]:'未取得可信任务回执；是否执行仍未知（'+String(e)+'）'}))}
 });
 const eligibility=remainingEligibility(preview,results);
 const draft=()=>operation(async()=>{
  if(!preview||!eligibility.ready)return;
  const path=await bridge.pickLocalPath!('new_file');if(!path)return;
  const result=await bridge.remoteWorkflowHandoff!(journal,undefined,path);
  if(!result||!('steps'in result)||!('title'in result)||!exactRemainingPlan(preview,result,eligibility.suffix))throw Error('新计划与确认未派发的后缀不符，未采用草案');
  onDraft(result);setNotice('已生成尚未授权的新计划。核对步骤后再主动提交。')
 });
 return <Disclosure className="remote-tool-slice" label="跨会话交接 · 恢复手册">
  <p className="text-xs">先核实历史任务，再决定是否接续。缺少记录不代表没有执行；旧授权不会继承。</p>
  <div className="flex flex-wrap items-center gap-2"><Button variant="secondary" disabled={disabled||busy} onClick={()=>void operation(pick)}>选择原手册日志</Button><Button variant="secondary" disabled={disabled||busy||!journal} onClick={()=>void load()}>核对交接记录</Button>{journal&&<span className="text-xs">已选择历史日志</span>}</div>
  {journal&&<Disclosure className="text-xs break-all" label="高级：原日志位置" keepMounted={false}>{journal}</Disclosure>}
  {preview&&<section aria-label="历史手册交接证据" className="space-y-2 rounded border border-[var(--border-default)] p-2">
   <div className="flex items-center justify-between gap-2 flex-wrap"><p className="text-sm font-medium break-words">{preview.plan_title}</p><span className="text-xs text-[var(--text-secondary)]">{preview.verification_state==='verified'?'结构已核对':preview.verification_state==='invalid'?'记录有冲突':'记录不完整／待核实'}</span></div>
   {preview.journal_path_matches!==true&&<p className="text-xs">未确认是原始运行日志，只能历史查看或重新申请只读核实。</p>}
   <ol className="space-y-2">{preview.steps.map((row,i)=>{
    const {step}=row,result=results[step.request_id],state=evidenceState(row,preview);
    return <li className="border-l-2 border-[var(--border-default)] pl-2 text-xs space-y-1" key={step.request_id}>
     <p className="font-medium break-words">{i+1}. {step.action_name}</p>
     <p>{evidenceLabel(row,preview)}（本机历史记录）</p>
     {state!=='confirmed_undispatched'&&<Button size="sm" variant="secondary" disabled={disabled||busy} onClick={()=>void recover(row)}>重新申请只读核实</Button>}
     {lookupErrors[step.request_id]&&<p role="status" className="break-all">{lookupErrors[step.request_id]}</p>}
     {result&&<div className="rounded bg-[var(--bg-subtle)] p-2">
      <p>目标实际状态：{resultLabel(result.status.state)} · 退出码 {result.status.exit_code??'未知'}</p>
      {result.status.state==='succeeded'&&!freshSuccessful(preview,row,result)&&<p>成功执行凭证不完整，不作为继续依据。</p>}
      <Disclosure className="text-xs" label="执行凭证"><TaskEvidence evidence={result.status.evidence}/></Disclosure>
      {result.current_session_id===taskLinks?.sessionId&&<LinkedTask links={taskLinks} reference={{taskId:result.status.task_id,requestId:step.request_id,sourceSessionId:preview.original_session_id}} disabled={disabled||busy}/>}
     </div>}
     <Disclosure className="text-[var(--text-secondary)] break-all" label="高级：历史证据与原请求" keepMounted={false}>{row.historical_phase} · {step.request_id}</Disclosure>
    </li>
   })}</ol>
   <p className="text-xs" role="status">{eligibility.reason}</p>
   {eligibility.suffix.length>0&&<p className="text-xs">后续草案仅包含停止边界之后的 {eligibility.suffix.length} 个明确未派发步骤。</p>}
   <Button size="md" variant="primary" disabled={disabled||busy||!eligibility.ready} onClick={()=>void draft()}>新建剩余步骤计划（重新核实）</Button>
  </section>}
  {notice&&<p role="status" className="text-xs break-all">{notice}</p>}
 </Disclosure>
}
