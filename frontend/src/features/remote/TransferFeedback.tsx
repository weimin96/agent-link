import {type ReactNode} from 'react';
import {CircleX} from 'lucide-react';
import {StatusIndicator} from '@weimin96/wiui';
import './file-workspace.css';

/** The file-transfer state is a business mapping. WiUI owns status visuals,
 * accessible reason, keyboard Tooltip, animation and reduced motion. */
export function TransferStatusIndicator({label,reason,state,icon,loading=false,className='transfer-state'}:{label:string;reason?:string;state?:string;icon:ReactNode;loading?:boolean;className?:string}){
  const tone=state==='completed'?'success':state==='failed'?'danger':state==='unknown'||state==='suspended'||state==='awaiting_approval'?'warning':loading?'primary':'neutral';
  return <StatusIndicator label={label} description={reason} tone={tone} icon={icon} loading={loading} iconOnly data-state={state} className={className}/>;
}

/** Compact feedback when a request fails before a queue item is available. */
export function TransferFeedback({summary,reason}:{summary:string;reason:string}){
  return <div role="alert" className="transfer-feedback">
    <span>{summary}</span>
    <TransferStatusIndicator className="transfer-feedback-indicator" state="failed" label="错误原因" reason={reason} icon={<CircleX size={16} aria-hidden="true"/>}/>
  </div>;
}
