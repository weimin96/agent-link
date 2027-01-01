import {useId,useLayoutEffect,useRef,useState,type CSSProperties,type ReactNode} from 'react';
import {ArrowLeft,GripVertical} from 'lucide-react';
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
const MIN=230,MAX=520,DEFAULT=320,MIN_DETAIL=340,DIVIDER=9;
// Stable user preference key across desktop upgrades.
const WIDTH_KEY='devbridge.ui.task-list-width.v1';
const clamp=(width:number,max:number)=>Math.max(MIN,Math.min(max,Math.round(width)));
function initialWidth(){
  try{
    const n=Number(localStorage.getItem(WIDTH_KEY));
    return Number.isInteger(n)&&n>=MIN&&n<=MAX?n:DEFAULT;
  }catch{return DEFAULT;} // Optional layout preferences may be unavailable in private mode.
}

export function TaskWorkspaceSplit({selectedKey,mode,listAnchorKey,onSelect,onBack,list:listContent,detail}:Props){
  const [preferred,setPreferred]=useState(initialWidth);
  const currentWidth=useRef(preferred);
  const [max,setMax]=useState(MAX);
  const width=Math.min(preferred,max);
  const list=useRef<HTMLDivElement>(null);
  const grid=useRef<HTMLDivElement>(null);
  const rowRefs=useRef(new Map<string,HTMLButtonElement>());
  const savedScroll=useRef(0);
  const focusIntent=useRef<'detail'|'list'|'restore'|null>(mode==='list'&&listAnchorKey===selectedKey&&selectedKey?'restore':null);
  const detailsOpen=!!selectedKey&&mode==='detail';
  const uid=useId();
  useLayoutEffect(()=>{
    const node=grid.current;
    if(!node||typeof ResizeObserver==='undefined')return;
    const observer=new ResizeObserver(([entry])=>{
      if(entry)setMax(clamp(entry.contentRect.width-MIN_DETAIL-DIVIDER,MAX));
    });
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
  const resize=(next:number,save:boolean)=>{
    const n=clamp(next,max);currentWidth.current=n;setPreferred(n);
    if(save)try{localStorage.setItem(WIDTH_KEY,String(n));}catch{/* Keep the live in-memory size. */}
  };
  return (
    <section aria-label="任务工作区" className="task-frame">
      <div ref={grid} className="task-split" data-detail={detailsOpen} data-selected={!!selectedKey} style={{'--task-list-width':width+'px'} as CSSProperties}>
        <div ref={list} className="task-list" id={uid+'-tasks'}>
          {listContent({open,bind:(key,node)=>{if(node)rowRefs.current.set(key,node);else rowRefs.current.delete(key);}})}
        </div>
        {selectedKey&&<>
          <div role="separator" aria-orientation="vertical" aria-label="任务列表宽度" aria-controls={uid+'-tasks'} aria-valuemin={MIN} aria-valuemax={max} aria-valuenow={width} aria-valuetext={width+' 像素'} tabIndex={0} className="task-divider"
            onKeyDown={e=>{const value=e.key==='ArrowRight'?width+16:e.key==='ArrowLeft'?width-16:e.key==='Home'?MIN:e.key==='End'?max:undefined;if(value!==undefined){e.preventDefault();resize(value,true);}}}
            onPointerDown={e=>{if(e.button===0){e.currentTarget.setPointerCapture(e.pointerId);e.currentTarget.focus();}}}
            onPointerMove={e=>{if(!e.currentTarget.hasPointerCapture(e.pointerId))return;const rect=grid.current?.getBoundingClientRect();if(rect&&rect.width)resize(e.clientX-rect.left,false);}}
            onLostPointerCapture={()=>resize(currentWidth.current,true)}>
            <GripVertical size={11} aria-hidden="true"/>
          </div>
          {detail(<button type="button" className="task-back" aria-label="返回任务列表" onClick={()=>{focusIntent.current='list';onBack();}}><ArrowLeft size={16} aria-hidden="true"/>任务列表</button>)}
        </>}
      </div>
    </section>
  );
}
