import {Popover} from '@weimin96/wiui';
import {CircleHelp} from 'lucide-react';
import type {ReactNode} from 'react';
import {IconButton} from './ui';
import '@weimin96/wiui/styles/popover.css';
import './help-popover.css';

/** A compact, keyboard-accessible, read-only explanation beside a form label. */
export function HelpPopover({label,title,children}:{label:string;title:string;children:ReactNode}){
  return <Popover.Root>
    <Popover.Trigger>
      <IconButton className="help-popover-trigger" size="sm" type="button" aria-label={label}
        onMouseDown={event=>event.preventDefault()}><CircleHelp size={14} aria-hidden="true"/></IconButton>
    </Popover.Trigger>
    <Popover.Content aria-label={title} className="help-popover-content" onMouseDown={event=>event.preventDefault()}>
      {children}
    </Popover.Content>
  </Popover.Root>;
}
