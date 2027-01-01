import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {Accordion,Checkbox,Table} from '@weimin96/wiui';
import {useRef,useState} from 'react';
import {Button,Select} from '../../components/ui';
import {LinkedTask,type TaskLinks} from '../tasks/LinkedTask';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {CandidateSelection,CandidateReport,ChangeStatus,EnvironmentBaselineSummary} from '../../lib/types';
import {summary} from './environmentEvidence';

const validationNames:Record<string,string>={verified_current_definition:'当前动作定义的验证已核对',verified_historical_definition:'历史动作定义的验证记录',definition_changed:'动作定义变化，需重新验证',not_verified:'验证结果待核实'};
const recoveryNames:Record<string,string>={ready:'前置检查通过，仍须重新确认',blocked:'当前恢复前置条件不满足',unknown:'恢复条件待核实',not_applicable:'尚不适用'};
const stateNames:Record<string,string>={prepared:'独立工作区已准备',validating:'验证中',applied:'已应用记录',restored:'已恢复记录',discarded:'已清理记录',unknown:'状态待核实'};
const formatDate=(v:string|null|undefined)=>v&&Number.isFinite(Date.parse(v))?new Date(v).toLocaleString():'应用记录时间未知';
type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'>;current:EnvironmentBaselineSummary;sessionId:string;deviceId:string;changes:ChangeStatus[];disabled:boolean;taskLinks?:TaskLinks;onSelection:(selection:CandidateSelection|null)=>void;onReviewCandidate?:(candidate:ChangeStatus)=>void;onBusy?:(busy:boolean)=>void};
export function CandidateComparePanel({bridge,current,sessionId,deviceId,changes,disabled,taskLinks,onSelection,onReviewCandidate,onBusy}:Props){
 const [selected,setSelected]=useState<string[]>([]),[report,setReport]=useState<CandidateReport|null>(null),[choice,setChoice]=useState('');
 const [error,setError]=useState(''),[busy,setBusy]=useState(false);
 const lock=useRef(false);
 if(!bridge.remoteEnvironmentBaseline)return null;
 // Status receipts are collected from the current workbench, not from arbitrary
 // historical JSON. Only the registered, opaque project scope can be compared.
 const available=changes.filter(c=>!!current.project_scope_id&&c.baseline_scope_id===current.project_scope_id&&!!c.review_sha256&&!!c.base_commit&&c.state!=='unknown');
 const picked=available.filter(c=>selected.includes(c.change_id));
 const first=picked[0];
 const unavailable=disabled||busy;
 const reset=()=>{setReport(null);setChoice('');setError('');onSelection(null)};
 const ready=selected.length>=2&&selected.length<=4&&picked.length===selected.length&&picked.every(c=>c.base_commit===first?.base_commit);
 const inspect=async()=>{
  if(!ready||lock.current||unavailable)return;
  const selection:CandidateSelection={baseline_id:current.id,candidates:picked.map(c=>({change_id:c.change_id,review_sha256:c.review_sha256}))};
  lock.current=true;setBusy(true);onBusy?.(true);reset();
  try{
   const r=await bridge.remoteEnvironmentBaseline!({kind:'compare_candidates',session_id:sessionId,selection}) as CandidateReport;
   if(!r||r.version!==1||r.session_id!==sessionId||summary(r.baseline).id!==current.id||r.baseline.target_device_id!==deviceId||r.cause_established!==false||r.dependency_changes_known!==false||r.configuration_changes_known!==false||typeof r.same_action_names!=='boolean'||!Array.isArray(r.observations)||r.observations.length!==selection.candidates.length)throw Error('候选比较回执身份或范围不符');
   for(const candidate of selection.candidates){
    const matches=r.observations.filter(o=>o.current_change?.change_id===candidate.change_id&&o.current_change.review_sha256===candidate.review_sha256);
    if(matches.length!==1)throw Error('候选身份不匹配');
    const row=matches[0]!,expected=picked.find(c=>c.change_id===candidate.change_id);
    if(!expected||row.current_change.baseline_scope_id!==current.project_scope_id||row.current_change.base_commit!==expected.base_commit||!Array.isArray(row.checks)||row.planned_checks!==row.checks.length||row.current_definition_verified!==row.checks.filter(c=>c.state==='verified_current_definition').length||row.historical_definition_verified!==row.checks.filter(c=>c.state==='verified_historical_definition').length||row.checks.some(c=>{
     if(!c||!validationNames[c.state]||!row.current_change.validation_actions.includes(c.action_name))return true;
     if(!c.state.startsWith('verified_'))return !!c.task||!!c.stage_proof;
     return !c.task||!c.stage_proof||c.task.task_id!==c.stage_proof.task_id||c.stage_proof.action_name!==c.action_name||c.task.state!=='succeeded'||c.task.exit_code!==0||c.stage_proof.matches_current_definition!==(c.state==='verified_current_definition'?true:null)
    }))throw Error('候选验证凭证不能与所选变更对齐');
   }
   setReport(r);onSelection(selection)
  }catch(e){setError('比较未确认：'+String(e))}
  finally{lock.current=false;setBusy(false);onBusy?.(false)}
 };
 const sameCandidateStillSelected=!!report&&report.observations.every(o=>picked.some(c=>c.change_id===o.current_change.change_id&&c.review_sha256===o.current_change.review_sha256));
 const focus=sameCandidateStillSelected?report?.observations.find(o=>o.current_change.change_id===choice):undefined;
 return <Disclosure className="remote-tool-slice" label="候选修复方案对比">
  <p className="text-xs">比较同一项目范围、同一 Git 基线的 2–4 个实际变更回执。只核对现有结果，不执行验证、不排名、不应用方案。</p>
  {available.length===0?<p className="text-xs">请先在变更页逐项查询实际状态。未确认项目范围的旧回执不可参与本次比较。</p>:<fieldset disabled={unavailable} className="space-y-1 text-xs"><legend>选择实际变更</legend>{available.map((c,i)=>{
   const checked=selected.includes(c.change_id);
   const blocked=!checked&&(selected.length>=4||!!first&&c.base_commit!==first.base_commit);
   return <Checkbox key={c.change_id} className="flex items-start gap-2 border-t border-[var(--border-default)] py-2" disabled={blocked} checked={checked} onChange={e=>{reset();setSelected(old=>e.target.checked?[...old,c.change_id]:old.filter(id=>id!==c.change_id))}} label={<><span>候选 {i+1} · {c.file_count} 个文件 · {stateNames[c.state]??c.state}<span className="block text-[var(--text-secondary)]">{formatDate(c.application_recorded_at)}</span>{blocked&&c.base_commit!==first?.base_commit&&<span className="block">与已选 Git 基线不同</span>}</span></>}/>
  })}</fieldset>}
  <Button size="md" variant="primary" disabled={unavailable||!ready} onClick={()=>void inspect()}>比较候选方案证据</Button>
  {error&&<p role="alert" className="text-xs break-all">{error}</p>}
  {report&&sameCandidateStillSelected&&<section aria-label="候选修复方案比较结果" className="space-y-2 text-xs">
   <p>{report.same_action_names?'候选的登记验证动作名称一致。动作定义、运行环境与结果仍需分别核对。':'候选验证动作不一致，不能直接按通过数判断优劣。'}</p>
   <Table.Root aria-label="候选方案证据"><Table.Header><Table.Row><Table.Head scope="col">候选</Table.Head><Table.Head scope="col">变更文件</Table.Head><Table.Head scope="col">当前定义验证</Table.Head><Table.Head scope="col">历史定义验证</Table.Head></Table.Row></Table.Header><Table.Body>{report.observations.map((o,i)=><Table.Row key={o.current_change.change_id}><Table.Head scope="row">候选 {i+1}</Table.Head><Table.Cell>{o.current_change.file_count}</Table.Cell><Table.Cell>{o.current_definition_verified}/{o.planned_checks}</Table.Cell><Table.Cell>{o.historical_definition_verified}</Table.Cell></Table.Row>)}</Table.Body></Table.Root>
   <Accordion.Root type="multiple" density="compact">{report.observations.map((o,i)=><Accordion.Item key={o.current_change.change_id} value={o.current_change.change_id}><Accordion.Trigger>候选 {i+1} · 验证与恢复观察</Accordion.Trigger><Accordion.Content keepMounted>
    <p>{stateNames[o.current_change.state]??'状态待核实'} · {recoveryNames[o.current_change.recovery_preflight??'unknown']??'恢复条件待核实'}</p>
    <ul className="space-y-1">{o.checks.map((check,j)=><li key={j} className="rounded border p-1"><strong>{check.action_name}</strong> · {validationNames[check.state]}{check.task?.exit_code!=null?' · 退出码 '+check.task.exit_code:''}{check.task&&check.stage_proof&&<LinkedTask links={taskLinks} reference={{taskId:check.task.task_id,requestId:check.task.evidence?.request_id}} disabled={unavailable}/>}</li>)}</ul>
   </Accordion.Content></Accordion.Item>)}</Accordion.Root>
   <p>尚未验证引入依赖、配置变化、全部测试通过或根因；恢复能力只是一项当前前置检查。</p>
   {onReviewCandidate&&<label className="block">我想进一步审阅的候选<Select aria-label="进一步审阅候选" className="block w-full filled-field" value={choice} disabled={unavailable} onChange={e=>setChoice(e.target.value)}><option value="">请选择</option>{report.observations.map((o,i)=><option value={o.current_change.change_id} key={o.current_change.change_id}>候选 {i+1}</option>)}</Select></label>}
   {onReviewCandidate&&<Button size="sm" variant="secondary" disabled={!focus||unavailable} onClick={()=>{if(focus)onReviewCandidate(focus.current_change)}}>前往变更审阅（不应用）</Button>}
  </section>}
 </Disclosure>
}
