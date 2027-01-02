import {Checkbox} from '@weimin96/wiui';
import { useEffect, useId, useState } from 'react';
import {displayPath} from '../../lib/displayPath';
import { ShieldCheck } from 'lucide-react';
import { Button,Select,IconButton} from '../../components/ui';
import { ApprovalDialog } from '../../components/ApprovalDialog';
import {VerificationDetails,pairingDeviceId} from './PairingDialog';
import { CAPABILITY_LABELS, type Capability, type PendingApprovalRequest, type SessionApprovalDecision } from '../../lib/types';

interface ApprovalModalProps {
  request: PendingApprovalRequest;
  onApprove: (decision: SessionApprovalDecision) => void;
  onDeny: () => void;
  onStop?: () => void;
  submitting?: boolean;
  stopping?: boolean;
  stopUnconfirmed?: boolean;
}

// Repeated snapshots preserve focus and edits. Any different identity, scope or
// destination is a new local decision, even if it reuses the same session ID.
export function ApprovalModal(props: ApprovalModalProps) {
  const r = props.request;
  const reviewKey = JSON.stringify([r.sessionId, r.peerDeviceId, r.peerPublicAddress, r.peerAlias, r.peerFingerprint,
    r.localFingerprint, r.verificationCode, r.knownPeer, r.directory, r.ttlSeconds, r.supportsConnectedLifetime, r.dataDestination, [...r.requestedCapabilities].sort()]);
  return <ApprovalModalContent key={reviewKey} {...props}/>;
}

// Keep the actual capability labels and descriptions aligned with the native
// request. A shorter layout must not make a high-risk checkbox look harmless.
const riskNotes:Partial<Record<Capability,string>>={
  file_read:'本次连接可读取授权目录；受保护路径禁止读取。',
  file_write:'授权目录内新建及覆盖普通文件；受保护路径禁止写入。',
  full_terminal:'可访问登录用户全部可达资源，不限于授权目录；终端仍有独立时限。',
  predefined_action:'本次连接可执行本机配置的固定运维动作。',
  network_forward:'仅可提出申请；连接后地址和端口仍须另行确认。',
  browser:'仅受管浏览器及本机选定网页，不共享原浏览器登录和凭据；未选范围仍须确认。',
  computer:'仅本机选定且驱动核验的窗口与控件；更换窗口须本机选择。',
};

function pluginBlock(request:PendingApprovalRequest,cap:Capability){
  if(cap!=='browser'&&cap!=='computer')return undefined;
  const plugin=cap==='browser'?'Agent Browser':'Cua Driver';
  if(!request.pluginBlocks)return '插件状态未确认';
  switch(request.pluginBlocks[cap]){
    case 'not_installed':return plugin+' 未安装';
    case 'not_enabled':return plugin+' 未启用';
    case 'window_not_selected':return plugin+' 未启用（未选择窗口）';
    case undefined:return undefined;
    default:return plugin+' 暂不可用';
  }
}
function capabilityLabel(cap:Capability){return cap==='file_write'?'文件写入':CAPABILITY_LABELS[cap];}
function ApprovalModalContent({ request, onApprove, onDeny, onStop, submitting, stopping, stopUnconfirmed }: ApprovalModalProps) {
  const riskId = useId();
  const summaryId = useId();
  const detailsId=useId(),identityId=useId();
  const [detailsOpen,setDetailsOpen]=useState(false);
  // Never grant a hidden capability. Diagnostics-only CLI requests retain
  // their explicit read-only approval; normal desktop grants omit diagnostics.
  const visibleCapabilities=request.requestedCapabilities.length===1?request.requestedCapabilities:request.requestedCapabilities.filter(cap=>cap!=='diagnostics');
  const [untilDisconnect,setUntilDisconnect]=useState(!!request.supportsConnectedLifetime);
  const [selection, setSelection] = useState<Capability[]>(() => visibleCapabilities.filter(cap => cap === 'diagnostics' || cap === 'file_read'));
  const disabled = !!submitting || !!stopping || !!stopUnconfirmed;
  const availableSelection=selection.filter(cap=>!pluginBlock(request,cap));
  useEffect(()=>{
    setSelection(previous=>{
      const next=previous.filter(cap=>!pluginBlock(request,cap));
      return next.length===previous.length?previous:next;
    });
  },[request]);
  const ordinarySelected=availableSelection.some(cap=>['file_read','file_write','full_terminal','predefined_action'].includes(cap));
  const minutes=Math.round(request.ttlSeconds/60);
  const toggle = (cap: Capability) => {
    if(disabled||pluginBlock(request,cap))return;
    const next = selection.includes(cap) ? selection.filter(c => c !== cap) : [...selection, cap];
    setSelection(next);
  };

  return <ApprovalDialog requestKey={request.sessionId} title="远程协助确认" onDeny={onDeny}
    headerDetail={<IconButton type="button" className="pairing-check-toggle" tooltip="查看身份核验与数据去向" aria-label="查看身份核验与数据去向" aria-expanded={detailsOpen} aria-controls={detailsId} onClick={()=>setDetailsOpen(open=>!open)}><ShieldCheck size={16} aria-hidden="true"/></IconButton>}
    onStop={stopping||stopUnconfirmed?onStop:undefined} submitting={submitting || stopUnconfirmed} stopping={stopping} stopUnconfirmed={stopUnconfirmed}
    footer={<>
      <Button data-default-deny variant="secondary" disabled={disabled} onClick={onDeny}>拒绝</Button>
      <Button variant="primary" aria-label="批准本次协助" loading={submitting} aria-describedby={summaryId+' '+identityId} tooltip='批准所选权限' disabled={disabled || availableSelection.length === 0}
        onClick={() => onApprove({capabilities:availableSelection,...(ordinarySelected?{sessionOperationsPreauthorized:true as const}:{}),commandPreauthorized:false,untilDisconnect:!!request.supportsConnectedLifetime&&untilDisconnect})}>批准本次协助</Button>
    </>}>
    <div className="approval-session-review">
      <p className="sr-only" id={summaryId} aria-live="polite">{availableSelection.length?'本次允许：'+availableSelection.map(cap=>capabilityLabel(cap)+(cap==='file_write'?'（含覆盖）':'')).join('、'):'未选择权限'}{ordinarySelected?'。所选文件及命令权限，本次连接无需重复批准。':''}</p>
      <span className="sr-only" id={identityId}>设备身份已通过协助码认证，仍须确认本次权限。</span>
      <header className="approval-peer approval-peer-card">
        <h3>{request.peerAlias}</h3><p>设备 ID <bdi>{pairingDeviceId(request.peerDeviceId,request.peerPublicAddress)}</bdi></p>
      </header>
      <div id={detailsId} hidden={!detailsOpen}>
        {detailsOpen&&<>
          <p className="pairing-caution">设备身份已通过端到端协助码认证；仍须确认本次权限。</p>
          <VerificationDetails {...request} showCode/>
          <p className="approval-notice">对端可能将获准数据提供给 AI，后续用途无法验证。</p>
          <p className="approval-destination">数据去向（对端声明）：<bdi>{request.dataDestination}</bdi></p>
        </>}
      </div>
      <dl className="approval-facts form-panel form-stack">
        <div className="form-field">
          <dt>会话时长</dt><dd>{request.supportsConnectedLifetime
            ? <Select aria-label="会话时长" disabled={disabled} value={untilDisconnect?'connected':'fixed'} onChange={e=>setUntilDisconnect(e.target.value==='connected')}>
                <option value="connected">直到断开或撤销</option>
                <option value="fixed">限时 {minutes} 分钟（空闲 10 分钟结束）</option>
              </Select> : <div className="approval-readout">{minutes} 分钟（空闲 10 分钟结束）</div>}</dd>
        </div>
        <div className="form-field"><dt>授权目录</dt><dd className="approval-readout font-mono"><bdi>{displayPath(request.directory)}</bdi></dd></div>
      </dl>
      <fieldset className="approval-grants">
        <legend>本次权限</legend>
        {visibleCapabilities.map(cap=>{
          const block=pluginBlock(request,cap);
          const risk=block||riskNotes[cap];
          return <Checkbox key={cap} className="approval-grant" data-risk={!!risk} data-plugin-blocked={!!block} aria-label={capabilityLabel(cap)}
            aria-describedby={risk?riskId+cap:undefined} disabled={disabled||!!block} checked={availableSelection.includes(cap)} onChange={()=>toggle(cap)}
            label={<span className="approval-grant-content"><span className="approval-grant-title">{capabilityLabel(cap)}</span>
              {risk&&<span id={riskId+cap} className="approval-grant-note">{risk}</span>}</span>}/>;
        })}
      </fieldset>
    </div>
  </ApprovalDialog>;
}
