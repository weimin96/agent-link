import { type ReactNode, useEffect, useRef, useId } from 'react';
import { Power, ShieldCheck, X } from 'lucide-react';
import { Button } from './ui';
import './approval-dialog.css';

interface ApprovalDialogProps {
  requestKey: string;
  title: string;
  children: ReactNode;
  footer: ReactNode;
  verification?: ReactNode;
  headerDetail?: ReactNode;
  compact?: boolean;
  onDeny: () => void;
  onStop?: () => void;
  submitting?: boolean;
  stopping?: boolean;
  stopUnconfirmed?: boolean;
}

/** Respect collapsed details, hidden/inert descendants, and disabled controls. */
export function dialogTabStops(root:HTMLElement):HTMLElement[]{
  return Array.from(root.querySelectorAll<HTMLElement>('button,input,select,textarea,a[href],summary,[tabindex],[contenteditable="true"]')).filter(el=>{
    if(el.tabIndex<0||el.matches(':disabled,input[type="hidden"]'))return false;
    for(let node:HTMLElement|null=el;node&&node!==root;node=node.parentElement){
      if(node.hidden||node.hasAttribute('inert')||node.getAttribute('aria-hidden')==='true')return false;
      const style=getComputedStyle(node);
      if(style.display==='none'||style.visibility==='hidden'||style.visibility==='collapse')return false;
      if(node.parentElement instanceof HTMLDetailsElement&&!node.parentElement.open&&node!==node.parentElement.querySelector(':scope > summary'))return false;
    }
    return true;
  }).sort((a,b)=>{
    // Positive tabindex precedes native order; ties stay in document order.
    const order=(el:HTMLElement)=>el.tabIndex>0?el.tabIndex:Number.MAX_SAFE_INTEGER;
    return order(a)-order(b);
  });
}

/** Only request identity, not repeated snapshots or callback references,
 * resets focus. The body alone scrolls; all critical actions stay reachable. */
export function ApprovalDialog({ requestKey, title, children, footer, verification, headerDetail, compact, onDeny, onStop, submitting, stopping, stopUnconfirmed }: ApprovalDialogProps) {
  const panel = useRef<HTMLElement>(null);
  const overlay=useRef<HTMLDivElement>(null);
  const titleId=useId();
  const deny = useRef(onDeny);
  const busy = useRef(!!submitting || !!stopping);
  deny.current = onDeny;
  busy.current = !!submitting || !!stopping;
  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const root = panel.current;
    if(!root)return;
    // Native inert prevents pointer, keyboard and assistive-technology access
    // to the background. Restore only attributes this dialog owns.
    const changed:HTMLElement[]=[];
    const hideBackground=()=>{
      let ancestor:HTMLElement|null=overlay.current;
      while(ancestor?.parentElement){
        for(const sibling of Array.from(ancestor.parentElement.children)){
          if(sibling!==ancestor&&sibling instanceof HTMLElement&&!sibling.hasAttribute('inert')){
            sibling.setAttribute('inert','');changed.push(sibling);
          }
        }
        if(ancestor.parentElement===document.body)break;
        ancestor=ancestor.parentElement;
      }
    };
    hideBackground();
    const observer=new MutationObserver(hideBackground);
    for(let ancestor:HTMLElement|null=overlay.current;ancestor?.parentElement;ancestor=ancestor.parentElement){
      observer.observe(ancestor.parentElement,{childList:true});
      if(ancestor.parentElement===document.body)break;
    }
    const focusSafe=()=>{
      const stops=dialogTabStops(root);
      const denyTarget=stops.find(el=>el.hasAttribute('data-default-deny'));
      (denyTarget??stops[0]??root).focus();
    };
    focusSafe();
    const onFocus=(event:FocusEvent)=>{if(event.target instanceof Node&&!root.contains(event.target))focusSafe();};
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        if (!busy.current) deny.current();
      }
      if (event.key !== 'Tab') return;
      const all=dialogTabStops(root);
      if (!all.length) { event.preventDefault(); root.focus(); return; }
      const first=all[0]!,last=all[all.length-1]!;
      const focus=document.activeElement;
      const outside=!all.includes(focus as HTMLElement);
      if (event.shiftKey && (focus===first||outside)) {event.preventDefault();last.focus();}
      else if (!event.shiftKey && (focus===last||outside)) {event.preventDefault();first.focus();}
    };
    window.addEventListener('keydown',onKey);
    document.addEventListener('focusin',onFocus);
    return () => {
      window.removeEventListener('keydown',onKey);
      document.removeEventListener('focusin',onFocus);
      observer.disconnect();
      changed.forEach(el=>el.removeAttribute('inert'));
      if (previous?.isConnected && !root.contains(previous) && !previous.matches(':disabled')&&!previous.closest('[hidden],[inert]')) previous.focus();
      else document.getElementById('main-content')?.focus();
    };
  }, [requestKey]);
  return <div ref={overlay} className="approval-overlay" role="dialog" aria-modal="true" aria-labelledby={titleId}>
    <section ref={panel} tabIndex={-1} className={compact?"approval-panel approval-panel--compact":"approval-panel"}>
      <header className="approval-header">
        <ShieldCheck aria-hidden="true" size={20} />
        <h2 id={titleId}>{title}</h2>{headerDetail}
        <button type="button" disabled={submitting || stopping} aria-label="关闭授权窗口并拒绝" onClick={onDeny} className="approval-close">
          <X aria-hidden="true" size={16}/>
        </button>
      </header>
      <div data-testid="approval-scroll-body" className="approval-scroll">{children}</div>
      <footer className="approval-footer">
        {verification}
        {stopUnconfirmed && <p role="alert" className="approval-stop-error">无法确认会话是否已停止，请重试。</p>}
        <div className="approval-actions">
          <div className="approval-decisions">{footer}</div>
          {onStop && <Button variant="ghost" className="approval-stop" disabled={stopping} onClick={onStop}>
            <Power aria-hidden="true" size={15}/>
            {stopping ? '正在停止协助…' : stopUnconfirmed ? '重试停止整个协助' : '立即停止整个协助'}
          </Button>}
        </div>
      </footer>
    </section>
  </div>;
}
