import '../../components/filled-field.css';
import './remote-tools.css';
import {Card,StatusIndicator} from '@weimin96/wiui';
import {Disclosure} from '../../components/Disclosure';
import {lazy,Suspense,useEffect,useRef,useState} from 'react';
import type {TaskLinks} from '../tasks/LinkedTask';
import {WorkflowTemplates} from './WorkflowTemplates';
import {WorkflowHistory} from './WorkflowHistory';
import {WorkflowObservation} from './WorkflowObservation';
import {useWorkflowObservation,type RunBinding} from './useWorkflowObservation';
import {Button,Input,Select} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {RemoteAction,WorkflowStep,WorkflowPlan,WorkflowBudget} from '../../lib/types';
const WorkflowPrecheckPanel=lazy(()=>import('./WorkflowPrecheckPanel').then(module=>({default:module.WorkflowPrecheckPanel})));
export function WorkflowWorkspace({bridge,disabled,observationDisabled=disabled,sessionId,taskLinks,targetDeviceId}:{observationDisabled?:boolean;targetDeviceId?:string;bridge:RemoteWorkspaceBridge;disabled:boolean;sessionId:string;taskLinks?:TaskLinks}){
 const [actions,setActions]=useState<RemoteAction[]>([]);
 const [action,setAction]=useState('');
 const [title,setTitle]=useState('');
 const [steps,setSteps]=useState<WorkflowStep[]>([]);
 const [draftId,setDraftId]=useState<string|null>(null);
 const [draftSource,setDraftSource]=useState<'manual'|'template'|'handoff'>('manual');
 const [journal,setJournal]=useState('');
 const [maxActions,setMaxActions]=useState('');
 const [maxElapsed,setMaxElapsed]=useState('');
 const optionalLimit=(raw:string,max:number)=>raw===''?null:Number.isSafeInteger(Number(raw))&&Number(raw)>=1&&Number(raw)<=max?Number(raw):NaN;
 const actionsLimit=optionalLimit(maxActions,8),timeLimit=optionalLimit(maxElapsed,28800);
 const validBudget=!Number.isNaN(actionsLimit)&&!Number.isNaN(timeLimit);
 const budget:WorkflowBudget|undefined=validBudget&&(actionsLimit!==null||timeLimit!==null)?{max_actions:actionsLimit,max_elapsed_seconds:timeLimit}:undefined;
 const [used,setUsed]=useState(false);
 const [busy,setBusy]=useState(false);
 const [templateBusy,setTemplateBusy]=useState(false);
 const draftBusy=busy||templateBusy;
 const [error,setError]=useState('');
 const [binding,setBinding]=useState<RunBinding|null>(null);
 const lock=useRef(false);
 const alive=useRef(false);
 const blocked=useRef(disabled);
 useEffect(()=>{blocked.current=disabled},[disabled]);
 useEffect(()=>{alive.current=true;return()=>{alive.current=false}},[]);
 const {view,retry}=useWorkflowObservation(binding,busy,bridge.remoteInspectWorkflow);
 if(!bridge.remoteRunWorkflow||!bridge.remoteInspectWorkflow)return null;
 const load=async()=>{try{setError('');setActions([]);const result=await bridge.remoteActions();setActions(result);setAction(result[0]?.name??'');}catch(e){setError(String(e));}};
 const selectPath=async()=>{try{const path=await bridge.pickLocalPath?.('new_file');if(path)setJournal(path)}catch(e){setError('选择日志失败：'+String(e))}};
 const validDraft=!!title.trim()&&!!steps.length&&steps.length<=8&&steps.every(s=>Number.isSafeInteger(s.wait_seconds)&&s.wait_seconds>=1&&s.wait_seconds<=3600)&&validBudget;
 const currentPlan:WorkflowPlan|null=draftId&&validDraft?{plan_id:draftId,title:title.trim(),steps}:null;
 const preparePrecheck=():WorkflowPlan|null=>{
  if(!validDraft||used||lock.current||disabled||draftBusy||!sessionId)return null;
  const id=draftId??crypto.randomUUID();setDraftId(id);
  return {plan_id:id,title:title.trim(),steps:steps.map(step=>({...step}))}
 };
 const run=async()=>{
  if(!title.trim()||!steps.length||!validBudget||templateBusy||used||lock.current||disabled||!sessionId||(!journal&&!bridge.remoteAllocateWorkflowJournal))return;
  lock.current=true;
  const plan={plan_id:draftId??crypto.randomUUID(),title:title.trim(),steps:steps.map(s=>({...s}))};
  setBusy(true);setError('');setBinding(null);
  let dispatched=false;
  try{
   // Allocate before dispatch, using the exact fresh plan ID. No second run,
   // alternate path, or other session is tried after an ambiguous failure.
   const path=journal||await bridge.remoteAllocateWorkflowJournal!(plan.plan_id);
   if(!alive.current)return;
   if(blocked.current)throw Error('会话状态已变化，请重新核对当前授权');
   if(!path)throw Error('未取得日志位置');
   setBinding({sessionId,plan,journal:path});setUsed(true);dispatched=true;
   if(budget)await bridge.remoteRunWorkflow!(plan,path,budget);
   else await bridge.remoteRunWorkflow!(plan,path);
  }catch(e){if(alive.current)setError((dispatched?'本次调用未正常返回；请核对本次记录，不会自动重试：':'本次尚未提交：')+String(e));}
  finally{lock.current=false;if(alive.current)setBusy(false)}
 };
 const adoptDraft=(plan:WorkflowPlan,source:'template'|'handoff')=>{if(lock.current||!alive.current||blocked.current)throw Error('当前手册运行中或会话已变化，无法替换草案');setDraftId(plan.plan_id);setDraftSource(source);setTitle(plan.title);setSteps(plan.steps);setMaxActions('');setMaxElapsed('');setUsed(false);setJournal('');setBinding(null);setError('');};
 const pickLog=bridge.pickLocalPath&&<Button size="md" variant="secondary" disabled={draftBusy||used||disabled} onClick={()=>void selectPath()}>选择新的手册日志</Button>;
 return <Card.Root variant="plain" padding="sm" gap="sm" role="region" aria-label="可审阅自动化操作手册" className="remote-tool-panel">
  <Card.Header density="compact" padding="none" className="remote-tool-heading"><Card.Heading><Card.Title as="h3">自动化手册</Card.Title></Card.Heading><Card.Actions><StatusIndicator tone={binding?'neutral':'warning'} label={binding?'本次执行':draftSource==='handoff'?'交接新草案 · 尚未授权':draftSource==='template'?'模板新草案 · 尚未授权':'新草案 · 尚未授权'}/></Card.Actions></Card.Header>
  <p className="text-xs text-[var(--text-secondary)]">按顺序选择固定动作。每一步仍须目标端批准。</p>
  <Disclosure className="text-xs" label="审批与停止规则" keepMounted={false}><p>目标端先批准完整计划、再逐步批准。前一步必须有成功凭证才继续；失败、未知或观察超时停止后续，不自动取消、重放或恢复。</p></Disclosure>
  <label className="form-field">手册名称<Input aria-label="手册名称" disabled={disabled||draftBusy||used} maxLength={120} className="block w-full filled-field" value={title} onChange={e=>{setTitle(e.target.value);setDraftId(null);setDraftSource('manual')}}/></label>
  <div className="workflow-action-picker" data-actions={actions.length>0}>
   <Button size="md" variant="secondary" disabled={disabled||draftBusy||used} onClick={()=>void load()}>读取已注册动作</Button>
   {actions.length>0&&<Select aria-label="手册动作" className="min-w-0 max-w-full filled-field" disabled={disabled||draftBusy||used} value={action} onChange={e=>setAction(e.target.value)}>{actions.map(a=><option key={a.name} value={a.name}>{a.name}</option>)}</Select>}
   <Button size="md" variant="secondary" disabled={disabled||draftBusy||used||!action||steps.length>=8} onClick={()=>{setDraftId(null);setDraftSource('manual');setSteps(s=>[...s,{request_id:crypto.randomUUID(),action_name:action,wait_seconds:120}])}}>添加步骤</Button>
  </div>
  <ol className="remote-tool-list">{steps.map((step,i)=><li key={step.request_id} className="remote-tool-row text-xs space-y-1"><p className="font-medium">{i+1}. {step.action_name}</p>
    <label className="workflow-number-field">本机观察时限（秒） <Input aria-label={'步骤 '+(i+1)+' 观察时限'} className="w-20 filled-field" type="number" min={1} max={3600} disabled={draftBusy||used||disabled} value={step.wait_seconds} onChange={e=>{setDraftId(null);setDraftSource('manual');setSteps(rows=>rows.map(row=>row.request_id===step.request_id?{...row,wait_seconds:Number(e.target.value)}:row))}}/></label>
    <Disclosure label="步骤规则" keepMounted={false}>前置：{i===0?'计划获批':'上一任务确认成功'}；观察超时不等于目标进程停止；目标运行时限由对端动作配置决定。</Disclosure>
    <Button size="sm" variant="danger" disabled={disabled||draftBusy||used} onClick={()=>{setDraftId(null);setDraftSource('manual');setSteps(s=>s.filter(row=>row.request_id!==step.request_id))}}>删除步骤</Button>
  </li>)}</ol>
  <Disclosure className="text-xs" label="派发期限与步骤预算（可选）">
   <p>仅限制开始后续步骤。预算到期时，已经派发／受理的任务仍可能继续；会话授权期限、目标进程运行时限和本机观察时限互不相同。</p>
   <label className="workflow-number-field">最多派发步骤（1–8） <Input aria-label="最多派发步骤" className="w-24 filled-field" type="number" min={1} max={8} value={maxActions} onChange={e=>setMaxActions(e.target.value)} disabled={disabled||draftBusy||used} placeholder="不限"/></label>
   <label className="workflow-number-field">停止派发新步骤的经过时间（秒，1–28800） <Input aria-label="派发预算秒数" className="w-28 filled-field" type="number" min={1} max={28800} value={maxElapsed} onChange={e=>setMaxElapsed(e.target.value)} disabled={disabled||draftBusy||used} placeholder="不限"/></label>
   {!validBudget&&<p role="alert">预算必须是有效范围内的整数。</p>}
  </Disclosure>
  {bridge.remotePrecheckWorkflow&&<Suspense fallback={<p className="text-xs">加载草案预检查…</p>}><WorkflowPrecheckPanel bridge={bridge} plan={currentPlan} prepare={preparePrecheck} budget={budget} disabled={disabled||draftBusy||used||!validDraft} sessionId={sessionId} targetDeviceId={targetDeviceId}/></Suspense>}
  <div className="flex flex-wrap gap-2 text-xs items-center">
   {bridge.remoteAllocateWorkflowJournal?<><span>{journal?'已选择自定义日志位置。':'运行记录自动保存在本机应用私有目录。'}</span>
    <Disclosure className="w-full" label="高级：自选日志位置">{pickLog}{journal&&<><span className="break-all">{journal}</span><Button size="sm" variant="ghost" disabled={draftBusy||used} onClick={()=>setJournal('')}>恢复自动保存</Button></>}</Disclosure></>:<>{pickLog}<span className="break-all">{journal||'请选择不存在的本机日志文件'}</span></>}
   <Button size="md" variant="primary" disabled={disabled||draftBusy||used||!validBudget||!title.trim()||(!journal&&!bridge.remoteAllocateWorkflowJournal)||!steps.length||steps.some(s=>!Number.isSafeInteger(s.wait_seconds)||s.wait_seconds<1||s.wait_seconds>3600)} onClick={()=>void run()}>提交计划并运行</Button>
  </div>
  {busy&&<p role="status" className="text-xs">等待目标审批或任务结果。停止后续步骤不会自动取消当前任务；取消当前任务与立即停止整个协助是独立操作。</p>}
  {error&&<p role="alert" className="text-xs break-words">{error}</p>}
  {binding&&<WorkflowObservation key={binding.plan.plan_id} bridge={bridge} disabled={observationDisabled} taskLinks={taskLinks} binding={binding} view={view} busy={busy} retry={retry}/>}
  <WorkflowTemplates bridge={bridge} actions={actions} draftTitle={title} draftSteps={steps} disabled={disabled} working={busy} onBusy={setTemplateBusy} reloadActions={load} onDraft={plan=>adoptDraft(plan,'template')}/>
  <WorkflowHistory sessionId={sessionId} taskLinks={taskLinks} bridge={bridge} disabled={disabled||draftBusy} onDraft={plan=>adoptDraft(plan,'handoff')}/>
  {used&&!draftBusy&&<Button size="md" variant="secondary" disabled={disabled} onClick={()=>{setUsed(false);setTitle('');setSteps([]);setDraftId(null);setDraftSource('manual');setMaxActions('');setMaxElapsed('');setJournal('');setBinding(null);setError('');}}>新建手册（不重放原计划）</Button>}
 </Card.Root>;
}
