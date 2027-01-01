import {AppTooltip} from '../../components/AppTooltip';
import {Checkbox} from '@weimin96/wiui';
import {useId,useState} from 'react';
import {useDeadlineClock,useDisplayClock} from '../desktop/displayClock';
import {ShieldCheck} from 'lucide-react';
import {ApprovalDialog} from '../../components/ApprovalDialog';
import {Button,IconButton} from '../../components/ui';
import type {PendingFingerprint,PendingPairing} from '../../lib/types';
import {displayDeviceId} from '../../lib/deviceInvite';
import './pairing.css';

type Verification={verificationCode?:string;localFingerprint:string;peerFingerprint:string;peerDeviceId?:string;peerPublicAddress?:number};
export function pairingDeviceId(id:string,address?:number):string {
  return address!==undefined&&Number.isInteger(address)&&address>=100000000&&address<=999999999?displayDeviceId(String(address)):id;
}
export function VerificationDetails({verificationCode,localFingerprint,peerFingerprint,peerDeviceId,peerPublicAddress,showCode=false}:Verification&{showCode?:boolean}){
  const code=verificationCode&&/^[0123456789ABCDEFGHJKMNPQRSTVWXYZ]{4}-[0123456789ABCDEFGHJKMNPQRSTVWXYZ]{4}-[0123456789ABCDEFGHJKMNPQRSTVWXYZ]{5}$/.test(verificationCode)?verificationCode:undefined;
  return <>
    {showCode&&code&&<div className="pairing-code"><span>本次核验码</span><code><bdi>{code}</bdi></code><small>请通过电话或当面比较两端相同的码。</small></div>}
    <details className="pairing-details" open={!code||undefined}>
      <summary>{showCode||!code?'完整设备指纹':'查看本次核验码 / 完整指纹'}</summary>
      {!showCode&&code&&<div className="pairing-code"><span>本次核验码</span><code><bdi>{code}</bdi></code><small>请通过电话或当面比较两端相同的码。</small></div>}
      <p>旧版设备不显示核验码时，交叉核对双方指纹：本机对应对方的「对端指纹」。</p>
      <dl className="approval-fingerprints">{peerDeviceId&&pairingDeviceId(peerDeviceId,peerPublicAddress)!==peerDeviceId&&<div><dt>设备 UUID</dt><dd><bdi>{peerDeviceId}</bdi></dd></div>}<div><dt>本机指纹</dt><dd><bdi>{localFingerprint}</bdi></dd></div><div><dt>对端指纹</dt><dd><bdi>{peerFingerprint}</bdi></dd></div></dl>
    </details>
  </>;
}

function useVerificationCountdown(deadline?:string){
  const ends=deadline?Date.parse(deadline):NaN;
  // Display ticks stop when hidden; the precise expiry still disables the
  // confirmation at the deadline and rechecks wall time on system resume.
  const now=useDeadlineClock([deadline]);
  useDisplayClock(Number.isFinite(ends)&&ends>now);
  return Number.isFinite(ends)?Math.max(0,Math.ceil((ends-now)/1000)):null;
}

interface Props {
  request:PendingFingerprint;
  submitting?:boolean;
  stopping?:boolean;
  stopUnconfirmed?:boolean;
  onDecision:(confirm:boolean,remember?:boolean)=>void;
  onStop:()=>void;
}
export function PairingDialog(props:Props){
  const r=props.request;
  return <PairingDialogContent key={JSON.stringify([r.id,r.peerDeviceId,r.peerName,r.peerPublicAddress,r.peerFingerprint,r.localFingerprint,r.verificationCode,r.verificationExpiresAt,r.rememberSupported])} {...props}/>;
}
function PairingDialogContent({request,submitting,stopping,stopUnconfirmed,onDecision,onStop}:Props){
  const [remember,setRemember]=useState(false);
  const [detailsOpen,setDetailsOpen]=useState(false);
  const detailId=useId();
  const remaining=useVerificationCountdown(request.verificationExpiresAt);
  const expired=remaining===0;
  const disabled=!!submitting||!!stopping||!!stopUnconfirmed;
  return <ApprovalDialog compact requestKey={request.id} title="连接确认" headerDetail={<div className="pairing-header-tools"><IconButton type="button" className="pairing-check-toggle" tooltip="查看身份核验码与指纹" aria-label="查看身份核验码与指纹" aria-expanded={detailsOpen} aria-controls={detailId} onClick={()=>setDetailsOpen(open=>!open)}><ShieldCheck size={16} aria-hidden="true"/></IconButton><span className="pairing-timer" aria-label="核验剩余时间">{remaining===null?'时限待核实':expired?'已过期':`${remaining}s`}</span></div>}
    onDeny={()=>onDecision(false)} onStop={disabled||expired?onStop:undefined} submitting={submitting||stopUnconfirmed} stopping={stopping} stopUnconfirmed={stopUnconfirmed}
    verification={<div hidden={!request.rememberSupported}><Checkbox className="pairing-remember" checked={remember} disabled={disabled||expired||!request.rememberSupported} onChange={e=>setRemember(e.target.checked)} label={<>不再提示此设备 <span className="pairing-remember-note">（仅记住身份）</span></>}/></div>}
    footer={<><Button data-default-deny variant="secondary" disabled={disabled||expired} onClick={()=>onDecision(false)}>拒绝连接</Button><Button variant="primary" loading={submitting} disabled={disabled||expired} aria-label="允许本次连接" tooltip="允许表示已通过可信渠道核对身份" onClick={()=>onDecision(true,remember&&request.rememberSupported===true)}>允许本次连接</Button></>}>
    <div className="pairing-body">
      <dl className="pairing-peer"><dt>对方设备名称</dt><dd>{request.peerName||request.peerAlias||'设备名称待核实'}</dd><dt>对方设备 ID</dt><dd><bdi>{pairingDeviceId(request.peerDeviceId,request.peerPublicAddress)}</bdi></dd></dl>
      <div id={detailId} hidden={!detailsOpen}>
        {detailsOpen&&<><p className="pairing-caution">请通过可信渠道核对身份；点击允许表示已核对。</p><VerificationDetails {...request} showCode/></>}
      </div>
    </div>
  </ApprovalDialog>;
}

/** The host has only completed Noise, not received any grant request yet.
 * Non-modal so the owner can continue using the application while comparing. */
export function WaitingPairingStatus({request,onStop,stopping,stopUnconfirmed}:{request:PendingPairing;onStop:()=>void;stopping?:boolean;stopUnconfirmed?:boolean}){
  const remaining=useVerificationCountdown(request.expiresAt);
  return <section className="pairing-wait-strip" aria-label="等待对方确认">
    <div className="pairing-wait-line">
      <span role="status" className="pairing-wait-label">{stopUnconfirmed?'停止待确认':stopping?'正在停止':remaining===0?'核验已过期':'等待对方确认'}</span>
      {request.peerName&&<AppTooltip content={request.peerName}><bdi className="pairing-wait-peer">{request.peerName}</bdi></AppTooltip>}
      <AppTooltip content="请与对方核对本次核验码"><code className="pairing-wait-code"><span>核验码 </span><bdi>{request.verificationCode}</bdi></code></AppTooltip>
      <span className="pairing-timer" aria-label="核验剩余时间">{remaining===null?'时限待核实':remaining===0?'已过期':`${remaining}s`}</span>
      <Button variant="secondary" size="sm" disabled={stopping} onClick={onStop}>{stopUnconfirmed?'重试停止':stopping?'正在停止…':'拒绝连接'}</Button>
    </div>
    <details className="pairing-wait-details">
      <summary>核验详情</summary>
      <p>请与对方通过可信渠道比较相同核验码，尚未授权任何操作。</p>
      <dl className="pairing-peer">
        {!request.peerName&&<><dt>对方设备名称</dt><dd>设备名称待核实</dd></>}
        <dt>对方设备 ID</dt><dd><bdi>{pairingDeviceId(request.peerDeviceId,request.peerPublicAddress)}</bdi></dd>
        {pairingDeviceId(request.peerDeviceId,request.peerPublicAddress)!==request.peerDeviceId&&<><dt>设备 UUID</dt><dd><bdi>{request.peerDeviceId}</bdi></dd></>}
        <dt>本机指纹</dt><dd><bdi>{request.localFingerprint}</bdi></dd>
        <dt>对端指纹</dt><dd><bdi>{request.peerFingerprint}</bdi></dd>
      </dl>
    </details>
  </section>;
}
