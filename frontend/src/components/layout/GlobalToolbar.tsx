import {AppTooltip} from '../AppTooltip';
import {ArrowLeft,ArrowRight,MonitorDown,Moon,RefreshCw,Sun,Wifi,WifiOff} from 'lucide-react';
import {IconButton} from '../ui';
import {Badge,DropdownMenu,Spinner} from '@weimin96/wiui';
import {type CSSProperties,type ReactNode} from 'react';
import type {RelayStatus} from '../../lib/types';
import type {ThemePreference} from '../../lib/theme';

const relayLabels:Record<RelayStatus,string> = {
  offline:'离线',unverified:'中继旧版 · 传输未核验',connected:'在线',
  disconnected:'离线',reconnecting:'连接中',policy_blocked:'网络策略阻止',
};
const relayDescriptions:Record<RelayStatus,string>={offline:'当前处于离线策略',unverified:'中继旧版，协议未核验',connected:'中继连接已核验',disconnected:'尚未连接中继',reconnecting:'中继正在重新连接',policy_blocked:'网络策略阻止中继连接'};
const themeLabels:Record<ThemePreference,string>={system:'跟随系统',light:'浅色',dark:'深色'};
// The existing Lucide Wi-Fi geometry (ISC license) in semantic bottom-to-top
// order. WiUI owns all stagger timing, reduced-motion and animation styling.
const wifiSegments=['M12 20h.01','M8.5 16.429a5 5 0 0 1 7 0','M5 12.859a10 10 0 0 1 14 0','M2 8.82a15 15 0 0 1 20 0'];
function OnlineWifi(){
 return <svg width={14} height={14} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
   {wifiSegments.map((d,index)=><path key={d} d={d} data-wii-motion-segment="" style={{'--wii-motion-segment-index':index} as CSSProperties}/>)}
 </svg>;
}
interface Props {
 runtimeConnected:boolean;localDeviceName?:string|null;relayStatus:RelayStatus;preference:ThemePreference;onTheme:(theme:ThemePreference)=>void;
 sessionControls?:ReactNode;receiving?:boolean;
 canGoBack?:boolean;canGoForward?:boolean;onBack?:()=>void;onForward?:()=>void;onRefresh?:()=>void;refreshing?:boolean;
}
export function GlobalToolbar({runtimeConnected,localDeviceName,relayStatus,preference,onTheme,sessionControls,receiving=false,canGoBack,canGoForward,onBack,onForward,onRefresh,refreshing}:Props) {
  const name=runtimeConnected?localDeviceName?.trim():undefined;
  const tone=runtimeConnected&&relayStatus==='connected'?'success':runtimeConnected&&['offline','policy_blocked','unverified','reconnecting'].includes(relayStatus)?'warning':'neutral';
  const RelayIcon=runtimeConnected&&['unverified','connected','reconnecting'].includes(relayStatus)?Wifi:WifiOff;
  return <header className="desk-toolbar" aria-label="状态栏">
    {(onBack||onForward||onRefresh)&&<nav className="toolbar-history" aria-label="页面浏览">
      {onBack&&<IconButton size="sm" aria-label="返回上一页" tooltip="返回上一页" disabled={!canGoBack} onClick={onBack}><ArrowLeft size={17} aria-hidden="true"/></IconButton>}
      {onForward&&<IconButton size="sm" aria-label="前进一页" tooltip="前进一页" disabled={!canGoForward} onClick={onForward}><ArrowRight size={17} aria-hidden="true"/></IconButton>}
      {onRefresh&&<IconButton size="sm" aria-label="刷新当前页" tooltip="刷新当前页" loading={refreshing} feedback="rotate" onClick={onRefresh}><RefreshCw size={15} aria-hidden="true" data-wii-feedback-icon=""/></IconButton>}
    </nav>}
    {(receiving||sessionControls)&&<div className="toolbar-session-zone">
      {receiving&&<div className="toolbar-role-status"><span role="img" aria-label="接受协助"><MonitorDown size={17} aria-hidden="true"/></span></div>}
      {sessionControls&&<div className="toolbar-sessions">{sessionControls}</div>}
    </div>}
    <div className="toolbar-actions">
      <div className="toolbar-status-pill">
        <AppTooltip content={runtimeConnected?relayDescriptions[relayStatus]:'未连接桌面核心'}><div className="relay-indicator" aria-label={runtimeConnected?`中继连接状态：${relayLabels[relayStatus]}`:'未连接桌面核心'}><Badge variant="plain" size="sm" className="toolbar-relay-badge" tone={tone} pulse={runtimeConnected&&relayStatus==='connected'} pulsePattern={runtimeConnected&&relayStatus==='connected'?'stagger':undefined} indicator={runtimeConnected&&relayStatus==='connected'?<OnlineWifi/>:runtimeConnected&&relayStatus==='reconnecting'?<Spinner size="sm" label="连接中"/>:<RelayIcon size={14}/>}><span className="toolbar-status-label">{runtimeConnected?relayLabels[relayStatus]:'未连接桌面核心'}</span></Badge></div></AppTooltip>
        {name&&<AppTooltip content={name}><span className="toolbar-device" aria-label="本机协助名称"><bdi>{name}</bdi></span></AppTooltip>}
      </div>
      <DropdownMenu.Root>
        <DropdownMenu.Trigger><IconButton className="toolbar-theme-trigger" variant="outline" shape="pill" size="sm" aria-label={'外观主题：'+themeLabels[preference]} tooltip="外观主题">{preference==='system'?<><Sun className="theme-system-light" size={16} aria-hidden="true"/><Moon className="theme-system-dark" size={16} aria-hidden="true"/></>:preference==='dark'?<Moon size={16} aria-hidden="true"/>:<Sun size={16} aria-hidden="true"/>}</IconButton></DropdownMenu.Trigger>
        <DropdownMenu.Content className="toolbar-theme-menu" aria-label="外观主题"><DropdownMenu.RadioGroup value={preference} onValueChange={value=>{if(value==='system'||value==='light'||value==='dark')onTheme(value);}}>
          {(['system','light','dark'] as const).map(theme=><DropdownMenu.RadioItem key={theme} value={theme}>{themeLabels[theme]}</DropdownMenu.RadioItem>)}
        </DropdownMenu.RadioGroup></DropdownMenu.Content>
      </DropdownMenu.Root>
    </div>
  </header>;
}
