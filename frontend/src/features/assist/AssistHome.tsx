import {AppTooltip} from '../../components/AppTooltip';
import {useDisplayClock} from '../desktop/displayClock';
import {remainingSeconds as until} from '../../lib/sessionClock';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ArrowRight, Check, Copy, Eye, EyeOff, RefreshCw, Power, KeyRound, Zap } from 'lucide-react';
import {PageHeader} from '../../components/layout/PageHeader';
import { Button,Input,IconButton } from '../../components/ui';
import { StatusIndicator,Card,CopyButton } from '@weimin96/wiui';
import { ConnectionNotice } from '../../components/ConnectionNotice';
import type { ActiveInvite, RelayStatus,SharedCliApi } from '../../lib/types';
import type {FavoriteConnectionDraft,FavoriteDevice} from '../../lib/favorites';
import {CommonDevices} from './CommonDevices';
import {parseDeviceInvite,validDeviceId,displayDeviceId,normalizeDeviceId,desktopAssistanceRequest,type DeviceInviteConnection} from '../../lib/deviceInvite';
import '../../components/filled-field.css';
import './assist-home.css';

interface AssistHomeProps {
  runtimeConnected: boolean;
  localDeviceId?:string|null;
  publicAddress?:string|null;
  numericAddressSupported?:boolean;
  longTermControl?:ReactNode;
  onStopWaiting?:()=>void|Promise<void>;
  pendingAction?:'connect'|'verify'|'stopping'|'stop-unconfirmed';
  onAbortPending?:()=>void|Promise<void>;
  busy?: boolean;
  connecting?:boolean;
  canEditHostInvite?: boolean;
  relayStatus: RelayStatus;
  invite: ActiveInvite | null;
  remainingSeconds?: number;
  actionError: string | null;
  onGenerateInvite: () => void | Promise<void>;
  onCopyInvite: () => void | Promise<void>;
  onManageLongTermCode?: () => void;
  onConnectCode: (connection: DeviceInviteConnection) => void | Promise<void>;
  initialFavoriteDraft?:FavoriteConnectionDraft;
  onInitialDraftConsumed?:(draft:FavoriteConnectionDraft)=>void;
  favoritesApi?:SharedCliApi;
  refreshRevision?:number;
  onInspectFavorite?:(sessionId:string)=>void;
  onConnectFavorite?:(row:FavoriteDevice,code?:string)=>void|Promise<void>;
}

type RequestKind = 'generate' | 'copy' | 'connect';

export function AssistHome({
  runtimeConnected, localDeviceId, publicAddress,numericAddressSupported,longTermControl, onStopWaiting,pendingAction,onAbortPending, busy = false, connecting=false, canEditHostInvite=false, relayStatus, invite, remainingSeconds: fixedSeconds, actionError,
  onGenerateInvite, onCopyInvite, onManageLongTermCode, onConnectCode,initialFavoriteDraft,onInitialDraftConsumed,favoritesApi,refreshRevision,onInspectFavorite,onConnectFavorite,
}: AssistHomeProps) {
  const now = useDisplayClock(!!invite && fixedSeconds===undefined);
  const remainingSeconds = fixedSeconds ?? until(invite?.expiresAt, now) ?? 0;
  const [deviceId,setDeviceId]=useState(()=>initialFavoriteDraft?.row.address??'');
  const [selectedFavorite,setSelectedFavorite]=useState<FavoriteDevice|null>(()=>initialFavoriteDraft?.row??null);
  const idField=useRef<HTMLInputElement>(null);
  const [invalidId,setInvalidId]=useState(false);
  const [inputCode, setInputCode] = useState(()=>initialFavoriteDraft?.code??'');
  // Receipt handoff is consumed after the form's first mount. Later requests
  // must never overwrite user edits; success naturally retires this form.
  useEffect(()=>{if(initialFavoriteDraft)onInitialDraftConsumed?.(initialFavoriteDraft);},[initialFavoriteDraft,onInitialDraftConsumed]);
  const [hideTemporary,setHideTemporary]=useState(false);
  const [showPeerCode,setShowPeerCode]=useState(false);
  useEffect(()=>{setHideTemporary(false);},[invite?.code]);
  const [invalid, setInvalid] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [pending, setPending] = useState<RequestKind | null>(null);
  const request = useRef<RequestKind | null>(null);
  const field = useRef<HTMLInputElement>(null);
  const blocked = !runtimeConnected || relayStatus === 'policy_blocked' || relayStatus === 'offline';
  const disabled = blocked || busy || pending !== null;
  const activeInvite = invite && remainingSeconds > 0 ? invite : null;
  const expired = !!invite && !activeInvite;
  const localId=runtimeConnected?(publicAddress??localDeviceId??activeInvite?.deviceId):null;
  const receiving=!!activeInvite||canEditHostInvite;
  const displayLocalId=localId?displayDeviceId(localId):'尚未连接';
  const longLocalId=!!localId&&displayLocalId.length>16;
  const run = async (kind: RequestKind, action: () => void | Promise<void>) => {
    if (request.current !== null) return;
    request.current = kind;
    setPending(kind);
    setFailure(null);
    try { await action(); }
    catch (error) { setFailure(error instanceof Error ? error.message : '请求未确认，请重试。'); }
    finally { request.current = null; setPending(null); }
  };
  const connect = () => {
    if (disabled || request.current) return;
    const code = inputCode.trim();
    if (!code) { setInvalid(true); field.current?.focus(); return; }
    if (!validDeviceId(deviceId)) {setInvalidId(true);idField.current?.focus();return;}
    const favorite=selectedFavorite;
    // Request acceptance is not an authorized session. Keep the masked
    // in-memory draft until success/unmount, explicit clearing or target switch.
    setShowPeerCode(false);
    if(favorite&&normalizeDeviceId(deviceId).toLowerCase()===normalizeDeviceId(favorite.address).toLowerCase()&&onConnectFavorite){
      void run('connect',()=>onConnectFavorite(favorite,code));return;
    }
    void run('connect', () => onConnectCode({deviceId:normalizeDeviceId(deviceId),inviteCode:code,...desktopAssistanceRequest()}));
  };

  const selectFavorite=(row:FavoriteDevice)=>{
    if(disabled)return;
    setSelectedFavorite(row);setDeviceId(row.address);setInputCode('');setShowPeerCode(false);setInvalidId(false);setInvalid(false);field.current?.focus();
  };
  const selectRecent=(address:string)=>{
    if(disabled)return;
    setSelectedFavorite(null);setDeviceId(address);setInputCode('');setShowPeerCode(false);setInvalidId(false);setInvalid(false);field.current?.focus();
  };
  const connectFavorite=(row:FavoriteDevice)=>{
    if(disabled||!onConnectFavorite)return;
    // The stored-code shortcut is a distinct attempt; never erase an
    // unrelated draft on a failed connection.
    setShowPeerCode(false);
    void run('connect',()=>onConnectFavorite(row));
  };
  // Keep status and cancel/retry in the existing title action slot rather
  // than inserting a block above the page. Confirmed receiving keeps its own
  // action and an in-flight stop can't briefly surface a second action.
  const headerAction=pendingAction&&onAbortPending?<div className="assist-header-status">
    {pendingAction==='stopping'?<Button size="sm" variant="outline" className="launch-stop" loading disabled aria-label="正在停止协助"><Power size={15} aria-hidden="true"/>正在停止…</Button>:
      <><StatusIndicator tone={pendingAction==='stop-unconfirmed'?'warning':'neutral'} loading={pendingAction==='connect'&&connecting}
        label={pendingAction==='connect'?'等待连接 / 核验':pendingAction==='verify'?'状态待核实':'停止状态待核实'}/>
        <Button size="sm" variant="danger" onClick={()=>void onAbortPending()}>{pendingAction==='stop-unconfirmed'?'重试停止':pendingAction==='verify'?'停止':'停止等待'}</Button></>}
    </div>:receiving&&onStopWaiting?<Button size="sm" variant="outline" className="launch-stop" aria-label="停止全部接收" disabled={blocked||pending!==null||!canEditHostInvite} onClick={()=>void onStopWaiting()}><Power size={15} aria-hidden="true"/>停止接收</Button>:undefined;
  return <div className="assist-launcher">
    <PageHeader title="远程协助" className="assist-home-heading" actions={headerAction}/>
    {!runtimeConnected && <p role="status" className="launch-notice">未连接桌面核心，请在桌面应用中连接。</p>}
    {relayStatus === 'policy_blocked' && <p role="alert" className="launch-error">当前网络策略不允许连接，请联系管理员。</p>}
    {runtimeConnected && relayStatus === 'offline' && <p role="status" className="launch-notice">当前处于离线策略，无法连接或生成协助码。</p>}
    <ConnectionNotice source="assist-local" error={failure??''}/>
    <ConnectionNotice error={actionError??''}/>

    <Card.Root variant="plain" padding="none" gap="none" className="assist-identity-grid" aria-label="本机设备和协助码">
      <section className="assist-identity-cell assist-id-cell" aria-labelledby="accept-assist-heading">
        <header className="assist-cell-heading"><h2 id="accept-assist-heading">本机设备 ID</h2>{numericAddressSupported&&!publicAddress&&localId&&<span className="launch-state">完整 ID</span>}</header>
        <div className="assist-well launch-local-id">
          <AppTooltip content={longLocalId?localId:undefined}><code aria-label="本设备 ID" data-full-id={longLocalId||undefined} tabIndex={longLocalId?0:undefined}>{displayLocalId}</code></AppTooltip>
          {localId&&<CopyButton value={localId} size="xs" variant="outline" label="复制" copiedLabel="已复制" errorLabel="失败" resetAfterMs={1800} className="launch-id-copy" aria-label="复制 ID" onCopy={()=>setFailure(null)} onError={()=>setFailure('无法自动复制，请手动复制设备 ID。')}/> }
        </div>
      </section>
      <section className="assist-identity-cell launch-temporary" aria-label="临时协助码">
        <header className="assist-cell-heading assist-code-heading">
          <div className="assist-code-title"><h2>临时协助码</h2>{activeInvite?<span className="launch-state is-active" role="timer">{Math.floor(remainingSeconds/60)}:{String(remainingSeconds%60).padStart(2,'0')} 后失效</span>:<StatusIndicator tone={expired?'warning':'neutral'} label={expired?'已过期':'未生成'}/>}</div>
          <Button className="assist-generate" size="xs" variant="ghost" disabled={blocked||pending!==null||(busy&&!canEditHostInvite)} loading={pending==='generate'} feedback={invite?'rotate':undefined} aria-label={pending==='generate'?'正在生成':invite?'重新生成协助码':'生成一次性协助码'} onClick={()=>void run('generate',onGenerateInvite)}>
            {invite?<RefreshCw size={14} aria-hidden="true" data-wii-feedback-icon=""/>:<KeyRound size={14} aria-hidden="true"/>}
            {pending==='generate'?'生成中':invite?'换码':'生成'}
          </Button>
        </header>
        <div className="assist-well launch-code-field" data-state={activeInvite?'ready':'idle'}>
          {activeInvite&&!hideTemporary?<code data-testid="invite-code-value" className="launch-code">{activeInvite.code.replace(/^(\d{3})(\d{3})$/,'$1 $2')}</code>:<span className="launch-code-placeholder" aria-hidden="true">{activeInvite?'••••••':'—'}</span>}
          <div className="launch-code-actions">
            <IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" aria-label={hideTemporary?'显示临时协助码':'隐藏临时协助码'} tooltip={hideTemporary?'显示':'隐藏'} disabled={!activeInvite} onClick={()=>setHideTemporary(v=>!v)}>{hideTemporary?<Eye size={16}/>:<EyeOff size={16}/>}</IconButton>
            <IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" aria-label="复制临时连接信息" tooltip={activeInvite?.copied?'已复制':'复制 ID 和协助码'} disabled={!activeInvite||blocked||pending!==null} onClick={()=>void run('copy',onCopyInvite)}>{activeInvite?.copied?<Check size={16}/>:<Copy size={16}/>}</IconButton>
          </div>
        </div>
        {!longTermControl&&onManageLongTermCode&&<Button type="button" variant="ghost" size="xs" className="launch-link" onClick={onManageLongTermCode}>管理长期协助码 <ArrowRight size={14} aria-hidden="true"/></Button>}
      </section>
      {longTermControl??<section className="assist-identity-cell launch-longterm" aria-label={runtimeConnected?'本机长期协助码':'长期协助码状态'}><header className="assist-cell-heading"><h2>长期协助码</h2><StatusIndicator tone="neutral" label="不可用"/></header><div className="assist-well launch-code-field"><span className="launch-code-placeholder" aria-hidden="true">—</span><Button size="xs" variant="secondary" disabled aria-label="长期码不可用">启用</Button></div></section>}
    </Card.Root>
    <Card.Root variant="plain" padding="md" gap="md" className="assist-connect-panel" aria-labelledby="start-assist-heading">
      <header className="assist-connect-heading"><h2 id="start-assist-heading">连接伙伴设备</h2></header>
      <form className="launch-form" onPaste={e=>{const pair=parseDeviceInvite(e.clipboardData.getData('text/plain'));if(pair&&!disabled){e.preventDefault();setDeviceId(pair.deviceId);if(selectedFavorite&&normalizeDeviceId(pair.deviceId).toLowerCase()!==normalizeDeviceId(selectedFavorite.address).toLowerCase())setSelectedFavorite(null);setInputCode(pair.inviteCode);setShowPeerCode(false);setInvalidId(false);setInvalid(false);}}} onSubmit={event=>{event.preventDefault();connect();}}>
        <div className="launch-peer-fields">
          <div className="launch-peer-field form-field filled-field"><label htmlFor="peer-device-input" className="sr-only">对方设备 ID</label><Input id="peer-device-input" ref={idField} value={deviceId} disabled={disabled} autoComplete="off" spellCheck={false} placeholder="对方 9 位设备 ID" aria-invalid={invalidId} aria-describedby={invalidId?'connect-id-error':undefined} onChange={e=>{setDeviceId(e.target.value);if(selectedFavorite&&normalizeDeviceId(e.target.value).toLowerCase()!==normalizeDeviceId(selectedFavorite.address).toLowerCase()){setSelectedFavorite(null);setInputCode('');}setInvalidId(false);}}/>
            {invalidId&&<p id="connect-id-error" role="alert" className="launch-error">请输入 9 位设备 ID 或完整 UUID。</p>}
          </div>
          <div className="launch-peer-field form-field filled-field"><label htmlFor="peer-invite-input" className="sr-only">对方协助码</label><Input id="peer-invite-input" ref={field} type={showPeerCode?'text':'password'} autoComplete="off" spellCheck={false} value={inputCode} disabled={disabled} placeholder="临时或长期协助码" aria-invalid={invalid} aria-describedby={invalid?'connect-code-error':undefined} onChange={event=>{setInputCode(event.target.value);setInvalid(false);}} suffix={<IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" aria-label={showPeerCode?'隐藏对方协助码':'显示对方协助码'} disabled={disabled||!inputCode} onClick={()=>setShowPeerCode(v=>!v)}>{showPeerCode?<EyeOff size={16}/>:<Eye size={16}/>}</IconButton>}/>
            {invalid&&<p id="connect-code-error" role="alert" className="launch-error">请输入对方提供的协助码。</p>}
          </div>
          <Button size="lg" variant="primary" tone="neutral" fullWidth type="submit" className="connect-cta" aria-label="连接设备" disabled={disabled} loading={pending==='connect'||connecting}><Zap size={15} aria-hidden="true"/>{pending==='connect'||connecting?'等待对方确认':'连接'}</Button>
        </div>
      </form>
    </Card.Root>
    <CommonDevices api={favoritesApi} disabled={disabled||!onConnectFavorite} refreshRevision={refreshRevision} onSelect={selectFavorite} onSelectRecent={selectRecent} onConnect={connectFavorite} onInspect={onInspectFavorite}/>
  </div>;
}
