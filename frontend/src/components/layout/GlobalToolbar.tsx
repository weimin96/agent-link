import {AppTooltip} from '../AppTooltip';
import {ArrowLeft,ArrowRight,MonitorDown,Moon,RefreshCw,Sun,Wifi,WifiOff} from 'lucide-react';
import {IconButton} from '../ui';
import {Badge,DropdownMenu,Spinner} from '@weimin96/wiui';
import {type CSSProperties,type ReactNode} from 'react';
import type {RelayStatus} from '../../lib/types';
import {classifyReceiving,type ReceivingIndicator} from '../../features/desktop/receivingStatus';
import type {ThemePreference} from '../../lib/theme';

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
 sessionControls?:ReactNode;receiving?:boolean;receivingIndicator?:ReceivingIndicator;
 canGoBack?:boolean;canGoForward?:boolean;onBack?:()=>void;onForward?:()=>void;onRefresh?:()=>void;refreshing?:boolean;
}
export function GlobalToolbar({runtimeConnected,localDeviceName,relayStatus,preference,onTheme,sessionControls,receiving=false,receivingIndicator,canGoBack,canGoForward,onBack,onForward,onRefresh,refreshing}:Props) {
  const name=runtimeConnected?localDeviceName?.trim():undefined;
  // Older/standalone hosts without receiving facts never advertise a live
  // incoming route merely because a transport is connected.
  const status=receivingIndicator??classifyReceiving({runtimeConnected,networkPolicy:'auto',relayStatus,activeSession:null,pendingApproval:null,pendingFingerprint:null},{nowMs:Date.now()});
  const connectable=status.state==='connectable';
  const connecting=status.state==='connecting';
  const RelayIcon=status.state==='closed'?Wifi:WifiOff;
  return <header className="desk-toolbar" aria-label="状态栏">
    {(onBack||onForward||onRefresh)&&<nav className="toolbar-history" aria-label="页面浏览">
      {onBack&&<IconButton size="xs" aria-label="返回上一页" tooltip="返回上一页" disabled={!canGoBack} onClick={onBack}><ArrowLeft size={17} aria-hidden="true"/></IconButton>}
      {onForward&&<IconButton size="xs" aria-label="前进一页" tooltip="前进一页" disabled={!canGoForward} onClick={onForward}><ArrowRight size={17} aria-hidden="true"/></IconButton>}
      {onRefresh&&<IconButton size="xs" aria-label="刷新当前页" tooltip="刷新当前页" loading={refreshing} feedback="rotate" onClick={onRefresh}><RefreshCw size={15} aria-hidden="true" data-wii-feedback-icon=""/></IconButton>}
    </nav>}
    {(receiving||sessionControls)&&<div className="toolbar-session-zone">
      {receiving&&<div className="toolbar-role-status"><span role="img" aria-label="接受协助"><MonitorDown size={17} aria-hidden="true"/></span></div>}
      {sessionControls&&<div className="toolbar-sessions">{sessionControls}</div>}
    </div>}
    <div className="toolbar-actions">
      <div className="toolbar-status-pill">
        <AppTooltip content={status.tooltip}><div className="relay-indicator" aria-label={`接收状态：${status.label}`}><Badge variant="plain" size="sm" className="toolbar-relay-badge" tone={connectable?'success':'neutral'} pulse={connectable} pulsePattern={connectable?'stagger':undefined} indicator={connectable?<OnlineWifi/>:connecting?<Spinner size="sm" label="连接中"/>:<RelayIcon size={14}/>}><span className="toolbar-status-label">{status.label}</span></Badge></div></AppTooltip>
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
