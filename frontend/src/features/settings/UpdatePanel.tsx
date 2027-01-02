import {Card,Progress,SettingsGroup,SettingsRow,StatusIndicator} from '@weimin96/wiui';
import {Download,RefreshCw} from 'lucide-react';
import {useState} from 'react';
import {installedNotes,ReleaseNotes,ReleaseNotesDialog} from './ReleaseNotes';
import {version} from '../../../package.json';
import {Button} from '../../components/ui';
import {OperationNotice} from '../../components/OperationNotice';
import type {NetworkPolicy} from '../../lib/types';
import type {OnlineUpdate} from './useOnlineUpdate';

export function UpdatePanel({update:u,disabled,policy,unavailableReason}:{update:OnlineUpdate;disabled:boolean;policy:NetworkPolicy;unavailableReason?:string}){
  const available=u.result?.status==='available',ready=u.phase==='ready',downloading=u.phase==='downloading';
  const currentVersion=u.result?.current_version??version,currentNotes=installedNotes(currentVersion);
  const [showCurrentNotes,setShowCurrentNotes]=useState(false);
  return <Card.Root variant="plain" padding="md" className="settings-section form-stack text-sm">
    <h2>软件更新</h2>
    <SettingsGroup density="compact" dividers={false}>
      <SettingsRow label="当前版本" controlWidth="min(68%, 580px)">
    <div className="flex w-full flex-wrap items-center justify-between gap-3"><div className="min-w-0 space-y-1 [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <p className="font-medium">AgentLink · {currentVersion}</p>
        {currentNotes&&<Button variant="ghost" size="sm" onClick={()=>setShowCurrentNotes(true)}>更新日志</Button>}
        {u.result?.status==='up_to_date'&&u.enabled&&u.phase==='idle'&&!u.error&&<span role="status"><StatusIndicator tone="success" size="sm" label="当前已是最新版本"/></span>}
      </div>
      {u.checkedAt&&<p className="text-xs text-[var(--text-secondary)]">上次检查 {u.checkedAt.toLocaleString('zh-CN')}</p>}
    </div>
    {(u.phase==='idle'||u.phase==='checking')&&<Button variant="secondary" disabled={!u.enabled||u.phase==='checking'} loading={u.phase==='checking'} feedback="rotate" aria-label={u.phase==='checking'?'检查中…':u.error&&!available?'重新检查':'检查更新'} onClick={u.check}>
      <RefreshCw size={16} aria-hidden="true" data-wii-feedback-icon=""/>{u.phase==='checking'?'检查中…':u.error&&!available?'重新检查':'检查更新'}</Button>}
    </div>
      </SettingsRow>
    </SettingsGroup>
    {!u.enabled&&<p role="status">{unavailableReason??(policy==='offline'?'离线模式':'当前网络模式')+'下无法更新。'}</p>}
    {u.result?.status==='not_configured'&&<p role="status">当前安装包未配置在线更新，请使用官网安装包升级。</p>}
    {available&&<div className="space-y-3 border-t border-[var(--border-subtle)] pt-4">
      <p className="font-semibold">发现新版本 {u.result?.latest_version}</p>
      {u.result?.notes&&<div className="max-h-[40vh] overflow-y-auto"><ReleaseNotes notes={u.result.notes}/></div>}
      {downloading?<div role="status"><p>{u.percent!==null?`下载中 ${u.percent}%`:'正在下载…'}</p>
        <Progress label="更新下载进度" value={u.percent??undefined} className="w-full"/></div>
      :u.phase==='installing'?<p role="status">正在安装并重启…</p>
      :ready?<><p role="status">{disabled?'更新已下载，协助结束后可安装。':'更新已下载，安装后将重启 AgentLink。'}</p>
        <Button disabled={disabled||!u.enabled} onClick={u.install}>安装并重启</Button></>
      :<Button disabled={!u.enabled||u.phase==='checking'||!u.result?.token} onClick={u.download}><Download size={16}/>{u.error?'重试下载':'下载更新'}</Button>}
    </div>}
    {showCurrentNotes&&currentNotes&&<ReleaseNotesDialog version={currentVersion} notes={currentNotes} onDismiss={()=>setShowCurrentNotes(false)}/>}
    <OperationNotice source="software-update" error={u.error} context="update" snapshot/>
  </Card.Root>;
}
