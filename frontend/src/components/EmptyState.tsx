import type {LucideIcon} from 'lucide-react';

export function EmptyState({icon:Icon,title,detail}: {icon:LucideIcon;title:string;detail?:string}) {
  return <div className="empty-state">
    <span className="empty-state-icon"><Icon size={28} strokeWidth={1.6} aria-hidden="true"/></span>
    <div><p className="font-medium">{title}</p>{detail && <p className="mt-1 text-xs text-[var(--text-secondary)]">{detail}</p>}</div>
  </div>;
}
