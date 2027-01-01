import type {ReactElement,ReactNode} from 'react';
import {Tooltip} from '@weimin96/wiui';

/** Application call sites share WiUI's actual trigger, portal, delays and
 * dismissal behavior. No additional DOM wrapper or native title is emitted. */
export function AppTooltip({content,children,disabled=false}:{content?:ReactNode;children:ReactElement<Record<string,unknown>>;disabled?:boolean}){
  if(!content)return children;
  return <Tooltip.Root disabled={disabled}><Tooltip.Trigger>{children}</Tooltip.Trigger><Tooltip.Content>{content}</Tooltip.Content></Tooltip.Root>;
}
