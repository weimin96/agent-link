import {useDisplayClock} from '../desktop/displayClock';
import {remainingSeconds as until} from '../../lib/sessionClock';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { ArrowRight, Check, Copy, Eye, EyeOff, LoaderCircle, MonitorDown, MonitorUp, RefreshCw, Power, KeyRound } from 'lucide-react';
import { Button,Input,IconButton } from '../../components/ui';
import { Card,Badge } from '@weimin96/wiui';
import { ConnectionNotice } from '../../components/ConnectionNotice';
import type { ActiveInvite, RelayStatus } from '../../lib/types';
import {parseDeviceInvite,validDeviceId,displayDeviceId,normalizeDeviceId,desktopAssistanceRequest,type DeviceInviteConnection} from '../../lib/deviceInvite';
import './assist-home.css';

interface AssistHomeProps {
  runtimeConnected: boolean;
  localDeviceId?:string|null;
  localDeviceName?:string|null;
  publicAddress?:string|null;
  numericAddressSupported?:boolean;
  longTermControl?:ReactNode;
  onStopWaiting?:()=>void|Promise<void>;
  busy?: boolean;
  canEditHostInvite?: boolean;
  relayStatus: RelayStatus;
  invite: ActiveInvite | null;
  remainingSeconds?: number;
  actionError: string | null;
  onGenerateInvite: () => void | Promise<void>;
  onCopyInvite: () => void | Promise<void>;
  onManageLongTermCode?: () => void;
  onConnectCode: (connection: DeviceInviteConnection) => void | Promise<void>;
}

type RequestKind = 'generate' | 'copy' | 'connect';

export function AssistHome({
  runtimeConnected, localDeviceId, localDeviceName, publicAddress,numericAddressSupported,longTermControl, onStopWaiting, busy = false, canEditHostInvite=false, relayStatus, invite, remainingSeconds: fixedSeconds, actionError,
  onGenerateInvite, onCopyInvite, onManageLongTermCode, onConnectCode,
}: AssistHomeProps) {
  const now = useDisplayClock(!!invite && fixedSeconds===undefined);
  const remainingSeconds = fixedSeconds ?? until(invite?.expiresAt, now) ?? 0;
  const [deviceId,setDeviceId]=useState('');
  const idField=useRef<HTMLInputElement>(null);
  const [invalidId,setInvalidId]=useState(false);
  const [inputCode, setInputCode] = useState('');
  const [hideTemporary,setHideTemporary]=useState(false);
  const [showPeerCode,setShowPeerCode]=useState(false);
  const [idCopied,setIdCopied]=useState(false);
  useEffect(()=>{setHideTemporary(false);},[invite?.code]);
  useEffect(()=>{if(!idCopied)return;const timer=window.setTimeout(()=>setIdCopied(false),1800);return()=>window.clearTimeout(timer);},[idCopied]);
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
    setInputCode('');setShowPeerCode(false);
    void run('connect', () => onConnectCode({deviceId:normalizeDeviceId(deviceId),inviteCode:code,...desktopAssistanceRequest()}));
  };

  return <div className="assist-launcher">
    {!runtimeConnected && <p role="status" className="launch-notice">未连接桌面核心，请在桌面应用中连接。</p>}
    {relayStatus === 'policy_blocked' && <p role="alert" className="launch-error">当前网络策略不允许连接，请联系管理员。</p>}
    {runtimeConnected && relayStatus === 'offline' && <p role="status" className="launch-notice">当前处于离线策略，无法连接或生成协助码。</p>}
    <ConnectionNotice source="assist-local" error={failure??''}/>
    <ConnectionNotice error={actionError??''}/>

    <Card.Root className="launch-device-strip" aria-labelledby="accept-assist-heading">
        <header className="launch-header">
          <div className="launch-icon"><MonitorDown size={18} strokeWidth={1.75} aria-hidden="true"/></div>
          <div className="launch-title"><h2 id="accept-assist-heading" title={localDeviceName??undefined}>设备 ID</h2>
            <div className="launch-local-id">{numericAddressSupported&&!publicAddress&&localId&&<span className="launch-state">完整 ID</span>}<code aria-label="本设备 ID" data-full-id={longLocalId||undefined} title={localId??undefined}>{displayLocalId}</code>{localId&&<IconButton type="button" className="launch-icon-button launch-id-copy" aria-label="复制 ID" title={idCopied?'已复制':'复制 ID'} onClick={async()=>{try{await navigator.clipboard.writeText(localId);setIdCopied(true);setFailure(null);}catch{setFailure('无法自动复制，请手动复制设备 ID。');}}}>
              {idCopied?<Check size={14} aria-hidden="true"/>:<Copy size={14} aria-hidden="true"/>}
            </IconButton>}</div>
          </div>
          <div className="launch-receive-state"><Badge tone={relayStatus==='connected'?'success':relayStatus==='offline'?'neutral':'warning'}>{relayStatus==='connected'?'连接就绪':relayStatus==='offline'?'连接已关闭':runtimeConnected?'连接待确认':'桌面核心未连接'}</Badge>
          {receiving&&onStopWaiting&&<Button size="sm" variant="ghost" className="launch-stop" aria-label="停止全部接收" disabled={blocked||pending!==null||!canEditHostInvite} onClick={()=>void onStopWaiting()}><Power size={15} aria-hidden="true"/>停止接收</Button>}</div>
        </header>
    </Card.Root>
    <div className="launch-directions">
      <Card.Root className="launch-side launch-accept" aria-label="接收协助">
        <header className="launch-header launch-card-heading"><div className="launch-icon"><MonitorDown size={17} strokeWidth={1.75} aria-hidden="true"/></div><div className="launch-title"><h2>接收协助</h2></div></header>
        <div className="launch-code-grid">
          <section className="launch-code-tile launch-temporary" aria-label="临时协助码">
            <div className="launch-code-heading"><h3>临时协助码</h3>
              {activeInvite?<span className="launch-state is-active" role="timer">{Math.floor(remainingSeconds/60)}:{String(remainingSeconds%60).padStart(2,'0')} 后失效</span>:<span className={`launch-state${expired?' is-expired':''}`}>{expired?'已过期':'未生成'}</span>}
            </div>
            <div className="launch-code-field" data-state={activeInvite?'ready':'idle'}>
              {activeInvite&&!hideTemporary?<code data-testid="invite-code-value" className="launch-code">{activeInvite.code}</code>:<span className="launch-code-placeholder" aria-hidden="true">{activeInvite?'••••••':'—'}</span>}
              <div className="launch-code-actions">
                <IconButton type="button" className="launch-icon-button" aria-label={hideTemporary?'显示临时协助码':'隐藏临时协助码'} title={hideTemporary?'显示':'隐藏'} disabled={!activeInvite} onClick={()=>setHideTemporary(v=>!v)}>{hideTemporary?<Eye size={16}/>:<EyeOff size={16}/>}</IconButton>
                <IconButton type="button" className="launch-icon-button" aria-label="复制临时连接信息" title={activeInvite?.copied?'已复制':'复制 ID 和协助码'} disabled={!activeInvite||blocked||pending!==null} onClick={()=>void run('copy',onCopyInvite)}>{activeInvite?.copied?<Check size={16}/>:<Copy size={16}/>}</IconButton>
              </div>
            </div>
            <div className="launch-code-footer">
              <Button size="sm" variant={activeInvite?'secondary':'primary'} disabled={blocked||pending!==null||(busy&&!canEditHostInvite)} aria-busy={pending==='generate'} aria-label={pending==='generate'?'正在生成':invite?'重新生成协助码':'生成一次性协助码'} onClick={()=>void run('generate',onGenerateInvite)}>
                {pending==='generate'?<LoaderCircle className="launch-pending" size={15} aria-hidden="true"/>:invite?<RefreshCw size={15} aria-hidden="true"/>:<KeyRound size={15} aria-hidden="true"/>}
                {pending==='generate'?'生成中':invite?'换码':'生成'}
              </Button>
            </div>
            {!longTermControl&&onManageLongTermCode&&<button type="button" className="launch-link" onClick={onManageLongTermCode}>管理长期协助码 <ArrowRight size={14} aria-hidden="true"/></button>}
          </section>
          {longTermControl??(runtimeConnected?<section className="launch-code-tile launch-longterm" aria-label="本机长期协助码"><div className="launch-code-heading"><h3>长期协助码</h3><span className="launch-state">不可用</span></div><div className="launch-code-field"><span className="launch-code-placeholder" aria-hidden="true">—</span></div><div className="launch-code-footer"><Button size="sm" variant="secondary" disabled aria-label="长期码不可用">启用</Button></div></section>:null)}
        </div>
      </Card.Root>
      <Card.Root className="launch-side" aria-labelledby="start-assist-heading">
        <header className="launch-header">
          <div className="launch-icon"><MonitorUp size={18} strokeWidth={1.75} aria-hidden="true"/></div>
          <div className="launch-title"><h2 id="start-assist-heading">连接伙伴设备</h2><span>需对方确认</span></div>
        </header>
        <form className="launch-form" onPaste={e=>{const pair=parseDeviceInvite(e.clipboardData.getData('text/plain'));if(pair&&!disabled){e.preventDefault();setDeviceId(pair.deviceId);setInputCode(pair.inviteCode);setShowPeerCode(false);setInvalidId(false);setInvalid(false);}}} onSubmit={event=>{event.preventDefault();connect();}}>
          <div className="launch-peer-fields">
            <div className="launch-peer-field form-field"><label htmlFor="peer-device-input">对方设备 ID</label>
              <Input id="peer-device-input" ref={idField} value={deviceId} disabled={disabled} autoComplete="off" spellCheck={false} placeholder="输入对方设备 ID" aria-invalid={invalidId} aria-describedby={invalidId?'connect-id-error':undefined} onChange={e=>{setDeviceId(e.target.value);setInvalidId(false);}}/>
              {invalidId&&<p id="connect-id-error" role="alert" className="launch-error">请输入 9 位设备 ID 或完整 UUID。</p>}
            </div>
            <div className="launch-peer-field form-field"><label htmlFor="peer-invite-input">对方协助码</label>
              <div className="launch-peer-secret"><Input id="peer-invite-input" ref={field} type={showPeerCode?'text':'password'} autoComplete="off" spellCheck={false} value={inputCode} disabled={disabled} placeholder="输入临时或长期协助码" aria-invalid={invalid} aria-describedby={invalid?'connect-code-error':undefined} onChange={event=>{setInputCode(event.target.value);setInvalid(false);}} suffix={<IconButton type="button" className="launch-icon-button" aria-label={showPeerCode?'隐藏对方协助码':'显示对方协助码'} disabled={disabled||!inputCode} onClick={()=>setShowPeerCode(v=>!v)}>{showPeerCode?<EyeOff size={16}/>:<Eye size={16}/>}</IconButton>}/>
              </div>
              {invalid&&<p id="connect-code-error" role="alert" className="launch-error">请输入对方提供的协助码。</p>}
            </div>
            <div className="launch-connect-actions"><Button size="md" variant="primary" type="submit" disabled={disabled} aria-busy={pending==='connect'}>{pending==='connect'?<LoaderCircle className="launch-pending" size={16} aria-hidden="true"/>:<ArrowRight size={16} aria-hidden="true"/>}{pending==='connect'?'正在连接':'连接设备'}</Button>
</div>
          </div>
        </form>
      </Card.Root>
    </div>
  </div>;
}
