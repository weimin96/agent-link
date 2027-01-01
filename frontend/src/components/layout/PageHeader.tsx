import type {ReactNode} from 'react';
export function PageHeader({title,actions}:{title:string;actions?:ReactNode}){
  return <header className="desk-header-line"><h1 className="page-heading">{title}</h1>{actions&&<div className="desk-page-actions">{actions}</div>}</header>;
}
