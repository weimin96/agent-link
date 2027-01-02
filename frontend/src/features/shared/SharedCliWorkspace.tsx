import '../remote/remote-tools.css';
import {Description,List} from '@weimin96/wiui';
import {DeviceAvatar} from '../../components/DeviceAvatar';
import {Disclosure} from '../../components/Disclosure';
import {useDeadlineClock} from '../desktop/displayClock';
import {eligibleDiagnosticSessions,mapSharedSession,operational,operationAllowed,type SessionOperation} from '../../lib/sessionReadiness';
import {feedbackRole} from '../../lib/desktopFeedback';
import type {LocalBrowser} from '../../lib/localBrowser';
import {authorizeLinkedTask,type ScopedTask,type TaskReference,type TaskLinks} from '../tasks/LinkedTask';
import {useTaskNavigation} from '../tasks/useTaskNavigation';
import {TaskWorkbenchHeader} from '../tasks/TaskWorkbenchHeader';
import {TaskWorkspaceSplit} from '../tasks/TaskWorkspaceSplit';
import {TaskDetailTabs} from '../tasks/TaskDetailTabs';
import './shared-task-workbench.css';
import {TaskEvidence} from '../tasks/TaskEvidence';
import {useEffect,useState,useRef,useCallback,useMemo,type ReactNode} from 'react';
import {Terminal, RefreshCw, ListChecks, FileClock} from 'lucide-react';
import {Button,Select} from '../../components/ui';
import type {DesktopBridge} from '../../lib/bridge';
import {parseSessionEnd} from "../../lib/types";
import type {SessionEnd,AuditEntry,SharedCliApi,SharedCliSession,SharedCliTask,SharedCliTasks,SharedCliObservation,RemoteAction,SharedHistoryView} from '../../lib/types';
import {RemoteWorkspace,type WorkspaceSection} from '../remote/RemoteWorkspace';
import {sharedWorkspaceBridge} from './sharedWorkspaceBridge';
import {useTransferObservations} from '../remote/useTransferObservations';
import {historyTitle,historyStatus} from './historyLabels';
import {BindCurrentDevice} from './DeviceDirectory';
import {CAPABILITY_LABELS} from '../../lib/types';
import {createLazyPage} from '../../components/LazyModule';
import {preloadWorkspaceSection} from '../remote/workspaceLoaders';
import {WorkspaceOverview,WorkspaceDashboard,WorkspaceDuration,workspaceEvents,type OverviewFacts} from '../remote/WorkspaceOverview';
import {WorkspaceTabs,WorkspaceToolsMenu} from '../remote/WorkspaceTabs';
import {useSharedRefresh} from './sharedEvents';
import {ReadLifecycle} from './readLifecycle';
import type {SharedChangeBatch} from '../../lib/types';
import {appendLogWindow} from '../tasks/logWindow';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';

const LazyMultiDeviceCompare=createLazyPage(()=>import('./MultiDeviceCompare').then(m=>({default:m.MultiDeviceCompare})));
const LazyActivityTimeline=createLazyPage(()=>import('./ActivityTimeline').then(m=>({default:m.ActivityTimeline})));
const LazyTaskLogReader=createLazyPage(()=>import('../tasks/TaskLogReader').then(m=>({default:m.TaskLogReader})),<p role="status" className="empty-state">加载中…</p>);

const statusLabel=(state:string)=>({pending:'等待',awaiting_approval:'等待目标端批准',accepted:'已受理',running:'运行中',cancelling:'取消中',succeeded:'已完成',failed:'失败',denied:'已拒绝',expired:'已过期',cancelled:'已取消',unknown:'结果待核实'}[state]??state);
const fileLaneLabel=(kind:SharedCliSession['direct_file_kind'])=>kind?({lan:'局域网 TCP',public_tcp:'公网 TCP',routed_private_tcp:'跨网段直连',p2p:'WebRTC P2P',turn_relay:'TURN 中继'}[kind]??'未识别通道'):'中继';

function checkedObservation(result:SharedCliObservation,taskId:string){
  if(result.status.task_id!==taskId)throw Error('返回的日志不属于所选任务。');
  return result;
}

type LocalActionDraft={id:string;action:string};
// Retain the old key for removing pre-upgrade action drafts, including sensitive values.
const draftKey=(session:SharedCliSession)=>'agentlink.pending-action.v1.'+session.target_device_id+'.'+session.session_id;
function loadActionDraft(session:SharedCliSession):LocalActionDraft|null{
  const raw=localStorage.getItem(draftKey(session));if(raw===null)return null;
  let draft:unknown;
  try{draft=JSON.parse(raw);}catch{/* Parsing errors can quote the stored record. Report only the fixed message below. */}
  if(draft&&typeof draft==='object'&&'id'in draft&&'action'in draft&&typeof draft.id==='string'&&typeof draft.action==='string'&&draft.id&&draft.action)return {id:draft.id,action:draft.action};
  throw Error('本机未确认请求记录损坏，请先核对原请求。');
}
function persistActionDraft(session:SharedCliSession,draft:LocalActionDraft){
  // Before dispatch, retain the exact ID even if IPC never responds.
  localStorage.setItem(draftKey(session),JSON.stringify(draft));
}
function clearActionDraft(session:SharedCliSession,id:string){
  if(loadActionDraft(session)?.id===id)localStorage.removeItem(draftKey(session));
}

function SessionDetail({api,session,available:transportAvailable,pickLocalPath,audit=[],nowMs,overviewExtra,localBrowser,controls,deviceFacts}:{api:SharedCliApi;session:SharedCliSession;available:boolean;pickLocalPath?:DesktopBridge['pickLocalPath'];audit?:AuditEntry[];nowMs?:number;overviewExtra?:ReactNode;localBrowser?:LocalBrowser;controls?:ReactNode;deviceFacts?:{os:string|null;arch:string|null}}){
  const [workspaceSection,setWorkspaceSection]=useState<WorkspaceSection>(api.workspace?'overview':'tasks');
  const section=workspaceSection;
  const setSection=setWorkspaceSection;
  const [receipts,setReceipts]=useState<SharedCliTasks>({tasks:[],omitted:0});
  const [actions,setActions]=useState<Array<RemoteAction&{is_high_privilege:boolean}>>([]);
  const [action,setAction]=useState('');
  const [request,setRequest]=useState<LocalActionDraft|null>(()=>{try{return loadActionDraft(session);}catch{return null;}});
  const [observation,setObservation]=useState<SharedCliObservation|null>(null);
  const currentObservation=useRef<SharedCliObservation|null>(null);
  const [logCatchup,setLogCatchup]=useState(false);
  const [logGap,setLogGap]=useState('');
  currentObservation.current=observation;
  const {id:taskId,mode:taskViewMode,select:setSelectedTask,back:backToTasks,retain:retainTask}=useTaskNavigation();
  const selectedTask=taskId??'';
  const [error,setError]=useState('');
  const [loading,setLoading]=useState(false);
  const [receiptLoaded,setReceiptLoaded]=useState(false);
  const [history,setHistory]=useState<SharedHistoryView>({events:[],receipts:[]});
  const [historyError,setHistoryError]=useState('');
  const [historyLoaded,setHistoryLoaded]=useState(false);
  const workspaceBridge=useMemo(()=>{const bound=sharedWorkspaceBridge(api,session.session_id,pickLocalPath);return localBrowser?{...bound,localBrowser}:bound;},[api,session.session_id,pickLocalPath,localBrowser]);
  const remoteSession=mapSharedSession(session,transportAvailable);
  const facts:OverviewFacts={
    transport:session.transport_mode==='wss'?'WSS 实时中继':session.transport_mode==='https'?'HTTPS 轮询':undefined,
    route:session.direct_file_kind&&session.direct_file_lane_available!==false?fileLaneLabel(session.direct_file_kind)+' 文件通道':undefined,
    routeDetail:session.direct_file_negotiation?'初始择路 '+session.direct_file_negotiation.elapsed_ms+' ms':undefined,
    platform:deviceFacts?[deviceFacts.os,deviceFacts.arch].filter(Boolean).join(' · '):undefined,
    platformId:deviceFacts?.os,
    fingerprint:session.target_fingerprint,
  };
  const available=operational(remoteSession,transportAvailable);
  const allowed=(op:SessionOperation)=>operationAllowed(remoteSession,op,available);
  const allowTaskList=allowed('task.list'),allowObservation=allowed('task.observe');
  const {rows:transfers,refresh:refreshTransfers}=useTransferObservations({sessionId:session.session_id,enabled:available&&!!api.workspace&&(section==='transfers'||section==='overview'),read:workspaceBridge.remoteTransferList,sharedApi:api,recoveryEnabled:section==='transfers'});
  const currentAuthority=useRef(remoteSession);currentAuthority.current=remoteSession;

  const inFlight=useRef(false);
  const backgroundRead=useRef(false);
  const cancelInFlight=useRef(false);
  const observationEpoch=useRef(0);
  const [cancelPending,setCancelPending]=useState(false);
  const alive=useRef(true);
  // This coordinator belongs to the exact device, session and availability epoch.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const reads=useMemo(()=>new ReadLifecycle(),[api,session.session_id,session.target_device_id,available]);
  useEffect(()=>()=>reads.invalidate(),[reads]);
  useEffect(()=>{if(!allowTaskList)reads.invalidate('tasks');},[reads,allowTaskList]);
  const refresh=useCallback(async(batch?:SharedChangeBatch)=>{
    const wants=(kind:'tasks'|'history')=>!batch||batch.reset||batch.scopes.some(scope=>scope.kind===kind&&(scope.session_id===null||scope.session_id===session.session_id||kind==='history'));
    const jobs:Promise<void>[]=[];
    if(!available)return;
    if(wants('tasks')&&allowTaskList){
      jobs.push(reads.read('tasks',()=>api.tasks(session.session_id),list=>{setReceipts(list);setReceiptLoaded(true);retainTask(id=>list.tasks.some(t=>t.task_id===id));},e=>setError(String(e))));
    }
    if(wants('history')&&api.history){
      const history=api.history.bind(api);
      jobs.push(reads.read('history',()=>history(session.target_device_id,null),value=>{setHistory(value);setHistoryError('');setHistoryLoaded(true);},e=>setHistoryError(String(e))));
    }
    await Promise.all(jobs);
  },[api,session.session_id,session.target_device_id,retainTask,reads,available,allowTaskList]);
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;};},[available,refresh]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='history'||(scope.kind==='tasks'&&(scope.session_id===null||scope.session_id===session.session_id))),2000,available);
  const perform=async(effect:()=>Promise<void>)=>{
    if(!available||inFlight.current||cancelInFlight.current)return;
    inFlight.current=true;setLoading(true);setError('');
    try{await effect();}catch(e){if(alive.current)setError(String(e));}finally{inFlight.current=false;if(alive.current)setLoading(false);}
  };
  const [actionsLoaded,setActionsLoaded]=useState(false);
  const loadActions=()=>perform(async()=>{if(!allowed('task.actions'))return;const result=await api.actions(session.session_id);if(alive.current){setActions(result);setAction(result[0]?.name??'');setActionsLoaded(true);}});
  const run=(retry?:LocalActionDraft)=>perform(async()=>{
    if(!allowed('task.submit'))return;
    const stored=loadActionDraft(session);
    if(stored&&retry&&stored.id!==retry.id)throw Error('先核实本机原未确认请求。');
    const pending=(history.pending_actions??[]).find(row=>row.session_id===session.session_id&&row.device_id===session.target_device_id&&row.action_name===action&&!row.confirmed_task_id&&!row.rejected_code);
    if(!retry&&!request&&!stored&&api.history&&(!historyLoaded||historyError))throw Error('本机操作回执读取未确认，禁止生成新请求。');
    if(!retry&&!request&&!stored&&pending)throw Error('相同动作有未确认记录，请先核实或重试原请求。');
    const selected=retry??request??stored??{id:crypto.randomUUID(),action};
    if(!selected.action)return;
    persistActionDraft(session,selected);
    setRequest(selected);
    let receipt:Awaited<ReturnType<SharedCliApi['run']>>;
    try{receipt=await api.run(session.session_id,selected.id,selected.action);}
    catch(error){
      // An error response may already be an authenticated daemon rejection;
      // reconcile receipts immediately instead of relying on timer polling.
      await refresh();
      throw error;
    }
    clearActionDraft(session,selected.id);
    if(alive.current){setRequest(null);setSelectedTask(receipt.task_id);setObservation(null);await refresh();}
  });
  const observe=(taskId:string)=>perform(async()=>{
    if(!allowed('task.observe'))return;
    const epoch=++observationEpoch.current;
    setSelectedTask(taskId);setObservation(null);setLogGap('');setLogCatchup(false);
    const result=checkedObservation(await api.observe(session.session_id,taskId),taskId);
    if(alive.current&&epoch===observationEpoch.current){setObservation(result);await refresh();}
  });
  const scope=(rows:SharedCliTask[]):ScopedTask[]=>rows.map(t=>({taskId:t.task_id,sessionId:t.session_id,requestId:t.request_id,originalSessionId:t.original_session_id,readOnly:t.history_read_only,state:t.state,actionName:t.action_name,observedAt:t.last_observed_ms>0?new Date(t.last_observed_ms).toISOString():null}));
  const availableRef=useRef(available);
  useEffect(()=>{availableRef.current=available},[available]);
  const openLinkedTask=async(reference:TaskReference)=>{
    if(!operationAllowed(currentAuthority.current,'task.observe',availableRef.current)||!alive.current||inFlight.current||cancelInFlight.current)throw Error('会话暂不可用，请等待其他控制请求结束');
    inFlight.current=true;setLoading(true);
    const assertActive=()=>{if(!alive.current||!availableRef.current)throw Error('当前会话已停止或切换')};
    try{
      const task=await authorizeLinkedTask({sessionId:session.session_id,tasks:scope(receipts.tasks),open:openLinkedTask},reference,async ref=>{
        assertActive();if(!operationAllowed(currentAuthority.current,'task.history',availableRef.current))throw Error('当前会话不能申请历史任务授权');return ref.requestId?workspaceBridge.remoteRequestTaskHistoryByRequest(ref.requestId):workspaceBridge.remoteRequestTaskHistory(ref.taskId);
      },async()=>{
        assertActive();if(!operationAllowed(currentAuthority.current,'task.list',availableRef.current))throw Error('当前会话不能查询任务');const list=await api.tasks(session.session_id);assertActive();setReceipts(list);setReceiptLoaded(true);return scope(list.tasks)
      });
      assertActive();if(!operationAllowed(currentAuthority.current,'task.observe',availableRef.current))throw Error('当前会话不能观察任务');const epoch=++observationEpoch.current;
      const result=await api.observe(session.session_id,task.taskId);assertActive();
      if(result.status.task_id!==task.taskId||reference.requestId&&result.status.evidence&&reference.requestId!==result.status.evidence.request_id)throw Error('返回的任务凭证和关联请求不一致');
      if(epoch===observationEpoch.current){setSection('tasks');setSelectedTask(task.taskId);setLogGap('');setLogCatchup(false);setObservation(result);}
      await refresh();
    }finally{inFlight.current=false;if(alive.current)setLoading(false)}
  };
  const links:TaskLinks={sessionId:session.session_id,tasks:scope(receipts.tasks),open:openLinkedTask};
  const cancel=async()=>{
    if(!allowed('task.cancel')||!selectedTask||cancelInFlight.current)return;
    cancelInFlight.current=true;
    ++observationEpoch.current;
    setCancelPending(true);
    setError('');
    const taskId=selectedTask;
    try{
      const result=await api.cancel(session.session_id,taskId);
      if(result.task_id!==taskId)throw Error('返回的取消回执不属于所选任务。');
      if(alive.current){
        setObservation(previous=>previous?{...previous,status:result}:{status:result,logs:{offset:0,next_offset:0,data:'',truncated:false},latest_confirmed:false});
        await refresh();
      }
    }catch(e){if(alive.current)setError('取消结果待核实：'+String(e));}
    finally{cancelInFlight.current=false;if(alive.current)setCancelPending(false);}
  };
  const knownRequest=request?(history.pending_actions??[]).find(row=>row.session_id===session.session_id&&row.device_id===session.target_device_id&&row.request_id===request.id):undefined;
  const selected=receipts.tasks.find(task=>task.task_id===selectedTask);
  const liveTask=selected&&(['pending','accepted','running','awaiting_approval','cancelling'].includes(observation?.status.state??selected.state)||!!api.observePage&&!!observation&&observation.logs.total_output_bytes!=null&&!observation.latest_confirmed);
  const queueBusy=!!session.rpc_queue?.active||!!session.rpc_queue?.waiting||!!session.rpc_queue?.bulk_active;
  useEffect(()=>{
    if(!api.workspace||section!=='tasks'||!allowObservation||!selectedTask||!liveTask||queueBusy)return;
    let closed=false,ticking=false,wakePending=false;let timer:number|undefined;
    const schedule=(delay:number)=>{
      window.clearTimeout(timer);
      if(!closed&&isWindowVisible())timer=window.setTimeout(()=>void tick(),delay);
    };
    const tick=async()=>{
      if(closed||!isWindowVisible())return;
      if(ticking){wakePending=true;return;}
      ticking=true;
      if(!inFlight.current&&!backgroundRead.current&&!cancelInFlight.current){
        backgroundRead.current=true;const epoch=++observationEpoch.current;
        try{
          let current=currentObservation.current;
          let budget=8;
          do{
            if(closed||!isWindowVisible()||!alive.current||epoch!==observationEpoch.current||cancelInFlight.current||inFlight.current)break;
            const previous=current?.status.task_id===selectedTask?current:null;
            const fetched:SharedCliObservation=api.observePage&&previous
              ?await api.observePage(session.session_id,selectedTask,previous.logs.next_offset,4096)
              :await api.observe(session.session_id,selectedTask);
            if(closed||!alive.current||epoch!==observationEpoch.current)break;
            checkedObservation(fetched,selectedTask);
            if(api.observePage&&previous&&fetched.logs.offset!==previous.logs.next_offset)setLogGap('日志游标不连续，当前只显示已核实的片段。');
            const next:SharedCliObservation=api.observePage&&previous?{...fetched,logs:appendLogWindow(previous.logs,fetched.logs)}:fetched;
            current=next;currentObservation.current=next;setObservation(next);
            setLogCatchup(next.logs.total_output_bytes!=null&&!next.latest_confirmed&&(!previous||fetched.logs.next_offset>previous.logs.next_offset));
            if(!api.observePage||!previous||fetched.logs.next_offset<=previous.logs.next_offset||next.latest_confirmed)break;
          }while(--budget>0);
          if(!closed&&isWindowVisible()&&alive.current&&epoch===observationEpoch.current&&!api.watchChanges)await refresh();
        }
        catch(e){if(!closed&&alive.current&&epoch===observationEpoch.current)setError('日志观察未确认：'+String(e));}
        finally{backgroundRead.current=false;}
      }
      ticking=false;
      const delay=wakePending?0:1500;wakePending=false;
      schedule(delay);
    };
    const unsubscribe=subscribeWindowActivity(activity=>{
      if(activity==='hidden'){window.clearTimeout(timer);wakePending=false;}
      else if(activity==='foreground'){
        if(ticking)wakePending=true;
        else schedule(0);
      }
    });
    schedule(1500);
    return()=>{closed=true;unsubscribe();window.clearTimeout(timer);};
  },[api,session.session_id,section,allowObservation,selectedTask,liveTask,queueBusy,refresh]);
  useDeadlineClock([session.expires_at]);
  return <div className="shared-session-body">
    {api.workspace&&section!=='tasks'&&<div className="workspace-header-group"><WorkspaceOverview session={remoteSession} nowMs={nowMs} actions={controls} facts={facts} hasTabs/><WorkspaceTabs capabilities={session.granted_capabilities} section={section} onSelect={setSection} onIntent={preloadWorkspaceSection} historyAvailable={!!api.history||!!api.devices} endContent={<WorkspaceDuration session={remoteSession} nowMs={nowMs}/>}/></div>}
    <div className="workspace-scroll-region" data-fixed-header={!!api.workspace&&section!=='tasks'} data-section={section} role="region" aria-label="当前工作区内容" tabIndex={api.workspace&&section!=='tasks'?0:undefined}>
    {api.workspace&&section==='overview'&&<WorkspaceDashboard session={remoteSession} facts={facts} transfers={transfers} tasks={receipts.tasks.map(t=>({id:t.task_id,name:t.action_name,state:t.state}))} events={workspaceEvents(session.session_id,history.receipts,audit,history.pending_actions??[])} onNavigate={setSection} available={available} nowMs={nowMs}/>}

    {overviewExtra&&<div hidden={section!=='environment'}>{overviewExtra}</div>}
    {section==='history'&&api.history&&api.workspace&&<section aria-label="跨会话交接" className="remote-environment-tools space-y-2">
      <h3 className="font-semibold text-sm">跨会话交接</h3>
      <p className="text-xs">仅展示同一设备的历史本机回执；原会话授权不再有效。恢复任务只读，文件和变更需重新申请授权。</p>
      {!historyLoaded?<p className="text-xs">等待实际历史记录…</p>:<ul className="space-y-2">{history.receipts.filter(row=>row.device_id===session.target_device_id&&row.session_id!==session.session_id&&row.payload.kind!=='session').sort((a,b)=>b.seq-a.seq).slice(0,20).map(row=><li key={row.seq} className="flex flex-wrap items-center justify-between gap-2 text-xs border-t pt-2"><span>{historyTitle(row)} · {historyStatus(row)}</span>
      {row.payload.kind==='task'&&session.granted_capabilities.includes('diagnostics')&&<Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.history')} onClick={()=>void perform(async()=>{if(!allowed('task.history'))return;if(row.payload.kind!=='task')return;const id=await workspaceBridge.remoteRequestTaskHistory(row.payload.task_id);setSelectedTask(id);setObservation(null);setSection('tasks');await refresh();})}>重新申请只读授权</Button>}
      </li>)}</ul>}
      {(history.pending_actions??[]).filter(row=>row.device_id===session.target_device_id&&row.session_id!==session.session_id&&!row.confirmed_task_id&&!row.rejected_code).slice(0,20).map(row=><div key={row.request_id} className="flex flex-wrap items-center gap-2 text-xs"><span>{row.action_name} · 原请求结果待核实</span><Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.history')} onClick={()=>void perform(async()=>{if(!allowed('task.history'))return;const id=await workspaceBridge.remoteRequestTaskHistoryByRequest(row.request_id);setSelectedTask(id);setObservation(null);setSection('tasks');await refresh();})}>申请只读核实</Button></div>)}
      {session.granted_capabilities.includes('predefined_action')&&session.granted_capabilities.includes('diagnostics')&&<Button size="md" variant="secondary" disabled={!available} onClick={()=>setSection('automation')}>恢复自动化操作手册</Button>}
    </section>}
    {section==='history'&&api.devices&&api.bindDevice&&<BindCurrentDevice api={api} sessionId={session.session_id} deviceId={session.target_device_id} disabled={!available}/>}
    {(section==='history'||!api.workspace)&&<Disclosure className="shared-channel-details" label="授权及传输通道详情"><p>{session.granted_capabilities.map(cap=>CAPABILITY_LABELS[cap]).join('、')} · {session.transport_mode==='wss'?'WSS':'HTTPS 轮询'}{session.rpc_queue?.waiting?(' · '+session.rpc_queue.waiting+' 项排队'):''}{session.rpc_queue?.bulk_active?' · 文件传输中，取消优先':''}{session.rpc_queue?.control_waiting?(' · '+session.rpc_queue.control_waiting+' 项控制请求等待'):''}</p>{session.direct_file_negotiation&&<p>文件通道：{fileLaneLabel(session.direct_file_lane_available===false?null:session.direct_file_kind)} · 初始择路 {session.direct_file_negotiation.stages.map(fileLaneLabel).join(' → ')} · {session.direct_file_negotiation.elapsed_ms} ms{session.direct_file_negotiation.budget_exhausted?' · 候选尝试预算已用完':''}{session.direct_file_negotiation.initial_path&&session.direct_file_lane_available===false?' · 直连已失效，未确认的传输须核实':''}</p>}</Disclosure>}
    <div hidden={section!=='tasks'} className="shared-tasks"><TaskWorkbenchHeader peer={remoteSession.peerAlias} onReturn={api.workspace?()=>setSection('overview'):undefined} controls={<>{controls}{api.workspace&&<WorkspaceToolsMenu capabilities={session.granted_capabilities} section={section} onSelect={setSection} onIntent={preloadWorkspaceSection} historyAvailable={!!api.history||!!api.devices}/>}</>}/><div className="shared-actionbar" data-task-detail={!!selected&&taskViewMode==='detail'}><h3>任务</h3>
      <Button size="md" variant="secondary" disabled={loading||cancelPending||!allowed('task.actions')} onClick={()=>void loadActions()}>读取可用动作</Button>
      {actions.length>0&&<><Select aria-label="CLI 会话可用动作" className="min-w-0" value={action} onChange={e=>setAction(e.target.value)} disabled={loading||cancelPending||!allowed('task.submit')||!!request}>{actions.map(a=><option key={a.name} value={a.name}>{a.name}{a.is_high_privilege?'（需目标端确认）':''}</option>)}</Select><Button size="md" variant="primary" disabled={loading||cancelPending||!allowed('task.submit')||!action||!!request||!!api.history&&(!historyLoaded||!!historyError)} onClick={()=>void run()}>申请执行</Button></>}
      <Button variant="secondary" aria-label="刷新任务" tooltip="刷新任务" feedback="rotate" loading={loading} disabled={loading||cancelPending||!allowed('task.list')} onClick={()=>void refresh()}><RefreshCw size={16} aria-hidden="true" data-wii-feedback-icon="" /></Button>
      {actionsLoaded&&actions.length===0&&<span role="status">对方未提供可用动作。</span>}
    </div>
    {request&&<div className="shared-receipt-notice">
      {knownRequest?.rejected_code?<><p>请求 {request.action} 已被目标端明确拒绝。</p><Button size="sm" variant="secondary" disabled={loading||cancelPending} onClick={()=>{try{clearActionDraft(session,request.id);setRequest(null);setError('');}catch(e){setError(String(e));}}}>确认拒绝结果</Button></>:knownRequest?.confirmed_task_id?<><p>请求 {request.action} 已确认受理，可查看真实任务。</p><Button size="sm" variant="secondary" disabled={loading||cancelPending} onClick={()=>{try{clearActionDraft(session,request.id);setRequest(null);setSelectedTask(knownRequest.confirmed_task_id!);setObservation(null);setError('');}catch(e){setError(String(e));}}}>查看已受理任务</Button></>:<>
      <p>请求 {request.action} 尚未确认，保留原请求 ID 以防重复执行。</p>
      <Button size="md" variant="primary" disabled={loading||cancelPending||!allowed('task.submit')} onClick={()=>void run(request)}>重试同一请求</Button>
      {api.workspace&&<Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.history')} onClick={()=>void perform(async()=>{if(!allowed('task.history'))return;const id=await workspaceBridge.remoteRequestTaskHistoryByRequest(request.id);clearActionDraft(session,request.id);setRequest(null);setSelectedTask(id);setObservation(null);await refresh();})}>申请核实原请求</Button>}</>}
    </div>}
    {(history.pending_actions??[]).filter(row=>row.device_id===session.target_device_id&&!row.confirmed_task_id&&!row.rejected_code&&row.request_id!==request?.id).map(row=><div key={row.request_id} className="shared-receipt-notice">
      <p>{row.action_name} · 结果待核实{row.session_id!==session.session_id?' · 历史会话':''}</p>
      {row.session_id===session.session_id&&row.retry_without_args&&!request&&<Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.submit')} onClick={()=>void run({id:row.request_id,action:row.action_name})}>重试原请求</Button>}
      {api.workspace&&<Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.history')} onClick={()=>void perform(async()=>{if(!allowed('task.history'))return;const id=await workspaceBridge.remoteRequestTaskHistoryByRequest(row.request_id);setSelectedTask(id);setObservation(null);await refresh();})}>申请只读核实</Button>}
      <Disclosure label="原请求编号" keepMounted={false}>{row.request_id}</Disclosure>
    </div>)}
    {error&&<p role={feedbackRole(error)} className="text-xs break-all [&[role=alert]]:text-[var(--danger-ink)]">{error}</p>}
    <TaskWorkspaceSplit
      selectedKey={selected?.task_id??null}
      listAnchorKey={selectedTask||null} mode={taskViewMode} onBack={backToTasks}
      onSelect={id=>void observe(id)}
      list={({open,bind})=><div className="shared-receipts">
        <header><ListChecks aria-hidden="true" size={17}/><h4>本次任务回执</h4>{receiptLoaded&&<span>{receipts.tasks.length}</span>}</header>
        {!receiptLoaded?<p role="status">等待回执…</p>:receipts.tasks.length===0?<p>该会话暂无已确认任务回执。</p>:(
          <List.Root density="compact" dividers aria-label="本次任务回执">{receipts.tasks.map(t=><List.Item key={t.task_id} selected={selectedTask===t.task_id} aria-label={t.action_name}
              ref={(el:HTMLButtonElement|null)=>bind(t.task_id,el)} disabled={loading||cancelPending||!available} onClick={()=>open(t.task_id)}>
              <List.Content><List.Title>{t.action_name}</List.Title><List.Meta>{statusLabel(t.state)}{t.history_read_only?' · 历史只读':''}</List.Meta></List.Content>
          </List.Item>)}</List.Root>)}
    {api.history&&<Disclosure className="shared-history-picker" label="选择同一设备的历史任务">{history.receipts.filter(row=>row.device_id===session.target_device_id&&row.session_id!==session.session_id&&row.payload.kind==='task').slice(0,20).map(row=>row.payload.kind==='task'&&<div className="flex flex-wrap gap-2 items-center justify-between" key={row.seq}><span>{historyTitle(row)} · {historyStatus(row)}</span><Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.history')} onClick={()=>void perform(async()=>{if(!allowed('task.history'))return;if(row.payload.kind!=='task')return;const id=await workspaceBridge.remoteRequestTaskHistory(row.payload.task_id);setSelectedTask(id);setObservation(null);await refresh();})}>申请只读授权</Button></div>)}</Disclosure>}
    {receipts.omitted>0&&<p className="text-xs text-[var(--text-secondary)]">{receipts.omitted} 条旧回执已裁剪，不影响目标任务。</p>}
      </div>}
      detail={back=>selectedTask?<div className="task-detail shared-task-detail">
        <header className="task-detail-heading">
          {back}<div className="shared-task-id"><h4>{selected?.action_name??'已受理任务'}</h4>
            <span>{statusLabel(observation?.status.state??selected?.state??'unknown')}{selected?.history_read_only?' · 历史只读':''}</span></div>
          <div className="shared-task-commands">
            <Button size="sm" variant="secondary" disabled={loading||cancelPending||!allowed('task.observe')} onClick={()=>void observe(selectedTask)}>获取最新日志</Button>
            {selected&&!selected.history_read_only&&['running','pending','accepted','awaiting_approval'].includes(observation?.status.state??selected.state)&&<Button size="sm" variant="danger" disabled={cancelPending||!allowed('task.cancel')} onClick={()=>void cancel()}>{cancelPending?'取消待确认…':'取消任务'}</Button>}
          </div>
        </header>
        {cancelPending&&<p role="status">取消已提交，等待目标端确认。</p>}
        <div className="shared-proof-note"><FileClock size={15} aria-hidden="true"/>
          {observation?.status.evidence?'已收到执行凭证':'执行凭证未确认'}
          {observation?.status.exit_code!=null&&<span>退出码 {observation.status.exit_code}</span>}
        </div>
        <TaskDetailTabs key={selectedTask}
          logs={observation?<><p className="shared-window-status">{observation.latest_confirmed?'最新日志窗口':'当前日志片段，尚未确认已到末尾'}</p>
          <LazyTaskLogReader key={session.session_id+':'+selectedTask} page={observation.logs} label="共享任务日志" enabled={allowed('task.observe')}
        catchup={logCatchup&&!observation.latest_confirmed} notice={logGap} remoteTruncated={observation.logs.truncated}
        readEarlier={api.observePage?async before=>{const start=Math.max(0,before-4096);return checkedObservation(await api.observePage!(session.session_id,selectedTask,start,before-start),selectedTask).logs;}:undefined}
        searchAll={api.searchLogs?request=>api.searchLogs!(session.session_id,selectedTask,request):undefined}
        readNext={api.observePage?async after=>checkedObservation(await api.observePage!(session.session_id,selectedTask,after,4096),selectedTask).logs:undefined}
          jumpLatest={()=>void observe(selectedTask)}/></>:<p role="status">{loading?'正在读取目标端日志…':'尚未取得日志，可重新获取。'}</p>}
          evidence={<TaskEvidence evidence={observation?.status.evidence}/>}
          info={<Description className="shared-receipt-facts" items={[
            {key:'task',label:'任务编号',value:selectedTask},
            {key:'request',label:'请求编号',value:selected?.request_id??'待核实'},
            {key:'device',label:'目标设备',value:session.target_device_id},
            {key:'session',label:'会话编号',value:session.session_id},
            ...(selected?.original_session_id?[{key:'original',label:'原会话编号',value:selected.original_session_id}]:[]),
            {key:'observed',label:'最近观察',value:selected&&selected.last_observed_ms>0?new Date(selected.last_observed_ms).toLocaleString():'尚未确认'}
          ]}/>}
        />
      </div>:null}
    />
    </div>
    {historyError&&<p role={feedbackRole(historyError)} className="text-xs break-all text-[var(--text-secondary)]">本机历史读取未确认，保留上次已知回执：{historyError}</p>}
    {section==='history'&&<LazyActivityTimeline key={session.session_id} records={history.events} pending={history.pending_actions} audit={audit.filter(e=>e.scope?.session_id===session.session_id)} sessionId={session.session_id}/>}
    {api.workspace&&<fieldset disabled={!available} hidden={section==='overview'} className="remote-workspace-content min-w-0"><RemoteWorkspace compactTaskDetail={!!selected&&taskViewMode==='detail'} onNavigate={setSection} taskLinks={links} knownChanges={history.receipts.filter(row=>row.payload.kind==='change')} remoteAvailable={available} bridge={workspaceBridge} session={remoteSession} transfers={transfers} onTransferRefresh={refreshTransfers} section={section} onTask={()=>{setSection('tasks');void refresh();}} showActions={false}/></fieldset>}
    </div>
  </div>
}
// Stable stop fence: moving this key would lose the pending-stop safety state.
const STOP_FENCE_KEY='agentlink.shared-stop-pending.v1';
function readStopFences():string[]{
  try {const value:unknown=JSON.parse(localStorage.getItem(STOP_FENCE_KEY)??'[]');return Array.isArray(value)?value.filter((id):id is string=>typeof id==='string'):[];}
  catch{return [];}
}
function saveStopFences(ids:string[]){
  try{localStorage.setItem(STOP_FENCE_KEY,JSON.stringify(ids));}catch{/* in-memory fence remains enforced */}
}
interface SharedWorkspaceProps {api:SharedCliApi;audit?:AuditEntry[];remoteAllowed?:boolean;pickLocalPath?:DesktopBridge['pickLocalPath'];localBrowser?:LocalBrowser;controls?:ReactNode;}

export function useSharedSessionModel(api:SharedCliApi|undefined,preferredSessionId?:string|null,enabled=true) {
  const [sessions,setSessions]=useState<SharedCliSession[]>([]);
  const [ended,setEnded]=useState<SessionEnd[]>([]);
  const [selected,setSelected]=useState('');
  const [deviceLabels,setDeviceLabels]=useState<Record<string,string>>({});
  const [deviceFacts,setDeviceFacts]=useState<Record<string,{os:string|null;arch:string|null}>>({});
  const autoSelectOnce=useRef(true);
  const preferredRef=useRef(preferredSessionId);
  preferredRef.current=preferredSessionId;
  const [available,setAvailable]=useState(false);
  const [error,setError]=useState('');
  const [stopPending,setStopPending]=useState(false);
  const stopInFlight=useRef(false);
  const [stopFences,setStopFences]=useState(readStopFences);
  const stopWaiting=useRef(stopFences);
  const [stopNotice,setStopNotice]=useState<{kind:'confirmed'|'unconfirmed';ids:string[];message:string;remoteAcknowledged?:boolean}|null>(null);
  const stopAcks=useRef(new Map<string,boolean>());
  // A replacement API or disabled subscription is a different read scope.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const reads=useMemo(()=>new ReadLifecycle(),[api,enabled]);
  useEffect(()=>()=>reads.invalidate(),[reads]);
  const refresh=useCallback(async()=>{
    if(!api||!enabled)return;
    await reads.read('sessions',()=>api.sessions(),result=>{
      setAvailable(true);setError('');setSessions(result.sessions);
      const receipts=Array.isArray(result.ended)?result.ended.map(parseSessionEnd).filter((r):r is SessionEnd=>!!r).slice(-64):[];
      setEnded(previous=>JSON.stringify(previous)===JSON.stringify(receipts)?previous:receipts);
      const remaining=stopWaiting.current.filter(id=>result.sessions.some(row=>row.session_id===id));
      const ended=stopWaiting.current.filter(id=>!remaining.includes(id));
      if(ended.length){
        stopWaiting.current=remaining;saveStopFences(remaining);setStopFences(remaining);
        const acknowledged=ended.every(id=>stopAcks.current.get(id)===true);
        for(const id of ended)stopAcks.current.delete(id);
        // A completed stop belongs to the ended session(s), never to a new
        // active one; a still-live unconfirmed fence keeps its own warning.
        if(result.sessions.length===0)setStopNotice({kind:'confirmed',ids:ended,message:'已断开连接',remoteAcknowledged:acknowledged});
        else setStopNotice(old=>old?.kind==='unconfirmed'&&old.ids.some(id=>remaining.includes(id))?old:null);
      }else if(result.sessions.length>0){setStopNotice(old=>old?.kind==='confirmed'?null:old);}
      const initial=autoSelectOnce.current;
      if(result.sessions.length||preferredRef.current)autoSelectOnce.current=false;
      setSelected(old=>{
        if(result.sessions.some(row=>row.session_id===old))return old;
        if(preferredRef.current)return result.sessions.some(row=>row.session_id===preferredRef.current)?preferredRef.current:'';
        return !old&&initial&&api.workspace&&result.sessions.length===1?result.sessions[0]?.session_id??'':'';
      });
    },e=>{setAvailable(false);setError(String(e));});
  },[api,enabled,reads]);
  useEffect(()=>{if(!enabled)setAvailable(false);},[enabled]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='sessions'||scope.kind==='tasks'||scope.kind==='transfers'||scope.kind==='history'),3000,enabled);
  useEffect(()=>{if(preferredSessionId){setSelected(preferredSessionId);void refresh();}},[preferredSessionId,refresh]);
  const refreshLabels=useCallback(async()=>{
    if(!api?.devices)return;
    const devices=api.devices.bind(api);
    await reads.read('devices',()=>devices(),result=>{
      setDeviceLabels(Object.fromEntries(result.devices.flatMap(row=>{const label=row.label||row.remote_alias;return label?[[row.device_id,label]]:[];})));
      setDeviceFacts(Object.fromEntries(result.devices.filter(row=>row.bound).map(row=>[row.device_id,{os:row.os,arch:row.arch}])));
    },()=>setDeviceFacts({}));
  },[api,reads]);
  useSharedRefresh(api,refreshLabels,batch=>batch.scopes.some(scope=>scope.kind==='devices'),3000,enabled&&sessions.length>0&&!!api?.devices);

  const stop=async(exactId?:string)=>{
    const id=exactId??(selected||stopWaiting.current[0]);
    if(!api||!id||stopInFlight.current)return;
    stopInFlight.current=true;
    if(!stopWaiting.current.includes(id)){stopWaiting.current=[...stopWaiting.current,id];saveStopFences(stopWaiting.current);setStopFences(stopWaiting.current);}
    setStopPending(true);setStopNotice(null);
    try{
      const receipt=await api.stop(id);
      if(!receipt.local_stopped)throw new Error('本机停止未确认');
      stopAcks.current.set(id,receipt.remote_acknowledged);
      await refresh();
      // An invalidation snapshot can reconcile the fence before the RPC
      // receipt arrives. Only update the exact already-confirmed stop.
      if(receipt.remote_acknowledged)setStopNotice(old=>old?.kind==='confirmed'&&old.ids.length===1&&old.ids[0]===id?{...old,remoteAcknowledged:true}:old);
    }catch(e){if(stopWaiting.current.includes(id))setStopNotice({kind:'unconfirmed',ids:[id],message:'无法确认共享会话已停止：'+String(e)});}
    finally{if(!stopWaiting.current.includes(id))stopAcks.current.delete(id);stopInFlight.current=false;setStopPending(false);}
  };
  const current=sessions.find(row=>row.session_id===selected);
  const notice=stopNotice?.message??'';
  const dismissConfirmedNotice=useCallback(()=>setStopNotice(old=>old?.kind==='confirmed'?null:old),[]);
  return {sessions,ended,selected,setSelected,current,available,error,stopPending,stopFences,notice,noticeKind:stopNotice?.kind,stopRemoteAcknowledged:stopNotice?.remoteAcknowledged,dismissConfirmedNotice,refresh,stop,deviceLabels,deviceFacts};
}
export type SharedSessionModel=ReturnType<typeof useSharedSessionModel>;


/** Mounted inside App's single assistance workspace. Connection initiation and
 * stop/notice controls belong to App; they are not repeated in this view. */
export function SharedWorkspaceView({api,model,remoteAllowed=true,pickLocalPath,audit,nowMs,localBrowser,controls}:SharedWorkspaceProps&{model:SharedSessionModel;nowMs?:number}){
  const {sessions,selected,setSelected,current,available,error,stopPending,stopFences,refresh,deviceLabels,deviceFacts}=model;
  const diagnosticSessions=eligibleDiagnosticSessions(sessions.filter(s=>!stopFences.includes(s.session_id)),available&&remoteAllowed&&!stopPending);
  const canCompare=!!api.workspace&&!!current&&diagnosticSessions.some(s=>s.session_id===current.session_id)&&diagnosticSessions.some(s=>s.target_device_id!==current.target_device_id);

  return <section aria-label="当前协助工作台" className="shared-workbench">
    {(!current||!available)&&<div className="shared-workbench-heading"><h2><Terminal size={18} aria-hidden="true"/>当前协助工作台</h2><Button size="sm" variant="ghost" feedback="rotate" onClick={()=>void refresh()}><RefreshCw size={16} aria-hidden="true" data-wii-feedback-icon=""/>刷新</Button></div>}
    {!available&&<p className="text-xs text-[var(--text-secondary)] break-all">{error?'无法确认协助状态：'+error:'正在读取协助状态…'}</p>}
    {!remoteAllowed&&<p role="status" className="text-sm">离线策略：禁止桌面端远程操作，仍可停止共享会话。</p>}
    {available&&sessions.length===0&&<p className="text-sm text-[var(--text-secondary)]">暂无活跃协助。</p>}
    {sessions.length>0&&(!current||sessions.length>1)&&<List.Root density="compact" dividers aria-label="可用协助会话">{sessions.map(row=>{
      const name=deviceLabels[row.target_device_id]??row.target_alias??("远程设备 · "+row.target_fingerprint.slice(0,12));
      const active=selected===row.session_id;
      return <List.Item key={row.session_id} selected={active} aria-label={'查看会话 '+name} disabled={!available||stopPending} onClick={()=>setSelected(row.session_id)}>
        <List.Leading><DeviceAvatar platform={row.target_os??deviceFacts[row.target_device_id]?.os} sizePx={34}/></List.Leading><List.Content><List.Title>{name}</List.Title><List.Meta>{row.granted_capabilities.length} 项授权 · {row.transport_mode==='wss'?'WSS':'轮询'}</List.Meta></List.Content>
        {active&&<List.Trailing>已选中</List.Trailing>}
      </List.Item>
    })}</List.Root>}
    {current&&<SessionDetail key={current.session_id} overviewExtra={canCompare?<LazyMultiDeviceCompare api={api} sessions={diagnosticSessions} referenceSessionId={current.session_id} deviceLabels={deviceLabels}/>:undefined} api={api} session={current} nowMs={nowMs} controls={controls} deviceFacts={deviceFacts[current.target_device_id]} localBrowser={localBrowser} audit={audit} pickLocalPath={pickLocalPath} available={available&&!stopPending&&!stopFences.includes(current.session_id)&&remoteAllowed}/>}
  </section>
}
