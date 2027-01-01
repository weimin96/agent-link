import {useCallback,useId,useLayoutEffect,useRef,useState,type ReactNode} from 'react';
import {ArrowLeftRight,ChevronDown,ChevronLeft,ChevronRight,Network,LayoutDashboard,SquareTerminal} from 'lucide-react';
import {DropdownMenu} from '@weimin96/wiui';
import '@weimin96/wiui/styles/dropdown-menu.css';
import {Button,IconButton} from '../../components/ui';
import {navigateButtonGroup} from '../../components/navKeys';
import type {Capability} from '../../lib/types';
import type {WorkspaceSection} from './RemoteWorkspace';
import './workspace-tabs.css';

type PrimarySection='overview'|'transfers'|'terminal'|'network';
function primarySection(section:WorkspaceSection):PrimarySection {
  if(section==='transfers')return 'transfers';
  if(section==='terminal'||section==='tasks'||section==='automation'||section==='history'||section==='environment'||section==='browser'||section==='computer')return 'terminal';
  if(section==='network')return 'network';
  return 'overview';
}
// One flat menu for the existing command-related destinations. The same
// component is available from the dedicated task workbench header so selecting
// a task never strands the operator away from the terminal.
export function WorkspaceToolsMenu({capabilities,section,onSelect,historyAvailable=false}:{capabilities:Capability[];section:WorkspaceSection;onSelect:(section:WorkspaceSection)=>void;historyAvailable?:boolean}){
  const tools:{id:WorkspaceSection;label:string}[]=[
    {id:'terminal',label:'终端'},
    {id:'tasks',label:'任务'},
    ...(capabilities.includes('predefined_action')&&capabilities.includes('diagnostics')?[{id:'automation' as const,label:'自动化'}]:[]),
    ...(capabilities.includes('diagnostics')?[{id:'environment' as const,label:'环境诊断'}]:[]),
    ...(capabilities.includes('browser')?[{id:'browser' as const,label:'浏览器'}]:[]),
    ...(capabilities.includes('computer')?[{id:'computer' as const,label:'电脑操作'}]:[]),
    ...(historyAvailable?[{id:'history' as const,label:'会话记录'}]:[]),
  ];
  const current=tools.find(tool=>tool.id===section);
  return <DropdownMenu.Root>
    <DropdownMenu.Trigger><Button className="workspace-tools-trigger" variant="ghost" size="sm" aria-label="命令行工具" type="button">
      <span>工具{current&&current.id!=='terminal'&&<span className="workspace-tools-current"> · {current.label}</span>}</span><ChevronDown size={14} aria-hidden="true"/>
    </Button></DropdownMenu.Trigger>
    <DropdownMenu.Content className="workspace-tools-menu" aria-label="命令行工具">
      <DropdownMenu.RadioGroup value={section} onValueChange={value=>{const selection=tools.find(tool=>tool.id===value);if(selection)onSelect(selection.id);}}>
        {tools.map(tool=><DropdownMenu.RadioItem key={tool.id} value={tool.id}>{tool.label}</DropdownMenu.RadioItem>)}
      </DropdownMenu.RadioGroup>
    </DropdownMenu.Content>
  </DropdownMenu.Root>;
}
export function WorkspaceTabs({capabilities,section,onSelect,historyAvailable=false,endContent}:{capabilities:Capability[];section:WorkspaceSection;onSelect:(section:WorkspaceSection)=>void;historyAvailable?:boolean;endContent?:ReactNode}){
  const group=primarySection(section);
  const tabs:{id:PrimarySection;label:string;target:WorkspaceSection;icon:typeof Network}[]=[
    {id:'overview',icon:LayoutDashboard,label:'概览',target:'overview'},
    {id:'transfers',icon:ArrowLeftRight,label:'文件传输',target:'transfers'},
    {id:'terminal',icon:SquareTerminal,label:'命令行',target:'terminal'},
    {id:'network',icon:Network,label:'网络转发',target:'network'},
  ];
  const navId=useId();
  const shell=useRef<HTMLDivElement>(null);
  const nav=useRef<HTMLElement>(null);
  const track=useRef<HTMLDivElement>(null);
  const indicator=useRef<HTMLSpanElement>(null);
  const trailing=useRef<HTMLDivElement>(null);
  const [edges,setEdges]=useState({overflow:false,before:false,after:false});
  const updateEdges=useCallback(()=>{
    const n=nav.current;
    if(!n||!shell.current)return;
    // Compare to the full rail, not to space temporarily occupied by the arrows.
    const overflow=n.scrollWidth>shell.current.clientWidth-(trailing.current?.offsetWidth??0)+1;
    const before=overflow&&n.scrollLeft>1;
    const after=overflow&&n.scrollLeft+n.clientWidth<n.scrollWidth-1;
    setEdges(old=>old.overflow===overflow&&old.before===before&&old.after===after?old:{overflow,before,after});
  },[]);
  const measure=useCallback(()=>{
    const n=nav.current;
    const active=n?.querySelector<HTMLButtonElement>('[aria-current=page]');
    if(active&&n){
      indicator.current?.style.setProperty('--indicator-x',active.offsetLeft+'px');
      indicator.current?.style.setProperty('--indicator-width',active.offsetWidth+'px');
      // Scroll this horizontal rail only: selecting a tab must not move <main>.
      const x=active.offsetLeft, end=x+active.offsetWidth;
      if(x<n.scrollLeft)n.scrollLeft=x;
      else if(end>n.scrollLeft+n.clientWidth)n.scrollLeft=end-n.clientWidth;
    }else indicator.current?.style.setProperty('--indicator-width','0px');
    updateEdges();
  },[updateEdges]);
  useLayoutEffect(()=>{
    measure();
    const observer=typeof ResizeObserver==='undefined'?null:new ResizeObserver(measure);
    for(const el of [shell.current,track.current,nav.current,trailing.current])if(el)observer?.observe(el);
    window.addEventListener('resize',measure);
    return ()=>{observer?.disconnect();window.removeEventListener('resize',measure);};
  },[group,edges.overflow,measure]);
  const scroll=(direction:number)=>{
    const n=nav.current;
    if(n)n.scrollBy({left:direction*Math.max(1,n.clientWidth-34),behavior:'instant'});
  };
  return <div className="workspace-tab-shell" ref={shell}>
    {edges.overflow&&<IconButton variant="ghost" type="button" className="workspace-tab-page" aria-label="向前滚动工作区导航" aria-controls={navId} disabled={!edges.before} onClick={()=>scroll(-1)}><ChevronLeft size={16} aria-hidden="true"/></IconButton>}
    <nav id={navId} ref={nav} aria-label="会话工作区" onScroll={updateEdges} onKeyDown={navigateButtonGroup} className="workspace-switcher">
      <div className="workspace-tab-track" ref={track}>
        {tabs.map(t=><Button variant="ghost" size="sm" type="button" aria-current={group===t.id?'page':undefined} key={t.id} onClick={()=>onSelect(t.target)}><t.icon size={16} strokeWidth={1.8} aria-hidden="true"/>{t.label}</Button>)}
        <span ref={indicator} className="workspace-tab-indicator" aria-hidden="true"/>
      </div>
    </nav>
    {edges.overflow&&<IconButton variant="ghost" type="button" className="workspace-tab-page" aria-label="向后滚动工作区导航" aria-controls={navId} disabled={!edges.after} onClick={()=>scroll(1)}><ChevronRight size={16} aria-hidden="true"/></IconButton>}
    {(group==='terminal'||endContent)&&<div ref={trailing} className="workspace-tab-trailing">
      {group==='terminal'&&<WorkspaceToolsMenu capabilities={capabilities} section={section} onSelect={onSelect} historyAvailable={historyAvailable}/>}
      {endContent}
    </div>}
  </div>;
}
