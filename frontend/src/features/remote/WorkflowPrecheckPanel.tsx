import './remote-tools.css';
import {Description} from '@weimin96/wiui';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import {useRef,useState} from 'react';
import {Button} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {WorkflowPlan,WorkflowBudget,WorkflowPrecheck} from '../../lib/types';
import {CAPABILITY_LABELS,type Capability} from '../../lib/types';

const registry:Record<string,string>={registered:'目标已公布此动作',missing:'目标未公布此动作',unknown:'动作名待核实'};
const blockers:Record<string,string>={unregistered_action:'目标没有公布该固定动作',missing_capability:'本次会话缺少能力授权',action_budget_too_small:'计划步骤数超过派发预算'};
const cap=(name:string|null)=>name?(CAPABILITY_LABELS[name as Capability]??name):'待核实';
const snapshotKey=(p:WorkflowPlan,budget:WorkflowBudget|undefined)=>JSON.stringify({plan:p,budget:budget??null});
export function WorkflowPrecheckPanel({bridge,plan,prepare,budget,disabled,sessionId,targetDeviceId}:{bridge:Pick<RemoteWorkspaceBridge,'remotePrecheckWorkflow'>;plan:WorkflowPlan|null;prepare:()=>WorkflowPlan|null;budget?:WorkflowBudget;disabled:boolean;sessionId:string;targetDeviceId?:string}){
 const [stored,setStored]=useState<{key:string;report:WorkflowPrecheck}|null>(null);
 const [busy,setBusy]=useState(false),[error,setError]=useState('');
 const lock=useRef(false);
 if(!bridge.remotePrecheckWorkflow)return null;
 const currentKey=plan?snapshotKey(plan,budget):null,report=stored?.key===currentKey?stored.report:null;
 const inspect=async()=>{
  if(disabled||lock.current)return;
  const selected=prepare();if(!selected)return;
  const key=snapshotKey(selected,budget);
  lock.current=true;setBusy(true);setStored(null);setError('');
  try{
   const result=await bridge.remotePrecheckWorkflow!(selected,budget);
   if(!result||result.session_id!==sessionId||targetDeviceId&&result.target_device_id!==targetDeviceId||result.plan_id!==selected.plan_id||!result.plan_sha256||result.approval_granted!==false||result.dispatched!==false||result.can_run_without_approval!==false||!['review_required','blocked','unknown'].includes(result.state)||!Array.isArray(result.steps)||result.steps.length!==selected.steps.length||result.steps.some((step,i)=>step.request_id!==selected.steps[i]!.request_id||step.action_name!==selected.steps[i]!.action_name||step.wait_seconds!==selected.steps[i]!.wait_seconds||step.requires_owner_approval!==true||!registry[step.registry_state])||!result.budget||result.budget.max_actions!==(budget?.max_actions??null)||result.budget.max_elapsed_seconds!==(budget?.max_elapsed_seconds??null)||result.budget.steps!==selected.steps.length||result.budget.declared_wait_seconds!==selected.steps.reduce((total,step)=>total+step.wait_seconds,0)||!Array.isArray(result.blockers)||!Array.isArray(result.unknowns))throw Error('预检查回执与本次计划、预算或会话不符');
   setStored({key,report:result})
  }catch(e){setError('预检查未确认：'+String(e))}
  finally{lock.current=false;setBusy(false)}
 };
 return <section className="remote-tool-slice space-y-2" aria-label="手册预执行检查">
  <div className="flex flex-wrap items-center justify-between gap-2"><h4 className="font-medium text-sm">提交前检查（只读）</h4><Button variant="secondary" disabled={disabled||busy} onClick={()=>void inspect()}>{busy?'核对中…':'预检查本次草案'}</Button></div>
  <p className="text-xs">核对当前目标公开的固定动作、现有能力和派发预算，不创建授权、不派发步骤。</p>
  {error&&<p role="alert" className="text-xs break-all">{error}</p>}
  {stored&&!report&&<p className="text-xs">草案或预算已变化；之前结果不再适用。请重新预检查。</p>}
  {report&&<section aria-label="草案预检查结果" className="space-y-2 text-xs">
   <p className="font-medium">{report.state==='review_required'?'结构核对完成，仍须逐步申请目标端审批':report.state==='blocked'?'发现当前计划障碍，未运行':'核对不完整，结果待核实'}</p>
   <p>本次授权有效期至 {report.session_expires_at&&Number.isFinite(Date.parse(report.session_expires_at))?new Date(report.session_expires_at).toLocaleString():'待核实'}。当前授权不代表后续步骤已经获批。</p>
   <ol aria-label="逐项预检查" className="remote-tool-list">{report.steps.map((step,i)=><li key={step.request_id} className="remote-tool-row"><strong>{i+1}. {step.action_name}</strong><p>{registry[step.registry_state]} · {cap(step.required_capability)}：{step.capability_granted===true?'在本次授权范围内':step.capability_granted===false?'尚缺授权':'待核实'}{step.high_privilege===true?' · 高权限固定动作':''}</p><p>本机观察 {step.wait_seconds} 秒；目标仍需逐次批准。</p></li>)}</ol>
   <Description items={[
    {key:'steps',label:'计划步骤数',value:report.budget.steps},
    {key:'actions',label:'动作预算',value:report.budget.action_limit_fits?'容纳已列步骤':'不足'},
    {key:'wait',label:'观察时限合计',value:report.budget.declared_wait_seconds+' 秒（不是实际运行时间）'},
    {key:'time',label:'时间预算',value:report.budget.elapsed_fit==='unbounded'?'无时间派发限制':'能否容纳所有步骤待核实'}
   ]}/>
   {report.blockers.length>0&&<ul>{report.blockers.map((b,i)=><li key={i}>{blockers[b.code]??'发现待核实限制'}{b.capability?'：'+cap(b.capability):''}</li>)}</ul>}
   <p>项目未提交修改、恢复条件、实际传输量与最终运行结果均未建立，不能由本次只读检查推断。</p>
   <Disclosure keepMounted={false} label="高级：核对摘要及未核实项"><EvidenceCode value={report}/></Disclosure>
  </section>}
 </section>
}
