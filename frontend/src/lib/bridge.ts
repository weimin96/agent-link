import {applyCachedLogDelta,failedLogWindow,type CachedLogDelta,type LogWindow} from './taskLogWindow';
import {localFolderBrowser,type LocalBrowser} from './localBrowser';
import {parseReadiness,sessionState} from './sessionReadiness';
import {parseSessionEnd} from './types';
import type {NetworkRequest,NetworkStartReceipt,NetworkStatus,BrowserFormReceipt,BrowserExcerpt,BrowserReadRequest,BrowserOperation,BrowserOperationReceipt,ComputerOperation,ComputerReceipt} from './types';
import { workspaceBridge,mapTransferReceipt } from "../features/shared/sharedWorkspaceBridge";
import type { EnvironmentBaselineOperation,SupportExportReceipt,WorkflowPrecheck,WorkflowTemplateOperation,WorkflowTemplateRevision,WorkflowPlan,WorkflowBudget,WorkflowStopResponse,WorkflowJournalList,WorkflowJournal,WorkflowHandoff,HandoffTaskResult,EnvironmentRequest,EnvironmentComparison,LogSearchRequest, LogSearchPage, TaskRefreshResult, TaskLogPage, SharedCliApi, SharedWorkspaceOperation } from './types';
import { invoke } from './desktopFeedbackInvoke';
import { listen } from '@tauri-apps/api/event';
import type {DeviceInviteConnection} from './deviceInvite';
import {localPluginCenter, type PluginCenterApi} from './plugins';
import type {TerminalRequest,TerminalResponse} from './types';
import type {
  ActiveSession,
  AppStateSnapshot,
  AuditEntry,
  IncomingOperation,
  Capability,
  NetworkPolicy,
  PendingApprovalRequest,
  SessionApprovalDecision,
  PendingFingerprint,
  RelayStatus,
  TaskItem,TaskExecutionEvidence,
  TaskState, TransferItem, SharedTransferReceipt, TransferAction, LocalResources, OperationApproval, RemoteAction, DirectoryPage,
} from './types';

export interface DesktopInviteResult {
  target_device_id: string;
  invite_code: string;
  local_fingerprint: string;
  expires_at: string;
}

export interface OnlineUpdateCheck {
  status: 'not_configured'|'available'|'up_to_date';
  downloaded?: boolean;
  current_version: string;
  channel?: 'signed-release'|'internal-update';
  latest_version: string|null;
  notes: string|null;
  token: string|null;
}
export interface UpdateProgress { token?:string; received:number; total:number|null }
export interface StateChangeNotice { epoch?:string; revision?:number; changed_sections?:number; urgent?:boolean }
export type LocalPickerKind='file'|'directory'|'new_file';
export interface DesktopBridge {
  plugins?:PluginCenterApi;
  checkUpdate?():Promise<OnlineUpdateCheck>;
  downloadUpdate?(token:string):Promise<void>;
  installUpdate?(token:string):Promise<void>;
  subscribeUpdateProgress?(handler:(progress:UpdateProgress)=>void):Promise<()=>void>;
  localBrowser?:LocalBrowser;
  pickLocalPath?(kind:LocalPickerKind):Promise<string|null>;
  shared?:SharedCliApi;
  directWorkspace?(sessionId:string):RemoteWorkspaceBridge;
  getAppState(selected?:{id:string;sessionId:string}|null): Promise<AppStateSnapshot>;
  subscribeStateChanges?(onChange:(change?:StateChangeNotice)=>void):Promise<()=>void>;
  publicDeviceAddress?():Promise<number|null>;
  resolveDeviceAddress?(deviceId:string):Promise<string>;
  createInvite(): Promise<DesktopInviteResult>;
  startConnect(connection:DeviceInviteConnection): Promise<void>;
  startSharedConnect?(connection:DeviceInviteConnection):Promise<void>;
  confirmPeerFingerprint(id: string, confirm: boolean, remember?:boolean): Promise<void>;
  approveIncomingSession(params: SessionApprovalDecision & { sessionId: string; fingerprintVerified: boolean }): Promise<void>;
  configureResources(resources: Pick<LocalResources,'project_root'>): Promise<void>;
  confirmOperation(id: string, confirm: boolean, readMode?: 'pages'|'project'): Promise<void>;
  remoteAllocateWorkflowJournal?(plan_id:string):Promise<string>;
  remoteListWorkflowJournals?():Promise<WorkflowJournalList>;
  remoteStopWorkflowAfterCurrent?(journal:string,plan_id:string):Promise<WorkflowStopResponse>;
  remoteCancelWorkflowCurrentTask?(journal:string,plan_id:string,task_id:string):Promise<unknown>;
  remoteRunWorkflow?(plan:WorkflowPlan,journal:string,budget?:WorkflowBudget):Promise<unknown>;
  remoteWorkflowHandoff?(journal:string,request_id?:string,remaining_plan?:string):Promise<WorkflowHandoff|HandoffTaskResult|WorkflowPlan>;
  remoteInspectWorkflow?(journal:string):Promise<WorkflowJournal>;
  remoteExportEngineeringSupport?(content_sha256:string,out:string):Promise<SupportExportReceipt>;
  remotePrecheckWorkflow?(plan:WorkflowPlan,budget?:WorkflowBudget):Promise<WorkflowPrecheck>;
  remoteEnvironmentBaseline?(operation:EnvironmentBaselineOperation):Promise<unknown>;
  remoteWorkflowTemplate?(operation:WorkflowTemplateOperation):Promise<WorkflowTemplateRevision|WorkflowTemplateRevision[]|WorkflowPlan>;
  remoteCompareEnvironment?(request:EnvironmentRequest,localProject:string|null):Promise<EnvironmentComparison>;
  remoteBrowserCheckTools?(requestId:string):Promise<BrowserFormReceipt>;
  remoteBrowserRead?(requestId:string,request:BrowserReadRequest):Promise<BrowserExcerpt>;
  remoteBrowserOperate?(requestId:string,operation:BrowserOperation):Promise<BrowserOperationReceipt>;
  remoteComputerOperate?(requestId:string,operation:ComputerOperation):Promise<ComputerReceipt>;
  remoteInfo(): Promise<unknown>;
  remoteNetworkStart?(request:NetworkRequest):Promise<NetworkStartReceipt>;
  remoteNetworkList?():Promise<NetworkStatus[]>;
  remoteNetworkStop?(id:string):Promise<unknown>;
  remoteTerminal(request:TerminalRequest):Promise<TerminalResponse>;
  remoteActions(): Promise<RemoteAction[]>;
  remoteRunTask(action: string, requestId: string): Promise<string>;
  remoteRequestTaskHistory(taskId: string): Promise<string>;
  remoteRequestTaskHistoryByRequest(requestId: string): Promise<string>;
  remoteRefreshTask(taskId: string, sessionId: string, latest?:boolean): Promise<TaskRefreshResult|void>;
  remoteReadTaskLogAt(taskId:string,sessionId:string,offset:number):Promise<TaskLogPage>;
  remoteSearchTaskLogs(taskId:string,sessionId:string,request:LogSearchRequest):Promise<LogSearchPage>;
  remoteReadTaskLogBefore(taskId:string,sessionId:string,before:number):Promise<TaskLogPage>;
  remoteListFiles(path: string, cursor?: string): Promise<DirectoryPage>;
  remoteTransferList?(refreshRecovery?:boolean):Promise<TransferItem[]>;
  remoteTransferControl?(action:TransferAction,id:string):Promise<unknown>;
  remotePushAuto?(local:string,remote:string):Promise<unknown>;
  remotePullAuto?(remote:string,local:string):Promise<unknown>;
  remotePushDirectoryAuto?(folderId:string,localRelative:string,remote:string):Promise<unknown>;
  remotePullDirectoryAuto?(remote:string,folderId:string,localRelative:string):Promise<unknown>;
  denyIncomingSession(reason: string): Promise<void>;
  revokeActiveSession(reason: string): Promise<void>;
  setHostNewOperationsPaused(sessionId:string,paused:boolean):Promise<boolean>;
  checkRelayHealth(): Promise<RelayStatus>;
  updateDeviceName?(name:string):Promise<string>;
  updateRelayUrl(relayUrl: string): Promise<string>;
  updateStunEndpoint?(endpoint: string): Promise<string>;
  updateTurnEndpoint?(endpoint:string,username:string,password:string):Promise<string>;
  updateNetworkPolicy(policy: NetworkPolicy): Promise<NetworkPolicy>;
  cancelTask(taskId: string, sessionId: string): Promise<void>;
  listAuditEvents(): Promise<AuditEntry[]>;
  listIncomingOperations?(): Promise<IncomingOperation[]>;
}

export type RemoteWorkspaceBridge = Pick<DesktopBridge,
  'remoteNetworkStart'|'remoteNetworkList'|'remoteNetworkStop'|'localBrowser'|'pickLocalPath'|'remoteInfo'|'remoteBrowserCheckTools'|'remoteBrowserRead'|'remoteBrowserOperate'|'remoteComputerOperate'|'remoteCompareEnvironment'|'remoteEnvironmentBaseline'|'remoteExportEngineeringSupport'|'remotePrecheckWorkflow'|'remoteWorkflowTemplate'|'remoteAllocateWorkflowJournal'|'remoteListWorkflowJournals'|'remoteStopWorkflowAfterCurrent'|'remoteCancelWorkflowCurrentTask'|'remoteRunWorkflow'|'remoteInspectWorkflow'|'remoteWorkflowHandoff'|'remoteTerminal'|'remoteActions'|'remoteRunTask'|
  'remoteRequestTaskHistory'|'remoteRequestTaskHistoryByRequest'|'remoteListFiles'|
  'remotePushAuto'|'remotePullAuto'|'remotePushDirectoryAuto'|'remotePullDirectoryAuto'|'remoteTransferList'|'remoteTransferControl'>;

interface RawAppStateDto {
  device_id: string;
  local_device_name?: string;
  local_fingerprint: string;
  network_policy: NetworkPolicy;
  relay_url?: string;
  stun_endpoint?: string | null;
  turn_endpoint?: string | null;
  relay_status?: string;
  preferred_shared_session?:string|null;
  shared_connect_pending?:boolean;
  controller_end?:import("./types").SessionEnd|null;
  active_session: {
    readiness?:import("./types").SessionReadiness;
    session_id: string;
    peer_device_id: string;
    peer_public_address?: number;
    known_peer?:boolean;
    peer_alias: string;
    peer_os?:string;
    peer_arch?:string;
    state: 'pending' | 'active' | 'paused' | 'revoked' | 'expired';
    capabilities: Capability[];
    connected_at?: string;
    expires_at: string;
    role: "host" | "controller";
    new_operations_paused?: boolean;
    command_preauthorized?: boolean;
    until_disconnect?: boolean;
    rpc_queue?:import("./types").RpcQueueSnapshot|null;
  } | null;
  pending_approval?: {
    session_id: string;
    peer_device_id: string;
    peer_public_address?: number;
    known_peer?:boolean;
    peer_alias: string;
    peer_fingerprint: string;
    local_fingerprint: string;
    verification_code?:string;
    requested_capabilities: Capability[];
    plugin_blocks?: Partial<Record<Capability,string>>;
    requested_ttl_seconds: number;
    supports_connected_lifetime?: boolean;
    data_destination: string;
    directory?: string | null;
  } | null;
  pending_fingerprint?: {
    id: string;
    peer_device_id: string;
    peer_fingerprint: string;
    local_fingerprint: string;
    already_pinned: boolean;
    verification_code?:string;
    verification_expires_at?:string;
    remember_supported?:boolean;
    peer_alias?:string;
    peer_name?:string;
    peer_public_address?:number;
  } | null;
  pending_pairing?: {
    route_id:string;
    peer_device_id:string;
    peer_name?:string;
    peer_public_address?:number;
    peer_fingerprint:string;
    local_fingerprint:string;
    verification_code:string;
    expires_at:string;
  } | null;
  tasks?: {
    history_read_only?: boolean;
    session_id: string;
    peer_device_id?: string;
    request_id?: string | null;
    original_session_id?: string | null;
    id: string;
    name: string;
    device_alias: string;
    state: string;
    exit_code: number | null;
    evidence?:TaskExecutionEvidence|null;
    truncated: boolean;
    remote_truncated?:boolean;
    cache_truncated?:boolean;
    log_start_offset?:number;
    next_offset?:number;
    total_output_bytes?:number|null;
    logs: string[];
  }[];
  resources: LocalResources;
  pending_operation: OperationApproval | null;
  busy: boolean;
  host_invite_editable?:boolean;
  host_short_available?:boolean|null;
  host_long_available?:boolean|null;
  host_invite_expires_at?:string|null;
  connection_error: string | null;
  transfers?: SharedTransferReceipt[];
  audit_events: {
    event_id: string;
    scope?:{session_id:string;request_id:string|null}|null;
    actor: string;
    action: string;
    decision: string;
    result: string;
    at: string;
  }[];
}

function rejectUnboundWorkspace<T>():Promise<T> {
  return Promise.reject(new Error('请先选择明确的协助会话'));
}

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function mapAudit(items: RawAppStateDto['audit_events']): AuditEntry[] {
  return items.map((e) => ({
    eventId: e.event_id,
    scope:e.scope,
    actor: e.actor,
    action: e.action,
    decision: e.decision,
    result: e.result,
    at: e.at,
  }));
}

function mapRelayStatus(raw: string | undefined, policy: NetworkPolicy): RelayStatus {
  if (policy === 'offline' || raw === 'offline') return 'offline';
  if (raw === 'connected') return 'connected';
  if (raw === 'unverified') return 'unverified';
  if (raw === 'reconnecting') return 'reconnecting';
  if (raw === 'policy_blocked') return 'policy_blocked';
  return 'disconnected';
}

function mapTaskState(raw: string): TaskState {
  switch (raw) {
    case 'awaiting_approval':
    case 'running':
    case 'cancelling':
    case 'succeeded':
    case 'failed':
    case 'cancelled':
    case 'unknown':
      return raw;
    default:
      return 'unknown';
  }
}

function disconnectedSnapshot(): AppStateSnapshot {
  return {
    runtimeConnected: false,
    deviceId: null,
    localFingerprint: null,
    networkPolicy: 'offline',
    relayUrl: '未连接（需在 AgentLink 桌面端运行）',
    relayStatus: 'disconnected',
    activeSession: null,
    pendingApproval: null,
    pendingFingerprint: null,
    tasks: [],
    transfers: [],
    auditEvents: [],
    enterpriseLocked: false,
    enterpriseLockReason: '',
  };
}

/**
 * 默认桥接实现：在真实 Tauri 2 桌面宿主内调用白名单 IPC 命令；
 * 在纯浏览器预览中诚实返回未连接状态，绝不伪造设备指纹、中继连接或任务记录。
 */
interface StateDelta {epoch:string;revision:number;changes:Partial<RawAppStateDto>;}

/** Owner-local state and the selected log stream have independent cursors.
 * Serialize reads to prevent overlapping polls applying a stale delta.
 */
export function createTauriBridge(): DesktopBridge {
  let epoch:string|undefined;
  let revision:number|undefined;
  let rawState:RawAppStateDto|undefined;
  let windowCache:LogWindow|null=null;
  let previousRaw:RawAppStateDto|undefined;
  let previousWindow:LogWindow|null=null;
  let previousMapped:AppStateSnapshot|undefined;
  let pendingRead:Promise<unknown>=Promise.resolve();
  const readState=async(selected?:{id:string;sessionId:string}|null):Promise<AppStateSnapshot>=>{
      if(!isTauriRuntime())return disconnectedSnapshot();
      const delta=await invoke<StateDelta>('get_app_state_delta',{epoch:epoch??null,since:revision??null});
      if(delta.epoch!==epoch){rawState=undefined;windowCache=null;previousMapped=undefined;}
      epoch=delta.epoch;revision=delta.revision;
      if(!rawState||Object.keys(delta.changes).length>0)rawState={...rawState,...delta.changes} as RawAppStateDto;
      const raw=rawState;
      const currentTask=selected&&raw.tasks?.find(t=>t.id===selected.id&&t.session_id===selected.sessionId);
      const key=currentTask?currentTask.session_id+':'+currentTask.id:null;
      if(!currentTask||!key)windowCache=null;
      else if(windowCache?.key!==key||windowCache.start!==currentTask.log_start_offset||windowCache.end!==currentTask.next_offset||windowCache.error){
        try{
          const known=windowCache?.key===key&&!windowCache.error?windowCache:null;
          const load=async(end:number|null)=>invoke<CachedLogDelta>('get_cached_task_log',{sessionId:currentTask.session_id,taskId:currentTask.id,knownEnd:end});
          const page=await load(known?.end??null);
          try{windowCache=applyCachedLogDelta(key,known,page);}
          catch(error){
            // One exact full reload is permitted for a discontinuous cached
            // delta. A transport/revocation error is never silently retried.
            if(!known)throw error;
            windowCache=applyCachedLogDelta(key,null,await load(null));
          }
        }catch(error){windowCache=failedLogWindow(key,error);}
      }
      if(raw===previousRaw&&windowCache===previousWindow&&previousMapped&&(!previousMapped.activeSession||Date.parse(previousMapped.activeSession.expiresAt)>Date.now()))return previousMapped;
      // Preserve observer object identity across unrelated section deltas
      // (e.g. transfers progress must not rebuild activeSession props).
      const reuseSession=!!(previousMapped&&previousRaw?.active_session===raw.active_session
        &&(!previousMapped.activeSession||Date.parse(previousMapped.activeSession.expiresAt)>Date.now()));
      let activeSession: ActiveSession | null = null;
      if(reuseSession){
        activeSession=previousMapped?.activeSession??null;
      }else if(raw.active_session && ["active","paused"].includes(raw.active_session.state) && Date.parse(raw.active_session.expires_at) > Date.now()){
        activeSession={
            sessionId: raw.active_session.session_id,
            peerDeviceId: raw.active_session.peer_device_id,
            peerPublicAddress: raw.active_session.peer_public_address,
            peerOs: raw.active_session.peer_os,
            peerArch: raw.active_session.peer_arch,
            knownPeer: raw.active_session.known_peer===true,
            peerAlias: raw.active_session.peer_alias,
            state: raw.active_session.state === 'paused' ? 'paused' : 'active',
            capabilities: raw.active_session.capabilities,
            connectedAt: raw.active_session.connected_at,
            expiresAt: raw.active_session.expires_at,
            untilDisconnect:raw.active_session.until_disconnect??false,
            role: raw.active_session.role,
            newOperationsPaused: raw.active_session.new_operations_paused ?? false,
            commandPreauthorized: raw.active_session.command_preauthorized ?? false,
            rpcQueue:raw.active_session.rpc_queue,
            readiness:parseReadiness(raw.active_session.readiness),
          };
        activeSession.state=sessionState(activeSession,true);
      }
      const pendingApproval: PendingApprovalRequest | null = previousMapped&&previousRaw?.pending_approval===raw.pending_approval
        ? previousMapped.pendingApproval
        : raw.pending_approval
        ? {
            sessionId: raw.pending_approval.session_id,
            knownPeer: raw.pending_approval.known_peer===true,
            peerAlias: raw.pending_approval.peer_alias,
            peerDeviceId: raw.pending_approval.peer_device_id,
            peerPublicAddress: raw.pending_approval.peer_public_address,
            peerFingerprint: raw.pending_approval.peer_fingerprint,
            localFingerprint: raw.pending_approval.local_fingerprint,
            verificationCode: raw.pending_approval.verification_code,
            directory: raw.pending_approval.directory ?? '未共享项目目录',
            requestedCapabilities: raw.pending_approval.requested_capabilities,
            pluginBlocks:raw.pending_approval.plugin_blocks,
            ttlSeconds: raw.pending_approval.requested_ttl_seconds,
            supportsConnectedLifetime:raw.pending_approval.supports_connected_lifetime??false,
            dataDestination: raw.pending_approval.data_destination,
          }
        : null;
      const pendingFingerprint: PendingFingerprint | null = previousMapped&&previousRaw?.pending_fingerprint===raw.pending_fingerprint
        ? previousMapped.pendingFingerprint
        : raw.pending_fingerprint
        ? {
            id: raw.pending_fingerprint.id,
            peerDeviceId: raw.pending_fingerprint.peer_device_id,
            peerFingerprint: raw.pending_fingerprint.peer_fingerprint,
            localFingerprint: raw.pending_fingerprint.local_fingerprint,
            alreadyPinned: raw.pending_fingerprint.already_pinned,
            verificationCode: raw.pending_fingerprint.verification_code,
            verificationExpiresAt: raw.pending_fingerprint.verification_expires_at,
            rememberSupported: raw.pending_fingerprint.remember_supported===true,
            peerAlias: raw.pending_fingerprint.peer_alias,
            peerName: raw.pending_fingerprint.peer_name,
            peerPublicAddress: raw.pending_fingerprint.peer_public_address,
          }
        : null;
      const pendingPairing = previousMapped&&previousRaw?.pending_pairing===raw.pending_pairing
        ? previousMapped.pendingPairing
        : raw.pending_pairing?{
          routeId:raw.pending_pairing.route_id,
          peerDeviceId:raw.pending_pairing.peer_device_id,
          peerName:raw.pending_pairing.peer_name,
          peerPublicAddress:raw.pending_pairing.peer_public_address,
          peerFingerprint:raw.pending_pairing.peer_fingerprint,
          localFingerprint:raw.pending_pairing.local_fingerprint,
          verificationCode:raw.pending_pairing.verification_code,
          expiresAt:raw.pending_pairing.expires_at,
        }:null;
      // Delta application preserves the raw reference of every unchanged
      // section. Reuse the corresponding immutable observer arrays too:
      // one transfer progress update must not remap task history or audit.
      // The selected log has independent cursor/error/reset identity.
      const tasks: TaskItem[] = previousMapped && previousRaw?.tasks === raw.tasks && previousWindow === windowCache
        ? previousMapped.tasks
        : (raw.tasks ?? []).map((t) => ({
        id: t.id,
        sessionId: t.session_id,
        deviceId: t.peer_device_id,
        requestId: t.request_id,
        originalSessionId: t.original_session_id,
        name: t.name,
        historyReadOnly: t.history_read_only ?? false,
        deviceAlias: t.device_alias,
        durationLabel: '—',
        state: mapTaskState(t.state),
        exitCode: t.exit_code,
        evidence:t.evidence,
        truncated: t.truncated,
        remoteTruncated:t.remote_truncated,
        cacheTruncated:t.cache_truncated,
        logStartOffset:t.log_start_offset,
        nextOffset:t.next_offset,
        totalOutputBytes:t.total_output_bytes,
        logs: windowCache?.key===t.session_id+':'+t.id?windowCache.logs:[],
        logCacheError:windowCache?.key===t.session_id+':'+t.id?windowCache.error:undefined,
      }));
      const transfers: TransferItem[] = previousMapped && previousRaw?.transfers === raw.transfers
        ? previousMapped.transfers
        : (raw.transfers ?? []).map(mapTransferReceipt);
      const auditEvents = previousMapped && previousRaw?.audit_events === raw.audit_events
        ? previousMapped.auditEvents
        : mapAudit(raw.audit_events);
      const mapped:AppStateSnapshot = {
        runtimeConnected: true,
        deviceId: raw.device_id,
        localDeviceName: raw.local_device_name?.trim() || null,
        localFingerprint: raw.local_fingerprint,
        networkPolicy: raw.network_policy,
        relayUrl: raw.relay_url ?? '由本地核心配置管理',
        stunEndpoint: raw.stun_endpoint ?? '',
        turnEndpoint: raw.turn_endpoint ?? '',
        relayStatus: mapRelayStatus(raw.relay_status, raw.network_policy),
        activeSession,
        controllerEnd:parseSessionEnd(raw.controller_end),
        preferredSharedSession:raw.preferred_shared_session,
        sharedConnectPending:raw.shared_connect_pending,
        pendingApproval,
        pendingFingerprint,
        pendingPairing,
        tasks,
        transfers,
        auditEvents,
        enterpriseLocked: false,
        enterpriseLockReason: '由企业策略锁定',
        resources: raw.resources, pendingOperation: raw.pending_operation, busy: raw.busy, hostInviteEditable:raw.host_invite_editable===true,hostShortAvailable:typeof raw.host_short_available==='boolean'?raw.host_short_available:null,
        hostLongAvailable:typeof raw.host_long_available==='boolean'?raw.host_long_available:null,
        hostInviteExpiresAt:typeof raw.host_invite_expires_at==='string'&&Number.isFinite(Date.parse(raw.host_invite_expires_at))?raw.host_invite_expires_at:null, connectionError: raw.connection_error,
      };
      previousRaw=raw;previousWindow=windowCache;previousMapped=mapped;
      return mapped;
  };
  return {
    localBrowser:localFolderBrowser(),
    pickLocalPath:kind=>invoke<string|null>('pick_local_path',{kind}),
    directWorkspace:sessionId=>workspaceBridge(<T,>(operation:SharedWorkspaceOperation)=>invoke<T>('controller_workspace',{target:{source:'direct',session_id:sessionId},operation}),kind=>invoke<string|null>('pick_local_path',{kind}),sessionId,selection=>invoke('directory_transfer',{target:{source:'direct',session_id:sessionId},...selection})),
    shared:{
      sessions:()=>invoke('shared_sessions'),
      watchChanges:(cursor,waitMs)=>invoke('shared_watch_changes',{cursor,waitMs}),
      daemonSnapshot:()=>invoke('shared_daemon_snapshot'),
      subscribeDaemonChanges:handler=>listen('shared-daemon-changed',event=>handler(event.payload as import('./types').SharedDaemonChange)),
      wakeDaemonDiscovery:async()=>{await invoke('shared_daemon_wake');},
      devices:()=>invoke('shared_devices'),
      favoriteList:()=>invoke('list_favorites'),
      favoriteRevealCode:(id,address,deviceId)=>invoke('reveal_favorite_code',{id,address,deviceId}),
      favoriteSave:input=>invoke('save_favorite',{input}),
      favoriteRemove:id=>invoke('remove_favorite',{id}),
      favoriteConnect:(id,code,requestFullTerminal,requestedTools)=>invoke('connect_favorite',{id,code:code??null,requestFullTerminal,requestedTools}),
      rememberController:sessionId=>invoke('remember_controller',{sessionId}),
      forgetController:deviceId=>invoke('forget_controller',{deviceId}),
      history:(deviceId,sessionId)=>invoke('shared_history',{deviceId:deviceId??null,sessionId:sessionId??null}),
      resolveDeviceAddress:deviceId=>invoke<string>('resolve_device_address',{deviceId}),
      hostCode:(action,code)=>invoke('remembered_host',{action,...(code?{code}:{})}),
      contactCode:(deviceId,action,code,requestFullTerminal,requestedTools)=>invoke('remembered_contact',{deviceId,action,code:code??null,requestFullTerminal:requestFullTerminal??false,requestedTools:requestedTools??[]}),
      bindDevice:(sessionId,label)=>invoke('shared_bind_device',{sessionId,label}),
      unbindDevice:deviceId=>invoke('shared_unbind_device',{deviceId}),
      workspace:(sessionId,operation)=>invoke('controller_workspace',{target:{source:'shared',session_id:sessionId},operation}),
      directoryTransfer:(sessionId,selection)=>invoke('directory_transfer',{target:{source:'shared',session_id:sessionId},...selection}),
      tasks:sessionId=>invoke('shared_tasks',{sessionId}),
      actions:sessionId=>invoke('controller_workspace',{target:{source:'shared',session_id:sessionId},operation:{operation:'actions'}}),
      run:(sessionId,requestId,actionName)=>invoke('controller_workspace',{target:{source:'shared',session_id:sessionId},operation:{operation:'run',body:{request_id:requestId,action_name:actionName}}}),
      observe:(sessionId,taskId)=>invoke('shared_observe_task',{sessionId,taskId}),
      searchLogs:(sessionId,taskId,request)=>invoke('shared_search_task_logs',{sessionId,taskId,request}),
      observePage:(sessionId,taskId,offset,limit)=>invoke('shared_observe_task_page',{sessionId,taskId,offset,limit}),
      cancel:(sessionId,taskId)=>invoke('shared_cancel_task',{sessionId,taskId}),
      stop:sessionId=>invoke('shared_stop_session',{sessionId}),
    },
    plugins:isTauriRuntime()?localPluginCenter:undefined,
    async checkUpdate(){if(!isTauriRuntime())throw new Error('请使用桌面应用检查升级');return invoke<OnlineUpdateCheck>('check_update');},
    async downloadUpdate(token){if(!isTauriRuntime())throw new Error('请使用桌面应用下载升级');await invoke('download_update',{token});},
    async installUpdate(token){if(!isTauriRuntime())throw new Error('请使用桌面应用安装升级');await invoke('install_update',{token});},
    async subscribeUpdateProgress(handler){if(!isTauriRuntime())return ()=>{};return listen<UpdateProgress>('desktop-update-progress',event=>handler(event.payload));},
    async subscribeStateChanges(onChange){if(!isTauriRuntime())return ()=>{};return listen<StateChangeNotice>("desktop-state-changed",event=>onChange(event.payload));},
    getAppState(selected){
      const read=pendingRead.then(()=>readState(selected),()=>readState(selected));
      pendingRead=read;
      return read;
    },
    publicDeviceAddress:()=>invoke<number|null>("public_device_address"),
    resolveDeviceAddress:deviceId=>invoke<string>("resolve_device_address",{deviceId}),
    async createInvite() {
      if (!isTauriRuntime()) {
        throw new Error('桌面核心未连接，请通过 AgentLink 桌面应用运行。');
      }
      return invoke<DesktopInviteResult>('create_invite');
    },
    async startSharedConnect(connection){await invoke("start_shared_connect",{...connection});},
    async startConnect(connection) {
      if (!isTauriRuntime()) {
        throw new Error('桌面核心未连接，请通过 AgentLink 桌面应用运行。');
      }
      await invoke('start_connect', {...connection});
    },
    async confirmPeerFingerprint(id, confirm, remember) {
      if (!isTauriRuntime()) {
        return;
      }
      await invoke('confirm_peer_fingerprint', { id, confirm, ...(remember===true?{remember:true}:{}) });
    },
    async approveIncomingSession(params) { await invoke('approve_incoming_session', {request:params}); },
    async configureResources(resources) { await invoke('configure_resources', { resources }); },
    async confirmOperation(id, confirm, readMode) { await invoke('confirm_operation', { id, confirm, ...(readMode?{readMode}:{}) }); },
    remoteInfo:rejectUnboundWorkspace,
    remoteActions:rejectUnboundWorkspace,
    remoteRunTask:rejectUnboundWorkspace,
    remoteRequestTaskHistory:rejectUnboundWorkspace,
    remoteRequestTaskHistoryByRequest:rejectUnboundWorkspace,
    async remoteRefreshTask(taskId, sessionId,latest) { return invoke<TaskRefreshResult>('remote_refresh_task', { taskId, sessionId,latest:latest??false }); },
    async remoteReadTaskLogAt(taskId,sessionId,offset) {return invoke<TaskLogPage>('remote_read_task_log_at',{taskId,sessionId,offset});},
    async remoteSearchTaskLogs(taskId,sessionId,request) {return invoke<LogSearchPage>('remote_search_task_logs',{taskId,sessionId,request});},
    async remoteReadTaskLogBefore(taskId,sessionId,before) {return invoke<TaskLogPage>('remote_read_task_log_before',{taskId,sessionId,before});},
    remoteListFiles:rejectUnboundWorkspace,
    remotePushAuto:rejectUnboundWorkspace,
    remotePullAuto:rejectUnboundWorkspace,
    remotePushDirectoryAuto:rejectUnboundWorkspace,
    remotePullDirectoryAuto:rejectUnboundWorkspace,
    remoteTerminal:rejectUnboundWorkspace,
    async denyIncomingSession(reason) {
      if (!isTauriRuntime()) {
        return;
      }
      await invoke('deny_incoming_session', { reason });
    },
    async setHostNewOperationsPaused(sessionId,paused) { return invoke("set_host_new_operations_paused",{sessionId,paused}); },
    async revokeActiveSession(reason) {
      if (!isTauriRuntime()) {
        return;
      }
      await invoke('revoke_active_session', { reason });
    },
    async checkRelayHealth() {
      if (!isTauriRuntime()) {
        throw new Error('桌面核心未连接。');
      }
      const raw = await invoke<string>('check_relay_health');
      return mapRelayStatus(raw, 'auto');
    },
    updateDeviceName:name=>invoke<string>('update_device_name',{name}),
    async updateRelayUrl(relayUrl) {
      if (!isTauriRuntime()) {
        throw new Error('桌面核心未连接。');
      }
      return invoke<string>('update_relay_url', { relayUrl });
    },
    updateStunEndpoint:endpoint=>invoke<string>('update_stun_endpoint',{endpoint}),
    updateTurnEndpoint:(endpoint,username,password)=>invoke<string>('update_turn_endpoint',{endpoint,username,password}),
    async updateNetworkPolicy(policy) {
      if (!isTauriRuntime()) {
        throw new Error('桌面核心未连接。');
      }
      return invoke<NetworkPolicy>('update_network_policy', { policy });
    },
    async cancelTask(taskId, sessionId) {
      if (!isTauriRuntime()) {
        return;
      }
      await invoke('remote_cancel_task', { taskId, sessionId });
    },
    listIncomingOperations:()=>invoke<IncomingOperation[]>('list_incoming_operations'),
    async listAuditEvents() {
      if (!isTauriRuntime()) {
        return [];
      }
      const raw = await invoke<RawAppStateDto['audit_events']>('list_audit_events');
      return mapAudit(raw);
    },
  };
}
