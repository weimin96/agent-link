import {AppTooltip} from '../../components/AppTooltip';
import {ArrowDownToLine} from 'lucide-react';
import type {OnlineUpdate} from './useOnlineUpdate';

export function UpdateBadge({update:u,installBlocked}:{update:OnlineUpdate;installBlocked:boolean}){
  if(!u.enabled||u.result?.status!=='available'||!u.result.token)return null;
  const ready=u.phase==='ready',busy=u.phase==='downloading'||u.phase==='installing',ring=busy||ready;
  const action=ready?'安装并重启':u.phase==='downloading'?'下载中':u.phase==='installing'?'正在安装':u.error?'重试下载':'下载新版本';
  const label=u.phase==='installing'?'正在安装':ready?'已下载':u.error?'重试下载':'新版本';
  const title=ready&&installBlocked?'协助结束后安装并重启':action;
  return <AppTooltip content={title+' · '+u.result.latest_version}><button type="button" className="desk-update" aria-label={title+' '+u.result.latest_version}
    disabled={busy||u.phase==='checking'||(ready&&installBlocked)} onClick={ready?u.install:u.download}>
    <ArrowDownToLine className="desk-update-icon" size={16} aria-hidden="true"/>
    <span className="desk-update-label">{label} {u.result.latest_version}</span>
    <span aria-hidden="true" className="desk-update-compact">{u.error&&!ready?'重试':label}</span>
    {ring&&<svg role="progressbar" aria-label="更新下载进度" aria-valuemin={0} aria-valuemax={100} aria-valuenow={u.percent??undefined}
      className={u.percent===null?'desk-update-ring indeterminate':'desk-update-ring'} width="17" height="17" viewBox="0 0 20 20">
      <circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" opacity=".28" strokeWidth="2.5"/>
      <circle cx="10" cy="10" r="7.5" fill="none" stroke="currentColor" strokeWidth="2.5" pathLength="100"
        strokeDasharray={`${u.percent??25} 100`} transform="rotate(-90 10 10)"/>
    </svg>}
  </button></AppTooltip>;
}
