import type {ReactNode} from 'react';
export function PageHeader({title,actions,className=""}:{title:string;actions?:ReactNode;className?:string}){
  return <header className={'desk-header-line '+className}><h1 className="page-heading">{title}</h1>{actions&&<div className="desk-page-actions">{actions}</div>}</header>;
}
