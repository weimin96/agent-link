import '../../components/filled-field.css';
import './remote-tools.css';
import {Select} from '../../components/ui';
import {useState} from 'react';
import {AssistanceCasePanel} from './AssistanceCasePanel';
import {EngineeringHealthPanel} from './EngineeringHealthPanel';
import {CandidateComparePanel} from './CandidateComparePanel';
import {SupportPackagePanel} from './SupportPackagePanel';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {TaskLinks} from '../tasks/LinkedTask';
import type {CandidateSelection,ChangeStatus,EnvironmentBaselineSummary,HealthSelection,RepairSelection} from '../../lib/types';

type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteEnvironmentBaseline'|'remoteExportEngineeringSupport'|'pickLocalPath'>;baselines:EnvironmentBaselineSummary[];sessionId:string;deviceId:string;disabled:boolean;taskLinks?:TaskLinks;changes:ChangeStatus[];repair:RepairSelection|null;display:(value:unknown)=>string;labelItem:(key:string)=>string;onReviewCandidate?:(candidate:ChangeStatus)=>void;onOpenTasks?:()=>void};
export function EngineeringProduct(props:Props){
 const {bridge,baselines,sessionId,deviceId,disabled}=props;
 const [selected,setSelected]=useState('');
 const [active,setActive]=useState(false);
 if(!bridge.remoteEnvironmentBaseline)return null;
 const choices=baselines.filter(b=>b.target_device_id===deviceId&&b.session_id===sessionId);
 const current=choices.find(b=>b.id===selected);
 return <section aria-label="工程检查与交付" className="remote-tool-slice space-y-2">
  <h3 className="font-semibold text-sm">工程检查与交付</h3>
  <p className="text-xs text-[var(--text-secondary)]">先选择当前授权会话已留存的实际基线。检查、候选对比和诊断包均基于真实凭证，不会自动执行任务或变更。</p>
  <label className="block text-xs">当前采集基线<Select aria-label="工程当前基线" className="block w-full filled-field" value={selected} disabled={disabled||active} onChange={e=>setSelected(e.target.value)}><option value="">请选择已留存基线</option>{choices.map(b=><option key={b.id} value={b.id}>{new Date(b.collected_at).toLocaleString()} · {b.request.include_project?'项目':'设备'}</option>)}</Select></label>
  {choices.length===0&&<p className="text-xs">请在上方「项目环境历史基线与修复验证」申请采集并留存，或加载本机基线。</p>}
  {current&&<EngineeringEvidence key={current.id} {...props} current={current} onBusy={setActive}/>}
 </section>
}
function EngineeringEvidence({bridge,baselines,sessionId,deviceId,disabled,taskLinks,changes,repair,display,labelItem,onReviewCandidate,onOpenTasks,current,onBusy}:Props&{current:EnvironmentBaselineSummary;onBusy:(busy:boolean)=>void}){
 const [health,setHealth]=useState<HealthSelection|null>(null),[candidates,setCandidates]=useState<CandidateSelection|null>(null);
 const [area,setArea]=useState<'health'|'candidates'|'support'|'case'|null>(null);
 const busy=(kind:'health'|'candidates'|'support'|'case',value:boolean)=>{setArea(old=>value?kind:old===kind?null:old);onBusy(value)};
 return <div className="space-y-2">
  <AssistanceCasePanel bridge={bridge} current={current} history={baselines} sessionId={sessionId} deviceId={deviceId} taskLinks={taskLinks} changes={changes} repair={repair} display={display} labelItem={labelItem} disabled={disabled||area!==null&&area!=='case'} onBusy={v=>busy('case',v)}/>
  <EngineeringHealthPanel bridge={bridge} current={current} history={baselines} sessionId={sessionId} deviceId={deviceId} taskLinks={taskLinks} disabled={disabled||area!==null&&area!=='health'} display={display} labelItem={labelItem} onSelection={setHealth} onOpenTasks={onOpenTasks} onBusy={v=>busy('health',v)}/>
  <CandidateComparePanel bridge={bridge} current={current} sessionId={sessionId} deviceId={deviceId} changes={changes} taskLinks={taskLinks} disabled={disabled||area!==null&&area!=='candidates'} onSelection={setCandidates} onReviewCandidate={onReviewCandidate} onBusy={v=>busy('candidates',v)}/>
  <SupportPackagePanel bridge={bridge} current={current} sessionId={sessionId} health={health} candidates={candidates} repair={repair} disabled={disabled||area!==null&&area!=='support'} onBusy={v=>busy('support',v)}/>
 </div>
}
