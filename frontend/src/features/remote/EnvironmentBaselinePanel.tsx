import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import {Table} from '@weimin96/wiui';
import {summary,comparison,matchesValidation} from './environmentEvidence';
import {lazy,Suspense,useRef,useState} from 'react';
import {Button,Select} from '../../components/ui';
import {LinkedTask,type TaskLinks} from '../tasks/LinkedTask';
import {TaskEvidence} from '../tasks/TaskEvidence';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {ChangeStatus,EnvironmentBaselineSummary,EnvironmentBaselineRecord,EnvironmentBaselineComparison,EnvironmentRequest,EnvironmentValidationOptions,EnvironmentValidationSelection,EnvironmentObservedValidation,RepairCriterion,RepairReport,RepairSelection} from '../../lib/types';

const EngineeringProduct=lazy(()=>import('./EngineeringProduct').then(module=>({default:module.EngineeringProduct})));
const field='block w-full min-w-0 filled-field';
const date=(raw:string|null|undefined)=>raw&&Number.isFinite(Date.parse(raw))?new Date(raw).toLocaleString():'时间未核实';
const explanations:Record<string,string>={runtime_compatibility:'可能涉及运行时兼容性',dependency_drift:'可能涉及依赖变化',service_reachability:'可能涉及本机服务连通性',configuration_or_artifact:'可能涉及配置或构建产物',platform_difference:'可能涉及平台差异'};
const transitions:Record<string,string>={confirmed_transition:'观察到条件由不满足变为满足',already_satisfied:'两次观察都已满足',not_satisfied:'观察条件尚未满足',indeterminate:'观察不足，无法判断'};
const applied:Record<string,string>={applied_and_reviewed_files_match:'报告核对时确认变更已应用，受审文件一致',applied_but_reviewed_files_differ:'记录为已应用，但当前受审文件已经变化',applied_match_unknown:'记录为已应用，文件一致性未知',not_currently_applied:'当前未确认该变更已应用',state_unknown:'变更状态未知'};
const timeline:Record<string,string>={recorded_before_independent_check:'存在早于独立检查的已持久应用记录（不是精确应用时刻）',unknown:'无法核实应用记录时间',outside_selected_interval_or_order:'应用记录不符合本次采集区间或检查顺序'};
const criterionKey=(criterion:RepairCriterion)=>JSON.stringify(criterion);
function isObject(value:unknown):value is Record<string,unknown>{return !!value&&typeof value==='object'}
function criteria(c:EnvironmentBaselineComparison):{label:string;criterion:RepairCriterion}[]{
 const out:{label:string;criterion:RepairCriterion}[]=[];
 const observed=(key:string)=>c.observed_differences.some(d=>d.item===key)?' · 有观察差异':' · 未观察到差异，待核对条件';
 if(c.before.request.include_project&&c.after.request.include_project){
  for(const artifact of ['dist','build','target'] as const)out.push({label:artifact+' 产物存在'+observed('artifact.'+artifact),criterion:{kind:'artifact_present',artifact}});
  for(const configuration of ['env','env_example'] as const)out.push({label:configuration+' 配置存在'+observed('config.'+configuration),criterion:{kind:'configuration_present',configuration}});
 }
 for(const port of c.before.request.loopback_ports??[]){
  if(Number.isInteger(port)&&port>=1&&port<=65535&&(c.after.request.loopback_ports??[]).includes(port)){
   for(const family of ['ipv4','ipv6'] as const)out.push({label:'回环端口 '+port+' · '+family+observed('loopback.'+port),criterion:{kind:'loopback_reachable',port,family}});
  }
 }
 return out;
}
export function EnvironmentBaselinePanel({bridge,sessionId,deviceId,request,requestValid,disabled,taskLinks,changes=[],display,labelItem,onReviewCandidate,onOpenTasks}:{onOpenTasks?:()=>void;onReviewCandidate?:(candidate:ChangeStatus)=>void;bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'|'remoteExportEngineeringSupport'|'pickLocalPath'>;sessionId:string;deviceId:string;request:EnvironmentRequest;requestValid:boolean;disabled:boolean;taskLinks?:TaskLinks;changes?:ChangeStatus[];display:(value:unknown)=>string;labelItem:(key:string)=>string}){
 const [rows,setRows]=useState<EnvironmentBaselineSummary[]|null>(null);
 const [before,setBefore]=useState(''),[after,setAfter]=useState('');
 const [detail,setDetail]=useState<EnvironmentBaselineRecord|null>(null);
 const [observations,setObservations]=useState<EnvironmentBaselineComparison|null>(null);
 const [options,setOptions]=useState<EnvironmentValidationOptions|null>(null);
 const [taskId,setTaskId]=useState('');
 const [validation,setValidation]=useState<EnvironmentObservedValidation|null>(null);
 const [changeId,setChangeId]=useState(''),[proofId,setProofId]=useState(''),[criterionIndex,setCriterionIndex]=useState('');
 const [report,setReport]=useState<RepairReport|null>(null);
 const [notice,setNotice]=useState(''),[busy,setBusy]=useState(false);
 const lock=useRef(false);
 if(!bridge.remoteEnvironmentBaseline)return null;
 const call=bridge.remoteEnvironmentBaseline;
 const unavailable=disabled||busy;
 function clearResult(){setObservations(null);setOptions(null);setTaskId('');setValidation(null);setChangeId('');setProofId('');setCriterionIndex('');setReport(null);setDetail(null)}
 async function action(fn:()=>Promise<void>){
  if(lock.current||unavailable)return;
  lock.current=true;setBusy(true);setNotice('');
  try{await fn()}catch(e){setNotice('本次结果未确认：'+String(e))}
  finally{lock.current=false;setBusy(false)}
 }
 const scoped=(list:EnvironmentBaselineSummary[])=>list.filter(row=>row.target_device_id===deviceId);
 async function list(){
  setRows(null);clearResult();setBefore('');setAfter('');
  const result=await call({kind:'list'});if(!Array.isArray(result))throw Error('基线列表无法核实');
  setRows(scoped(result.map(summary)));
 }
 async function capture(){
  const currentRequest={...request,loopback_ports:[...(request.loopback_ports??[])]};
  const row=summary(await call({kind:'capture',session_id:sessionId,request:currentRequest}));
  if(row.session_id!==sessionId||row.target_device_id!==deviceId)throw Error('留存回执与当前设备/会话不符');
  if(row.request.probe_tools!==currentRequest.probe_tools||row.request.include_project!==currentRequest.include_project||JSON.stringify([...(row.request.loopback_ports??[])].sort((a,b)=>a-b))!==JSON.stringify(currentRequest.loopback_ports.sort((a,b)=>a-b)))throw Error('留存范围与明确申请不符');
  setRows(old=>[row,...(old??[]).filter(r=>r.id!==row.id)]);setNotice('已确认本机私有基线留存。')
 }
 async function read(id:string){
  setDetail(null);
  const r=await call({kind:'read',id}) as EnvironmentBaselineRecord;
  if(!r||r.version!==1||summary(r.summary).id!==id||r.summary.target_device_id!==deviceId||!r.target?.content)throw Error('读取的基线与所选记录不符');
  setDetail(r)
 }
 const earlier=rows?.find(r=>r.id===before),later=rows?.find(r=>r.id===after);
 const validPair=!!earlier&&!!later&&Date.parse(earlier.collected_at)<Date.parse(later.collected_at);
 async function compare(){
  clearResult();
  const c=comparison(await call({kind:'compare',before,after}),before,after);
  if(c.before.target_device_id!==deviceId||c.after.target_device_id!==deviceId)throw Error('对比设备不符');
  setObservations(c)
 }
 async function loadOptions(){
  setOptions(null);setTaskId('');setValidation(null);setReport(null);
  const o=await call({kind:'options',session_id:sessionId}) as EnvironmentValidationOptions;
  if(o?.session_id!==sessionId||o.requires_target_approval!==true||!Array.isArray(o.registered_fixed_actions)||!Array.isArray(o.high_privilege_actions))throw Error('当前目标动作未确认');
  setOptions(o)
 }
 const currentPair=!!observations&&observations.before.session_id===sessionId&&observations.after.session_id===sessionId;
 const availableTasks=taskLinks?.sessionId===sessionId?taskLinks.tasks.filter(t=>t.sessionId===sessionId&&!t.readOnly&&(!t.originalSessionId||t.originalSessionId===sessionId)&&!!t.requestId&&!!t.actionName&&['succeeded','failed'].includes(t.state??'')&&!!options?.registered_fixed_actions.includes(t.actionName)): [];
 const selectedTask=availableTasks.find(t=>t.taskId===taskId);
 const selection:EnvironmentValidationSelection|null=currentPair&&observations&&selectedTask?.requestId&&selectedTask.actionName?{before:observations.before.id,after:observations.after.id,task_id:selectedTask.taskId,request_id:selectedTask.requestId,action_name:selectedTask.actionName}:null;
 async function verify(){setValidation(null);setReport(null);if(!selection)return;setValidation(matchesValidation(await call({kind:'verify',session_id:sessionId,selection}),sessionId,deviceId,selection))}
 const selectedChanges=changes.filter(c=>c.state==='applied'&&!!c.validation_evidence?.length);
 const chosen=selectedChanges.find(c=>c.change_id===changeId);
 const proof=chosen?.validation_evidence?.find(p=>p.task_id===proofId);
 const choices=observations?criteria(observations):[];
 const criterion=choices.find(c=>criterionKey(c.criterion)===criterionIndex)?.criterion;
 async function repair(){
  setReport(null);if(!selection||!chosen||!proof||!criterion)return;
  const expected={validation:selection,change:{change_id:chosen.change_id,review_sha256:chosen.review_sha256},change_validation_task_id:proof.task_id,criterion};
  const r=await call({kind:'repair_report',session_id:sessionId,selection:expected}) as RepairReport;
  if(!r||r.version!==1||r.session_id!==sessionId||r.cause_established!==false||r.current_change?.change_id!==chosen.change_id||r.current_change.review_sha256!==chosen.review_sha256||r.staged_validation?.task_id!==proof.task_id||r.staged_validation_task?.task_id!==proof.task_id||!isObject(r.criterion?.criterion)||!Object.entries(criterion).every(([k,v])=>(r.criterion.criterion as unknown as Record<string,unknown>)[k]===v)||!transitions[r.criterion.transition])throw Error('修复证据与所选条件不符');
  matchesValidation(r.independent_check,sessionId,deviceId,selection);
  setReport(r)
 }
 const repairSelection:RepairSelection|null=report&&selection&&chosen&&proof&&criterion&&report.current_change.change_id===chosen.change_id&&report.current_change.review_sha256===chosen.review_sha256&&report.staged_validation.task_id===proof.task_id?{validation:selection,change:{change_id:chosen.change_id,review_sha256:chosen.review_sha256},change_validation_task_id:proof.task_id,criterion}:null;
 return <><Disclosure className="remote-tool-slice" label="项目环境历史基线与修复验证">
  <p className="text-xs">使用上方明确勾选的目标采集范围。留存必须由目标端再次批准；本机最近64个脱敏快照，仅用于比较，不保存项目路径、原始文件或凭据。未获批准不会自动退回普通查询。</p>
  <div className="flex flex-wrap gap-2"><Button size="md" variant="primary" disabled={unavailable||!requestValid} onClick={()=>void action(capture)}>申请采集并留存历史基线</Button><Button variant="secondary" disabled={unavailable} onClick={()=>void action(list)}>加载目标设备基线</Button></div>
  {rows&&<>
   {rows.length===0?<p className="text-xs">本机尚无该目标设备的基线。</p>:<div className="space-y-2">
    <p className="text-xs">先选择旧记录，再选择新记录。核心将核对设备完整身份、项目范围和采集选项。</p>
    {([['旧基线',before,setBefore],['新基线',after,setAfter]] as const).map(([label,value,select])=><label className="block text-xs" key={label}>{label}<Select aria-label={label} className={field} disabled={unavailable} value={value} onChange={e=>{select(e.target.value);clearResult()}}><option value="">请选择记录</option>{rows.map(row=><option key={row.id} value={row.id}>{date(row.collected_at)} · {row.request.include_project?'项目':'系统'}{row.request.probe_tools?'+运行时':''}{row.request.loopback_ports?.length?'+端口':''}{row.project_session_only?'（仅原会话）':''}</option>)}</Select></label>)}
    <div className="flex flex-wrap gap-2"><Button size="sm" variant="secondary" disabled={unavailable||!before} onClick={()=>void action(()=>read(before))}>查看旧基线</Button><Button size="sm" variant="secondary" disabled={unavailable||!after} onClick={()=>void action(()=>read(after))}>查看新基线</Button><Button size="md" variant="primary" disabled={unavailable||!validPair} onClick={()=>void action(compare)}>对比所选历史基线</Button></div>
   </div>}
  </>}
  {detail&&<Disclosure className="text-xs" keepMounted={false} label={<>历史脱敏快照 · {date(detail.summary.collected_at)}</>}><EvidenceCode value={detail.target}/></Disclosure>}
  {observations&&<section aria-label="历史基线差异" className="space-y-2 rounded border p-2">
   <h4 className="font-medium text-sm">实际观察差异</h4>
   <p className="text-xs">{date(observations.before.collected_at)} → {date(observations.after.collected_at)}</p>
   {observations.observed_differences.length===0?<p className="text-xs">所选范围内未观察到差异；不代表其余环境或业务均正常。</p>:<Table.Root aria-label="历史环境观察"><Table.Header><Table.Row><Table.Head scope="col">检查项</Table.Head><Table.Head scope="col">旧</Table.Head><Table.Head scope="col">新</Table.Head></Table.Row></Table.Header><Table.Body>{observations.observed_differences.map(d=><Table.Row key={d.item}><Table.Head scope="row" className="break-all">{labelItem(d.item)}</Table.Head><Table.Cell className="break-all">{display(d.left)}</Table.Cell><Table.Cell className="break-all">{display(d.right)}</Table.Cell></Table.Row>)}</Table.Body></Table.Root>}
   {observations.hypotheses.length>0&&<section className="text-xs"><h5 className="font-medium">待核实的可能解释（非根因）</h5><ul>{observations.hypotheses.map(h=><li key={h.fact_id+':'+h.possible_explanation}>{labelItem(h.fact_id)}：{explanations[h.possible_explanation]??'尚未确认的可能解释'}</li>)}</ul></section>}
   {!currentPair?<p className="text-xs">跨会话记录只用于历史观察；任务验证需要当前会话中的两次采集和真实执行回执。</p>:<>
    <p className="text-xs">从实际注册动作中另行批准并执行检查，在任务结束后采集新基线。这里仅核对两次采集区间内的真实任务，不自动执行任务。</p>
    <Button variant="secondary" disabled={unavailable} onClick={()=>void action(loadOptions)}>读取可用于验证的固定动作</Button>
    {options&&<div className="space-y-1 text-xs">
     {options.registered_fixed_actions.length===0?<p>当前没有可用于验证的固定动作。</p>:<p className="break-all">已公布动作：{options.registered_fixed_actions.map(a=>a+(options.high_privilege_actions.includes(a)?'（高权限）':'')).join('、')}</p>}
     <label>选择已结束的实际检查任务<Select aria-label="验证任务" className={field} disabled={unavailable} value={taskId} onChange={e=>{setTaskId(e.target.value);setValidation(null);setReport(null)}}><option value="">请选择任务</option>{availableTasks.map((t,i)=><option key={t.taskId} value={t.taskId}>{t.actionName} · {t.state==='succeeded'?'成功回执':'失败回执'} · {date(t.observedAt)} · 记录 {i+1}</option>)}</Select></label>
     {availableTasks.length===0&&<p>没有可核对的当前任务回执，请前往任务页正常发起检查并获取真实结果。</p>}
     <Button size="md" variant="primary" disabled={unavailable||!selection} onClick={()=>void action(verify)}>核对检查任务凭证</Button>
    </div>}
   </>}
  </section>}
  {validation&&<section aria-label="独立检查结果" className="rounded border p-2 space-y-2 text-sm">
   <p>{validation.conclusion==='checked_action_succeeded_cause_not_established'?'实际检查成功':'实际检查失败'}，故障原因与业务恢复仍未建立。</p>
   <TaskEvidence evidence={validation.validation_task.evidence}/>{selection&&<LinkedTask links={taskLinks} reference={{taskId:selection.task_id,requestId:selection.request_id,sourceSessionId:sessionId}} disabled={unavailable}/>}
  </section>}
  {validation&&selection&&<section aria-label="修复证据核对" className="rounded border p-2 space-y-2 text-xs">
   <h4 className="font-medium text-sm">可验证修复记录</h4>
   <p>先在变更页取得已应用变更的当前凭证；再明确选择其验证任务和观察条件。核对记录、观察事实及独立检查，不会认定故障根因或自动回滚。</p>
   <label>本次确认的已应用变更<Select aria-label="修复变更" value={changeId} disabled={unavailable} className={field} onChange={e=>{setChangeId(e.target.value);setProofId('');setReport(null)}}><option value="">请选择变更</option>{selectedChanges.map((c,i)=><option key={c.change_id} value={c.change_id}>{c.file_count} 个文件 · {date(c.application_recorded_at)} · 变更 {i+1}</option>)}</Select></label>
   {selectedChanges.length===0&&<p>暂无本次核实为已应用的变更记录，请前往变更页查询实际状态。</p>}
   {chosen&&<label>变更验证凭证<Select aria-label="变更验证任务" value={proofId} disabled={unavailable} className={field} onChange={e=>{setProofId(e.target.value);setReport(null)}}><option value="">请选择验证回执</option>{chosen.validation_evidence?.map((p,i)=><option key={p.task_id} value={p.task_id}>{p.action_name} · {date(p.verified_at)} · 凭证 {i+1}</option>)}</Select></label>}
   <label>观察条件<Select aria-label="修复观察条件" value={criterionIndex} disabled={unavailable} className={field} onChange={e=>{setCriterionIndex(e.target.value);setReport(null)}}><option value="">请选择基线采集范围内的条件</option>{choices.map(c=><option key={criterionKey(c.criterion)} value={criterionKey(c.criterion)}>{c.label}</option>)}</Select></label>
   <Button size="md" variant="primary" disabled={unavailable||!chosen||!proof||!criterion} onClick={()=>void action(repair)}>核对修复证据</Button>
  </section>}
  {report&&<section aria-label="修复证据结果" className="rounded border p-2 space-y-2 text-xs">
   <h4 className="font-medium text-sm">修复证据核对 · 非根因结论</h4><p>以下为本次核对时的记录；后续发生变更需要重新核对。</p>
   <p>{labelItem(report.criterion.fact_id)}：{display(report.criterion.before)} → {display(report.criterion.after)}。{transitions[report.criterion.transition]}</p>
   <p>{applied[report.current_change_observation]??'当前变更观察待核实'}</p>
   <p>{timeline[report.application_timeline]??'应用顺序待核实'}</p>
   <p>变更验证动作：{report.staged_validation.action_name} · 实际退出码 {report.staged_validation_task.exit_code??'未确认'}</p>
   <TaskEvidence evidence={report.staged_validation_task.evidence}/>
   <LinkedTask links={taskLinks} reference={{taskId:report.staged_validation_task.task_id,requestId:report.staged_validation_task.evidence?.request_id}} disabled={unavailable}/>
   <p>独立检查：{report.independent_check.conclusion==='checked_action_succeeded_cause_not_established'?'成功':'失败'}。故障原因尚未建立；业务是否完全恢复与是否可安全回滚仍需单独核实。</p>
   <Disclosure keepMounted={false} label="高级：完整修复证据"><EvidenceCode value={report}/></Disclosure>
  </section>}
  {notice&&<p role="status" className="text-xs break-all">{notice}</p>}
 </Disclosure>
 <Suspense fallback={<p className="text-xs">加载工程检查工具…</p>}><EngineeringProduct onOpenTasks={onOpenTasks} bridge={bridge} baselines={rows??[]} sessionId={sessionId} deviceId={deviceId} disabled={unavailable} taskLinks={taskLinks} changes={changes} repair={repairSelection} display={display} labelItem={labelItem} onReviewCandidate={onReviewCandidate}/></Suspense>
 </>
}
