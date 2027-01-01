import {AppTooltip} from '../../components/AppTooltip';
import {Button,ProgressRing} from '@weimin96/wiui';
import {ArrowDownToLine} from 'lucide-react';
import type {OnlineUpdate} from './useOnlineUpdate';

export function UpdateBadge({update:u,installBlocked}:{update:OnlineUpdate;installBlocked:boolean}){
  if(!u.enabled||u.result?.status!=='available'||!u.result.token)return null;
  const ready=u.phase==='ready',busy=u.phase==='downloading'||u.phase==='installing',ring=busy||ready;
  const action=ready?'安装并重启':u.phase==='downloading'?'下载中':u.phase==='installing'?'正在安装':u.error?'重试下载':'下载新版本';
  const label=u.phase==='installing'?'正在安装':u.phase==='downloading'?'下载中':ready?'已下载':u.error?'重试下载':'新版本';
  const compactLabel=u.phase==='installing'?'安装中':u.error&&!ready?'重试':label;
  const title=ready&&installBlocked?'协助结束后安装并重启':action;
  return <AppTooltip content={title+' · '+u.result.latest_version}><Button type="button" variant="soft" size="sm" shape="rounded" fullWidth className="desk-update" aria-label={title+' '+u.result.latest_version}
    disabled={busy||u.phase==='checking'||(ready&&installBlocked)} onClick={ready?u.install:u.download}>
    <span className="desk-update-content"><ArrowDownToLine className="desk-update-icon" size={16} aria-hidden="true"/>
    <span className="desk-update-label">{label} {u.result.latest_version}</span>
    <span aria-hidden="true" className="desk-update-compact">{compactLabel}</span>
    {ring&&<ProgressRing label="更新下载进度" value={u.percent??undefined} indeterminate={u.percent===null} tone={ready?'success':'primary'} size={24} thickness={2.5} showValue={false} className="desk-update-ring"/>}
    </span>
  </Button></AppTooltip>;
}
