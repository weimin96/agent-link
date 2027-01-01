import type {ReactNode} from 'react';
import {ArrowLeft} from 'lucide-react';
import {Button} from '../../components/ui';

export function TaskWorkbenchHeader({peer,onReturn,controls}:{peer?:string;onReturn?:()=>void;controls?:ReactNode}){return <header className="task-workbench-header"><div><h2>任务与传输详情</h2>{peer&&<p>{peer}</p>}</div><div className="task-workbench-actions">{controls}{onReturn&&<Button size="sm" variant="secondary" onClick={onReturn}><ArrowLeft size={15} aria-hidden="true"/>返回工作台</Button>}</div></header>;}
