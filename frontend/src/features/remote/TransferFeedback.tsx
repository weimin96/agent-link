import {useId,type ReactNode} from 'react';
import {CircleX} from 'lucide-react';
import {AppTooltip} from '../../components/AppTooltip';
import './file-workspace.css';

/** The reason is available to assistive technology even while the visual
 * tooltip is closed. The permanent status icon never adds a second row. */
export function TransferStatusIndicator({label,reason,state,children,className='transfer-state'}:{label:string;reason?:string;state?:string;children:ReactNode;className?:string}){
  const reasonId=useId();
  return <>
    <AppTooltip content={reason?<><strong>{label}</strong><br/>{reason}</>:label}>
      <span className={className} data-state={state} role="img" aria-label={label} aria-describedby={reason?reasonId:undefined} tabIndex={0}>{children}</span>
    </AppTooltip>
    {reason&&<span hidden id={reasonId}>{reason}</span>}
  </>;
}

/** Compact feedback when the request fails before a queue item is available,
 * or a task-control request fails separately from the task's receipt. */
export function TransferFeedback({summary,reason}:{summary:string;reason:string}){
  return <div role="alert" className="transfer-feedback">
    <span>{summary}</span>
    <TransferStatusIndicator className="transfer-feedback-indicator" state="failed" label="错误原因" reason={reason}><CircleX size={16} aria-hidden="true"/></TransferStatusIndicator>
  </div>;
}
