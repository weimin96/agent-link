import {useEffect,useRef,type ReactNode} from 'react';
import './navigation-motion.css';
import {NotificationProvider} from '../NotificationProvider';
import {Bot, Cable, History, Puzzle, Settings2, Star} from 'lucide-react';
import {navigateButtonGroup} from '../navKeys';
import type {NavTab} from '../../lib/types';

export const NAV_ITEMS = [
  {id:'assist',label:'远程协助',icon:Cable,shortcut:1},
  {id:'favorites',label:'收藏设备',icon:Star,shortcut:7},
  {id:'audit',label:'记录',icon:History,shortcut:4},
  {id:'plugins',label:'插件中心',icon:Puzzle,shortcut:3},
  {id:'settings',label:'设置',icon:Settings2,shortcut:5},
  {id:'ai',label:'AI 接入',icon:Bot,shortcut:6},
] as const;

interface AppShellProps {
  toolbar:ReactNode;
  updateBadge?:ReactNode;
  sessionControls:ReactNode;
  activeTab:NavTab;
  workspace:boolean;
  onNavigate:(tab:NavTab)=>void;
  onIdentity?:()=>void;
  children:ReactNode;
  overlays:ReactNode;
}
export function AppShell({updateBadge,toolbar,sessionControls,activeTab,workspace,onNavigate,onIdentity,children,overlays}:AppShellProps) {
  const content=useRef<HTMLDivElement>(null);
  const previous=useRef({activeTab,workspace});
  useEffect(()=>{
    const changed=previous.current.activeTab!==activeTab||previous.current.workspace!==workspace;
    previous.current={activeTab,workspace};
    const area=content.current;
    if(!changed||!area?.animate||!window.matchMedia)return;
    const reduced=window.matchMedia('(prefers-reduced-motion: reduce)');
    if(reduced.matches)return;
    // Animate the existing surface; never re-key children or reset a live form.
    const animation=area.animate([{opacity:.78},{opacity:1}],{duration:145,easing:'ease-out'});
    const stop=()=>{if(reduced.matches)animation.cancel();};
    reduced.addEventListener('change',stop);
    return ()=>{reduced.removeEventListener('change',stop);animation.cancel();};
  },[activeTab,workspace]);
  return <NotificationProvider><div className="desk-shell" onKeyDown={event=>{
    if(!event.altKey||event.ctrlKey||event.metaKey||event.shiftKey||event.repeat||event.nativeEvent.isComposing||event.defaultPrevented)return;
    if(!(event.target instanceof Element)||event.target.closest('input,textarea,select,[contenteditable=true],[role=dialog]')||document.querySelector('[role=dialog][aria-modal="true"]'))return;
    const shortcut=Number(/^Digit([1-7])$/.exec(event.code)?.[1]??0);
    if(shortcut===2&&onIdentity){event.preventDefault();onIdentity();return;}
    const item=NAV_ITEMS.find(nav=>nav.shortcut===shortcut);
    if(item){event.preventDefault();onNavigate(item.id);}
  }}>
    <a href="#main-content" className="sr-only focus:not-sr-only focus:absolute focus:top-1 focus:left-1 focus:z-50 focus:rounded focus:bg-[var(--bg-surface)] focus:px-3 focus:py-2" onClick={event=>{event.preventDefault();document.getElementById('main-content')?.focus();}}>跳转到主内容</a>
    {toolbar}
    {sessionControls}
    <div className="desk-body">
      <nav aria-label="主导航" onKeyDown={navigateButtonGroup} className="desk-nav">
        {NAV_ITEMS.map(({id,label,icon:Icon,shortcut})=>
          <button key={id} data-nav={id} type="button" className="desk-nav-item" aria-label={label} title={label+' · Alt+'+shortcut} aria-keyshortcuts={'Alt+'+shortcut} aria-current={activeTab===id?'page':undefined} onClick={()=>onNavigate(id)}>
            <Icon size={18} strokeWidth={1.8} aria-hidden="true"/><span>{label}</span>
          </button>)}
        {updateBadge}
      </nav>
      <main id="main-content" tabIndex={-1} className={`desk-main ${workspace?'desk-main--workspace':''}`}>
        <div ref={content} className={`desk-content ${workspace?'desk-content--workspace':''}`}>
          <h1 className={workspace?'sr-only':'page-heading'}>{workspace?'工程工作区':NAV_ITEMS.find(item=>item.id===activeTab)?.label}</h1>
          {children}
        </div>
      </main>
    </div>
    {overlays}
  </div></NotificationProvider>;
}
