import {Fingerprint, Monitor, MonitorDown, MonitorUp, Moon, Sun, Wifi, WifiOff} from 'lucide-react';
import {StatusBadge} from '../ui';
import type {ReactNode} from 'react';
import type {RelayStatus} from '../../lib/types';
import type {ThemePreference} from '../../lib/theme';

const relayLabels:Record<RelayStatus,string> = {
  offline:'离线',unverified:'中继旧版 · 传输未核验',connected:'在线',
  disconnected:'离线',reconnecting:'连接中',policy_blocked:'网络策略阻止',
};
const relayDescriptions:Record<RelayStatus,string>={offline:'当前处于离线策略',unverified:'中继旧版 · 传输未核验',connected:'中继连接已核验',disconnected:'尚未连接中继',reconnecting:'中继正在重新连接',policy_blocked:'网络策略阻止中继连接'};
const themeLabels:Record<ThemePreference,string>={system:'跟随系统',light:'浅色',dark:'深色'};
interface Props {runtimeConnected:boolean;localDeviceName?:string|null;relayStatus:RelayStatus;preference:ThemePreference;onTheme:(theme:ThemePreference)=>void;onIdentity:()=>void;sessionControls?:ReactNode;receiving?:boolean;assisting?:boolean;}
export function GlobalToolbar({runtimeConnected,localDeviceName,relayStatus,preference,onTheme,onIdentity,sessionControls,receiving=false,assisting=false}:Props) {
  const name=runtimeConnected?localDeviceName?.trim():undefined;
  const warn=runtimeConnected&&['offline','unverified','reconnecting','policy_blocked'].includes(relayStatus);
  const tone=runtimeConnected&&relayStatus==='connected'?'success':warn?'warning':'neutral';
  const RelayIcon=runtimeConnected&&['unverified','connected','reconnecting'].includes(relayStatus)?Wifi:WifiOff;
  const ThemeIcon=preference==='system'?Monitor:preference==='dark'?Moon:Sun;
  return <header className="desk-toolbar">
    <div className="toolbar-leading">
      {name&&<span className="toolbar-device" aria-label="本机协助名称" title={name}><bdi>{name}</bdi></span>}
      <div className="relay-indicator" aria-label={runtimeConnected?`中继连接状态：${relayLabels[relayStatus]}`:'未连接桌面核心'} title={runtimeConnected?relayDescriptions[relayStatus]:'未连接桌面核心'}><StatusBadge tone={tone} icon={<RelayIcon size={14}/>} label={runtimeConnected?relayLabels[relayStatus]:'未连接桌面核心'}/></div>
      {(receiving||assisting)&&<div className="toolbar-role-status">
        {receiving&&<span role="img" aria-label="接受协助" title="接受协助"><MonitorDown size={17} aria-hidden="true"/></span>}
        {assisting&&<span role="img" aria-label="协助对方" title="协助对方"><MonitorUp size={17} aria-hidden="true"/></span>}
      </div>}
      {sessionControls&&<div className="toolbar-sessions">{sessionControls}</div>}
    </div>
    <div className="toolbar-actions">
      <button type="button" className="toolbar-identity" aria-label="本机身份" onClick={onIdentity}>
        <Fingerprint size={18} aria-hidden="true"/><span>本机身份</span>
      </button>
      <details className="toolbar-disclosure" onKeyDown={event=>{if(event.key==='Escape'){event.currentTarget.open=false;event.currentTarget.querySelector('summary')?.focus();}}} onBlur={event=>{if(!event.currentTarget.contains(event.relatedTarget))event.currentTarget.open=false;}}>
        <summary aria-label={'外观主题：'+themeLabels[preference]} title="外观主题"><ThemeIcon size={18} aria-hidden="true"/></summary>
        <div className="theme-popover" role="group" aria-label="外观主题">
          {(['system','light','dark'] as const).map(theme=><button key={theme} type="button" aria-pressed={theme===preference} onClick={event=>{onTheme(theme);const details=event.currentTarget.closest('details');if(details){details.open=false;details.querySelector('summary')?.focus();}}}>{themeLabels[theme]}</button>)}
        </div>
      </details>
    </div>
  </header>;
}
