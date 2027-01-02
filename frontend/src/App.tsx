import {disconnectedFacts} from './features/desktop/desktopFacts';
import {createSnapshotStore,useSnapshotSelector,type SnapshotStore} from './features/desktop/snapshotStore';
import {classifyReceiving} from './features/desktop/receivingStatus';
import {useDesktopSnapshot} from './features/desktop/useDesktopSnapshot';
import {connectionCommandSettled,type ConnectionCommand} from './features/desktop/connectAttempt';
import {sessionState,operational,mapSharedSession,operationAllowed} from './lib/sessionReadiness';
import {NetworkSessionContext,networkKey,useNetworkSessionOwner} from './features/remote/networkSession';
import {connectFavoriteFromSnapshot,type FavoriteConnectionDraft,type FavoriteDevice} from './lib/favorites';
import {formatDeviceInvite,type DeviceInviteConnection} from './lib/deviceInvite';
import type {SessionApprovalDecision,SessionEnd} from './lib/types';
import {displayPath} from './lib/displayPath';
import {describeDesktopError} from './lib/desktopFeedback';
import {useDeadlineClock} from './features/desktop/displayClock';
import {isWindowVisible,subscribeWindowActivity} from './lib/windowActivity';
import {authorizeLinkedTask,type ScopedTask,type TaskReference,type TaskLinks} from './features/tasks/LinkedTask';
import {FavoritesDevicePage,CurrentFavoriteButton} from './features/shared/FavoritesDevicePage';
import { SharedWorkspaceView,useSharedSessionModel } from './features/shared/SharedCliWorkspace';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ComponentProps, type RefObject } from 'react';
import { Button } from './components/ui';
import {Power} from 'lucide-react';
import {HostWorkspaceDashboard} from './features/remote/HostWorkspaceDashboard';
import { createLazyPage } from './components/LazyModule';
import {AppShell} from './components/layout/AppShell';
import {GlobalToolbar} from './components/layout/GlobalToolbar';
import {HostAssistanceCode} from './features/shared/SavedAssistance';
import {SessionControlBar} from './components/layout/SessionControlBar';
import {DisconnectNotice} from './components/layout/DisconnectNotice';
import {PeerDisconnectDialog,type PeerDisconnectInfo} from './components/layout/PeerDisconnectDialog';
import {useTheme} from './lib/theme';
import { DeviceNameEditor,RememberController } from './features/shared/DeviceProfile';
import { ApprovalModal } from './features/assist/ApprovalModal';
import {PairingDialog,WaitingPairingStatus,pairingDeviceId} from './features/assist/PairingDialog';
import { AssistHome } from './features/assist/AssistHome';
import { ConnectionNotice } from './components/ConnectionNotice';
import {OperationNotice} from './components/OperationNotice';
import {Notification} from './components/NotificationProvider';
import {SettingsGroups,type SettingsGroup} from './features/settings/SettingsGroups';
import {UpdateBadge} from './features/settings/UpdateBadge';
import {useOnlineUpdate} from './features/settings/useOnlineUpdate';
import { UpdatePanel } from './features/settings/UpdatePanel';
import {ReleaseNotesAfterUpgrade} from './features/settings/ReleaseNotes';
import {isTauri} from '@tauri-apps/api/core';
import {useTaskNavigation} from './features/tasks/useTaskNavigation';
import {TaskWorkbenchHeader} from './features/tasks/TaskWorkbenchHeader';
import {WorkspaceOverview,WorkspaceDashboard,WorkspaceDuration,overviewTransferFacts,workspaceEvents,type OverviewFacts} from "./features/remote/WorkspaceOverview";
import { WorkspaceTabs,WorkspaceToolsMenu } from "./features/remote/WorkspaceTabs";
import { ResourceSettings, RemoteWorkspace, OperationDialog, type WorkspaceSection } from './features/remote/RemoteWorkspace';
import {preloadWorkspaceSection} from './features/remote/workspaceLoaders';
import { createTauriBridge, type DesktopBridge } from './lib/bridge';
import {
  CAPABILITY_LABELS, taskKey,
  type ActiveInvite,
  type AppStateSnapshot,
  type NavTab,
  type NetworkPolicy,
  type RelayStatus,
  type ActiveSession,
  type TaskItem,
} from './lib/types';

const AiAccess=createLazyPage(()=>import('./features/settings/AiAccess').then(module=>({default:module.AiAccess})),<p role="status" className="empty-state">加载 AI 接入…</p>);
const PluginCenter=createLazyPage(()=>import('./features/settings/PluginCenter').then(module=>({default:module.PluginCenter})),<p role="status" className="empty-state">加载插件中心…</p>);
const LazyActivityTimeline=createLazyPage(()=>import('./features/shared/ActivityTimeline').then(module=>({default:module.ActivityTimeline})));
const LazyIncomingHistory=createLazyPage(()=>import('./features/shared/IncomingHistory').then(module=>({default:module.IncomingHistory})));
const LazySettingsView=createLazyPage(()=>import('./features/settings/SettingsView').then(module=>({default:module.SettingsView})));
const LazyTasksAndTransfersView=createLazyPage(()=>import('./features/tasks/TasksAndTransfersView').then(module=>({default:module.TasksAndTransfersView})));

interface AppProps {
  bridge?: DesktopBridge;
}

function stoppedSnapshot(snap:AppStateSnapshot){return snap.runtimeConnected&&!snap.activeSession&&!snap.pendingApproval&&!snap.pendingFingerprint&&!snap.pendingPairing&&!snap.pendingOperation&&snap.busy!==true;}

type ShellFacts=Pick<AppStateSnapshot,'runtimeConnected'|'deviceId'|'localDeviceName'|'localFingerprint'|'networkPolicy'|'relayUrl'|'stunEndpoint'|'turnEndpoint'|'relayStatus'|'enterpriseLocked'|'enterpriseLockReason'|'activeSession'|'controllerEnd'|'preferredSharedSession'|'sharedConnectPending'|'pendingApproval'|'pendingFingerprint'|'pendingPairing'|'pendingOperation'|'busy'|'hostInviteEditable'|'hostShortAvailable'|'hostLongAvailable'|'hostInviteExpiresAt'|'connectionError'|'resources'>;
const selectShellFacts=(s:AppStateSnapshot):ShellFacts=>({
  runtimeConnected:s.runtimeConnected,deviceId:s.deviceId,localDeviceName:s.localDeviceName,localFingerprint:s.localFingerprint,
  networkPolicy:s.networkPolicy,relayUrl:s.relayUrl,stunEndpoint:s.stunEndpoint,turnEndpoint:s.turnEndpoint,relayStatus:s.relayStatus,
  enterpriseLocked:s.enterpriseLocked,enterpriseLockReason:s.enterpriseLockReason,activeSession:s.activeSession,controllerEnd:s.controllerEnd,
  preferredSharedSession:s.preferredSharedSession,sharedConnectPending:s.sharedConnectPending,
  pendingApproval:s.pendingApproval,pendingFingerprint:s.pendingFingerprint,pendingPairing:s.pendingPairing,
  pendingOperation:s.pendingOperation,busy:s.busy,hostInviteEditable:s.hostInviteEditable,
  hostShortAvailable:s.hostShortAvailable,hostLongAvailable:s.hostLongAvailable,hostInviteExpiresAt:s.hostInviteExpiresAt,
  connectionError:s.connectionError,resources:s.resources,
});
// Shell and static views read only rpcQueue.waiting; per-chunk RPC latency/acquire
// counters must not wake the whole App tree.
function sameShellSession(a:ActiveSession|null,b:ActiveSession|null):boolean{
  if(a===b)return true;
  if(!a||!b)return false;
  if((a.rpcQueue?.waiting??0)!==(b.rpcQueue?.waiting??0))return false;
  if(a.capabilities.length!==b.capabilities.length||a.capabilities.some((cap,i)=>cap!==b.capabilities[i]))return false;
  const keys=['sessionId','peerDeviceId','peerPublicAddress','peerOs','peerArch','knownPeer','peerAlias','state','connectedAt','expiresAt','role','newOperationsPaused','commandPreauthorized','untilDisconnect'] as const;
  for(const key of keys)if(!Object.is(a[key],b[key]))return false;
  return JSON.stringify(a.readiness)===JSON.stringify(b.readiness);
}
function sameShellFacts(a:ShellFacts,b:ShellFacts):boolean{
  return (Object.keys(a) as (keyof ShellFacts)[]).every(key=>key==='activeSession'?sameShellSession(a.activeSession,b.activeSession):key==='controllerEnd'?(a.controllerEnd?.session_id===b.controllerEnd?.session_id&&a.controllerEnd?.reason===b.controllerEnd?.reason):Object.is(a[key],b[key]));
}
const selectTasks=(s:AppStateSnapshot)=>s.tasks;
const selectTransfers=(s:AppStateSnapshot)=>s.transfers;
const selectAudit=(s:AppStateSnapshot)=>s.auditEvents;
function scopeDirectTasks(rows:TaskItem[],sessionId:string,peerDeviceId:string|undefined):ScopedTask[]{
  return rows.filter(t=>t.sessionId===sessionId&&t.deviceId===peerDeviceId).map(t=>({taskId:t.id,sessionId:t.sessionId,requestId:t.requestId??t.evidence?.request_id,originalSessionId:t.originalSessionId,readOnly:t.historyReadOnly,state:t.state,actionName:t.name,observedAt:t.evidence?.terminal_recorded_at}));
}

export function App({ bridge: providedBridge }: AppProps) {
  const bridge = useMemo(() => providedBridge ?? createTauriBridge(), [providedBridge]);

  const {preference,setPreference}=useTheme();
  const [directorySession,setDirectorySession]=useState<string|null>(null);
  const [pageHistory,setPageHistory]=useState<{pages:NavTab[];index:number}>({pages:['assist'],index:0});
  const activeTab=pageHistory.pages[pageHistory.index]!;
  const transferredFavoriteDraft=useRef<FavoriteConnectionDraft|null>(null);
  const consumeFavoriteDraft=useCallback((draft:FavoriteConnectionDraft)=>{if(transferredFavoriteDraft.current===draft)transferredFavoriteDraft.current=null;},[]);
  useLayoutEffect(()=>()=>{transferredFavoriteDraft.current=null;},[bridge]);
  const setActiveTab=useCallback((tab:NavTab)=>setPageHistory(previous=>{
    if(previous.pages[previous.index]===tab)return previous;
    const pages=[...previous.pages.slice(0,previous.index+1),tab].slice(-24);
    return {pages,index:pages.length-1};
  }),[]);
  const navigateHistory=(delta:number)=>setPageHistory(previous=>({...previous,index:Math.max(0,Math.min(previous.pages.length-1,previous.index+delta))}));
  const [refreshRevision,setRefreshRevision]=useState(0);
  const [refreshing,setRefreshing]=useState(false);
  const [settingsGroup,setSettingsGroup]=useState<SettingsGroup>('network');
  const showIdentity=()=>{setSettingsGroup('identity');setActiveTab('settings');};
  const [directSection,setDirectSection]=useState<WorkspaceSection>('overview');

  const store=useMemo(()=>createSnapshotStore(disconnectedFacts),[]);
  const patchFacts = useCallback((patch: Partial<AppStateSnapshot>) => store.patch(patch), [store]);
  const facts=useSnapshotSelector(store,selectShellFacts,sameShellFacts);
  const {runtimeConnected, deviceId: localDeviceId, localFingerprint, localDeviceName=null,
    networkPolicy, relayUrl, relayStatus, enterpriseLocked, enterpriseLockReason,
    resources, pendingOperation, busy=false, hostInviteEditable=false, pendingApproval,
    pendingFingerprint, pendingPairing, activeSession,
    preferredSharedSession=null} = facts;
  const stunEndpoint = facts.stunEndpoint ?? '', turnEndpoint = facts.turnEndpoint ?? '';
  const publicKey=runtimeConnected&&networkPolicy!=='offline'&&relayStatus!=='policy_blocked'&&localDeviceId?`${relayUrl}|${localDeviceId}`:null;
  const [publicReceipt,setPublicReceipt]=useState<{key:string;value:string|null}|null>(null);
  const publicAddress=publicReceipt?.key===publicKey?publicReceipt?.value??null:null;
  useEffect(()=>{
    if(!publicKey||!bridge.publicDeviceAddress)return;
    let active=true;let timer:number|undefined;
    const read=async()=>{
      try{const id=await bridge.publicDeviceAddress!();if(active)setPublicReceipt({key:publicKey,value:id!==null?String(id):null});if(active&&id===null)timer=window.setTimeout(()=>void read(),60_000);}
      catch{if(active){setPublicReceipt({key:publicKey,value:null});timer=window.setTimeout(()=>void read(),60_000);}}
    };
    void read();return()=>{active=false;window.clearTimeout(timer);setPublicReceipt(null);};
  },[bridge,publicKey]);
  const updaterSupported=!!bridge.checkUpdate&&!!bridge.downloadUpdate&&!!bridge.installUpdate;
  const updateUnavailableReason=!runtimeConnected?'本机服务尚未连接，暂时无法更新。':!updaterSupported?'当前客户端不支持在线更新，请使用官网安装包升级。':undefined;
  const update = useOnlineUpdate(bridge,!updateUnavailableReason&&networkPolicy!=='offline'&&networkPolicy!=='relay-only');
  const [invite, setInvite] = useState<ActiveInvite | null>(null);
  const [generatingInvite,setGeneratingInvite]=useState(false);
  const inviteGeneration = useRef(0);
  useLayoutEffect(()=>()=>{inviteGeneration.current++;},[bridge]);
  const [connecting, setConnecting] = useState(false);
  const directSessionId=activeSession?.role==="controller"?activeSession.sessionId:null;
  const directWorkspace=useMemo(()=>directSessionId?bridge.directWorkspace?.(directSessionId)??bridge:bridge,[bridge,directSessionId]);
  const [sharedConnecting,setSharedConnecting]=useState(false);
  // A single owner-local session model exists for the whole app, not for
  // whichever page happens to be mounted. CLI/AI and GUI share this view.
  const sharedModel=useSharedSessionModel(bridge.shared,directorySession??preferredSharedSession,runtimeConnected);
  const sharedCurrent=sharedModel.current;
  const hasSharedWork=!!bridge.shared&&(sharedModel.sessions.length>0||sharedModel.stopFences.length>0);
  useEffect(()=>{if(activeTab!=='assist'||activeSession||hasSharedWork)transferredFavoriteDraft.current=null;},[activeTab,activeSession,hasSharedWork]);
  const sharedStopId=sharedModel.stopFences[0]??sharedCurrent?.session_id;
  const sharedStopUnconfirmed=!!sharedStopId&&sharedModel.stopFences.includes(sharedStopId);
  const inspectFavorite=(id:string)=>{setDirectorySession(id);sharedModel.setSelected(id);setActiveTab('assist');};

  const lastSharedSession=useRef<string|null>(null);
  useEffect(()=>{
    if(!activeSession?.role)setDirectSection('overview');
  },[activeSession?.sessionId,activeSession?.role]);

  const [pausePending,setPausePending] = useState(false);
  const [operationError, setActionError] = useState<string | null>(null);
  const [uncertainConnection,setUncertainConnection]=useState<ConnectionCommand|null>(null);
  const currentSnapshot=useRef<AppStateSnapshot>(store.getSnapshot());
  const connectSubmission=useRef(false);
  const connectionEpoch=useRef(0);
  // Bound to a confirmed owner-local reject/stop, not a generic remote revoke.
  const [localEndConfirmed,setLocalEndConfirmed]=useState(false);
  const [stopPhase,setStopPhase]=useState<'idle'|'stopping'|'unconfirmed'|'stopped'>('idle');
  const stopRef=useRef<typeof stopPhase>('idle');
  const stoppingRef=useRef(false);
  const [approvalSubmitting,setApprovalSubmitting]=useState(false);
  const approvalSubmittingRef=useRef(false);
  const lastSession=useRef<string|null>(null);
  const viewedPeerSessions=useRef(new Map<string,string>());
  const localPeerStops=useRef(new Set<string>());
  const consumedPeerEnds=useRef(new Set<string>());
  const [peerDisconnect,setPeerDisconnect]=useState<PeerDisconnectInfo|null>(null);
  const setStop=useCallback((phase:typeof stopPhase)=>{stopRef.current=phase;setStopPhase(phase);if(phase==='stopped')setLocalEndConfirmed(true);},[]);

  const selectedLog=useRef<{id:string;sessionId:string}|null>(null);
  const {id:selectedTaskId,mode:taskViewMode,select:setSelectedTaskId,back:backToTasks,retain:retainTask}=useTaskNavigation();
  const nowMs=useDeadlineClock([facts.hostInviteExpiresAt,invite?.expiresAt,activeSession?.expiresAt,...sharedModel.sessions.map(session=>session.expires_at)]);
  const directOperational=!!activeSession&&operational(activeSession,runtimeConnected&&networkPolicy!=='offline'&&stopPhase!=='stopping'&&stopPhase!=='unconfirmed',nowMs);
  const directState=activeSession?sessionState(activeSession,directOperational||runtimeConnected&&networkPolicy!=='offline',nowMs):'unavailable';
  const sharedAuthority=sharedCurrent?mapSharedSession(sharedCurrent,sharedModel.available&&!sharedModel.stopPending&&!sharedModel.stopFences.includes(sharedCurrent.session_id)&&networkPolicy!=='offline'):null;
  const sharedOperational=!!sharedAuthority&&operational(sharedAuthority);
  const showSessionWorkspace=activeTab==='assist';
  useEffect(()=>{
    const viewed=viewedPeerSessions.current, local=localPeerStops.current, consumed=consumedPeerEnds.current;
    if(showSessionWorkspace&&activeSession?.role==='controller')viewed.set(activeSession.sessionId,activeSession.peerAlias);
    if(showSessionWorkspace&&sharedCurrent)viewed.set(sharedCurrent.session_id,sharedModel.deviceLabels[sharedCurrent.target_device_id]??sharedCurrent.target_alias??'对方设备');
    if(activeSession?.role==='controller'&&(stopPhase==='stopping'||stopPhase==='unconfirmed'||stopPhase==='stopped'))local.add(activeSession.sessionId);
    for(const id of sharedModel.stopFences)local.add(id);
    const receipts:SessionEnd[]=[...(facts.controllerEnd?[facts.controllerEnd]:[]),...sharedModel.ended];
    for(const receipt of receipts){
      const id=receipt.session_id,peer=viewed.get(id);
      if(!peer||consumed.has(id))continue;
      // An end receipt may arrive before the matching session list clears.
      if(activeSession?.sessionId===id||sharedModel.sessions.some(row=>row.session_id===id))continue;
      consumed.add(id);viewed.delete(id);
      if(local.has(id))continue;
      setDirectorySession(previous=>previous===id?null:previous);
      setPeerDisconnect(previous=>previous??{sessionId:id,peer,reason:receipt.reason});
    }
    for(const bounded of [viewed,local,consumed]){
      while(bounded.size>128){const first=bounded.keys().next().value;if(first===undefined)break;bounded.delete(first);}
    }
  },[showSessionWorkspace,activeSession,sharedCurrent,sharedModel.deviceLabels,sharedModel.sessions,sharedModel.ended,sharedModel.stopFences,facts.controllerEnd,stopPhase]);

  const navigateDirectSection=useCallback((section:WorkspaceSection)=>setDirectSection(section),[]);
  const directNetworkActive=activeSession?.role==='controller'&&directOperational&&operationAllowed(activeSession,'network.list',directOperational,nowMs);
  const sharedNetworkActive=!activeSession&&!!sharedAuthority&&sharedOperational&&operationAllowed(sharedAuthority,'network.list',sharedOperational,nowMs);
  const networkAuthority=directNetworkActive?activeSession:sharedNetworkActive?sharedAuthority:null;
  const networkSession=useNetworkSessionOwner(runtimeConnected&&networkAuthority?networkKey(networkAuthority.sessionId,networkAuthority.peerDeviceId):null,
    !!(networkAuthority&&!operationAllowed(networkAuthority,'network.open')));
  const directObserve=!!activeSession&&operationAllowed(activeSession,'task.observe',directOperational,nowMs);
  const directCancel=!!activeSession&&operationAllowed(activeSession,'task.cancel',directOperational,nowMs);
  // The owner-local shared daemon is an independent transport. Its fresh,
  // non-fenced sessions are evidence of a real relay connection, even when
  // the direct desktop host/controller transport is locally disconnected.
  const sharedRelayConnected=sharedModel.available&&sharedModel.sessions.some(session=>!sharedModel.stopFences.includes(session.session_id)&&operational(mapSharedSession(session,sharedModel.available),sharedModel.available,nowMs));
  const displayRelayStatus:RelayStatus=sharedRelayConnected&&networkPolicy!=='offline'&&relayStatus!=='offline'&&relayStatus!=='policy_blocked'?'connected':relayStatus;


  const applySnapshot = useCallback(
    (snap: AppStateSnapshot) => {
      currentSnapshot.current=snap;
      store.setSnapshot(snap);
      setUncertainConnection(command=>command&&connectionCommandSettled(command,snap)?null:command);
      if(snap.activeSession||snap.pendingApproval||snap.pendingFingerprint||snap.pendingPairing)setLocalEndConfirmed(false);
      const preferred=snap.preferredSharedSession??null;
      if(!connectSubmission.current)setSharedConnecting(!!snap.sharedConnectPending);
      if(preferred&&preferred!==lastSharedSession.current){setLocalEndConfirmed(false);setDirectorySession(null);setActiveTab('assist');setConnecting(false);}
      lastSharedSession.current=preferred;
      const sessionId=snap.activeSession?.sessionId??null;
      if(lastSession.current!==sessionId){lastSession.current=sessionId;setSelectedTaskId(null);}
      else retainTask(id=>snap.tasks.some(t=>taskKey(t)===id));
      if(stopRef.current==='unconfirmed' && stoppedSnapshot(snap)){setStop('stopped');setInvite(null);setConnecting(false);setActionError(null);setUncertainConnection(null);}
      if (!connectSubmission.current&&(snap.connectionError || snap.busy === false || snap.activeSession || snap.pendingFingerprint)) setConnecting(false);
      if (snap.hostShortAvailable===false || snap.pendingApproval || snap.pendingPairing || snap.busy===false) setInvite(null);
    },
    [store,setStop,setSelectedTaskId,retainTask,setActiveTab],
  );
  const assistancePending = stopPhase==='unconfirmed' || busy || invite !== null || connecting ||
    activeSession !== null || pendingApproval !== null || pendingFingerprint !== null || !!pendingPairing || !!uncertainConnection;
  const updateBlocked = assistancePending || hasSharedWork || sharedConnecting || !!pendingOperation || stopPhase==='stopping';
  const {read:refreshSnapshot, retire:retireSnapshot, error:observationError, events:nativeEvents} = useDesktopSnapshot({
    bridge,apply:applySnapshot,selected:selectedLog,stopping:stoppingRef,connected:runtimeConnected,watching:assistancePending,
  });
  const observedSnapshot=useSnapshotSelector(store,s=>s!==disconnectedFacts);
  const receivingIndicator=classifyReceiving(facts,{
    observed:observedSnapshot,observationFailed:!!observationError,nowMs,sharedRelayConnected,
    occupied:hasSharedWork||connecting||sharedConnecting||!!uncertainConnection||stopPhase==='stopping'||stopPhase==='unconfirmed',
    opening:!!invite&&facts.hostInviteEditable!==true,
  });
  // A background reconciliation cannot replace a deliberately initiated operation's error.
  const nativeNotice=facts.connectionError?describeDesktopError(facts.connectionError,'connection'):null;
  const normalLocalEnd=localEndConfirmed||(!activeSession&&!busy&&!pendingApproval&&!pendingPairing&&!pendingFingerprint&&!sharedConnecting&&sharedModel.noticeKind==='confirmed');
  const expectedEnd=normalLocalEnd&&(nativeNotice?.code==='SESSION_REVOKED'||nativeNotice?.reason==='PAIRING_NOT_CONFIRMED');
  const actionError = operationError;
  const nativeError=expectedEnd?null:nativeNotice;
  const observationNotice=observationError?describeDesktopError(observationError,'connection'):null;
  // A read failure is not a connection result. A newer successful snapshot
  // resolves this observation only; independent operation errors remain.
  const readNotice=observationNotice?.code==='TIMEOUT'||observationNotice?.code==='STATE_UNKNOWN'
    ?{title:'连接状态待核实',description:'正在读取本机状态，请勿重复提交。',tone:'status' as const}:observationNotice;
  const commandFor=(kind:ConnectionCommand['kind'],peer:string,shared=false,ownerSession?:string):ConnectionCommand=>({
    kind,peer,shared,ownerSession,beforeDirect:currentSnapshot.current.activeSession?.sessionId,
    beforeShared:currentSnapshot.current.preferredSharedSession,beforeError:currentSnapshot.current.connectionError,
  });
  const reconcileConnection=()=>{retireSnapshot();return refreshSnapshot(()=>!stoppingRef.current).catch(()=>null);};
  const connectionCommandError=(error:unknown,command:ConnectionCommand,epoch:number)=>{
    if(epoch!==connectionEpoch.current||stoppingRef.current)return;
    const notice=describeDesktopError(error,'connection');
    if(notice.code==='TIMEOUT'||notice.code==='STATE_UNKNOWN'){
      if(!connectionCommandSettled(command,currentSnapshot.current))setUncertainConnection({...command,receiptUnknown:true});
    }else setActionError(String(error));
  };
  const handleDeviceNameSave=useCallback(async(name:string)=>{
    if(!bridge.updateDeviceName)throw Error('当前桌面核心不支持编辑设备名。');
    const saved=await bridge.updateDeviceName(name);
    // A snapshot already in flight may contain the earlier name. The native
    // save receipt is authoritative: invalidate pre-mutation reads and obtain
    // a new snapshot without making a successful save depend on its delivery.
    retireSnapshot();
    patchFacts({localDeviceName:saved});
    void refreshSnapshot().catch(()=>{});
    return saved;
  },[bridge,refreshSnapshot,retireSnapshot,patchFacts]);

  const refreshAudit = async () => {
    try {
      const items = await bridge.listAuditEvents();
      patchFacts({auditEvents:items});
    } catch { /* The normal desktop snapshot retains the last confirmed audit. */ }
  };

  const handleGenerateInvite = async () => {
    if(stoppingRef.current||stopRef.current==='unconfirmed')return;
    setStop('idle');setLocalEndConfirmed(false);
    const generation=++inviteGeneration.current;
    setGeneratingInvite(true);
    try {
      setActionError(null);
      const res = await bridge.createInvite();
      if(generation!==inviteGeneration.current)return;
      retireSnapshot();
      setInvite({
        code: res.invite_code,
        deviceId: res.target_device_id,
        localFingerprint: res.local_fingerprint,
        expiresAt: res.expires_at,
        copied: false,
      });
      patchFacts({localFingerprint:res.local_fingerprint});
      // Keep the local operation identified until its native state is re-observed.
      await Promise.all([refreshSnapshot().catch(()=>{}),refreshAudit()]);
    } catch (err) {
      if(generation===inviteGeneration.current)setActionError(err instanceof Error ? err.message : '生成邀请码失败。');
    } finally {
      if(generation===inviteGeneration.current)setGeneratingInvite(false);
    }
  };

  const handleCopyInvite = async () => {
    if (!invite) return;
    if (!navigator.clipboard?.writeText) {
      setActionError('当前环境不支持自动复制，请手动复制协助码。');
      return;
    }
    try {
      await navigator.clipboard.writeText(formatDeviceInvite(publicAddress??invite.deviceId,invite.code));
      setActionError(null);
      setInvite(current=>current?.code===invite.code&&current.expiresAt===invite.expiresAt?{...current,copied:true}:current);
    } catch {
      setActionError('写入系统剪贴板失败，请手动复制协助码。');
    }
  };

  const refreshPage=async()=>{
    if(refreshing)return;
    setRefreshing(true);setRefreshRevision(value=>value+1);
    try{await refreshSnapshot();}catch(error){setActionError(String(error));}
    finally{setRefreshing(false);}
  };
  const handleHomeFavoriteConnect=async(row:FavoriteDevice,code?:string)=>{
    const api=bridge.shared;
    if(!api?.favoriteList||!api.favoriteConnect||!runtimeConnected||networkPolicy==='offline'||displayRelayStatus==='offline'||displayRelayStatus==='policy_blocked'||activeSession||hasSharedWork||busy||connecting||sharedConnecting||stoppingRef.current||stopRef.current==='unconfirmed'||sharedStopUnconfirmed||connectSubmission.current||uncertainConnection)return;
    setStop('idle');setLocalEndConfirmed(false);setActionError(null);setConnecting(true);setSharedConnecting(true);
    const command=commandFor('start',row.address,true),epoch=++connectionEpoch.current;
    connectSubmission.current=true;retireSnapshot();
    try{
      const fresh=await api.favoriteList();
      await connectFavoriteFromSnapshot({favoriteConnect:api.favoriteConnect},row,fresh,code,()=>epoch===connectionEpoch.current&&!stoppingRef.current&&stopRef.current!=='unconfirmed'&&currentSnapshot.current.runtimeConnected&&!currentSnapshot.current.activeSession&&currentSnapshot.current.networkPolicy!=='offline'&&currentSnapshot.current.relayStatus!=='policy_blocked'&&currentSnapshot.current.relayStatus!=='offline');
    }catch(error){if(epoch===connectionEpoch.current){setConnecting(false);setSharedConnecting(false);connectionCommandError(error,command,epoch);}}
    finally{connectSubmission.current=false;}
    if(epoch===connectionEpoch.current)await reconcileConnection();
  };

  const handleConnectCode = async (connection: DeviceInviteConnection) => {
    if(stoppingRef.current||stopRef.current==='unconfirmed'||sharedStopUnconfirmed||connectSubmission.current||uncertainConnection)return;
    if(bridge.startSharedConnect&&bridge.shared?.workspace){setActiveTab('assist');await handleSharedConnect(connection);return;}
    setStop('idle');setLocalEndConfirmed(false);setActionError(null);setConnecting(true);
    const command=commandFor('start',connection.deviceId),epoch=++connectionEpoch.current;
    connectSubmission.current=true;retireSnapshot();
    try{await bridge.startConnect(connection);}
    catch(error){setConnecting(false);connectionCommandError(error,command,epoch);}
    finally{connectSubmission.current=false;}
    if(epoch===connectionEpoch.current)await reconcileConnection();
  };

  const handleSharedConnect=async(connection:DeviceInviteConnection)=>{
    if(!bridge.startSharedConnect||stoppingRef.current||stopRef.current==='unconfirmed'||connectSubmission.current||uncertainConnection)return;
    setStop('idle');setLocalEndConfirmed(false);setActionError(null);setConnecting(true);setSharedConnecting(true);
    const command=commandFor('start',connection.deviceId,true),epoch=++connectionEpoch.current;
    connectSubmission.current=true;retireSnapshot();
    try{await bridge.startSharedConnect(connection);}
    catch(error){setConnecting(false);setSharedConnecting(false);connectionCommandError(error,command,epoch);}
    finally{connectSubmission.current=false;}
    if(epoch===connectionEpoch.current)await reconcileConnection();
  };
  const startApproval=()=>{if(approvalSubmittingRef.current||stoppingRef.current||stopRef.current==='unconfirmed'||uncertainConnection)return false;approvalSubmittingRef.current=true;setApprovalSubmitting(true);setActionError(null);return true;};
  const endApproval=()=>{approvalSubmittingRef.current=false;setApprovalSubmitting(false);};
  const handleConfirmFingerprint = async(confirm:boolean,remember?:boolean)=>{
    if(!pendingFingerprint||!startApproval())return;
    const id=pendingFingerprint.id;
    const command=commandFor('fingerprint',pendingFingerprint.peerDeviceId,!!(bridge.startSharedConnect&&bridge.shared?.workspace)),epoch=++connectionEpoch.current;
    retireSnapshot();
    try{
      if(remember===true)await bridge.confirmPeerFingerprint(id,confirm,true);else await bridge.confirmPeerFingerprint(id,confirm);
      if(epoch===connectionEpoch.current&&!stoppingRef.current){if(!confirm)setLocalEndConfirmed(true);setConnecting(confirm);if(confirm&&!connectionCommandSettled(command,currentSnapshot.current))setUncertainConnection(command);}
    }catch(err){if(confirm)connectionCommandError(err,command,epoch);else if(!stoppingRef.current)setActionError(String(err));}
    finally{if(epoch===connectionEpoch.current)await reconcileConnection();endApproval();}
  };
  const handleApprove = async(decision:SessionApprovalDecision)=>{
    if(!pendingApproval||!startApproval())return;
    const request=pendingApproval;
    const command=commandFor('approval',request.peerDeviceId,false,request.sessionId),epoch=++connectionEpoch.current;
    retireSnapshot();
    try{await bridge.approveIncomingSession({sessionId:request.sessionId,fingerprintVerified:true,...decision});if(epoch===connectionEpoch.current&&!stoppingRef.current&&!connectionCommandSettled(command,currentSnapshot.current))setUncertainConnection(command);}
    catch(err){connectionCommandError(err,command,epoch);}
    finally{if(epoch===connectionEpoch.current)await reconcileConnection();endApproval();}
  };
  const handleDeny = async()=>{
    if(!pendingApproval||!startApproval())return;
    retireSnapshot();
    try{await bridge.denyIncomingSession('owner_rejected');setLocalEndConfirmed(true);}
    catch(err){if(!stoppingRef.current)setActionError(err instanceof Error?err.message:'拒绝请求未确认。');}
    finally{if(!stoppingRef.current)await reconcileConnection();endApproval();}
  };
  const handleDisconnectImmediate=async()=>{
    if(stoppingRef.current)return;
    if(activeSession?.role==='controller')localPeerStops.current.add(activeSession.sessionId);
    stoppingRef.current=true;setStop('stopping');inviteGeneration.current++;setGeneratingInvite(false);connectionEpoch.current++;retireSnapshot();setActionError(null);
    try{await bridge.revokeActiveSession('immediate_disconnect');}
    catch(err){setActionError(err instanceof Error?err.message:'停止请求未确认。');}
    try{
      const snap=await refreshSnapshot();
      if(snap&&stoppedSnapshot(snap)){setInvite(null);setConnecting(false);setStop('stopped');setActionError(null);setUncertainConnection(null);}
      else setStop('unconfirmed');
    }catch{setStop('unconfirmed');}
    finally{stoppingRef.current=false;}
  };

  const handleUpdatePolicy = async (policy: NetworkPolicy) => {
    setActionError(null);
    const applied = await bridge.updateNetworkPolicy(policy);
    retireSnapshot();
    patchFacts({networkPolicy:applied,relayStatus:applied==='offline'?'offline':'disconnected'});
    await refreshSnapshot();
    await refreshAudit();
  };

  const handleUpdateRelayUrl = async (nextUrl: string) => {
    setActionError(null);
    const saved = await bridge.updateRelayUrl(nextUrl);
    retireSnapshot();
    patchFacts({relayUrl:saved,relayStatus:networkPolicy==='offline'?'offline':'disconnected'});
    await refreshAudit();
    return saved;
  };

  const handleUpdateStunEndpoint = async (value: string) => {
    if(!bridge.updateStunEndpoint) throw new Error('请更新 AgentLink 后使用自定义 STUN。');
    const saved=await bridge.updateStunEndpoint(value);
    retireSnapshot();patchFacts({stunEndpoint:saved});
    await refreshSnapshot();
    return saved;
  };
  const handleUpdateTurnEndpoint = async (endpoint:string,username:string,password:string) => {
    if(!bridge.updateTurnEndpoint)throw new Error('请更新 AgentLink 后使用 TURN。');
    const saved=await bridge.updateTurnEndpoint(endpoint,username,password);
    retireSnapshot();patchFacts({turnEndpoint:saved});await refreshSnapshot();return saved;
  };
  const handleCheckRelayHealth = async () => {
    setActionError(null);
    const next = await bridge.checkRelayHealth();
    retireSnapshot();patchFacts({relayStatus:next});
    await refreshAudit();
    return next;
  };

  const openLinkedTask=useCallback((reference:TaskReference):Promise<void>=>{
    const openTask=async(target:TaskReference):Promise<void>=>{
      const snapNow=store.getSnapshot();
      const session=snapNow.activeSession?.role==='controller'?snapNow.activeSession:null;
      const sessionId=session?.sessionId??null;
      const assertActive=()=>{if(!sessionId||lastSession.current!==sessionId||stoppingRef.current||stopRef.current==='unconfirmed')throw Error('会话已变化或停止结果待确认')};
      assertActive();
      if(!session||!sessionId)throw Error('会话已变化或停止结果待确认');
      const liveOperational=operational(session,snapNow.runtimeConnected&&snapNow.networkPolicy!=='offline'&&stopRef.current!=='stopping'&&stopRef.current!=='unconfirmed');
      const taskRows=snapNow.tasks.filter(t=>t.sessionId===sessionId&&(!t.deviceId||t.deviceId===session.peerDeviceId));
      const scope=scopeDirectTasks(taskRows,sessionId,session.peerDeviceId);
      const task=await authorizeLinkedTask({sessionId,tasks:scope,open:openTask},target,async ref=>{
        assertActive();if(!operationAllowed(session,'task.history',liveOperational))throw Error('当前会话不能申请历史任务授权');
        return ref.requestId?directWorkspace.remoteRequestTaskHistoryByRequest(ref.requestId):directWorkspace.remoteRequestTaskHistory(ref.taskId);
      },async()=>{
        assertActive();
        const snap=await refreshSnapshot(()=>lastSession.current===sessionId&&!stoppingRef.current);
        if(snap?.activeSession?.sessionId!==sessionId)throw Error('不能确认当前会话；请选择实际任务');
        return scopeDirectTasks(snap.tasks,sessionId,session.peerDeviceId);
      });
      assertActive();setSelectedTaskId(task.sessionId+':'+task.taskId);setDirectSection('tasks');
    };
    return openTask(reference);
  },[store,directWorkspace,refreshSnapshot,setSelectedTaskId]);

  const isWorkspace=activeTab==='assist'&&(activeSession?.role==='controller'||hasSharedWork&&!!sharedCurrent);
  const inlineSessionControls=!!(isWorkspace&&(activeSession?.role==='controller'&&stopPhase!=='stopping'&&stopPhase!=='unconfirmed'||!activeSession&&sharedCurrent&&!!bridge.shared?.workspace&&!sharedStopUnconfirmed&&!sharedModel.stopPending));
  const pauseHost=async()=>{
    if(!activeSession||activeSession.role!=='host')return;
    setPausePending(true);
    try{await bridge.setHostNewOperationsPaused(activeSession.sessionId,!activeSession.newOperationsPaused);retireSnapshot();await refreshSnapshot();}
    catch(e){setActionError(String(e));try{await refreshSnapshot();}catch{/* keep last confirmed snapshot */}}
    finally{setPausePending(false);}
  };
  const sameShared=sharedCurrent?.session_id===sharedStopId?sharedCurrent:null;
  const directCaution=stopPhase==='stopping'||stopPhase==='unconfirmed'||!directOperational||directState==='paused';
  const directWarning=[
    directState==='paused'?'已批准的操作仍可继续，可查询、取消或立即断开。':activeSession?.readiness?.target_admission==='unknown'?'目标端新操作状态待核实。':null,
    activeSession?.rpcQueue&&activeSession.rpcQueue.waiting>0?'有 '+activeSession.rpcQueue.waiting+' 项请求正在排队，仍可立即断开。':null,
  ].filter(Boolean).join(' · ');
  const directSessionControls=(activeSession||stopPhase==='stopping'||stopPhase==='unconfirmed')&&<SessionControlBar
      label="当前活跃会话控制"
      state={stopPhase==='stopping'?'正在停止协助':stopPhase==='unconfirmed'?'无法确认会话是否已停止':directState==='revoked'?'授权已撤销':directState==='expired'?'授权已到期':directState==='paused'?'已暂停新操作':directOperational?'协助进行中':'连接状态待核实'}
      untilDisconnect={activeSession?.untilDisconnect}
      peer={activeSession?.peerAlias}
      expiresAt={activeSession?.expiresAt}
      capabilities={activeSession?.capabilities.map(c=>CAPABILITY_LABELS[c])}
      caution={directCaution} warning={directWarning||undefined}
      details={<>{activeSession?.peerDeviceId&&<p className="break-all">设备 ID：{pairingDeviceId(activeSession.peerDeviceId,activeSession.peerPublicAddress)}</p>}{activeSession?.role==='host'&&resources?.project_root&&<p className="break-all">授权目录：{displayPath(resources.project_root)}</p>}{activeSession?.role==='host'&&activeSession.capabilities.includes('network_forward')&&<p className="text-sm">网络转发按服务单独批准。暂停或断开会关闭转发，恢复后不会自动重开。</p>}{activeSession?.role==='host'&&bridge.shared?.rememberController&&<RememberController key={activeSession.sessionId} sessionId={activeSession.sessionId} known={!!activeSession.knownPeer} onRemember={bridge.shared.rememberController}/>}</>}
      actions={activeSession?.role==='host'&&<Button variant="secondary" size="sm" disabled={pausePending||stopPhase==='stopping'||stopPhase==='unconfirmed'} onClick={()=>void pauseHost()}>{activeSession.newOperationsPaused?'恢复新操作':'暂停新操作'}</Button>}
      stopPending={stopPhase==='stopping'}
      stopLabel={stopPhase==='stopping'?'正在停止…':stopPhase==='unconfirmed'?'重试停止':'断开连接'}
      onStop={()=>void handleDisconnectImmediate()}
    />;
  const sharedSessionControls=hasSharedWork&&<SessionControlBar label="已连接设备控制"
      state={sharedStopUnconfirmed?'协助停止待确认':sharedAuthority?.state==='expired'?'授权已到期':sharedAuthority?.state==='revoked'?'授权已撤销':sharedAuthority?.state==='paused'?'已暂停新操作':sharedOperational||!sharedCurrent&&sharedModel.available?'正在协助另一台设备':'连接状态待核实'}
      peer={sameShared?sharedModel.deviceLabels[sameShared.target_device_id]??sameShared.target_alias??sameShared.target_fingerprint.slice(0,12):undefined}
      untilDisconnect={sameShared?.until_disconnect}
      expiresAt={sameShared?.expires_at}
      capabilities={sameShared?.granted_capabilities.map(c=>CAPABILITY_LABELS[c])}
      caution={sharedStopUnconfirmed||!sharedModel.available||!!sharedCurrent&&!sharedOperational||sharedAuthority?.state==='paused'}
      warning={sharedStopUnconfirmed?'已禁止对此会话发起新操作，可重试停止。':sharedAuthority?.state==='paused'?'已暂停新请求，可停止已开启操作。':!sameShared&&sharedModel.sessions.length>0?sharedModel.sessions.length+' 个活跃协助，请选择设备':undefined}
      details={sameShared?<p className="break-all">目标指纹：{sameShared.target_fingerprint} · {sameShared.transport_mode==='wss'?'WSS':'HTTPS 轮询'}</p>:sharedStopUnconfirmed?<p>先前的协助会话</p>:undefined}
      stopLabel={sharedModel.stopPending?'正在确认…':sharedStopUnconfirmed?'重试停止协助':'断开连接'}
      stopPending={sharedModel.stopPending}
      onStop={sharedStopId?()=>{localPeerStops.current.add(sharedStopId);void sharedModel.stop(sharedStopId);}:undefined}
    />;
  const sessionControls=<>{directSessionControls}{sharedSessionControls}</>;
  // Normal outgoing controls live only in the assistance workbench. Incoming
  // control and uncertain stop recovery stay reachable regardless of page.
  // `busy` describes both starting a local receiving route and an outgoing
  // connection; it is not evidence of which operation the user requested.
  // Keep no-session status/stop actions in the existing home title area. A
  // transient busy snapshot must never insert a new row above the launcher.
  const showAssistHome=activeTab==='assist'&&!activeSession&&!hasSharedWork;
  const homeCanShowControls=showAssistHome&&!pendingPairing&&!pendingApproval&&!pendingFingerprint&&!pendingOperation;
  const homeStopControl=homeCanShowControls&&(stopPhase==='stopping'||stopPhase==='unconfirmed');
  const homePendingAction=homeStopControl?(stopPhase==='stopping'?'stopping':'stop-unconfirmed'):
    homeCanShowControls&&(connecting||sharedConnecting||!!uncertainConnection)?'connect':
    homeCanShowControls&&busy&&!hostInviteEditable&&!generatingInvite&&!invite?'verify':undefined;
  const hostWorkspace=activeTab==='assist'&&activeSession?.role==='host';
  // Ordinary session controls live beside the peer card, never in the global
  // navigation toolbar. Owners away from the receiving page retain one direct
  // emergency stop in the rail; unresolved receipts still get a recovery strip.
  const hostAway=activeSession?.role==='host'&&!hostWorkspace;
  const hostShortcut=hostAway?<Button variant="danger" size="sm" aria-label={stopPhase==='unconfirmed'?'重试停止':'断开连接'} tooltip={stopPhase==='unconfirmed'?'重试停止协助':'立即停止当前协助'} disabled={stopPhase==='stopping'} onClick={()=>void handleDisconnectImmediate()}><Power size={17} aria-hidden="true"/></Button>:undefined;
  const showRecoveryDirect=(stopPhase==='stopping'||stopPhase==='unconfirmed')&&!homeStopControl&&!hostWorkspace&&!hostAway;
  const showRecoveryShared=sharedStopUnconfirmed||sharedModel.stopPending||(showSessionWorkspace&&hasSharedWork&&!inlineSessionControls);
  const sessionNotices=<>
    {(showRecoveryDirect||showRecoveryShared)&&<div className="session-recovery-strip">{showRecoveryDirect&&directSessionControls}{showRecoveryShared&&sharedSessionControls}</div>}
    {!pendingOperation&&!pendingApproval&&!pendingFingerprint&&pendingPairing&&<WaitingPairingStatus key={pendingPairing.routeId} request={pendingPairing} stopping={stopPhase==='stopping'} stopUnconfirmed={stopPhase==='unconfirmed'} onStop={()=>void handleDisconnectImmediate()}/>}
    {sharedModel.notice&&sharedModel.noticeKind==='unconfirmed'&&<p role="status" className="px-4 py-2 text-sm">{sharedModel.notice}</p>}
    {(stopPhase==='stopped'||sharedModel.noticeKind==='confirmed')&&<DisconnectNotice remoteAcknowledged={stopPhase!=='stopped'&&sharedModel.stopRemoteAcknowledged} onDismiss={()=>{if(!activeSession&&!pendingApproval&&!pendingFingerprint&&!pendingPairing&&!busy)setLocalEndConfirmed(true);if(stopRef.current==='stopped')setStop('idle');sharedModel.dismissConfirmedNotice();}}/>}
  </>;
  return <NetworkSessionContext.Provider value={networkSession}><AppShell theme={preference}
    updateBadge={<UpdateBadge update={update} installBlocked={updateBlocked}/>}
    sessionShortcut={hostShortcut}
    toolbar={<GlobalToolbar localDeviceName={localDeviceName} runtimeConnected={runtimeConnected} relayStatus={displayRelayStatus} receivingIndicator={receivingIndicator} preference={preference} onTheme={setPreference} canGoBack={pageHistory.index>0} canGoForward={pageHistory.index<pageHistory.pages.length-1} onBack={()=>navigateHistory(-1)} onForward={()=>navigateHistory(1)} onRefresh={()=>void refreshPage()} refreshing={refreshing}/>}
    sessionControls={sessionNotices} activeTab={activeTab}
    workspace={isWorkspace} internalHeading={hostWorkspace||activeTab==='assist'&&!activeSession&&!hasSharedWork||activeTab==='audit'||activeTab==='ai'||activeTab==='settings'||activeTab==='plugins'&&runtimeConnected&&!!bridge.plugins||activeTab==='favorites'&&runtimeConnected&&!!bridge.shared?.devices} onNavigate={setActiveTab} onIdentity={showIdentity}
    overlays={<>
      {peerDisconnect&&!pendingOperation&&!pendingApproval&&!pendingFingerprint&&<PeerDisconnectDialog key={peerDisconnect.sessionId} info={peerDisconnect} onDismiss={()=>setPeerDisconnect(null)}/>}
      {pendingOperation && <OperationDialog key={pendingOperation.id} operation={pendingOperation} blocked={stopPhase==='unconfirmed'} stopping={stopPhase==='stopping'} onStop={()=>void handleDisconnectImmediate()} onDecision={async(confirm,readMode)=>{if(stopRef.current==='unconfirmed'||stoppingRef.current)return;try{await bridge.confirmOperation(pendingOperation.id,confirm,readMode);retireSnapshot();if(!stoppingRef.current)await refreshSnapshot(()=>!stoppingRef.current);}catch(e){if(!stoppingRef.current)setActionError(String(e));}}}/>}
      {!pendingOperation&&pendingApproval&&<ApprovalModal request={pendingApproval} submitting={approvalSubmitting||!!uncertainConnection||stopPhase==='unconfirmed'} stopUnconfirmed={stopPhase==='unconfirmed'} stopping={stopPhase==='stopping'} onApprove={decision=>void handleApprove(decision)} onDeny={()=>void handleDeny()} onStop={()=>void handleDisconnectImmediate()}/>}
      {!pendingOperation&&!pendingApproval&&pendingFingerprint&&<PairingDialog request={pendingFingerprint} submitting={approvalSubmitting||!!uncertainConnection} stopping={stopPhase==='stopping'} stopUnconfirmed={stopPhase==='unconfirmed'} onDecision={(confirm,remember)=>void handleConfirmFingerprint(confirm,remember)} onStop={()=>void handleDisconnectImmediate()}/>}
    </>}>
          <ConnectionNotice source="global-action" error={actionError??''}/>
          <Notification source="native-connection" content={nativeError} resolved={!nativeError&&!!(activeSession||preferredSharedSession)}/>
          <Notification source="connection-observation" content={readNotice} resolved={!observationError}/>
          <Notification source="connection-command-receipt" content={uncertainConnection?.receiptUnknown?{title:'连接结果待核实',description:'请等待原请求的确认，或停止等待后再连接。',tone:'status'}:null} resolved={!uncertainConnection?.receiptUnknown}/>
          <OperationNotice source="software-update" error={update.error} context="update" snapshot/>
          {activeSession?.role === 'controller' && stopPhase!=='stopping'&&stopPhase!=='unconfirmed' && <div hidden={!showSessionWorkspace}><section aria-label="当前协助工作台" className="direct-workspace" data-task-view={directSection==='tasks'}>
            <WorkspaceHeaderSlot store={store} session={activeSession} section={directSection} actions={sessionControls} onNavigate={navigateDirectSection}/>
            <div className="workspace-scroll-region" data-fixed-header={directSection!=='tasks'} data-section={directSection} role="region" aria-label="当前工作区内容" tabIndex={directSection!=='tasks'?0:undefined}>
            {directSection==='overview'&&<OverviewDashboardSlot store={store} session={activeSession} onNavigate={navigateDirectSection} available={directOperational}/>}
            {directSection==='history'&&<HistoryAuditSlot store={store} sessionId={activeSession.sessionId}/>}
            <RemoteWorkspaceSlot store={store} session={activeSession} bridge={directWorkspace} section={directSection} taskViewMode={taskViewMode} selectedTaskId={selectedTaskId} onNavigate={navigateDirectSection} remoteAvailable={directOperational} openLinkedTask={openLinkedTask} onTask={() => setDirectSection('tasks')}/>
            </div>
          </section></div>}
          {showAssistHome && (
            <AssistHome
              runtimeConnected={runtimeConnected}
              localDeviceId={localDeviceId}
              publicAddress={publicAddress}
              numericAddressSupported={!!bridge.publicDeviceAddress}
              onStopWaiting={hostInviteEditable?handleDisconnectImmediate:undefined}
              pendingAction={homePendingAction}
              onAbortPending={handleDisconnectImmediate}
              longTermControl={runtimeConnected&&bridge.shared?.hostCode?<HostAssistanceCode api={bridge.shared} publicAddress={publicAddress} disabled={networkPolicy==='offline'||displayRelayStatus==='policy_blocked'||connecting||sharedConnecting||!!uncertainConnection||stopPhase==='stopping'||stopPhase==='unconfirmed'||busy&&!hostInviteEditable}/>:undefined}
              canEditHostInvite={hostInviteEditable && !connecting && !sharedConnecting && !uncertainConnection && stopPhase!=='stopping' && stopPhase!=='unconfirmed'}
              connecting={connecting||sharedConnecting}
              busy={busy || connecting || sharedConnecting || !!uncertainConnection || stopPhase==='stopping'||stopPhase==='unconfirmed'}
              relayStatus={displayRelayStatus}
              invite={invite}
              actionError={null}
              onGenerateInvite={handleGenerateInvite}
              onCopyInvite={handleCopyInvite}
              onConnectCode={handleConnectCode}
              initialFavoriteDraft={transferredFavoriteDraft.current??undefined}
              onInitialDraftConsumed={consumeFavoriteDraft}
              favoritesApi={runtimeConnected?bridge.shared:undefined}
              refreshRevision={refreshRevision}
              onInspectFavorite={inspectFavorite}
              onConnectFavorite={bridge.shared?.favoriteConnect?handleHomeFavoriteConnect:undefined}
            />
          )}
          {showSessionWorkspace&&!activeSession&&hasSharedWork&&bridge.shared&&
            <SharedWorkspaceSlot store={store} model={sharedModel} api={bridge.shared} pickLocalPath={bridge.pickLocalPath} localBrowser={bridge.localBrowser} remoteAllowed={networkPolicy!=='offline'} controls={inlineSessionControls?<>{sharedCurrent&&sharedOperational&&<CurrentFavoriteButton api={bridge.shared} sessionId={sharedCurrent.session_id} deviceId={sharedCurrent.target_device_id}/>}<div className="toolbar-sessions">{sessionControls}</div></>:undefined}/>}
          {hostWorkspace&&activeSession&&<section aria-label="接受协助工作台" className="host-workspace-layout" key={activeSession.sessionId}>
            <WorkspaceOverview session={activeSession} label="当前连接" actions={<>
              {bridge.shared&&directOperational&&<CurrentFavoriteButton api={bridge.shared} sessionId={activeSession.sessionId} deviceId={activeSession.peerDeviceId}/>}
              {directSessionControls}
            </>}/>
            <HostWorkspaceDashboard session={activeSession} directory={resources?.project_root} connected={runtimeConnected} read={bridge.listIncomingOperations} onViewHistory={()=>setActiveTab('audit')}/>
          </section>}
          {activeTab==='ai'&&<AiAccess/>}
          {activeTab==='plugins'&&(runtimeConnected&&bridge.plugins
            ? <PluginCenter api={bridge.plugins} networkAllowed={networkPolicy!=='offline'&&networkPolicy!=='relay-only'} remoteAllowed={networkPolicy==='auto'||networkPolicy==='lan-direct'||networkPolicy==='p2p-direct'}/>
            : <p className="empty-state">{runtimeConnected?'当前桌面核心不支持插件管理。':'插件中心需要连接桌面核心。'}</p>)}
          {activeTab==='favorites'&&(runtimeConnected&&bridge.shared?.devices?<FavoritesDevicePage api={bridge.shared}
            onInspect={inspectFavorite}
            onConnecting={draft=>{transferredFavoriteDraft.current=draft??null;setLocalEndConfirmed(false);setActiveTab('assist');setSharedConnecting(true);}}
            connectionDisabled={networkPolicy==='offline'||displayRelayStatus==='policy_blocked'||busy||connecting||sharedConnecting||!!uncertainConnection||!!activeSession||stopPhase==='stopping'||stopPhase==='unconfirmed'||sharedStopUnconfirmed}/>:<p className="empty-state">{runtimeConnected?'当前桌面核心不支持收藏设备管理。':'收藏设备需要连接桌面核心。'}</p>)}

          <TasksViewSlot store={store} bridge={bridge} session={activeSession} activeTab={activeTab} directSection={directSection} hasSharedWork={hasSharedWork}
            stopPhase={stopPhase} directObserve={directObserve} directCancel={directCancel} nativeEvents={nativeEvents}
            stopping={stoppingRef} selectedLog={selectedLog} selectedTaskId={selectedTaskId} taskViewMode={taskViewMode}
            onSelectTask={setSelectedTaskId} onBack={backToTasks} onNavigate={navigateDirectSection}
            refreshSnapshot={refreshSnapshot} retireSnapshot={retireSnapshot} setActionError={setActionError}/>

          {activeTab === 'audit' && <LazyIncomingHistory connected={runtimeConnected} read={bridge.listIncomingOperations}/>}

          {activeTab === 'settings' && <SettingsGroups activeGroup={settingsGroup} onGroupChange={setSettingsGroup} panes={{
            identity:<DeviceNameEditor name={runtimeConnected?localDeviceName??'未获取设备名':'桌面核心未连接'} fingerprint={runtimeConnected?localFingerprint:null} onSave={runtimeConnected&&localDeviceName&&bridge.updateDeviceName?handleDeviceNameSave:undefined}/>,
            network: <LazySettingsView
              runtimeConnected={runtimeConnected}
              networkPolicy={networkPolicy}
              relayUrl={relayUrl}
              stunEndpoint={stunEndpoint}
              turnEndpoint={turnEndpoint}
              onUpdateTurnEndpoint={bridge.updateTurnEndpoint?handleUpdateTurnEndpoint:undefined}
              onUpdateStunEndpoint={bridge.updateStunEndpoint?handleUpdateStunEndpoint:undefined}
              relayStatus={displayRelayStatus}
              enterpriseLocked={enterpriseLocked}
              connectionActive={updateBlocked}
              enterpriseLockReason={enterpriseLockReason}
              onUpdatePolicy={handleUpdatePolicy}
              onUpdateRelayUrl={handleUpdateRelayUrl}
              onCheckRelayHealth={handleCheckRelayHealth}
            />,
            sharing: resources ? <ResourceSettings pickLocalPath={bridge.pickLocalPath} resources={resources} disabled={updateBlocked} onSave={async (next) => { await bridge.configureResources(next); retireSnapshot();const snap=await refreshSnapshot();return snap?.resources?.project_root; }} /> : null,
            updates: <UpdatePanel update={update} policy={networkPolicy} disabled={updateBlocked} unavailableReason={updateUnavailableReason}/>,
          }}/>}
  </AppShell><ReleaseNotesAfterUpgrade enabled={!providedBridge&&isTauri()} canShow={runtimeConnected&&!updateBlocked&&!pendingApproval&&!pendingFingerprint&&!pendingPairing&&!pendingOperation}/></NetworkSessionContext.Provider>;
}

function WorkspaceHeaderSlot({store,session,section,actions,onNavigate}:{store:SnapshotStore;session:ActiveSession;section:WorkspaceSection;actions:React.ReactNode;onNavigate:(section:WorkspaceSection)=>void}){
  const route=useSnapshotSelector(store,s=>overviewTransferFacts(session.sessionId,s.transfers).route??'');
  const facts=useMemo<OverviewFacts>(()=>route?{route,routeDetail:'来自本次文件传输回执'}:{},[route]);
  return <>{section==='tasks'?<TaskWorkbenchHeader peer={session.peerAlias} onReturn={()=>onNavigate('overview')} controls={<>{actions}<WorkspaceToolsMenu capabilities={session.capabilities} section={section} onSelect={onNavigate} onIntent={preloadWorkspaceSection} historyAvailable/></>}/>:<div className="workspace-header-group"><WorkspaceOverview session={session} actions={actions} facts={facts} hasTabs/>
    <WorkspaceTabs capabilities={session.capabilities} section={section} onSelect={onNavigate} onIntent={preloadWorkspaceSection} historyAvailable endContent={<WorkspaceDuration session={session}/>}/></div>}</>;
}

function OverviewDashboardSlot({store,session,onNavigate,available}:{store:SnapshotStore;session:ActiveSession;onNavigate:(section:WorkspaceSection)=>void;available:boolean}){
  const transfers=useSnapshotSelector(store,selectTransfers);
  const tasks=useSnapshotSelector(store,selectTasks);
  const audit=useSnapshotSelector(store,selectAudit);
  const currentTasks=useMemo(()=>tasks.filter(t=>t.sessionId===session.sessionId&&(!t.deviceId||t.deviceId===session.peerDeviceId)),[tasks,session.sessionId,session.peerDeviceId]);
  const facts=useMemo(()=>overviewTransferFacts(session.sessionId,transfers),[session.sessionId,transfers]);
  const events=useMemo(()=>workspaceEvents(session.sessionId,[],audit),[session.sessionId,audit]);
  const summaries=useMemo(()=>currentTasks.map(t=>({id:t.id,name:t.name,state:t.state})),[currentTasks]);
  return <WorkspaceDashboard session={session} facts={facts} transfers={transfers} tasks={summaries} events={events} onNavigate={onNavigate} available={available}/>;
}

function HistoryAuditSlot({store,sessionId}:{store:SnapshotStore;sessionId:string}){
  const audit=useSnapshotSelector(store,selectAudit);
  const filtered=useMemo(()=>audit.filter(e=>e.scope?.session_id===sessionId),[audit,sessionId]);
  return <LazyActivityTimeline key={sessionId} sessionId={sessionId} audit={filtered}/>;
}

function RemoteWorkspaceSlot({store,session,bridge,section,taskViewMode,selectedTaskId,onNavigate,remoteAvailable,openLinkedTask,onTask}:{store:SnapshotStore;session:ActiveSession;bridge:ComponentProps<typeof RemoteWorkspace>['bridge'];section:WorkspaceSection;taskViewMode:'list'|'detail';selectedTaskId:string|null;onNavigate:(section:WorkspaceSection)=>void;remoteAvailable:boolean;openLinkedTask:(reference:TaskReference)=>Promise<void>;onTask:()=>void}){
  const transfers=useSnapshotSelector(store,selectTransfers);
  const tasks=useSnapshotSelector(store,selectTasks);
  const currentTasks=useMemo(()=>tasks.filter(t=>t.sessionId===session.sessionId&&(!t.deviceId||t.deviceId===session.peerDeviceId)),[tasks,session.sessionId,session.peerDeviceId]);
  const compactTaskDetail=taskViewMode==='detail'&&currentTasks.some(t=>taskKey(t)===selectedTaskId);
  const taskLinks=useMemo<TaskLinks>(()=>({sessionId:session.sessionId,tasks:scopeDirectTasks(currentTasks,session.sessionId,session.peerDeviceId),open:openLinkedTask}),[currentTasks,session.sessionId,session.peerDeviceId,openLinkedTask]);
  return <div className="remote-workspace-content" hidden={section==='overview'}><RemoteWorkspace compactTaskDetail={compactTaskDetail} onNavigate={onNavigate} taskLinks={taskLinks} key={session.sessionId} bridge={bridge} session={session} remoteAvailable={remoteAvailable} transfers={transfers} section={section} onTask={onTask}/></div>;
}

function SharedWorkspaceSlot({store,...props}:{store:SnapshotStore}&Omit<ComponentProps<typeof SharedWorkspaceView>,'audit'>){
  const audit=useSnapshotSelector(store,selectAudit);
  return <SharedWorkspaceView {...props} audit={audit}/>;
}

/** Always mounted at App level so selection, cursor and catch-up effects run on
 * the exact same lifetimes as before, while their state/renders stay local. */
function TasksViewSlot({store,bridge,session,activeTab,directSection,hasSharedWork,stopPhase,directObserve,directCancel,nativeEvents,stopping:stoppingRef,selectedLog,selectedTaskId,taskViewMode,onSelectTask,onBack,onNavigate,refreshSnapshot,retireSnapshot,setActionError}:{
  store:SnapshotStore;bridge:DesktopBridge;session:ActiveSession|null;activeTab:NavTab;directSection:WorkspaceSection;hasSharedWork:boolean;
  stopPhase:'idle'|'stopping'|'unconfirmed'|'stopped';directObserve:boolean;directCancel:boolean;nativeEvents:boolean;
  stopping:RefObject<boolean>;selectedLog:RefObject<{id:string;sessionId:string}|null>;selectedTaskId:string|null;taskViewMode:'list'|'detail';
  onSelectTask:(id:string|null)=>void;onBack:()=>void;onNavigate:(section:WorkspaceSection)=>void;
  refreshSnapshot:(current?:()=>boolean)=>Promise<AppStateSnapshot|null>;retireSnapshot:()=>void;setActionError:(value:string|null)=>void;
}){
  const tasks=useSnapshotSelector(store,selectTasks);
  const sessionId=session?.sessionId??null;
  const sessionRole=session?.role;
  const peerDeviceId=session?.peerDeviceId;
  const [logCatchup,setLogCatchup]=useState(false);
  const [logNotice,setLogNotice]=useState('');
  const latestTaskRequest=useRef<string|null>(null);
  const currentTasks=useMemo(()=>sessionRole==='controller'
    ?tasks.filter(t=>t.sessionId===sessionId&&(!t.deviceId||t.deviceId===peerDeviceId)):[],
    [tasks,sessionId,sessionRole,peerDeviceId]);
  const selectedCurrent=currentTasks.find(t=>taskKey(t)===selectedTaskId);
  const refreshTask=selectedTaskId?selectedCurrent:currentTasks[0];
  const showingTaskView=activeTab==='assist'&&sessionRole==='controller'&&directSection==='tasks';
  const logSelection=showingTaskView?(selectedTaskId?selectedCurrent:currentTasks[0]):undefined;
  const logId=logSelection?.id;
  const logSessionId=logSelection?.sessionId;
  const selection=useMemo(()=>logId&&logSessionId?{id:logId,sessionId:logSessionId}:null,[logId,logSessionId]);
  const selectedLogKey=selection?taskKey(selection):null;
  useLayoutEffect(()=>{selectedLog.current=selection;},[selectedLog,selection]);
  useEffect(()=>{
    setLogCatchup(false);setLogNotice('');
    if(!selectedLogKey)return;
    let current=true;
    void refreshSnapshot(()=>current&&!stoppingRef.current).catch(error=>{if(current)setActionError(String(error));});
    return()=>{current=false;};
  },[selectedLogKey,refreshSnapshot,stoppingRef,setActionError]);
  const refreshTaskId=refreshTask?.id;
  const refreshSessionId=refreshTask?.sessionId;
  useEffect(() => {
    if (!showingTaskView || !directObserve||sessionRole !== 'controller'||stopPhase==='stopping'||stopPhase==='unconfirmed') return;
    if (!refreshTaskId||!refreshSessionId||refreshSessionId!==sessionId) return;
    let stopped = false;
    let running=false, wakePending=false;
    let timer: number | undefined;
    const schedule=(delay:number)=>{
      window.clearTimeout(timer);
      if(!stopped&&!stoppingRef.current&&isWindowVisible())timer=window.setTimeout(()=>void refresh(),delay);
    };
    const refresh = async () => {
      if(stopped||stoppingRef.current||!isWindowVisible())return;
      if(running){wakePending=true;return;}
      running=true;
      let more=false;
      const key=refreshSessionId+':'+refreshTaskId;
      const latest=latestTaskRequest.current===key;
      if(latest)latestTaskRequest.current=null;
      try {
        const result=latest?await bridge.remoteRefreshTask(refreshTaskId,refreshSessionId,true):await bridge.remoteRefreshTask(refreshTaskId,refreshSessionId);
        if(!stopped) {
          more=!!result?.has_more;
          setLogCatchup(more);
          if(latest)setLogNotice(result?.latest_unavailable?'目标端版本不支持定位最新日志，仍按顺序追赶。':more?'已跳至最新日志附近，正在追赶。':'已定位最新日志窗口。');
          if(!nativeEvents)await refreshSnapshot(()=>!stopped&&!stoppingRef.current);
        }
      }
      catch (error) { if (!stopped) {setLogCatchup(false);setActionError(String(error));} }
      finally{
        running=false;
        const delay=wakePending?0:more?25:1500;
        wakePending=false;
        schedule(delay);
      }
    };
    const unsubscribe=subscribeWindowActivity(activity=>{
      if(activity==='hidden'){window.clearTimeout(timer);wakePending=false;}
      else if(activity==='foreground'){
        if(running)wakePending=true;
        else schedule(0);
      }
    });
    void refresh();
    return () => { stopped = true; unsubscribe(); window.clearTimeout(timer); };
  }, [showingTaskView, directObserve,sessionId, sessionRole, refreshTaskId,refreshSessionId,stopPhase, bridge,refreshSnapshot,nativeEvents,stoppingRef,setActionError]);

  const handleCancelTask = async (id: string) => {
    try {
      setActionError(null);
      const task=currentTasks.find(t=>taskKey(t)===id);
      if(!task||task.historyReadOnly||!sessionId||!directCancel||stoppingRef.current)return;
      await bridge.cancelTask(task.id,task.sessionId);retireSnapshot();
      await refreshSnapshot();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '取消任务失败。');
    }
  };
  return showingTaskView && (!hasSharedWork||!!session) ? <LazyTasksAndTransfersView
    hideHeading
    tasks={currentTasks}
    selectedTaskId={selectedTaskId}
    taskViewMode={taskViewMode} onBack={onBack} onReturnWorkspace={()=>onNavigate('overview')}
    onSelectTask={onSelectTask}
    onCancelTask={(id) => void handleCancelTask(id)} canCancel={directCancel}
    logCatchup={logCatchup}
    logNotice={logNotice}
    onJumpToLatest={directObserve?task=>{latestTaskRequest.current=taskKey(task);setLogNotice('正在定位最新日志…');}:undefined}
    onReadAt={directObserve?async(task,offset)=>bridge.remoteReadTaskLogAt(task.id,task.sessionId,offset):undefined}
    onSearchLogs={directObserve?async(task,request)=>bridge.remoteSearchTaskLogs(task.id,task.sessionId,request):undefined}
    onReadEarlier={directObserve?async(task,before)=>bridge.remoteReadTaskLogBefore(task.id,task.sessionId,before):undefined}
  /> : null;
}

export default App;
