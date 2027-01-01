import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {Checkbox,Table} from '@weimin96/wiui';
import {useRef,useState} from 'react';
import {Button,Select} from '../../components/ui';
import {LinkedTask,type TaskLinks} from '../tasks/LinkedTask';
import {TaskEvidence} from '../tasks/TaskEvidence';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {EnvironmentBaselineSummary,HealthReport,HealthRuntimeTool,HealthLockfile,HealthSelection,RepairCriterion} from '../../lib/types';
import {summary,matchesValidation} from './environmentEvidence';

const tools:HealthRuntimeTool[]=['node','java','git','cargo','go','python3'];
const locks:HealthLockfile[]=['npm','pnpm','yarn','cargo','go','python','uv'];
const assessment:Record<string,string>={observed:'已观察',matches_reference:'与参考一致',differs_from_reference:'与参考有差异',satisfied:'所选条件满足',not_satisfied:'所选条件不满足',unknown:'待核实'};
const bases:Record<string,string>={version_probe:'版本探测',lock_digest:'依赖锁摘要',marker_presence:'配置/产物存在性',tcp_loopback:'本机 TCP 连通',no_application_protocol_probe:'未检测应用协议'};
const explanations:Record<string,string>={runtime_compatibility:'可能涉及运行环境兼容性',dependency_drift:'可能涉及依赖变化',service_reachability:'可能涉及本机服务连通性',configuration_or_artifact:'可能涉及配置或产物',platform_difference:'可能涉及平台差异'};
const formatDate=(v:string)=>new Date(v).toLocaleString();
const keyOf=(v:RepairCriterion)=>JSON.stringify(v);
const toggle=<T,>(selected:T[],item:T,yes:boolean)=>yes?[...selected,item]:selected.filter(x=>x!==item);
function scopeCriteria(current:EnvironmentBaselineSummary){
 const choices:{criterion:RepairCriterion;label:string}[]=[];
 if(current.request.include_project){
  for(const artifact of ['dist','build','target'] as const)choices.push({criterion:{kind:'artifact_present',artifact},label:artifact+' 产物存在'});
  for(const configuration of ['env','env_example'] as const)choices.push({criterion:{kind:'configuration_present',configuration},label:configuration+' 配置存在'});
 }
 for(const port of current.request.loopback_ports??[])for(const family of ['ipv4','ipv6'] as const)choices.push({criterion:{kind:'loopback_reachable',port,family},label:'回环 TCP '+port+' · '+family});
 return choices;
}
type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'>;current:EnvironmentBaselineSummary;history:EnvironmentBaselineSummary[];sessionId:string;deviceId:string;disabled:boolean;taskLinks?:TaskLinks;display:(v:unknown)=>string;labelItem:(s:string)=>string;onSelection:(selection:HealthSelection|null)=>void;onOpenTasks?:()=>void;onBusy?:(busy:boolean)=>void};
export function EngineeringHealthPanel({bridge,current,history,sessionId,deviceId,disabled,taskLinks,display,labelItem,onSelection,onBusy,onOpenTasks}:Props){
 const [reference,setReference]=useState('');
 const [runtime,setRuntime]=useState<HealthRuntimeTool[]>([]),[lockfiles,setLockfiles]=useState<HealthLockfile[]>([]),[required,setRequired]=useState<string[]>([]),[checkIds,setCheckIds]=useState<string[]>([]);
 const [report,setReport]=useState<HealthReport|null>(null),[error,setError]=useState(''),[busy,setBusy]=useState(false);
 const lock=useRef(false);
 if(!bridge.remoteEnvironmentBaseline)return null;
 const earlier=history.filter(r=>r.id!==current.id&&r.target_device_id===deviceId&&r.target_fingerprint===current.target_fingerprint&&Date.parse(r.collected_at)<Date.parse(current.collected_at));
 const ref=earlier.find(r=>r.id===reference);
 const choices=scopeCriteria(current);
 const tasks=ref?.session_id===sessionId&&current.session_id===sessionId&&taskLinks?.sessionId===sessionId?taskLinks.tasks.filter(t=>t.sessionId===sessionId&&!t.readOnly&&(!t.originalSessionId||t.originalSessionId===sessionId)&&!!t.requestId&&!!t.actionName&&['succeeded','failed'].includes(t.state??'')): [];
 const unavailable=disabled||busy;
 const label=(key:string)=>({'database.connectivity':'数据库连接','application.health':'应用协议健康'}[key]??labelItem(key));
 const reset=()=>{setReport(null);setError('');onSelection(null)};
 const inspect=async()=>{
  if(unavailable||lock.current||reference&&!ref||checkIds.some(id=>!tasks.some(t=>t.taskId===id)))return;
  const selection:HealthSelection={current:current.id,reference:reference||null,profile:{runtime_tools:runtime,lockfiles,required:choices.filter(c=>required.includes(keyOf(c.criterion))).map(c=>c.criterion)},checks:tasks.filter(t=>checkIds.includes(t.taskId)).map(t=>({before:reference,after:current.id,task_id:t.taskId,request_id:t.requestId!,action_name:t.actionName!}))};
  lock.current=true;setBusy(true);onBusy?.(true);reset();
  try {
   const r=await bridge.remoteEnvironmentBaseline!({kind:'engineering_health',session_id:sessionId,selection}) as HealthReport;
   if(!r||r.version!==1||r.cause_established!==false||summary(r.current).id!==current.id||r.current.target_device_id!==deviceId||((r.reference?summary(r.reference).id:null)!==selection.reference)||r.reference&&r.reference.target_device_id!==deviceId||!Array.isArray(r.rows)||r.rows.some(row=>!row||typeof row.item!=='string'||!assessment[row.assessment]||!bases[row.basis]||row.basis==='no_application_protocol_probe'&&row.assessment!=='unknown')||!Array.isArray(r.actual_checks)||r.actual_checks.length!==selection.checks.length||!Array.isArray(r.hypotheses)||!Array.isArray(r.observed_differences))throw Error('健康报告身份、检查范围或证据无法核实');
   selection.checks.forEach(check=>{
    const matches=r.actual_checks.filter(v=>v.validation_task?.task_id===check.task_id);
    if(matches.length!==1)throw Error('独立检查与选定任务不符');
    matchesValidation(matches[0],sessionId,deviceId,check)
   });
   setReport(r);onSelection(selection);
  }catch(e){setError('检查未确认：'+String(e))}
  finally{lock.current=false;setBusy(false);onBusy?.(false)}
 };
 return <Disclosure className="remote-tool-slice" label="工程健康检查">
  <p className="text-xs">根据已授权留存的快照和已执行检查出具事实报告。不执行任务，也不探测数据库或应用协议；未知项不会显示为正常。</p>
  <label className="block text-xs">可选历史参考基线<Select aria-label="健康参考基线" className="block w-full filled-field" value={reference} disabled={unavailable} onChange={e=>{reset();setReference(e.target.value);setCheckIds([])}}><option value="">仅查看当前采集事实</option>{earlier.map(r=><option key={r.id} value={r.id}>{formatDate(r.collected_at)} · {r.request.include_project?'项目':'设备'}</option>)}</Select></label>
  <Disclosure className="text-xs" label="选择健康检查范围">
   <fieldset disabled={unavailable||!current.request.probe_tools}><legend>运行环境版本（此前须批准采集）</legend><div className="grid grid-cols-2 gap-1">{tools.map(tool=><Checkbox key={tool} className="flex gap-1" checked={runtime.includes(tool)} onChange={e=>{reset();setRuntime(old=>toggle(old,tool,e.target.checked))}} label={<>{tool}</>}/>)}</div></fieldset>
   <fieldset disabled={unavailable||!current.request.include_project}><legend>依赖锁摘要（不是依赖正文）</legend><div className="grid grid-cols-2 gap-1">{locks.map(tool=><Checkbox key={tool} className="flex gap-1" checked={lockfiles.includes(tool)} onChange={e=>{reset();setLockfiles(old=>toggle(old,tool,e.target.checked))}} label={<>{tool}</>}/>)}</div></fieldset>
   <fieldset disabled={unavailable}><legend>必需条件（最多16项）</legend><div className="space-y-1">{choices.map(item=><Checkbox key={keyOf(item.criterion)} className="flex gap-1" disabled={required.length>=16&&!required.includes(keyOf(item.criterion))} checked={required.includes(keyOf(item.criterion))} onChange={e=>{reset();setRequired(old=>toggle(old,keyOf(item.criterion),e.target.checked))}} label={<>{item.label}</>}/>)}</div>{choices.length===0&&<p>当前基线未采集项目或回环端口。</p>}</fieldset>
  </Disclosure>
  {ref&&<Disclosure className="text-xs" label="选用实际检查任务（最多4项）"><p>任务须由当前目标独立批准并在参考、当前两次采集之间执行，仅核对已存在的回执。</p>
   {tasks.length===0?<p>无符合当前会话条件的已结束任务。</p>:tasks.map((task,i)=><Checkbox key={task.taskId} className="flex gap-1" checked={checkIds.includes(task.taskId)} disabled={unavailable||checkIds.length>=4&&!checkIds.includes(task.taskId)} onChange={e=>{reset();setCheckIds(old=>toggle(old,task.taskId,e.target.checked))}} label={<>{task.actionName} · {task.state==='succeeded'?'成功':'失败'} · 回执 {i+1}</>}/>)}</Disclosure>}
  <Button size="md" variant="primary" disabled={unavailable||!!reference&&!ref} onClick={()=>void inspect()}>核对工程健康报告</Button>
  {error&&<p role="alert" className="text-xs break-all">{error}</p>}
  {report&&<section aria-label="工程健康检查结果" className="space-y-2 text-xs">
   <p>当前采集 {formatDate(report.current.collected_at)}。所选范围内报告 {report.rows.filter(r=>r.assessment==='not_satisfied'||r.assessment==='differs_from_reference').length} 项未满足／有差异、{report.rows.filter(r=>r.assessment==='unknown').length} 项待核实。</p>
   <Table.Root aria-label="工程健康项"><Table.Header><Table.Row><Table.Head scope="col">检查项</Table.Head><Table.Head scope="col">当前事实</Table.Head><Table.Head scope="col">判定</Table.Head></Table.Row></Table.Header><Table.Body>{report.rows.map((row,i)=><Table.Row key={row.item+':'+i}><Table.Head scope="row" className="break-words">{label(row.item)}<span className="block font-normal text-[var(--text-secondary)]">{bases[row.basis]}</span></Table.Head><Table.Cell className="break-all">{display(row.current)}{report.reference&&<span className="block text-[var(--text-secondary)]">参考：{display(row.reference)}</span>}</Table.Cell><Table.Cell>{assessment[row.assessment]}</Table.Cell></Table.Row>)}</Table.Body></Table.Root>
   {report.observed_differences.length>0&&<Disclosure label={<>实际环境差异（{report.observed_differences.length} 项）</>}><ul className="space-y-1">{report.observed_differences.map((d,i)=><li key={i} className="break-all">{label(d.item)}：{display(d.left)} → {display(d.right)}</li>)}</ul></Disclosure>}
   {report.available_checks?.session_id===sessionId&&report.available_checks.requires_target_approval===true&&<Disclosure label="可申请验证的固定动作"><p className="break-all">{report.available_checks.registered_fixed_actions.length?report.available_checks.registered_fixed_actions.map(name=>name+(report.available_checks!.high_privilege_actions.includes(name)?'（高权限）':'')).join('、'):'当前没有可用验证动作'}</p><p>实际运行需在任务页独立申请目标端批准。</p>{onOpenTasks&&<Button size="sm" variant="secondary" onClick={onOpenTasks}>前往任务页</Button>}</Disclosure>}
   {report.hypotheses.length>0&&<Disclosure label="可能影响（非根因）"><ul>{report.hypotheses.map((h,i)=><li key={i}>{label(h.fact_id)}：{explanations[h.possible_explanation]??'待验证假设'}</li>)}</ul></Disclosure>}
   {report.actual_checks.map(v=><div key={v.validation_task.task_id} className="rounded border p-2"><p>实际检查：{v.conclusion==='checked_action_succeeded_cause_not_established'?'通过':'失败'}；故障原因仍未建立。</p><Disclosure label="真实执行凭证"><TaskEvidence evidence={v.validation_task.evidence}/></Disclosure><LinkedTask links={taskLinks} reference={{taskId:v.validation_task.task_id,requestId:v.validation_task.evidence?.request_id,sourceSessionId:sessionId}} disabled={unavailable}/></div>)}
   <p>数据库及应用协议健康必须另行验证。上述观察、条件判断或一次检查不能证明全部业务正常。</p>
  </section>}
 </Disclosure>
}
