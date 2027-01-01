import {Disclosure} from '../../components/Disclosure';
import {Accordion,Checkbox} from '@weimin96/wiui';
import {useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Button,Select} from '../../components/ui';
import {describeDesktopError,desktopMessage} from '../../lib/desktopFeedback';
import type {DeviceBaselineEvidence,EnvironmentBaselineSummary,EnvironmentRequest,MultiDeviceReport,MultiDeviceSelection,SharedCliApi,SharedCliSession} from '../../lib/types';
import {mapSharedSession,operationAllowed} from '../../lib/sessionReadiness';
import {ReadLifecycle} from './readLifecycle';

export function eligibleDiagnosticSessions(sessions:SharedCliSession[],enabled:boolean){
 return sessions.filter(s=>operationAllowed(mapSharedSession(s,enabled),'session.info',enabled));
}
function sameRequest(a:EnvironmentRequest,b:EnvironmentRequest){
 return a.probe_tools===b.probe_tools&&a.include_project===b.include_project&&
   JSON.stringify(a.loopback_ports??null)===JSON.stringify(b.loopback_ports??null);
}
function verifyReport(raw:unknown,selection:MultiDeviceSelection,rows:EnvironmentBaselineSummary[]):MultiDeviceReport {
 const report=raw as MultiDeviceReport;
 const identity=(e:DeviceBaselineEvidence,id:string,sid:string)=>!!e&&e.baseline_id===id&&e.session_id===sid&&rows.some(r=>r.id===id&&r.session_id===sid&&r.target_device_id===e.device_id&&Date.parse(r.collected_at)===Date.parse(e.observed_at));
 if(!report||report.cause_established!==false||!identity(report.reference,selection.reference.baseline_id,selection.reference.session_id)||
   !Array.isArray(report.candidates)||report.candidates.length!==selection.candidates.length||
   selection.candidates.some(wanted=>report.candidates.filter(c=>identity(c.candidate,wanted.baseline_id,wanted.session_id)).length!==1)||
   report.candidates.some(c=>!Array.isArray(c.differences)||!Array.isArray(c.hypotheses)||!Array.isArray(c.inconclusive_facts)))throw Error('多设备对比回执未核实');
 return report;
}
type Props={api:SharedCliApi;sessions:SharedCliSession[];referenceSessionId:string;deviceLabels:Record<string,string>};
const field='block w-full';
export function MultiDeviceCompare({api,sessions,referenceSessionId,deviceLabels}:Props){
 const identity=JSON.stringify(sessions.map(s=>[s.session_id,s.target_device_id,s.target_fingerprint]).sort((a,b)=>String(a[0]).localeCompare(String(b[0]))));
 return <ComparePanel key={referenceSessionId+':'+identity} api={api} sessions={sessions} referenceSessionId={referenceSessionId} deviceLabels={deviceLabels}/>;
}
function ComparePanel({api,sessions,referenceSessionId,deviceLabels}:Props){
 const [rows,setRows]=useState<EnvironmentBaselineSummary[]|null>(null);
 const [reference,setReference]=useState(''),[candidates,setCandidates]=useState<string[]>([]);
 const [report,setReport]=useState<MultiDeviceReport|null>(null),[error,setError]=useState(''),[busy,setBusy]=useState(false);
 const owner=useMemo(()=>({api,reads:new ReadLifecycle(),alive:false}),[api]);
 const inFlight=useRef(false);
 useLayoutEffect(()=>{owner.alive=true;inFlight.current=false;setBusy(false);setRows(null);setReference('');setCandidates([]);setReport(null);setError('');return()=>{owner.alive=false;owner.reads.invalidate();};},[owner]);
 const matching=(row:EnvironmentBaselineSummary)=>sessions.some(s=>s.session_id===row.session_id&&s.target_device_id===row.target_device_id&&s.target_fingerprint===row.target_fingerprint);
 const records=(rows??[]).filter(matching);
 const start=records.find(r=>r.id===reference&&r.session_id===referenceSessionId);
 const available=start?records.filter(r=>r.target_device_id!==start.target_device_id&&sameRequest(start.request,r.request)):[];
 const exact=available.filter(r=>candidates.includes(r.id));
 const selectedDevices=new Set(exact.map(r=>r.target_device_id));
 const valid=!!start&&exact.length===candidates.length&&exact.length>=1&&exact.length<=3&&selectedDevices.size===exact.length;
 const names=(row:{target_device_id:string;target_fingerprint?:string})=>deviceLabels[row.target_device_id]??sessions.find(s=>s.target_device_id===row.target_device_id)?.target_alias??row.target_fingerprint?.slice(0,12)??row.target_device_id;
 const label=(row:EnvironmentBaselineSummary)=>names(row)+' · '+new Date(row.collected_at).toLocaleString();
 async function read<T>(kind:string,load:()=>Promise<T>,accept:(value:T)=>void){
   if(inFlight.current||!api.workspace)return;
   inFlight.current=true;setBusy(true);setError('');setReport(null);
   try{
    await owner.reads.read(kind,load,value=>{if(owner.alive)accept(value)},cause=>{if(owner.alive)setError(cause instanceof Error&&cause.message==='多设备对比回执未核实'?cause.message:desktopMessage(describeDesktopError(cause,'workspace')))});
   }finally{if(owner.alive){inFlight.current=false;setBusy(false);}}
 }
 function load(){
  setRows(null);setReference('');setCandidates([]);
  void read('baseline-list',async()=>{
   const value=await api.workspace!<unknown>(referenceSessionId,{operation:'environment_baseline',body:{kind:'list'}});
   if(!Array.isArray(value))throw Error('基线列表未核实');
   return value.filter((v):v is EnvironmentBaselineSummary=>!!v&&typeof v.id==='string'&&typeof v.session_id==='string'&&typeof v.target_device_id==='string'&&
    typeof v.target_fingerprint==='string'&&!!v.request&&typeof v.request.include_project==='boolean'&&typeof v.request.probe_tools==='boolean'&&
    (v.request.loopback_ports==null||Array.isArray(v.request.loopback_ports))&&!!v.collected_at).filter(matching);
  },setRows);
 }
 function compare(){
  if(!start||!valid)return;
  const selection:MultiDeviceSelection={reference:{baseline_id:start.id,session_id:start.session_id},candidates:exact.map(r=>({baseline_id:r.id,session_id:r.session_id}))};
  void read('compare',async()=>verifyReport(await api.workspace!(referenceSessionId,{operation:'environment_baseline',body:{kind:'compare_devices',selection}}),selection,records),setReport);
 }
 return <Disclosure className="rounded border p-3" label="多设备环境对比">
   <Button variant="secondary" disabled={busy} onClick={load}>{busy&&!rows?'读取中…':'读取已批准基线'}</Button>
   {rows&&<fieldset className="space-y-2" disabled={busy}>
    {!records.some(r=>r.session_id===referenceSessionId)&&<p className="text-sm">当前设备尚无此会话已批准的基线。</p>}
    {records.some(r=>r.session_id===referenceSessionId)&&<label className="text-sm">参考设备基线<Select className={field} value={reference} onChange={e=>{setReference(e.target.value);setCandidates([]);setReport(null);}}>
     <option value="">选择参考基线</option>{records.filter(r=>r.session_id===referenceSessionId).map(r=><option key={r.id} value={r.id}>{label(r)}</option>)}</Select></label>}
    {start&&available.length===0&&<p className="text-sm">其他活跃设备尚无同采集范围的已批准基线。</p>}
    {!!available.length&&<div className="space-y-1"><p className="text-sm">对比设备（最多 3 台）</p>{available.map(r=><Checkbox key={r.id} className="flex gap-2 items-center text-sm" checked={candidates.includes(r.id)} disabled={!candidates.includes(r.id)&&(candidates.length>=3||selectedDevices.has(r.target_device_id))}
      onChange={e=>{setCandidates(old=>e.target.checked?[...old,r.id]:old.filter(id=>id!==r.id));setReport(null);}} label={<>{label(r)}</>}/>)}</div>}
    {valid&&<Button disabled={busy} onClick={compare}>{busy?'正在核对…':'核对所选设备'}</Button>}
   </fieldset>}
   {error&&<p role="alert" className="text-sm">{error}</p>}
   {report&&<section aria-label="设备差异核实结果" className="space-y-2 text-sm">
    <p>参考：{deviceLabels[report.reference.device_id]??report.reference.device_id} · {new Date(report.reference.observed_at).toLocaleString()}</p>
    {report.candidates.map(r=><article key={r.candidate.session_id} className="border rounded p-2 space-y-1">
     <strong>{deviceLabels[r.candidate.device_id]??r.candidate.device_id}</strong>
     <p>{r.differences.length} 项观察差异 · {r.inconclusive_facts.length} 项待核实</p>
     <Accordion.Root type="multiple" density="compact">
     {!!r.differences.length&&<Accordion.Item value="differences"><Accordion.Trigger>查看观察差异</Accordion.Trigger><Accordion.Content><ul>
      {r.differences.map((d,i)=><li key={i} className="break-all">{d.item}：{JSON.stringify(d.left)} → {JSON.stringify(d.right)}</li>)}</ul></Accordion.Content></Accordion.Item>}
     {!!r.inconclusive_facts.length&&<Accordion.Item value="inconclusive"><Accordion.Trigger>待核实项</Accordion.Trigger><Accordion.Content><ul>{r.inconclusive_facts.map((fact,i)=><li key={i}>{fact}</li>)}</ul></Accordion.Content></Accordion.Item>}
     {!!r.hypotheses.length&&<Accordion.Item value="hypotheses"><Accordion.Trigger>待验证假设</Accordion.Trigger><Accordion.Content><ul>{r.hypotheses.map((h,i)=><li key={i}>{h.possible_explanation}</li>)}</ul></Accordion.Content></Accordion.Item>}
    </Accordion.Root>
    </article>)}
    <p>仅比较已批准的采集结果，不代表故障原因已确认。</p>
   </section>}
 </Disclosure>;
}
