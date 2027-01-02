import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {Card,Radio,SettingsGroup,SettingsRow} from '@weimin96/wiui';
import {operational,operationAllowed,type SessionOperation} from '../../lib/sessionReadiness';
import type {TaskLinks} from '../tasks/LinkedTask';
import { useEffect, useRef, useState } from 'react';
import {ChangeReviewDetails} from './ChangeWorkflow';
import {NetworkSessionContext,networkKey,useNetworkSession} from './networkSession';
import {NetworkApprovalDetails,readNetworkApproval} from './NetworkApprovalDetails';
import {OperationFacts} from './OperationFacts';
import {ComputerFrameView,computerVisualReview} from './ComputerFrameView';
import { Button,Input,Select} from '../../components/ui';
import {LocalPathField} from '../../components/LocalPathField';
import {OperationNotice} from '../../components/OperationNotice';
import {displayPath} from '../../lib/displayPath';
import { ApprovalDialog } from '../../components/ApprovalDialog';
import type { DesktopBridge, RemoteWorkspaceBridge } from '../../lib/bridge';
import {createLazyPage} from '../../components/LazyModule';
import {loadEnvironmentCompare,loadNetworkWorkspace,loadDualPaneTransfer,loadPluginToolsWorkspace,loadTerminalWorkspace,loadWorkflowWorkspace} from './workspaceLoaders';
import {useTransferObservations} from './useTransferObservations';
import type {WatchQueueRestart} from './DualPaneTransfer';
import {TransferList} from "../tasks/TransferList";
import type { ComputerFrame, ChangeStatus, ActiveSession, LocalResources, OperationApproval, RemoteAction, TransferItem, SharedHistoryRecord } from '../../lib/types';

const input = 'w-full filled-field';
const toolSection = 'remote-environment-tools space-y-3';
const LazyNetworkWorkspace=createLazyPage(()=>loadNetworkWorkspace().then(m=>({default:m.NetworkWorkspace})));
const LazyEnvironmentCompare=createLazyPage(()=>loadEnvironmentCompare().then(m=>({default:m.EnvironmentCompare})));
const LazyDualPaneTransfer=createLazyPage(()=>loadDualPaneTransfer().then(m=>({default:m.DualPaneTransfer})));
const LazyWorkflowWorkspace=createLazyPage(()=>loadWorkflowWorkspace().then(m=>({default:m.WorkflowWorkspace})));
const LazyBrowserToolsWorkspace=createLazyPage(()=>loadPluginToolsWorkspace().then(m=>({default:m.BrowserToolsWorkspace})));
const LazyComputerToolsWorkspace=createLazyPage(()=>loadPluginToolsWorkspace().then(m=>({default:m.ComputerToolsWorkspace})));
const LazyTerminalWorkspace=createLazyPage(()=>loadTerminalWorkspace().then(m=>({default:m.TerminalWorkspace})),<p role="status" className="remote-console-loading">正在加载终端…</p>);

export function ResourceSettings({resources,disabled,onSave,pickLocalPath}: {resources: LocalResources;disabled:boolean;onSave:(resources: Pick<LocalResources,'project_root'>)=>Promise<string|null|void>;pickLocalPath?:DesktopBridge['pickLocalPath']}) {
  const [draft,setDraft]=useState<string|null>(null);
  const [error,setError]=useState('');
  const [validation,setValidation]=useState('');
  const [saving,setSaving]=useState(false);
  const [receipt,setReceipt]=useState<{requested:string|null;canonical:string|null|void}|null>(null);
  const flight=useRef(false);
  const authority=resources.project_root??'';
  const root=draft??authority;
  const normalize=(value:string|null|void)=>displayPath(value??'').trim();
  const changed=normalize(root)!==normalize(authority);
  const confirmed=!!receipt&&normalize(receipt.canonical===undefined?receipt.requested:receipt.canonical)===normalize(authority);
  useEffect(()=>{if(confirmed)setDraft(null);},[confirmed]);
  const validPath=(value:string)=>!value||(/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(value)&&!/[\p{Cc}]/u.test(value));
  const save=async(value=root,picked=false)=>{
    if(disabled||saving||flight.current||normalize(value)===normalize(authority)||(!picked&&receipt))return;
    const requested=value.trim()||null;
    if(requested&&!validPath(requested)){setValidation('请输入本机文件夹的绝对路径。');return;}
    flight.current=true;setSaving(true);setDraft(value);setReceipt(null);setError('');setValidation('');
    try{
      const canonical=await onSave({project_root:requested});
      setReceipt({requested,canonical});
      if(canonical!==undefined)setDraft(canonical??'');
    }catch(e){setError(String(e));}
    finally{flight.current=false;setSaving(false);}
  };
  return <Card.Root variant="plain" padding="md" gap="sm" className="settings-section form-stack">
    <h2 className="font-semibold">工作目录</h2>
    <SettingsGroup density="compact" dividers={false}>
      <SettingsRow label="本机路径" controlWidth="min(68%, 580px)">
    <form className="w-full min-w-0" onSubmit={e=>{e.preventDefault();void save();}} onBlur={e=>{
      if(!(e.relatedTarget instanceof Node&&e.currentTarget.contains(e.relatedTarget)))void save();
    }} onKeyDown={e=>{
      if(e.target instanceof HTMLInputElement&&e.key==='Enter'&&!e.nativeEvent.isComposing&&e.keyCode!==229){e.preventDefault();void save();}
    }}>
      <LocalPathField compact hideLabel label="工作目录" value={root}
        onChange={value=>{setDraft(value);setReceipt(null);setError('');setValidation('');}}
        onPick={value=>void save(value,true)} disabled={disabled||saving} picker={pickLocalPath}
        placeholder="默认 ~/.agentlink/workspace" choices={[{kind:'directory',label:'选择文件夹'}]}/>
      {validation&&<p role="alert" className="text-sm text-[var(--danger-ink)]">{validation}</p>}
      {(saving||changed&&!confirmed)&&<p role="status" className="text-xs text-[var(--text-secondary)]">
        {saving?'保存中…':receipt?'等待配置确认':'尚未保存'}
      </p>}
    </form>
      </SettingsRow>
    </SettingsGroup>
    <OperationNotice source="work-directory-error" error={error} context="settings"/>
  </Card.Root>;
}

export function OperationDialog({operation,onDecision,onStop,stopping,blocked}: {operation: OperationApproval; onDecision: (confirm: boolean, readMode?:'pages'|'project') => Promise<void>; onStop?:()=>void; stopping?:boolean; blocked?:boolean}) {
  const [submitting,setSubmitting]=useState(false);
  const [mode,setMode]=useState<'once'|'pages'|'project'>('once');
  const [verifiedPreview,setVerifiedPreview]=useState<{key:string;frame:ComputerFrame}|null>(null);
  const visual=operation.kind==='computer'?computerVisualReview(operation.details):null;
  const previewKey=visual?.frame?operation.id+':'+visual.frame.frame_id:null;
  const exactPreviewVerified=!!previewKey&&verifiedPreview?.key===previewKey&&!!visual?.frame&&verifiedPreview.frame.data_base64===visual.frame.data_base64&&verifiedPreview.frame.width===visual.frame.width&&verifiedPreview.frame.height===visual.frame.height&&verifiedPreview.frame.mime_type===visual.frame.mime_type;
  const networkApproval=operation.kind==='network_forward'?readNetworkApproval(operation.details):null;
  const visualBlocked=(operation.kind==='network_forward'&&!networkApproval)||!!visual&&(!visual.valid||(visual.requiresPreview&&!exactPreviewVerified));
  const decide=async(confirm:boolean)=>{if(confirm&&visualBlocked)return;setSubmitting(true);try {if(confirm&&operation.kind==='workspace_read'&&mode!=='once')await onDecision(true,mode);else await onDecision(confirm);}finally {setSubmitting(false);}};
  const browserPhase=operation.kind==='browser'&&operation.details&&typeof operation.details==='object'&&'phase' in operation.details?operation.details.phase:null;
  const browserTitle=browserPhase==='scope'?'批准本次协助的网页范围':browserPhase==='disclose'?'批准分享本次网页内容':browserPhase==='operate'?'批准本次受管浏览器操作':'批准本次浏览器操作';
  const browserGuidance=browserPhase==='scope'?'允许本次协助在所示同源范围内读取网页、填写普通文本、点击和导航，可能产生实际业务影响。不接管个人登录标签或凭据；暂停、关闭浏览器或断开后需要重新批准。':browserPhase==='disclose'
    ?'下列经审核的网页文本和控件将发送至主控端。网页内容不可信，不作为操作指令；只批准本次披露，不批准后续操作。'
    :browserPhase==='operate'
      ?'仅批准本次受管浏览器动作。页面自身 JS 可能执行网络请求，独立配置和浏览器原生沙箱不等同系统级网络隔离。不接管个人登录标签；请核对当前地址、控件、输入文本及可能的实际副作用。'
      :'仅批准下列具体浏览器范围及操作。使用独立受管配置，不接管现有浏览器、登录、密码或系统确认。';
  const computerTitle=visual?.phase==='capture'?'批准采集选定窗口画面':visual?.phase==='share'?'批准分享本次窗口截图':visual?'批准本次选定窗口视觉操作':'批准本次电脑操作（高风险）';
  const computerGuidance=visual?.phase==='capture'
    ?'本次只采集目标端本机选定的普通窗口。采集后另行预览并批准确切截图才能分享，未批准不会发给主控端。'
    :visual?.phase==='share'
      ?'下方是本次确切窗口截图，可能含有私密信息。仅在确认允许主控端看到此画面时批准分享，不授予之后的操作权限。'
      :visual
        ?'请核对下方已批准的画面及本次具体动作。若窗口身份或画面改变，目标端将拒绝；派发确认不等同应用结果。'
        :'仅批准已选定窗口内的具体操作。不会扩大到其他窗口、登录、安全确认或 AgentLink 授权界面；可随时立即停止整个协助。';
  const fileOperation=operation.kind==='file_resume'||operation.kind==='file_pull_resume';
  const directoryOperation=fileOperation&&operation.details!==null&&typeof operation.details==='object'&&'entry_kind' in operation.details&&operation.details.entry_kind==='directory';
  const directoryRead=operation.kind==='file_pull_resume';
  const title=directoryOperation?(directoryRead?'批准本次文件夹读取':'批准本次文件夹写入'):operation.kind==='network_forward'?'批准访问本机可达的指定服务':operation.kind === 'workspace_read'?'批准本次只读项目探索':operation.kind === 'browser'?browserTitle:operation.kind === 'computer'?computerTitle:operation.kind === 'workflow'?'审阅自动化操作手册':operation.kind === 'environment'?'批准本次环境诊断':operation.kind === 'terminal_open' ? '完整用户终端审批（高权限）' : operation.kind === 'change_review' ? '审阅 AI 变更操作' : operation.kind === 'change_context' ? '批准读取已提交基线' : operation.kind === 'file_pull_resume' ? '批准可恢复文件读取' : operation.kind === 'file_resume' ? '批准可恢复文件写入' : operation.kind === 'task_history' ? '批准只读恢复历史任务' : operation.kind === 'task' ? '批准本次固定动作' : '批准本次文件写入';
  return <ApprovalDialog requestKey={operation.id} title={title} onDeny={()=>void decide(false)} onStop={onStop} submitting={submitting||blocked} stopping={stopping} stopUnconfirmed={blocked} footer={<div className="flex flex-wrap gap-2 justify-end">
    <Button size="md" data-default-deny disabled={submitting||stopping||blocked} variant="secondary" onClick={()=>void decide(false)}>拒绝</Button>
    <Button size="md" variant="primary" disabled={submitting||stopping||blocked||visualBlocked} onClick={()=>void decide(true)}>{browserPhase==='scope'?'批准网页范围':operation.kind!=='workspace_read'||mode==='once'?'仅批准本次':mode==='pages'?'批准连续翻页':'批准项目只读'}</Button>
  </div>}>
    {operation.kind==='workspace_read'&&<fieldset className="mb-3 flex flex-wrap gap-3" disabled={submitting||!!blocked||!!stopping}>
      <legend className="mb-2 font-medium">读取范围</legend>
      <Radio.Group name="read-mode" aria-label="读取范围" value={mode} orientation="horizontal" onValueChange={value=>{if(value==='once'||value==='pages'||value==='project')setMode(value);}}>
        {(['once','pages','project'] as const).map((value,i)=><Radio.Item key={value} value={value} label={['本次','本查询连续翻页','整个已选项目只读'][i]}/>)}
      </Radio.Group>
      {mode!=='once'&&<p>{mode==='project'?'同时允许浏览整个项目、查找、搜索和读取文件。':'仅允许同一查询按版本连续取下一页。'}最多 5 分钟、32 页，每页至多 24 KiB。暂停或断开后失效。</p>}
    </fieldset>}
    <p className="mb-3 text-sm">{directoryOperation?(directoryRead?'请核对源目录、传输流大小与来源摘要。仅允许本次读取普通文件及目录结构。':'请核对目标目录、传输流大小与内容摘要。本次不会覆盖已有同名目录。'):operation.kind==='network_forward'?'仅转发以下服务，停止协助即失效。':operation.kind==='workspace_read'?'脱敏结果将发送至主控端。禁止写入和执行命令。' :operation.kind==='browser'?browserGuidance:operation.kind==='computer'?computerGuidance:operation.kind==='workflow'?'批准内容明确的固定动作计划并不授予额外权限；每个动作仍由目标端逐次确认。':operation.kind==='environment'?'本次仅发送固定开发工具版本及授权项目的依赖锁摘要、配置与产物存在性，不提供源码、变量值或凭据。':operation.kind === 'terminal_open' ? '允许当前对端运行任意用户命令。起始目录不是沙箱，原始输出可能包含秘密且会发送到主控端；随时停止协助即可撤销。' : operation.kind === 'change_review' ? '请核对准确版本、内容与影响，仅批准当前操作。' : operation.kind === 'change_context' ? '以下选定提交内容将发往主控端，仅批准本次读取。' : operation.kind === 'file_pull_resume' ? '只批准本次具体文件、来源版本与起始偏移。对端可保留已下载数据；重新连接仍需本机批准。' : operation.kind === 'file_resume' ? '核对本次具体路径、原件和源摘要；异常断线或主动暂停可能保留临时数据；原编号 24 小时内可申请续传，重新连接仍需本机批准。撤销活动会话将尝试清理。' : operation.kind === 'task_history' ? '仅在当前会话允许读取指定任务状态及脱敏日志，不允许重新执行或取消。核对设备指纹及任务编号。' : '只对下面这一次请求生效。核对程序、参数、路径与摘要，拒绝不确定的操作。'}</p>
    {visual?.frame&&<ComputerFrameView key={previewKey} frame={visual.frame} point={visual.point}
      alt="待本机批准的窗口截图预览" onReady={ready=>setVerifiedPreview(ready&&previewKey&&visual.frame?{key:previewKey,frame:visual.frame}:null)}/>}
    {visual&&!visual.valid&&<p role="alert" className="text-sm text-[var(--text-secondary)]">截图、画面编号或动作范围无法核实。不能批准，仍可拒绝或停止协助。</p>}
    {visual?.valid&&visual.requiresPreview&&visualBlocked&&<p role="status" className="text-sm">正在核实确切预览像素，之后才能批准。</p>}
    {operation.kind==='network_forward'?<NetworkApprovalDetails approval={networkApproval}/>:operation.kind==='workflow'?<WorkflowApproval details={operation.details}/>:operation.kind==='environment'?<EnvironmentApproval details={operation.details}/>:operation.kind==='change_review'||operation.kind==='change_context'?<ChangeReviewDetails details={operation.details}/>:<OperationFacts details={visual?visual.details:operation.details}/>}
  </ApprovalDialog>;
}

export type WorkspaceSection='overview'|'tasks'|'terminal'|'transfers'|'history'|'automation'|'environment'|'browser'|'computer'|'network';
export function RemoteWorkspace({bridge,session,onTask,transfers,showActions=true,compactTaskDetail=false,section,remoteAvailable=true,knownChanges=[],taskLinks,onNavigate,onTransferRefresh}: {onTransferRefresh?:()=>void;onNavigate?:(section:WorkspaceSection)=>void;bridge: RemoteWorkspaceBridge; session: ActiveSession; onTask: () => void; transfers: TransferItem[]; showActions?:boolean;compactTaskDetail?:boolean;section:WorkspaceSection;remoteAvailable?:boolean;knownChanges?:SharedHistoryRecord[];taskLinks?:TaskLinks}) {
  // Only exact, confirmed receipt metadata from this session is eligible for
  // the still-available read-only engineering comparison. The target
  // independently revalidates candidate references.
  const confirmedChanges=Array.from(knownChanges.filter(row=>row.device_id===session.peerDeviceId&&row.session_id===session.sessionId&&row.payload.kind==='change').sort((a,b)=>b.seq-a.seq).reduce((rows,row)=>{
    if(row.payload.kind==='change'&&!rows.has(row.payload.status.change_id))rows.set(row.payload.status.change_id,row.payload.status);
    return rows;
  },new Map<string,ChangeStatus>()).values()).slice(0,32);
  const [historyId,setHistoryId] = useState('');
  const [historyKind,setHistoryKind] = useState<'task'|'request'>('task');
  const [lastRequest,setLastRequest] = useState<string|null>(null);
  const [actions,setActions] = useState<RemoteAction[]>([]);
  const [status,setStatus] = useState('');
  const [result,setResult] = useState<unknown>(null);
  type OperationKind='workspace'|'browser'|'computer';
  type OperationLease={sessionId:string;kind:OperationKind};
  const ownership=useRef<OperationLease|null>(null);
  const [activeLease,setActiveLease]=useState<OperationLease|null>(null);
  const pendingKind=activeLease?.sessionId===session.sessionId?activeLease.kind:null;
  const working=pendingKind!==null;
  const available=operational(session,remoteAvailable);
  const allowed=(op:SessionOperation)=>operationAllowed(session,op,remoteAvailable);
  const browserAvailable=allowed('browser.read')||allowed('browser.operate')||allowed('browser.close');
  const computerAvailable=allowed('computer.operate');
  function acquire(kind:OperationKind){
    if(!available||(kind==='browser'&&!browserAvailable)||(kind==='computer'&&!computerAvailable)||ownership.current?.sessionId===session.sessionId)return null;
    const lease={sessionId:session.sessionId,kind};
    ownership.current=lease;setActiveLease(lease);
    return ()=>{
      if(ownership.current===lease){ownership.current=null;setActiveLease(null);}
    };
  }
  const run = async (message: string, op: () => Promise<unknown>) => {
    const release=acquire('workspace');if(!release)return;
    setStatus(message); setResult(null);
    try {const next = await op();setResult(next);setStatus(next && typeof next==='object' && 'suspended' in next && next.suspended===true ? '断点已保留，文件尚未提交' : '请求已确认');}
    catch(e) {setStatus('请求未完成：' + String(e));}
    finally {release();}
  };
  const can = (cap: ActiveSession['capabilities'][number]) => session.capabilities.includes(cap);
  const visible=(which:WorkspaceSection)=>section===which;
  // Lazy sections mount on first visit and then stay mounted under `hidden`
  // (same pattern as SettingsGroups), preserving terminals, transfers and
  // pending tool receipts without loading unvisited sections on connect.
  const [visited,setVisited]=useState<{sessionId:string;sections:ReadonlySet<WorkspaceSection>}>(()=>({sessionId:session.sessionId,sections:new Set()}));
  useEffect(()=>{
    setVisited(previous=>{
      const sameSession=previous.sessionId===session.sessionId;
      if(sameSession&&previous.sections.has(section))return previous;
      const sections=new Set<WorkspaceSection>(sameSession?previous.sections:[]);
      sections.add(section);
      return {sessionId:session.sessionId,sections};
    });
  },[session.sessionId,section]);
  const mounted=(which:WorkspaceSection)=>visible(which)||(visited.sessionId===session.sessionId&&visited.sections.has(which));
  const transferView=section==='transfers';
  // Shared workspaces have one transfer observer in their parent (the
  // overview needs its facts too). Direct workspaces consume desktop snapshots.
  const transferObserver=useTransferObservations({sessionId:session.sessionId,enabled:transferView&&available&&!onTransferRefresh,read:bridge.remoteTransferList,snapshot:transfers});
  const refreshTransfers=onTransferRefresh??transferObserver.refresh;
  const queueTransfers=onTransferRefresh?transfers.filter(row=>row.sessionId===session.sessionId):transferObserver.rows;
  const watchQueueRestart=useRef<WatchQueueRestart|null>(null);
  const control=bridge.remoteTransferControl;
  const controlTransfer:typeof control=available&&control?async(action,id)=>{
    const row=(action==='continue'||action==='retry')&&queueTransfers.find(item=>item.id===id);
    const onReceipt=row?watchQueueRestart.current?.(row):undefined;
    const receipt=await control(action,id);
    onReceipt?.(receipt);
    return receipt;
  }:undefined;
  const afterTransfer=(receipt:Promise<unknown>)=>receipt.finally(refreshTransfers);
  const networkAvailable=available&&allowed('network.list');
  const networkPaused=!allowed('network.open');
  const networkSession=useNetworkSession(networkAvailable?networkKey(session.sessionId,session.peerDeviceId):null,networkPaused);
  const compactTools=section==='tasks'&&compactTaskDetail;
  return <div className="remote-workspace-body" data-section={section} data-task-tools={compactTools?'detail':undefined} data-has-feedback={!!status||result!==null}>
    {section==='network'&&(!networkAvailable||!networkSession)&&<p role="status" className="empty-state">{!available||can('network_forward')?'网络转发连接暂不可用。':session.readiness?'当前连接不支持网络转发申请，请检查两端版本及实时中继。':'本次会话未授权网络转发。'}</p>}
    {section==='terminal'&&!can('full_terminal')&&<p role="status" className="empty-state">本次会话未授权完整命令行。</p>}
    {transferView&&!can('file_read')&&!can('file_write')&&<p role="status" className="empty-state">本次会话未授权文件传输。</p>}
    {visible('network')&&networkAvailable&&networkSession&&<NetworkSessionContext.Provider value={networkSession}><LazyNetworkWorkspace key={session.sessionId} deviceId={session.peerDeviceId} sessionId={session.sessionId} bridge={bridge} disabled={!networkAvailable} paused={networkPaused} allowList={allowed('network.list')} allowStop={allowed('network.stop')} requestOnly={!can('network_forward')}/></NetworkSessionContext.Provider>}
    <section className={section==='tasks'?'remote-task-tools':toolSection} aria-label={section==='tasks'?'任务操作':undefined} hidden={!visible('environment')&&!visible('tasks')}>
      <h2 className="font-semibold">{visible('environment')?'设备环境':'任务操作'}</h2>
      <div className="flex gap-2 flex-wrap" hidden={!visible('environment')&&!visible('tasks')}>
        {visible('environment')&&can('diagnostics') && <Button variant="primary" size="md" disabled={working||!allowed('session.info')} onClick={() => void run('正在查询设备…', () => bridge.remoteInfo())}>查询设备环境</Button>}
        {showActions&&visible('tasks')&&can('predefined_action') && <Button size="sm" disabled={working||!allowed('task.actions')} variant="secondary" onClick={() => void run('正在读取动作…',async () => {setActions(await bridge.remoteActions()); return '动作清单已更新';})}>获取可用动作</Button>}
      </div>
      {can('diagnostics') && <Disclosure hidden={!visible('tasks')} label="高级：申请历史任务只读授权"><div className="flex gap-2 items-end flex-wrap"><div className="text-sm flex-1"><label className="form-field">历史查询类型<Select className={input} value={historyKind} onChange={e=>setHistoryKind(e.target.value === "request" ? "request" : "task")}><option value="task">任务 ID</option><option value="request">请求 ID（回执丢失）</option></Select></label><label className="form-field">原编号<Input className={input} value={historyId} onChange={e=>setHistoryId(e.target.value)} placeholder="输入原编号"/></label></div><Button size="md" variant="primary" disabled={working || !allowed('task.history')|| !historyId.trim()} onClick={()=>void run('等待目标端只读授权…',async()=>{const id=await (historyKind === "request" ? bridge.remoteRequestTaskHistoryByRequest(historyId.trim()) : bridge.remoteRequestTaskHistory(historyId.trim()));onTask();return id;})}>申请读取历史</Button></div></Disclosure>}
      {lastRequest && <Disclosure className="text-xs break-all" label="高级：最近请求编号">{lastRequest}。若回执丢失可申请只读恢复。</Disclosure>}
      {visible('tasks')&&actions.map(action => <div key={action.name} className="action-choice flex flex-wrap gap-2 items-center text-sm"><span>{action.name} · {action.description}</span><Button variant="primary" size="sm" disabled={working || !allowed('task.submit')|| !can(action.required_capability) || action.allow_extra_args} onClick={() => {const requestId=crypto.randomUUID();setLastRequest(requestId);void run('等待目标端批准…',async () => {const id=await bridge.remoteRunTask(action.name,requestId);onTask();return id;});}}>申请执行</Button></div>)}
    </section>
    {bridge.localBrowser?(mounted('transfers')&&<div hidden={!transferView}><LazyDualPaneTransfer watchQueueRestart={watchQueueRestart} key={session.sessionId} active={transferView} local={bridge.localBrowser} list={(p,c)=>bridge.remoteListFiles(p,c)} push={(l,r)=>afterTransfer(bridge.remotePushAuto!(l,r))} pull={(r,l)=>afterTransfer(bridge.remotePullAuto!(r,l))} read={allowed('file.list')} pullable={!!bridge.remotePullAuto&&allowed('file.pull')} pushable={!!bridge.remotePushAuto&&allowed('file.push')} pushDirectory={allowed('file.push_directory')&&bridge.remotePushDirectoryAuto?(folderId,localRelative,remote)=>afterTransfer(bridge.remotePushDirectoryAuto!(folderId,localRelative,remote)):undefined} pullDirectory={allowed('file.pull_directory')&&bridge.remotePullDirectoryAuto?(remote,folderId,localRelative)=>afterTransfer(bridge.remotePullDirectoryAuto!(remote,folderId,localRelative)):undefined} busy={working} acquire={()=>acquire('workspace')}/></div>):transferView&&<p role="status" className="empty-state">本机目录浏览不可用，请使用桌面客户端。</p>}
    {transferView&&(!bridge.remotePushAuto||!bridge.remotePullAuto)&&<p role="status">自动断点传输不可用，请更新客户端。</p>}
    {can('predefined_action')&&can('diagnostics')&&mounted('automation')&&<div hidden={!visible('automation')}><LazyWorkflowWorkspace targetDeviceId={session.peerDeviceId} taskLinks={taskLinks} sessionId={session.sessionId} key={session.sessionId} bridge={bridge} disabled={working||!allowed('task.submit')} observationDisabled={working||!available}/></div>}
    {can('diagnostics')&&<div hidden={!visible('environment')}><LazyEnvironmentCompare onOpenTasks={onNavigate?()=>onNavigate('tasks'):undefined} sessionId={session.sessionId} deviceId={session.peerDeviceId} taskLinks={taskLinks} changes={confirmedChanges} bridge={bridge} canProject={can('file_read')} disabled={working||!allowed('session.info')}/></div>}
    {pendingKind&&pendingKind!=='workspace'&&!visible(pendingKind)&&<p role="status" className="rounded-md border border-[var(--border-default)] bg-[var(--bg-subtle)] p-3 text-sm">{pendingKind==='browser'?'浏览器':'电脑'}操作仍在等待目标端处理，切换工作区不会重新发送请求。</p>}
    {can('browser')&&mounted('browser')&&<div hidden={!visible('browser')}><LazyBrowserToolsWorkspace key={session.sessionId+':browser'} bridge={bridge} disabled={!browserAvailable||(working&&pendingKind!=='browser')} readDisabled={!allowed('browser.read')} operateDisabled={!allowed('browser.operate')} closeDisabled={!allowed('browser.close')} acquire={()=>acquire('browser')}/></div>}
    {can('computer')&&mounted('computer')&&<div hidden={!visible('computer')}><LazyComputerToolsWorkspace key={session.sessionId+':computer'} bridge={bridge} disabled={!computerAvailable||(working&&pendingKind!=='computer')} acquire={()=>acquire('computer')}/></div>}
    {can('full_terminal')&&mounted('terminal')&&<div hidden={!visible('terminal')}><LazyTerminalWorkspace key={session.sessionId} sessionKey={JSON.stringify([session.sessionId,session.peerDeviceId])} visible={visible('terminal')} autoOpenAllowed={session.readiness?.target_admission!=='unknown'} bridge={bridge} disabled={working||!available} connected={allowed('terminal.read')} openDisabled={!allowed('terminal.open')} inputDisabled={!allowed('terminal.input')} closeDisabled={!allowed('terminal.close')}/></div>}
    {transferView && <TransferList key={session.sessionId} title="传输任务队列" transfers={queueTransfers} control={controlTransfer} onRefresh={refreshTransfers} canRestart={row=>allowed(row.entryKind==='directory'?(row.direction==='push'?'file.push_directory':'file.pull_directory'):(row.direction==='push'?'file.push':'file.pull'))}/>}
    {status && !transferView && <p role="status" className="text-sm break-words">{status}</p>}
    {!transferView&&result !== null && <div className="space-y-2 text-sm">{typeof result==='object'&&result!==null&&Object.entries(result).filter(([,v])=>typeof v==='string'||typeof v==='number'||typeof v==='boolean').slice(0,12).map(([key,value])=>{const labels:Record<string,string>={os:'系统',arch:'架构',hostname:'设备名称',version:'版本',device_id:'设备 ID',size_bytes:'文件大小（B）',relative_path:'项目路径',from:'远程文件',to:'本机路径',suspended:'保留断点'};return labels[key]?<p key={key} className="break-all"><span className="text-[var(--text-secondary)]">{labels[key]}：</span>{typeof value==='boolean'?(value?'是':'否'):String(value)}</p>:null;})}<Disclosure keepMounted={false} label="高级：完整响应"><pre className="text-xs bg-[var(--bg-subtle)] rounded p-3 whitespace-pre-wrap break-all max-h-64 overflow-auto">{JSON.stringify(result,null,2)}</pre></Disclosure></div>}
  </div>;
}

function EnvironmentApproval({details}:{details:unknown}){
  const value=details as {peer?:string;session?:string;request?:{probe_tools:boolean;include_project:boolean;loopback_ports?:number[]};local_project?:string|null;retain_baseline?:boolean};
  return <div className="space-y-2 text-sm">
    <p>对端：{value.peer??'未知'}</p>
    <p>固定开发工具版本：{value.request?.probe_tools?'已请求本次探测':'不执行版本命令'}</p>
    <p>目标项目摘要：{value.request?.include_project?'仅已配置项目内固定依赖锁文件摘要及配置/产物存在性':'不读取项目'}</p>
    {value.request?.include_project&&<p className="break-all">本机授权目录：{value.local_project??'未知'}</p>}
    <p>回环 TCP 端口：{value.request?.loopback_ports?.length?value.request.loopback_ports.join("、"):"不进行连接检查"}（仅本机，不发送应用数据）</p>
    <p className="text-xs text-[var(--text-secondary)]">{value.retain_baseline===true?'本次批准将允许对端把脱敏快照留存在其应用私有目录，并以不透明项目编号关联历史对比。不保存项目路径、文件原文或环境变量值。':'只批准本次查询，不允许保存为历史基线。'}</p>
    <p className="text-xs text-[var(--text-secondary)]">不会发送文件正文、环境变量值、凭据或未授权目录。TCP 可连接不代表服务健康。</p>
    <Disclosure label="高级：会话标识"><p className="break-all">{value.session??'未知'}</p></Disclosure>
  </div>;
}

function WorkflowApproval({details}:{details:unknown}){
  const value=details as {peer?:string;plan?:{title:string;steps:{request_id:string;action_name:string;wait_seconds:number}[]};review?:{steps:{request_id:string;action_name:string;runtime_timeout_seconds:number;required_capability:string}[];plan_sha256:string;session_id:string}};
  if(!value.plan||!Array.isArray(value.plan.steps)||!value.review||!Array.isArray(value.review.steps))return <p role="alert" className="text-sm">无法解析工作流审批内容，请拒绝本次请求。</p>;
  return <div className="space-y-2">
    <h3 className="font-medium break-words">{value.plan.title}</h3>
    <p className="text-xs">对端：{value.peer??'未知'}。执行时仅使用目标端已有固定参数。</p>
    <ol className="space-y-2">{value.plan.steps.map((step,index)=>{
      const review=value.review?.steps.find(r=>r.request_id===step.request_id&&r.action_name===step.action_name);
      return <li key={step.request_id} className="rounded border border-[var(--border-default)] p-2 text-xs space-y-1">
        <strong className="break-words">{index+1}. {step.action_name}</strong>
        <p>权限：{review?review.required_capability:'待核实'}；前置：{index===0?'计划已批准':'上一任务经确认成功'}。</p>
        <p>目标进程运行时限：{review?.runtime_timeout_seconds??'未知'} 秒；本机观察时限：{step.wait_seconds} 秒（不自动取消目标任务）。</p>
        <p>每次独立审批；只有实际退出码 0 及持久成功凭证才继续。失败/未知/等待超时即停止后续步骤，不自动重放或取消已运行任务。</p>
      </li>;
    })}</ol>
    <p className="text-xs">恢复：必须根据具体操作重新确认，不能自动回滚或恢复旧授权。停止整个协助始终有效。</p>
    <Disclosure className="text-xs break-all" label="高级：计划与会话校验">计划 SHA：{value.review.plan_sha256}<br/>会话：{value.review.session_id}</Disclosure>
  </div>;
}
