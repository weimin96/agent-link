import type {LucideIcon} from 'lucide-react';
import {Empty} from '@weimin96/wiui';

/** Domain copy and icon; WiUI owns the empty-state presentation. */
export function EmptyState({icon:Icon,title,detail}: {icon:LucideIcon;title:string;detail?:string}) {
  return <Empty title={title} description={detail} icon={<Icon size={26} strokeWidth={1.6} aria-hidden="true"/>}/>;
}
