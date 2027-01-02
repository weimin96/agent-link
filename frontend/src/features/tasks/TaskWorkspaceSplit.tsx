import {useId,useLayoutEffect,useRef,useState,type ReactNode} from 'react';
import {Button} from '../../components/ui';
import {SplitPanel} from '@weimin96/wiui';
import {ArrowLeft} from 'lucide-react';
import type {TaskViewMode} from './useTaskNavigation';
import './task-workspace.css';

interface ListActions {
  open:(key:string)=>void;
  bind:(key:string,node:HTMLButtonElement|null)=>void;
}
interface Props {
  selectedKey:string|null;
  mode:TaskViewMode;
  listAnchorKey:string|null;
  onSelect:(key:string)=>void;
  onBack:()=>void;
  list:(actions:ListActions)=>ReactNode;
  detail:(back:ReactNode)=>ReactNode;
}
const MIN=230,MAX=520,DEFAULT_SHARE=38,MIN_DETAIL=340,DIVIDER=8;
// Stable user preference key across desktop upgrades.
const WIDTH_KEY='agentlink.ui.task-list-width.v1';
const clamp=(width:number,max:number)=>Math.max(MIN,Math.min(max,Math.round(width)));
function initialWidth(){
  try{
    const n=Number(localStorage.getItem(WIDTH_KEY));
    return Number.isInteger(n)&&n>=MIN&&n<=MAX?n:null;
  }catch{return null;} // Optional layout preferences may be unavailable in private mode.
}

export function TaskWorkspaceSplit({selectedKey,mode,listAnchorKey,onSelect,onBack,list:listContent,detail}:Props){
  const [preferred,setPreferred]=useState(initialWidth);
  const [available,setAvailable]=useState(792);
  const list=useRef<HTMLDivElement>(null);
  const grid=useRef<HTMLDivElement>(null);
  const rowRefs=useRef(new Map<string,HTMLButtonElement>());
  const savedScroll=useRef(0);
  const focusIntent=useRef<'detail'|'list'|'restore'|null>(mode==='list'&&listAnchorKey===selectedKey&&selectedKey?'restore':null);
  const detailsOpen=!!selectedKey&&mode==='detail';
  const uid=useId();
  const left=uid+'-tasks',right=uid+'-detail';
  const defaultShare=preferred===null?DEFAULT_SHARE:100*clamp(preferred,Math.min(MAX,available-MIN_DETAIL))/available;
  useLayoutEffect(()=>{
    const node=grid.current;
    if(!node||typeof ResizeObserver==='undefined')return;
    const update=(width:number)=>{if(width>0)setAvailable(Math.max(MIN+MIN_DETAIL,width-DIVIDER));};
    update(node.getBoundingClientRect().width);
    const observer=new ResizeObserver(([entry])=>{if(entry)update(entry.contentRect.width);});
    observer.observe(node);
    return ()=>observer.disconnect();
  },[]);
  useLayoutEffect(()=>{
    if((focusIntent.current==='list'||focusIntent.current==='restore')&&selectedKey){
      if(list.current)list.current.scrollTop=savedScroll.current;
      const row=rowRefs.current.get(selectedKey);
      // Section navigation retains its own focus; only Back returns focus to the row.
      if(focusIntent.current==='list')row?.focus({preventScroll:true});
      // Also reveal the row in its outer scrollport (the restored list scroll alone is insufficient).
      row?.scrollIntoView?.({block:'nearest',inline:'nearest',behavior:'instant'});
    }else if(focusIntent.current==='detail'&&detailsOpen){
      const back=grid.current?.querySelector<HTMLButtonElement>('.task-back');
      if(back?.getClientRects().length){back.focus({preventScroll:true});back.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});}
    }
    focusIntent.current=null;
  },[detailsOpen,selectedKey]);
  const open=(key:string)=>{
    savedScroll.current=list.current?.scrollTop??0;
    focusIntent.current='detail';onSelect(key);
  };
  return (
    <section aria-label="任务工作区" className="task-frame" ref={grid}>
      <SplitPanel.Group key={selectedKey?'two-pane':'single-pane'} orientation="horizontal" appearance="plain" narrowBreakpoint={701} showNarrowTabs={false} narrowPaneId={detailsOpen?right:left}
        className="task-split" data-detail={detailsOpen} data-selected={!!selectedKey}
        onLayoutCommit={layout=>{
          const share=layout[left];
          if(share===undefined||!selectedKey)return;
          const next=clamp(share*available/100,Math.min(MAX,available-MIN_DETAIL));
          setPreferred(next);
          try{localStorage.setItem(WIDTH_KEY,String(next));}catch{/* Optional layout preferences. */}
        }}>
        <SplitPanel.Pane keepMounted id={left} label="任务列表" defaultSize={selectedKey?defaultShare:100} minSize={MIN} maxSize={selectedKey?MAX:undefined} className="task-list-pane">
          <div ref={list} className="task-list">
            {listContent({open,bind:(key,node)=>{if(node)rowRefs.current.set(key,node);else rowRefs.current.delete(key);}})}
          </div>
        </SplitPanel.Pane>
        {selectedKey?<SplitPanel.Handle before={left} after={right} className="task-divider" aria-label="任务列表宽度"/>:null}
        {selectedKey?<SplitPanel.Pane keepMounted id={right} label="任务详情" defaultSize={100-defaultShare} minSize={MIN_DETAIL} className="task-detail-pane">
          {detail(<Button type="button" variant="ghost" size="sm" className="task-back" aria-label="返回任务列表" onClick={()=>{focusIntent.current='list';onBack();}}><ArrowLeft size={16} aria-hidden="true"/>任务列表</Button>)}
        </SplitPanel.Pane>:null}
      </SplitPanel.Group>
    </section>
  );
}
