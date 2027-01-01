import {Popover} from '@weimin96/wiui';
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
  const bar=useRef<HTMLElement>(null);
  const toolbar=useRef<HTMLElement|null>(null);
  const titleId=useId();
  useLayoutEffect(()=>{
    // The trigger determines horizontal alignment; the enclosing toolbar
    // determines the vertical edge, including wrapped session actions.
    toolbar.current=bar.current?.closest<HTMLElement>('.desk-toolbar')??bar.current;
  },[]);
  const hasWarning=caution||!!warning;
  return <section ref={bar} data-grant-open={open} aria-label={label} className="session-control" data-caution={hasWarning}>
    {onStop&&<Button variant="danger" size="sm" className="session-stop" aria-label={stopLabel} tooltip={stopLabel} disabled={stopPending} onClick={()=>{setOpen(false);onStop()}}><Power size={16} aria-hidden="true"/><span className="session-stop-label">{stopLabel}</span></Button>}
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger><Button variant="ghost" size="sm" className="session-grant" aria-label="本次授权范围">
        {hasWarning?<AlertCircle size={16} aria-hidden="true"/>:<ShieldCheck size={16} aria-hidden="true"/>}
        {caution&&<span className="session-caution-label" role="status">{state}</span>}
      </Button></Popover.Trigger>
      <Popover.Content side="bottom" align="end" sideOffset={8} collisionPadding={8}
        verticalAnchorRef={toolbar} closeOnFocusOutside className="session-popover" tabIndex={0} aria-labelledby={titleId}>
        <strong id={titleId}>当前协助信息</strong>
        <p>{caution?'状态：'+state:state}</p>{peer&&<p className="break-all">对端：{peer}</p>}
        <p>会话时长：<span className="session-time font-mono" aria-label={'授权剩余 '+duration}>{duration}</span></p>
        <p>{capabilities?capabilities.length+' 项授权':'授权待确认'} · {capabilities?.join('、')??'待确认'}</p>
        {warning&&<p className="session-warning" role="status">{warning}</p>}
        {details}
        {actions&&<div className="session-actions">{actions}</div>}
      </Popover.Content>
    </Popover.Root>
  </section>;
}
