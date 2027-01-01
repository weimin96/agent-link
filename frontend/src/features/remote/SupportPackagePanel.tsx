import {useEffect,useRef,useState} from 'react';
import {Button} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {CandidateSelection,EnvironmentBaselineSummary,HealthSelection,RepairSelection,SupportPreview,SupportSelection} from '../../lib/types';

type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'|'remoteExportEngineeringSupport'|'pickLocalPath'>;current:EnvironmentBaselineSummary;sessionId:string;health:HealthSelection|null;candidates:CandidateSelection|null;repair:RepairSelection|null;disabled:boolean;onBusy?:(busy:boolean)=>void};
export function SupportPackagePanel({bridge,current,sessionId,health,candidates,repair,disabled,onBusy}:Props){
 const [includeHealth,setIncludeHealth]=useState(false),[includeCandidates,setIncludeCandidates]=useState(false),[includeRepair,setIncludeRepair]=useState(false),[includeLogs,setIncludeLogs]=useState(false),[confirmedScopeKey,setConfirmedScopeKey]=useState('');
 const [preview,setPreview]=useState<{scope:string;data:SupportPreview}|null>(null);
 const [confirmedDigest,setConfirmedDigest]=useState('');
 const [saved,setSaved]=useState<{digest:string;path:string}|null>(null);
 const [error,setError]=useState(''),[busy,setBusy]=useState(false),[now,setNow]=useState(Date.now);
 const lock=useRef(false);
 const healthCurrent=health?.current===current.id?health:null,candidatesCurrent=candidates?.baseline_id===current.id?candidates:null,repairCurrent=repair?.validation.after===current.id?repair:null;
 const selectedHealth=includeHealth?healthCurrent:null,selectedCandidates=includeCandidates?candidatesCurrent:null,selectedRepair=includeRepair?repairCurrent:null;
 const canLogs=!!selectedRepair||!!selectedHealth?.checks.length;
 const scopeInputs={current:current.id,health:selectedHealth,candidates:selectedCandidates,repair:selectedRepair,include_redacted_log_excerpts:canLogs&&includeLogs};
 const inputKey=JSON.stringify(scopeInputs),confirmScope=confirmedScopeKey===inputKey;
 const selection:SupportSelection={...scopeInputs,confirm_scope:confirmScope};
 const scopeKey=JSON.stringify(selection);
 // Scope changes invalidate the visible preview and explicit confirmation.
 const active=preview?.scope===scopeKey&&confirmScope?preview.data:null;
 const previousScope=useRef(scopeKey),currentScope=useRef(inputKey);
 useEffect(()=>{if(currentScope.current!==inputKey){currentScope.current=inputKey;setConfirmedScopeKey('')}},[inputKey]);
 useEffect(()=>{
  if(previousScope.current!==scopeKey){previousScope.current=scopeKey;setConfirmedDigest('');setSaved(null)}
 },[scopeKey]);
 useEffect(()=>{if(!active)return;const tick=window.setInterval(()=>setNow(Date.now()),1000);return()=>window.clearInterval(tick)},[active]);
 if(!bridge.remoteEnvironmentBaseline)return null;
 const unavailable=disabled||busy;
 const expire=active&&(!Number.isFinite(Date.parse(active.expires_at))||Date.parse(active.expires_at)<=now);
 const canSave=!!active&&!expire&&confirmedDigest===active.package.content_sha256&&!!bridge.remoteExportEngineeringSupport&&!!bridge.pickLocalPath;
 const changeScope=(fn:()=>void)=>{fn();setConfirmedScopeKey('');setConfirmedDigest('');setSaved(null);setPreview(null);setError('')};
 const perform=async(fn:()=>Promise<void>)=>{
  if(unavailable||lock.current)return;
  lock.current=true;setBusy(true);onBusy?.(true);setError('');
  try{await fn()}catch(e){setError('操作未确认：'+String(e))}
  finally{lock.current=false;setBusy(false);onBusy?.(false)}
 };
 const create=()=>perform(async()=>{
  setPreview(null);setSaved(null);setConfirmedDigest('');
  if(!confirmScope)return;
  const result=await bridge.remoteEnvironmentBaseline!({kind:'support_package',session_id:sessionId,selection}) as SupportPreview;
  const value=result?.package,content=value?.content;
  if(!value||value.schema_version!==1||typeof value.content_sha256!=='string'||!/^[a-f0-9]{64}$/i.test(value.content_sha256)||!content||content.cause_established!==false||!Array.isArray(content.snapshots)||content.snapshots.filter(s=>s&&typeof s==='object'&&'role'in s&&s.role==='current').length!==1||!Array.isArray(content.redacted_log_excerpts)||!Array.isArray(content.unresolved)||content.redacted_log_excerpts_requested!==selection.include_redacted_log_excerpts||!selection.include_redacted_log_excerpts&&content.redacted_log_excerpts.length!==0||!!content.health!==!!selection.health||!!content.candidates!==!!selection.candidates||!!content.repair!==!!selection.repair||!Number.isFinite(Date.parse(result.expires_at))||Date.parse(result.expires_at)<=Date.now())throw Error('预览范围、有效期或校验摘要不符');
  setNow(Date.now());setPreview({scope:scopeKey,data:result});
 });
 const save=()=>perform(async()=>{
  if(!active||!canSave||Date.parse(active.expires_at)<=Date.now())throw Error('预览已失效，请重新生成');
  const digest=active.package.content_sha256;
  const out=await bridge.pickLocalPath!('new_file');if(!out)return;
  if(Date.parse(active.expires_at)<=Date.now()||previousScope.current!==scopeKey)throw Error('预览已到期或范围变化，没有保存文件');
  const result=await bridge.remoteExportEngineeringSupport!(digest,out);
  if(!result||result.saved!==true||result.content_sha256!==digest||result.path!==out)throw Error('文件保存回执与已确认预览不符');
  setSaved({digest,path:result.path})
 });
 const validSelection=!includeHealth||!!healthCurrent;
 const validCandidates=!includeCandidates||!!candidatesCurrent;
 const validRepair=!includeRepair||!!repairCurrent;
 return <details className="rounded border border-[var(--border-default)] p-2 space-y-2">
  <summary className="font-medium text-sm">导出工程诊断包</summary>
  <p className="text-xs">只包含明确选择的脱敏证据，不包含原授权、邀请码或凭据。重新核对范围后生成本机预览；保存前还需确认具体内容。不自动发送或分享。</p>
  <fieldset disabled={unavailable} className="space-y-1 text-xs">
   <legend>选择输出范围</legend>
   <p>当前选定基线（必含）</p>
   <label className="flex gap-1"><input type="checkbox" checked={includeHealth} disabled={!healthCurrent&&!includeHealth} onChange={e=>changeScope(()=>setIncludeHealth(e.target.checked))}/> 已核对的健康检查报告{!healthCurrent?'（尚无本次基线报告）':''}</label>
   <label className="flex gap-1"><input type="checkbox" checked={includeCandidates} disabled={!candidatesCurrent&&!includeCandidates} onChange={e=>changeScope(()=>setIncludeCandidates(e.target.checked))}/> 候选比较报告{!candidatesCurrent?'（尚无本次基线报告）':''}</label>
   <label className="flex gap-1"><input type="checkbox" checked={includeRepair} disabled={!repairCurrent&&!includeRepair} onChange={e=>changeScope(()=>setIncludeRepair(e.target.checked))}/> 修复验证记录{!repairCurrent?'（尚无本次基线报告）':''}</label>
   <label className="flex gap-1"><input type="checkbox" checked={canLogs&&includeLogs} disabled={!canLogs} onChange={e=>changeScope(()=>setIncludeLogs(e.target.checked))}/> 附选中检查任务的脱敏日志片段（可选）</label>
   {canLogs&&includeLogs&&<p className="rounded bg-[var(--warning-bg)] p-2 text-[var(--warning-text)]">即使日志已脱敏，仍可能含业务信息。请在保存前查看预览，后续共享须另行决定。</p>}
   <label className="flex gap-1"><input type="checkbox" checked={confirmScope} onChange={e=>{setConfirmedScopeKey(e.target.checked?inputKey:'');setPreview(null);setConfirmedDigest('');setSaved(null)}}/> 确认上述导出范围</label>
  </fieldset>
  <Button disabled={unavailable||!confirmScope||!validSelection||!validCandidates||!validRepair} onClick={()=>void create()}>生成诊断包预览</Button>
  {error&&<p role="alert" className="text-xs break-all">{error}</p>}
  {active&&<section aria-label="工程诊断包预览" className="space-y-2 text-xs border rounded p-2">
   <h4 className="text-sm font-medium">待保存预览（本机）</h4><p>基线快照 {active.package.content.snapshots.length} 份 · 日志片段 {active.package.content.redacted_log_excerpts.length} 项 · 未解决记录 {active.package.content.unresolved.length} 项</p>
   <p>有效期至 {new Date(active.expires_at).toLocaleString()}。{expire?'已过期，请重新生成。':'保存内容将匹配此预览的校验摘要。'}</p>
   <details><summary>查看完整脱敏内容与校验摘要</summary><pre className="max-h-64 overflow-auto whitespace-pre-wrap break-all">{JSON.stringify(active.package,null,2)}</pre></details>
   {active.package.content.redacted_log_excerpts.length>0&&<details><summary>查看随包日志片段（可能含敏感内容）</summary>{active.package.content.redacted_log_excerpts.map((row,i)=><pre key={i} className="whitespace-pre-wrap break-all max-h-40 overflow-auto">{row.excerpt}</pre>)}</details>}
   <label className="flex gap-1"><input type="checkbox" checked={confirmedDigest===active.package.content_sha256} disabled={unavailable||!!expire} onChange={e=>setConfirmedDigest(e.target.checked?active.package.content_sha256:'')}/> 我已核对上述预览，确认仅保存这份诊断包</label>
   <Button disabled={unavailable||!canSave} onClick={()=>void save()}>选择新文件并保存诊断包</Button>
   {!bridge.remoteExportEngineeringSupport&&<p>当前桌面核心不支持保存，需要升级。</p>}
   {saved?.digest===active.package.content_sha256&&<p role="status">已确认保存到本机。<span className="block break-all">{saved.path}</span></p>}
  </section>}
 </details>
}
