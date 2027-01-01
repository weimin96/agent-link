import {createContext,useCallback,useContext,useEffect,useId,useLayoutEffect,useRef,useState,type ReactNode,type RefObject} from 'react';
import {ChevronDown,X} from 'lucide-react';
import {Toast,IconButton} from '@weimin96/wiui';
import {AppTooltip} from './AppTooltip';
import './notification.css';

export type NoticeTone='success'|'status'|'ended'|'error';
export type NoticeContent={
  title:string;
  description?:string;
  tone:NoticeTone;
  code?:string;
  reason?:string;
  technical?:string;
  tooltip?:string;
  closeLabel?:string;
};
type Entry={id:number;source:string;fingerprint:string;content:NoticeContent;onDismiss?:()=>void};
type Publish=(source:string,notice:NoticeContent|null,snapshot:boolean,onDismiss?:()=>void,resolved?:boolean)=>void;
const NoticeContext=createContext<Publish|null>(null);
const MAX_NOTICES=24;
const MAX_SOURCES=256;
const SUCCESS_LIFETIME_MS=5000;
type DismissReason='timeout'|'close';
const fingerprint=(notice:NoticeContent)=>JSON.stringify([notice.title,notice.description,notice.tone,notice.code,notice.reason,notice.technical]);

/** Stay as close to the bottom-right as possible without putting the fixed
 * notice over the visible form controls. At very small window heights only
 * the overlay moves; no padding, scrolling or focus changes are imposed on
 * the actual workspace. A submit/focused field outranks other form controls
 * when the entire viewport is crowded. */
function useAvoidFormOverlap(ref:RefObject<HTMLElement|null>,visible:boolean){
  useLayoutEffect(()=>{
    const stack=ref.current,main=document.querySelector<HTMLElement>('#main-content');
    if(!visible||!stack||!main)return;
    let frame=0,offset=0;
    const place=()=>{
      frame=0;
      const bounds=stack.getBoundingClientRect();
      if(!bounds.width||!bounds.height)return;
      const baseTop=bounds.top+offset,baseBottom=bounds.bottom+offset;
      const view=main.getBoundingClientRect();
      const max=Math.max(0,baseTop-Math.max(4,view.top+4));
      const elements=Array.from(main.querySelectorAll<HTMLElement>('form button, form input, form select, form textarea'));
      const focused=document.activeElement;
      if(focused instanceof HTMLElement&&main.contains(focused)&&!elements.includes(focused))elements.push(focused);
      const boxes=elements.flatMap(element=>{
        const r=element.getBoundingClientRect();
        if(!r.width||!r.height||getComputedStyle(element).visibility==='hidden')return [];
        const clipped={top:Math.max(view.top,r.top),bottom:Math.min(view.bottom,r.bottom),left:Math.max(view.left,r.left),right:Math.min(view.right,r.right)};
        const width=Math.min(bounds.right,clipped.right)-Math.max(bounds.left,clipped.left);
        if(width<=0||clipped.top>=clipped.bottom)return [];
        const priority=element===focused||element.matches('button[type="submit"],input[type="submit"]')?100:1;
        return [{...clipped,width,priority}];
      });
      const scores=(shift:number)=>boxes.reduce((total,r)=>{
        const height=Math.min(baseBottom-shift,r.bottom)-Math.max(baseTop-shift,r.top);
        return total+Math.max(0,height)*r.width*r.priority;
      },0);
      // Candidate positions align just above a form control. Choose the closest
      // zero-overlap position, or the least overlap with priority controls if no
      // such position can fit within this viewport.
      const options=[0,...boxes.map(r=>Math.max(0,baseBottom-r.top+4)).filter(n=>n<=max)].sort((a,b)=>a-b);
      let best=0,bestScore=scores(0);
      for(const candidate of options){
        const score=scores(candidate);
        if(score<bestScore){best=candidate;bestScore=score;}
        if(bestScore===0)break;
      }
      if(Math.abs(best-offset)>.5){
        offset=best;
        stack.style.setProperty('--toast-avoidance',`${offset}px`);
      }
    };
    const schedule=()=>{if(!frame)frame=window.requestAnimationFrame(place);};
    place();
    window.addEventListener('resize',schedule);
    main.addEventListener('scroll',schedule,true);
    document.addEventListener('focusin',schedule);
    const observer=typeof ResizeObserver==='undefined'?undefined:new ResizeObserver(schedule);
    observer?.observe(stack);observer?.observe(main);
    return ()=>{
      if(frame)window.cancelAnimationFrame(frame);
      window.removeEventListener('resize',schedule);
      main.removeEventListener('scroll',schedule,true);
      document.removeEventListener('focusin',schedule);
      observer?.disconnect();
      stack.style.removeProperty('--toast-avoidance');
    };
  },[ref,visible]);
}

function NoticeCard({content,onDismiss}:{content:NoticeContent;onDismiss:(reason:DismissReason)=>void}){
  const {title,description,tone,code,reason,technical,tooltip,closeLabel}=content;
  const variant=tone==='error'?'danger':tone==='success'?'success':'info';
  // Custom acknowledgement labels (e.g. disconnect receipts) are manual-only.
  // Ordinary successful operations are transient; no timeout clears a source.
  const transient=tone==='success'&&!closeLabel;
  const [hovered,setHovered]=useState(false);
  const [focused,setFocused]=useState(false);
  const [expanded,setExpanded]=useState(false);
  const [clipped,setClipped]=useState(false);
  const copy=useRef<HTMLSpanElement>(null);
  const detailsId=useId();
  const expandable=!!(description||code||reason||technical)||clipped||expanded||[...title].length>16;
  const latestDismiss=useRef(onDismiss);latestDismiss.current=onDismiss;
  // The default one-line title is visually ellipsized, not shortened in the
  // source receipt. Even a title without a body can be opened if it overflows.
  useLayoutEffect(()=>{
    const heading=copy.current?.querySelector<HTMLElement>('.toast-title');
    if(!heading||expanded)return;
    const measure=()=>{if(heading.clientWidth>0)setClipped(heading.scrollWidth>heading.clientWidth+1);};
    measure();
    if(typeof ResizeObserver==='undefined')return;
    const observer=new ResizeObserver(measure);
    observer.observe(heading);
    return ()=>observer.disconnect();
  },[title,expanded]);
  useEffect(()=>{
    if(!transient||hovered||focused||expanded)return;
    const timer=window.setTimeout(()=>latestDismiss.current('timeout'),SUCCESS_LIFETIME_MS);
    return ()=>window.clearTimeout(timer);
  },[transient,hovered,focused,expanded]);
  return <Toast.Notification className={`toast-card is-${tone}${expanded?' is-expanded':''}${closeLabel==='关闭停止结果提示'?' disconnect-notice-card':''}`} variant={variant} title={<AppTooltip content={tooltip}><span className="toast-copy" ref={copy} tabIndex={tooltip?0:undefined}><strong className="toast-title">{title}</strong>{description&&!expanded&&<span className="sr-only">{description}</span>}</span></AppTooltip>}
    onMouseEnter={transient?()=>setHovered(true):undefined}
    onMouseLeave={transient?()=>setHovered(false):undefined}
    onFocusCapture={transient?()=>setFocused(true):undefined}
    onBlurCapture={transient?event=>{if(!event.currentTarget.contains(event.relatedTarget))setFocused(false);}:undefined}
    onKeyDown={event=>{if(expanded&&event.key==='Escape'){event.stopPropagation();event.preventDefault();setExpanded(false);}}}
    actions={<>
      {expandable&&<AppTooltip content={expanded?'收起详情':'查看详情'}><IconButton className="toast-detail-toggle" variant="ghost" size="xs" aria-expanded={expanded} aria-controls={detailsId}
        aria-label={(expanded?'收起通知详情：':'查看通知详情：')+title} onClick={()=>setExpanded(value=>!value)}><ChevronDown size={14} aria-hidden="true"/></IconButton></AppTooltip>}
      <AppTooltip content="关闭提示"><IconButton className="toast-close" variant="ghost" size="xs" aria-label={closeLabel??'关闭提示：'+title} onClick={()=>onDismiss('close')}><X size={15} aria-hidden="true"/></IconButton></AppTooltip>
    </>}>
    {expandable&&<div id={detailsId} className="toast-details" hidden={!expanded}>
      {expanded&&<>
        {description&&<p>{description}</p>}
        {(code||reason||technical)&&<div className="toast-technical">
          <span>技术详情</span>
          {(code||reason)&&<p>{[code,reason].filter(Boolean).join(' · ')}</p>}
          {technical&&<code>{technical}</code>}
        </div>}
      </>}
    </div>}
  </Toast.Notification>;
}

export function NotificationProvider({children}:{children:ReactNode}){
  const [entries,setEntries]=useState<Entry[]>([]);
  const [overflow,setOverflow]=useState(0);
  const entriesRef=useRef<Entry[]>([]);
  const stackRef=useRef<HTMLDivElement>(null);
  useAvoidFormOverlap(stackRef,entries.length>0||overflow>0);
  const lastBySource=useRef(new Map<string,string>());
  const seq=useRef(0);
  const publish=useCallback<Publish>((source,content,snapshot,onDismiss,resolved)=>{
    const last=lastBySource.current;
    // A polling component may briefly mount with no evidence. Only an explicit
    // event source can reset on empty; remounting a snapshot is not a new error.
    if(!content){
      if(!snapshot||resolved)last.delete(source);
      // Explicit fresh evidence resolves only this source. An ordinary null
      // value (navigation, cleared local form) still preserves receipts.
      if(resolved&&entriesRef.current.some(row=>row.source===source)){
        const next=entriesRef.current.filter(row=>row.source!==source);
        entriesRef.current=next;setEntries(next);
      }
      return;
    }
    const key=fingerprint(content);
    if(last.get(source)===key){
      // A later peer acknowledgement may enrich the existing receipt, not
      // manufacture a second disconnect notification.
      const previous=entriesRef.current.find(row=>row.source===source&&row.fingerprint===key);
      if(previous&&previous.content.tooltip!==content.tooltip){
        const refreshed=entriesRef.current.map(row=>row.id===previous.id?{...row,content}:row);
        entriesRef.current=refreshed;setEntries(refreshed);
      }
      return;
    }
    last.delete(source);
    last.set(source,key);
    if(last.size>MAX_SOURCES)last.delete(last.keys().next().value!);
    // Multiple actual results are independent. A duplicate already on screen
    // (including a StrictMode effect replay) should not add another card.
    if(entriesRef.current.some(row=>row.source===source&&row.fingerprint===key))return;
    const next=[{id:++seq.current,source,fingerprint:key,content,onDismiss},...entriesRef.current];
    if(next.length>MAX_NOTICES){
      // Keep actionable existing receipts; account for excess rather than silently
      // losing them. Repeated failures are deduped above.
      setOverflow(n=>n+1);
      return;
    }
    entriesRef.current=next;setEntries(next);
  },[]);
  const dismiss=useCallback((id:number,reason:DismissReason)=>{
    const row=entriesRef.current.find(item=>item.id===id);
    if(!row)return;
    const next=entriesRef.current.filter(item=>item.id!==id);
    entriesRef.current=next;setEntries(next);
    if(reason==='timeout')return;
    row.onDismiss?.();
    // Arrival and expiry never move focus. After explicit keyboard dismissal, recover a
    // useful focus target only if the removed control left focus on the body.
    window.requestAnimationFrame?.(()=>{
      if(document.activeElement===document.body&&!document.querySelector('[aria-modal="true"]'))(document.querySelector<HTMLElement>('.toast-stack .toast-close')??document.getElementById('main-content'))?.focus();
    });
  },[]);
  return <NoticeContext.Provider value={publish}>
    {children}
    {(entries.length>0||overflow>0)&&<Toast.Viewport role="complementary" placement="bottom-end" ref={stackRef} className="toast-stack" aria-label="通知">
      {entries.length>1&&<div className="toast-count">{entries.length} 条通知</div>}
      <div className="toast-list">
        {entries.map(row=><NoticeCard key={row.id} content={row.content} onDismiss={reason=>dismiss(row.id,reason)}/>)}
        {overflow>0&&<NoticeCard content={{title:`另有 ${overflow} 条通知，请查看相关记录。`,tone:'status'}} onDismiss={()=>setOverflow(0)}/>}
      </div>
    </Toast.Viewport>}
  </NoticeContext.Provider>;
}

/** Source state remains authoritative; closing only acknowledges presentation. */
export function Notification({source,content,snapshot=false,clearOnUnmount=false,onDismiss,resolved=false}:{source:string;content:NoticeContent|null;snapshot?:boolean;clearOnUnmount?:boolean;onDismiss?:()=>void;resolved?:boolean}){
  const publish=useContext(NoticeContext);
  const latestDismiss=useRef(onDismiss);
  latestDismiss.current=onDismiss;
  const current=content?fingerprint(content):'';
  // Isolated component stories/tests have no AppShell. Preserve a single fixed
  // fallback with the same dismissal behavior instead of an in-flow banner.
  const [dismissed,setDismissed]=useState<string|null>(null);
  const stackRef=useRef<HTMLDivElement>(null);
  useAvoidFormOverlap(stackRef,!publish&&!!content&&dismissed!==current);
  useEffect(()=>{setDismissed(null);},[current]);
  const stableContent=useRef(content);stableContent.current=content;
  useEffect(()=>{
    publish?.(source,stableContent.current,snapshot,()=>latestDismiss.current?.(),resolved);
  },[publish,source,current,content?.tooltip,snapshot,resolved]);
  useEffect(()=>()=>{if(clearOnUnmount)publish?.(source,null,false);},[publish,source,clearOnUnmount]);
  if(publish||!content||dismissed===current)return null;
  return <Toast.Viewport role="complementary" placement="bottom-end" ref={stackRef} className="toast-stack toast-standalone" aria-label="通知">
    <NoticeCard key={current} content={content} onDismiss={reason=>{setDismissed(current);if(reason==='close')latestDismiss.current?.();}}/>
  </Toast.Viewport>;
}
