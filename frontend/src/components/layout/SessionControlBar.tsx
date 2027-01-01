import {AppTooltip} from '../AppTooltip';
import {useDisplayClock} from '../../features/desktop/displayClock';
import {remainingSeconds} from '../../lib/sessionClock';
import {useId, useLayoutEffect, useRef, useState, type ReactNode} from 'react';
import './session-disclosure.css';
import {AlertCircle, Power, ShieldCheck} from 'lucide-react';
import {Button} from '../ui';

interface Props {
  label:string; state:string; peer?:string; remaining?:number|null; expiresAt?:string|null; untilDisconnect?:boolean;
  capabilities?:string[]; caution?:boolean;
  warning?:string; details?:ReactNode;
  actions?:ReactNode; stopLabel?:string; stopPending?:boolean; onStop?:()=>void;
}
function remainingLabel(value:number|null) {
  return value!==null&&Number.isFinite(value)?Math.floor(value/60)+':'+String(value%60).padStart(2,'0'):'待核实';
}
export function SessionControlBar({label,state,peer,remaining,expiresAt,untilDisconnect,capabilities,caution=false,warning,details,actions,stopLabel='断开连接',stopPending=false,onStop}:Props){
  const now=useDisplayClock(!!expiresAt&&!untilDisconnect);
  const duration=untilDisconnect?'直到断开':remainingLabel(remaining??remainingSeconds(expiresAt,now));
  const [open,setOpen]=useState(false);
  const grant=useRef<HTMLDetailsElement>(null);
  const bar=useRef<HTMLElement>(null);
  const panel=useRef<HTMLDivElement>(null);
  const titleId=useId();
  useLayoutEffect(()=>{
    const trigger=grant.current?.querySelector('summary'), anchor=bar.current, popup=panel.current;
    if(!open||!trigger||!anchor||!popup)return;
    // Measure the bar (including warnings/actions), not the icon's assumed offset.
    // Keep the panel on-screen even when the role, zoom or stop state changes.
    const viewport=window.visualViewport;
    const place=()=>{
      const gutter=8;
      const x=viewport?.offsetLeft??0,y=viewport?.offsetTop??0;
      const right=x+(viewport?.width??window.innerWidth),bottom=y+(viewport?.height??window.innerHeight);
      const width=Math.min(360,Math.max(0,right-x-2*gutter));
      const bounds=(anchor.closest('.desk-toolbar')??anchor).getBoundingClientRect();
      const left=Math.max(x+gutter,Math.min(trigger.getBoundingClientRect().right-width,right-gutter-width));
      const below=Math.max(0,bottom-bounds.bottom-gutter),above=Math.max(0,bounds.top-y-gutter);
      popup.style.width=width+'px';
      const flip=below<Math.min(popup.scrollHeight,above);
      Object.assign(popup.style,{
        left:left+'px',right:'auto',width:width+'px',maxHeight:(flip?above:below)+'px',
        top:flip?'auto':bounds.bottom+'px',bottom:flip?(window.innerHeight-bounds.top)+'px':'auto',
      });
    };
    place();
    const observer=typeof ResizeObserver==='undefined'?null:new ResizeObserver(place);
    observer?.observe(anchor); observer?.observe(trigger);
    window.addEventListener('resize',place);
    viewport?.addEventListener('resize',place); viewport?.addEventListener('scroll',place);
    const outside=(e:PointerEvent)=>{if(e.target instanceof Node&&grant.current&&!grant.current.contains(e.target))setOpen(false);};
    document.addEventListener('pointerdown',outside);
    return ()=>{
      observer?.disconnect();window.removeEventListener('resize',place);
      viewport?.removeEventListener('resize',place);viewport?.removeEventListener('scroll',place);
      document.removeEventListener('pointerdown',outside);
    };
  },[open]);
  const hasWarning=caution||!!warning;
  return <section ref={bar} data-grant-open={open} aria-label={label} className="session-control" data-caution={hasWarning}>
    {onStop&&<Button variant="danger" size="sm" className="session-stop" aria-label={stopLabel} tooltip={stopLabel} disabled={stopPending} onClick={onStop}><Power size={16} aria-hidden="true"/><span>{stopLabel}</span></Button>}
    <details ref={grant} open={open} className="session-grant" onKeyDown={e=>{if(e.key==='Escape'&&open){e.preventDefault();e.stopPropagation();setOpen(false);e.currentTarget.querySelector('summary')?.focus();}}} onBlur={e=>{if(!e.currentTarget.contains(e.relatedTarget))setOpen(false);}}>
      <AppTooltip disabled={open} content={[state,peer,warning].filter(Boolean).join(' · ')}><summary aria-label="本次授权范围" onClick={e=>{e.preventDefault();setOpen(value=>!value);}}>
        {hasWarning?<AlertCircle size={16} aria-hidden="true"/>:<ShieldCheck size={16} aria-hidden="true"/>}
        {caution&&<span className="session-caution-label" role="status">{state}</span>}
      </summary></AppTooltip>
      <div ref={panel} className="session-popover" tabIndex={0} role="region" aria-labelledby={titleId}>
        <strong id={titleId}>当前协助信息</strong>
        <p>{caution?'状态：'+state:state}</p>{peer&&<p className="break-all">对端：{peer}</p>}
        <p>会话时长：<span className="session-time font-mono" aria-label={'授权剩余 '+duration}>{duration}</span></p>
        <p>{capabilities?capabilities.length+' 项授权':'授权待确认'} · {capabilities?.join('、')??'待确认'}</p>
        {warning&&<p className="session-warning" role="status">{warning}</p>}
        {details}
        {actions&&<div className="session-actions">{actions}</div>}
      </div>
    </details>
  </section>;
}
