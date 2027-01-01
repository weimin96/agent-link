import {useId,useRef,useState,type ReactNode} from 'react';

const tabs=['输出日志','执行凭证','任务信息'] as const;
export function TaskDetailTabs({logs,evidence,info}:{logs:ReactNode;evidence:ReactNode;info:ReactNode}){
  const [tab,setTab]=useState(0);
  const uid=useId();
  const tabButtons=useRef<Array<HTMLButtonElement|null>>([]);
  return <>
    <div className="task-detail-tabs" role="tablist" aria-label="任务详情">
      {tabs.map((name,i)=><button key={name} type="button" ref={el=>{tabButtons.current[i]=el;}} role="tab" id={uid+'-tab'+i} aria-selected={tab===i} tabIndex={tab===i?0:-1} aria-controls={uid+'-panel'+i} onClick={()=>setTab(i)}
        onKeyDown={event=>{
          const next=event.key==='Home'?0:event.key==='End'?2:event.key==='ArrowRight'?(i+1)%3:event.key==='ArrowLeft'?(i+2)%3:null;
          if(next!==null){event.preventDefault();setTab(next);tabButtons.current[next]?.focus();}
        }}>{name}</button>)}
    </div>
    {[logs,evidence,info].map((content,i)=><div key={i} role="tabpanel" id={uid+'-panel'+i} aria-labelledby={uid+'-tab'+i} hidden={tab!==i} className="task-detail-panel">{content}</div>)}
  </>;
}
