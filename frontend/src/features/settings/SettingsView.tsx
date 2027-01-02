import {Card,Collapsible,SettingsGroup,SettingsRow,StatusIndicator} from '@weimin96/wiui';
import { useEffect, useRef, useState, type FocusEvent, type KeyboardEvent } from 'react';
import { Activity, Lock } from 'lucide-react';
import { Button,Input,Select} from '../../components/ui';
import {OperationNotice} from '../../components/OperationNotice';
import {HelpPopover} from '../../components/HelpPopover';
import './settings-network.css';
import type {
  NetworkPolicy,
  RelayStatus,
} from '../../lib/types';

interface SettingsViewProps {
  runtimeConnected: boolean;
  networkPolicy: NetworkPolicy;
  relayUrl: string;
  stunEndpoint?: string;
  turnEndpoint?:string;
  onUpdateTurnEndpoint?:(endpoint:string,username:string,password:string)=>Promise<string>;
  onUpdateStunEndpoint?: (endpoint:string)=>Promise<string>;
  relayStatus: RelayStatus;
  enterpriseLocked: boolean;
  connectionActive?:boolean;
  enterpriseLockReason: string;
  onUpdatePolicy: (policy: NetworkPolicy) => void | Promise<void>;
  onUpdateRelayUrl: (url: string) => Promise<string | void>;
  onCheckRelayHealth: () => Promise<RelayStatus|void>;
}

const RELAY_STATUS_TEXT: Record<RelayStatus, string> = {
  connected: '可达',
  disconnected: '',
  unverified: '旧版服务，协议未核验',
  offline: '离线',
  reconnecting: '重连中',
  policy_blocked: '策略拦截',
};

// Complete-edit syntax checks, not authorization. Native configuration and
// transport still validate addresses, public scope and credentials.
function validRelay(value:string){
  try{
    const parsed=new URL(value);
    return /^https?:\/\//.test(value)&&!!parsed.hostname&&!parsed.username&&!parsed.password&&!parsed.hash;
  }catch{return false;}
}
function validEndpoint(value:string,kind:'stun'|'turn'){
  const raw=value.trim().replace(new RegExp('^'+kind+':'),'');
  const match=raw.match(/^(\[[0-9a-fA-F:.]+\]|[0-9]+(?:\.[0-9]+){3}):(\d{1,5})$/);
  if(match){
    if(Number(match[2])<1024||Number(match[2])>65535)return false;
    const host=match[1]!;
    if(host.startsWith('[')){
      try{return new URL('http://'+host).hostname.startsWith('[');}catch{return false;}
    }
    return host.split('.').every(n=>String(Number(n))===n&&Number(n)>=0&&Number(n)<=255);
  }
  if(kind!=='stun')return false; // TURN remains numeric.
  const domain=raw.match(/^([a-zA-Z0-9.-]+):(\d{1,5})$/);
  if(!domain||Number(domain[2])<1024||Number(domain[2])>65535)return false;
  const host=domain[1]!.replace(/\.$/,'').toLowerCase();
  const labels=host.split('.');
  const tld=labels.at(-1)??'';
  return host.length<=253&&labels.length>=2
    &&labels.every(label=>label.length<=63&&/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/.test(label))
    &&/[a-z]/.test(tld)&&!['local','localhost','localdomain','onion'].includes(tld)
    &&host!=='home.arpa'&&!host.endsWith('.home.arpa');
}
function validCredential(value:string,max:number){
  return !!value&&new TextEncoder().encode(value).length<=max&&!/[\p{Cc}]/u.test(value);
}
function enterCompletes(event:KeyboardEvent,save:()=>void){
  if(event.key==='Enter'&&!event.nativeEvent.isComposing&&event.keyCode!==229){
    event.preventDefault();save();
  }
}
function leavesGroup(event:FocusEvent){return !(event.relatedTarget instanceof Node&&event.currentTarget.contains(event.relatedTarget));}

type ProbeReceipt = {scope:string; status:RelayStatus|'failed'};

export function SettingsView({
  runtimeConnected,
  networkPolicy,
  relayUrl,
  stunEndpoint="",
  turnEndpoint="",
  onUpdateTurnEndpoint,
  onUpdateStunEndpoint,
  relayStatus,
  enterpriseLocked,
  connectionActive=false,
  enterpriseLockReason,
  onUpdatePolicy,
  onUpdateRelayUrl,
  onCheckRelayHealth,
}: SettingsViewProps) {
  const [draft,setDraft]=useState<string|null>(null);
  const [savePending,setSavePending]=useState(false);
  const [advanced,setAdvanced]=useState(false);
  const [stunDraft,setStunDraft]=useState<string|null>(null);
  const [stunSaving,setStunSaving]=useState(false);
  const [stunError,setStunError]=useState('');
  const [stunValidation,setStunValidation]=useState('');
  const [stunReceipt,setStunReceipt]=useState<string|null>(null);
  const [turnDraft,setTurnDraft]=useState<string|null>(null);
  const [turnUser,setTurnUser]=useState('');
  const [turnPassword,setTurnPassword]=useState('');
  const [turnSaving,setTurnSaving]=useState(false);
  const [turnError,setTurnError]=useState('');
  const [turnValidation,setTurnValidation]=useState('');
  const [turnReceipt,setTurnReceipt]=useState<string|null>(null);
  const turnValue=turnDraft??turnEndpoint;
  const turnChanged=turnValue.trim()!==turnEndpoint||!!turnUser||!!turnPassword;
  const turnStatus=turnSaving?'保存中…':turnChanged?(turnReceipt!==null?'等待配置确认':'有未保存修改'):'';
  const turnReady=validEndpoint(turnValue,'turn')&&validCredential(turnUser,256)&&validCredential(turnPassword,512);
  const stunValue=stunDraft??stunEndpoint;
  const stunDirty=stunValue.trim()!==stunEndpoint;
  const [saveReceipt,setSaveReceipt]=useState<string|null>(null);
  const [saveError,setSaveError]=useState('');
  const [relayValidation,setRelayValidation]=useState('');
  const [policyPending,setPolicyPending]=useState(false);
  const [policyError,setPolicyError]=useState('');
  const [policyReceipt,setPolicyReceipt]=useState<NetworkPolicy|null>(null);
  const [checking,setChecking]=useState(false);
  const [checkError,setCheckError]=useState('');
  const [probeReceipt,setProbeReceipt]=useState<ProbeReceipt|null>(null);
  const draftUrl=draft??relayUrl;
  const dirty=draftUrl.trim()!==relayUrl;
  const locked=!runtimeConnected||enterpriseLocked;
  const endpointLocked=locked||connectionActive;
  const networkBusy=checking||savePending||policyPending||stunSaving||turnSaving;
  const flight=useRef(false);
  const probeScope=JSON.stringify([relayUrl,networkPolicy,runtimeConnected]);
  const probeVersion=useRef(0);
  useEffect(()=>{
    probeVersion.current++;
    setProbeReceipt(null);
    setCheckError('');
  },[probeScope]);
  const verifiedProbe=probeReceipt?.scope===probeScope?probeReceipt.status:null;
  // A disconnected snapshot can also mean never-probed or disconnected from a
  // peer. Report failure only from an explicit probe of this saved configuration.
  const result=networkPolicy==='offline'?'offline':relayStatus==='policy_blocked'?'policy_blocked':verifiedProbe;
  const resultText=!runtimeConnected||dirty?'':checking?'检测中…':result==='failed'?'检测失败':
    result==='disconnected'?'不可达或服务异常':result?RELAY_STATUS_TEXT[result]:'';
  const resultTone=resultText==='可达'?'success':
    resultText==='不可达或服务异常'||resultText==='检测失败'?'danger':
    result==='unverified'||result==='policy_blocked'?'warning':'neutral';
  useEffect(()=>{
    if (draft!==null && draft.trim()===relayUrl) setDraft(null);
  },[draft,relayUrl]);
  useEffect(()=>{
    if(stunDraft!==null&&stunDraft.trim()===stunEndpoint)setStunDraft(null);
  },[stunDraft,stunEndpoint]);
  useEffect(()=>{
    if(turnDraft!==null&&turnDraft.trim()===turnEndpoint)setTurnDraft(null);
  },[turnDraft,turnEndpoint]);
  useEffect(()=>{
    if(endpointLocked){setTurnUser('');setTurnPassword('');}
  },[endpointLocked]);
  useEffect(()=>{
    if(policyReceipt!==null&&policyReceipt===networkPolicy){setPolicyReceipt(null);}
  },[policyReceipt,networkPolicy]);
  const lockDescription=locked?'settings-lock-reason':undefined;
  const endpointLockDescription=lockDescription??(connectionActive?'settings-endpoint-lock':undefined);
  const errorText=(e:unknown,fallback:string)=>e instanceof Error?e.message:typeof e==='string'?e:fallback;

  async function saveRelay() {
    if (endpointLocked || networkBusy || flight.current || !dirty || saveReceipt!==null) return;
    const requested=draftUrl.trim();
    if(!validRelay(requested)){setRelayValidation('请输入完整的 HTTP 或 HTTPS 地址。');return;}
    flight.current=true;setSavePending(true);setSaveError('');setRelayValidation('');setSaveReceipt(null);
    try {
      const canonical=await onUpdateRelayUrl(requested);
      // A resolved callback alone is not proof of native state. Keep the draft
      // until a matching authoritative snapshot, even with an explicit receipt.
      setSaveReceipt(canonical??requested);
      if (typeof canonical==='string') setDraft(canonical);
    } catch(e) {setSaveError(errorText(e,'未能保存中继地址。'));}
    finally {flight.current=false;setSavePending(false);}
  }
  async function saveStun() {
    if(!onUpdateStunEndpoint||endpointLocked||networkBusy||flight.current||!stunDirty||stunReceipt!==null)return;
    const requested=stunValue.trim();
    if(requested&&!validEndpoint(requested,'stun')){setStunValidation('请输入有效的公网 IP 或域名:端口。');return;}
    flight.current=true;setStunSaving(true);setStunError('');setStunValidation('');setStunReceipt(null);
    try{const canonical=await onUpdateStunEndpoint(requested);setStunReceipt(canonical);setStunDraft(canonical);}
    catch(e){setStunError(errorText(e,'未能保存 STUN 地址。'));}
    finally{flight.current=false;setStunSaving(false);}
  }
  async function saveTurn(disable=false){
    if(!onUpdateTurnEndpoint||endpointLocked||networkBusy||flight.current)return;
    // Clearing a configured endpoint is always explicit. Incomplete editing
    // or an empty placeholder never disables TURN or writes credentials.
    if(disable?!turnEndpoint:!turnChanged||turnReceipt!==null)return;
    if(!disable&&!turnReady){
      setTurnValidation('请输入有效地址及完整的用户名、密码。');return;
    }
    const addr=disable?"":turnValue.trim();
    flight.current=true;setTurnSaving(true);setTurnError('');setTurnValidation('');setTurnReceipt(null);
    try{
      const canonical=await onUpdateTurnEndpoint(addr,addr?turnUser:"",addr?turnPassword:"");
      setTurnReceipt(canonical);setTurnDraft(canonical);setTurnUser("");setTurnPassword("");
    } catch(e){
      // Never echo credentials from transport or local IPC failures.
      let message=errorText(e,'未能保存 TURN 设置。');
      for(const secret of [turnPassword,turnUser])if(secret)message=message.split(secret).join('[已隐藏]');
      setTurnError(message);
    }
    finally{flight.current=false;setTurnSaving(false);}
  }
  async function setPolicy(policy:NetworkPolicy) {
    if (locked || networkBusy || flight.current || policy===networkPolicy) return;
    flight.current=true;setPolicyPending(true);setPolicyError('');setCheckError('');setPolicyReceipt(null);
    try {await onUpdatePolicy(policy);setPolicyReceipt(policy);}
    catch(e) {setPolicyError(errorText(e,'网络模式未能保存。'));}
    finally {flight.current=false;setPolicyPending(false);}
  }
  async function check() {
    if (networkBusy || flight.current || dirty || !runtimeConnected || networkPolicy==='offline') return;
    const version=probeVersion.current;
    flight.current=true;setChecking(true);setCheckError('');setProbeReceipt(null);
    try {
      const status=await onCheckRelayHealth();
      if(version===probeVersion.current&&status)setProbeReceipt({scope:probeScope,status});
    }
    catch(e) {
      if(version===probeVersion.current){
        setCheckError(errorText(e,'测试中继连通性失败。'));
        setProbeReceipt({scope:probeScope,status:'failed'});
      }
    }
    finally {flight.current=false;setChecking(false);}
  }
  function setAdvancedOpen(next:boolean) {
    if(!next){setTurnUser('');setTurnPassword('');setTurnValidation('');}
    setAdvanced(next);
  }

  return <div className="settings-network form-stack">
    <Card.Root role="region" variant="plain" padding="md" className="settings-section" aria-labelledby="settings-network-heading">
      <h2 id="settings-network-heading">网络连接</h2>
      {locked&&<p id="settings-lock-reason" className={'settings-notice'+(enterpriseLocked?' settings-note-lock':'')}>
        <Lock size={16} aria-hidden="true"/>{enterpriseLocked?(enterpriseLockReason||'企业策略已锁定网络配置。'):'桌面核心未连接，网络设置只读。'}
      </p>}
      <SettingsGroup density="compact" dividers>
      <SettingsRow label="网络模式" htmlFor="network-policy-select" controlWidth="min(68%, 580px)" labelAdornment={<HelpPopover label="了解网络模式" title="网络模式说明"><dl>
            <dt>自动</dt><dd>优先实时中继（WSS），允许的技术性断连可回退 HTTPS 轮询，不主动直连。</dd>
            <dt>局域网直连优先</dt><dd>经认证的同网段数据优先直连，不可用时使用中继。</dd>
            <dt>P2P 直连优先</dt><dd>依次尝试局域网、公网 TCP、P2P；不可用时回退中继。</dd>
            <dt>企业策略</dt><dd>遵守企业网络策略；认证、证书或策略错误时停止，不绕行。</dd>
            <dt>仅中继</dt><dd>禁止直连和局域网发现。</dd>
            <dt>离线</dt><dd>停止协助，不建立新连接。</dd>
          </dl></HelpPopover>}>
        <div className="network-field-group">
          <Select className="filled-field" id="network-policy-select" value={networkPolicy}
            disabled={locked||networkBusy} aria-describedby={lockDescription}
            onChange={e=>void setPolicy(e.target.value as NetworkPolicy)}>
            <option value="auto">自动</option>
            <option value="lan-direct">局域网直连优先</option>
            <option value="p2p-direct">P2P 直连优先</option>
            <option value="enterprise">企业策略</option>
            <option value="relay-only">仅中继</option>
            <option value="offline">离线（停止协助）</option>
          </Select>
          {(policyPending||policyReceipt!==null)&&<p role="status" className="network-hint">{policyPending?'保存中…':'等待配置确认'}</p>}
          <OperationNotice source="network-policy" error={policyError} context="settings"/>
        </div>
      </SettingsRow>
      {connectionActive&&!locked&&<p id="settings-endpoint-lock" className="settings-notice">协助期间不可修改服务器地址。</p>}
      <SettingsRow label="中继地址" htmlFor="relay-url-input" controlWidth="min(68%, 580px)">
        <form className="network-field-group" onSubmit={e=>{e.preventDefault();void saveRelay();}} onBlur={e=>{if(leavesGroup(e))void saveRelay();}}>
          <Input className="filled-field" id="relay-url-input" type="url" autoComplete="off" spellCheck={false}
            value={draftUrl} disabled={endpointLocked||networkBusy} aria-invalid={!!relayValidation} aria-describedby={[endpointLockDescription,relayValidation?'settings-relay-error':null].filter(Boolean).join(' ')||undefined}
            onKeyDown={e=>enterCompletes(e,()=>void saveRelay())}
            onChange={e=>{setDraft(e.target.value);setSaveReceipt(null);setRelayValidation('');setSaveError('');setCheckError('');}}/>
          {relayValidation&&<p id="settings-relay-error" role="alert" className="settings-feedback">{relayValidation}</p>}
          <OperationNotice source="relay-error" error={saveError} context="settings"/>
          {dirty&&<div className="network-status-line">
            <span role="status" className="network-hint">{savePending?'保存中…':saveReceipt!==null?'等待配置确认':'尚未保存'}</span>
            <Button variant="ghost" size="xs" disabled={networkBusy} onClick={()=>{
              setDraft(null);setSaveReceipt(null);setRelayValidation('');setSaveError('');setCheckError('');
            }}>放弃修改</Button>
          </div>}
          <div className="network-status-line">
            {resultText&&<span role="status" aria-label="已保存地址的连通性"><StatusIndicator tone={resultTone} label={resultText} loading={checking}/></span>}
            <Button className="network-test-action" variant="secondary" disabled={!runtimeConnected||networkBusy||dirty||networkPolicy==='offline'} onClick={()=>void check()}>
              <Activity size={15} aria-hidden="true"/>{checking?'检测中…':'测试中继连通性'}
            </Button>
          </div>
          <OperationNotice source="network-check" error={checkError} context="settings"/>
        </form>
      </SettingsRow>
      </SettingsGroup>
    </Card.Root>
    {(onUpdateStunEndpoint||onUpdateTurnEndpoint)&&<Card.Root role="region" variant="plain" padding="md" className="network-advanced settings-section" aria-labelledby="network-advanced-button">
      <Collapsible.Root className="network-advanced-section" density="compact" open={advanced} disabled={turnSaving||stunSaving} onOpenChange={setAdvancedOpen}>
      <Collapsible.Trigger indicator id="network-advanced-button"
        onPointerDown={e=>{if(advanced&&document.activeElement?.closest('#turn-settings-form'))e.preventDefault();}}>
        <span className="network-advanced-title">高级设置</span>
      </Collapsible.Trigger>
      <Collapsible.Content className="network-advanced-grid">
        {onUpdateStunEndpoint&&<form className="settings-row" onSubmit={e=>{e.preventDefault();void saveStun();}} onBlur={e=>{if(leavesGroup(e))void saveStun();}}>
          <div className="settings-label-help"><label htmlFor="stun-endpoint-input">STUN 服务器</label>
            <HelpPopover label="了解 STUN 服务器" title="STUN 服务器说明"><p>探测公网 IP 和端口映射，帮助 P2P 建立直连，不转发协助数据。填写公网 IP 或域名及端口，留空使用默认中继 STUN。</p></HelpPopover>
          </div>
          <div className="network-field-group">
            <Input className="filled-field" id="stun-endpoint-input" type="text" autoComplete="off" spellCheck={false}
              placeholder="默认中继 STUN" value={stunValue} disabled={endpointLocked||networkBusy} aria-invalid={!!stunValidation}
              aria-describedby={[endpointLockDescription,stunValidation?'stun-endpoint-error':null].filter(Boolean).join(' ')||undefined}
              onKeyDown={e=>enterCompletes(e,()=>void saveStun())}
              onChange={e=>{setStunDraft(e.target.value);setStunReceipt(null);setStunError('');setStunValidation('');}}/>
            {stunDirty&&<p role="status" className="network-hint">{stunSaving?'保存中…':stunReceipt!==null?'等待配置确认':'STUN 尚未保存'}</p>}
            {stunValidation&&<p id="stun-endpoint-error" role="alert" className="settings-feedback">{stunValidation}</p>}
            <OperationNotice source="stun-error" error={stunError} context="settings"/>
          </div>
        </form>}
        {onUpdateTurnEndpoint&&<form id="turn-settings-form" className="settings-row" onSubmit={e=>{e.preventDefault();void saveTurn();}} onBlur={e=>{if(leavesGroup(e)&&turnReady)void saveTurn();}}>
          <div className="settings-label-help"><label htmlFor="turn-endpoint-input">TURN 中继</label>
            <HelpPopover label="了解 TURN 中继" title="TURN 中继说明"><p>P2P 直连不可用时，可经已配置的 TURN 中继转发数据，消耗中继服务器带宽。需填写公网 IP、UDP 端口及服务认证凭据。</p></HelpPopover>
          </div>
          <div className="network-field-group" onKeyDown={e=>{if(e.target instanceof HTMLInputElement)enterCompletes(e,()=>void saveTurn());}}>
            <Input className="filled-field" id="turn-endpoint-input" autoComplete="off" spellCheck={false}
              placeholder="公网 IP:UDP 端口" value={turnValue} disabled={endpointLocked||networkBusy} aria-invalid={!!turnValidation}
              aria-describedby={[endpointLockDescription,turnStatus?'turn-endpoint-note':null,turnValidation?'turn-endpoint-error':null].filter(Boolean).join(' ')||undefined}
              onChange={e=>{setTurnDraft(e.target.value);setTurnReceipt(null);setTurnError('');setTurnValidation('');}}/>
            <div className="network-credentials">
              <label className="form-field">用户名<Input className="filled-field" aria-label="TURN 用户名" type="password" autoComplete="new-password" placeholder={turnEndpoint?'重新填写用户名':''} value={turnUser} disabled={endpointLocked||networkBusy} onChange={e=>{setTurnUser(e.target.value);setTurnReceipt(null);setTurnError('');setTurnValidation('');}}/></label>
              <label className="form-field">密码<Input className="filled-field" aria-label="TURN 密码" type="password" autoComplete="new-password" placeholder={turnEndpoint?'重新填写密码':''} value={turnPassword} disabled={endpointLocked||networkBusy} onChange={e=>{setTurnPassword(e.target.value);setTurnReceipt(null);setTurnError('');setTurnValidation('');}}/></label>
            </div>
            {(turnStatus||turnEndpoint)&&<div className="network-status-line">
              {turnStatus&&<span id="turn-endpoint-note" role="status" className="network-hint">{turnStatus}</span>}
              {turnEndpoint&&<Button type="button" variant="secondary" className="network-test-action" disabled={endpointLocked||networkBusy} onClick={()=>void saveTurn(true)}>关闭 TURN</Button>}
            </div>}
            {turnValidation&&<p id="turn-endpoint-error" role="alert" className="settings-feedback">{turnValidation}</p>}
            <OperationNotice source="turn-error" error={turnError} context="settings"/>
          </div>
        </form>}
      </Collapsible.Content>
      </Collapsible.Root>
    </Card.Root>}
  </div>;
}
