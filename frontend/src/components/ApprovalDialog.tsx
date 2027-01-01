import { type CSSProperties,type ReactNode } from 'react';
import {Dialog} from '@weimin96/wiui';
import { Power, ShieldCheck, X } from 'lucide-react';
import { Button,IconButton } from './ui';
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

/** Only request identity, not repeated snapshots or callback references,
 * resets focus. The body alone scrolls; all critical actions stay reachable. */
export function ApprovalDialog({ requestKey, title, children, footer, verification, headerDetail, compact, onDeny, onStop, submitting, stopping, stopUnconfirmed }: ApprovalDialogProps) {
  // WiUI owns the actual modal isolation, tab trap, outside-click policy
  // and focus restoration. The approval decision remains application state;
  // a dismissal cannot approve, or interrupt an in-flight decision.
  return <Dialog.Root key={requestKey} open closeOnOutsideClick={false}
    onOpenChange={open=>{if(!open&&!submitting&&!stopping)onDeny();}}>
    <Dialog.Content size={compact?"sm":"md"} style={{"--wii-dialog-width":compact?"480px":"560px"} as CSSProperties} backdropClassName="agentlink-approval-backdrop" className={compact?"agentlink-approval-dialog agentlink-approval-dialog--compact":"agentlink-approval-dialog"} initialFocus="[data-default-deny]:not(:disabled)" animateSize={false}>
    <section className={compact?"approval-panel approval-panel--compact":"approval-panel"}>
      <header className="approval-header">
        <ShieldCheck aria-hidden="true" size={20} />
        <Dialog.Title>{title}</Dialog.Title>{headerDetail}
        <IconButton type="button" size="sm" shape="rounded" disabled={submitting || stopping} aria-label="关闭授权窗口并拒绝" onClick={onDeny} className="approval-close">
          <X aria-hidden="true" size={16}/>
        </IconButton>
      </header>
      <div data-testid="approval-scroll-body" className="approval-scroll">{children}</div>
      <footer className="approval-footer">
        {verification}
        {stopUnconfirmed && <p role="alert" className="approval-stop-error">无法确认会话是否已停止，请重试。</p>}
        <div className="approval-actions">
          <div className="approval-decisions">{footer}</div>
          {onStop && <Button size="md" variant="danger" className="approval-stop" disabled={stopping} onClick={onStop}>
            <Power aria-hidden="true" size={15}/>
            {stopping ? '正在停止协助…' : stopUnconfirmed ? '重试停止整个协助' : '立即停止整个协助'}
          </Button>}
        </div>
      </footer>
    </section>
    </Dialog.Content>
  </Dialog.Root>;
}
