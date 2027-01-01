import type {ReactNode} from 'react';
import {ArrowLeftRight,ChevronDown,Network,LayoutDashboard,SquareTerminal} from 'lucide-react';
import {DropdownMenu,WorkspaceTabs as WiiWorkspaceTabs} from '@weimin96/wiui';
import '@weimin96/wiui/styles/dropdown-menu.css';
import {Button} from '../../components/ui';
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
const tabs:{id:PrimarySection;label:string;icon:ReactNode}[]=[
  {id:'overview',icon:<LayoutDashboard size={16} strokeWidth={1.8} aria-hidden="true"/>,label:'概览'},
  {id:'transfers',icon:<ArrowLeftRight size={16} strokeWidth={1.8} aria-hidden="true"/>,label:'文件传输'},
  {id:'terminal',icon:<SquareTerminal size={16} strokeWidth={1.8} aria-hidden="true"/>,label:'命令行'},
  {id:'network',icon:<Network size={16} strokeWidth={1.8} aria-hidden="true"/>,label:'网络转发'},
];
export function WorkspaceTabs({capabilities,section,onSelect,historyAvailable=false,endContent}:{capabilities:Capability[];section:WorkspaceSection;onSelect:(section:WorkspaceSection)=>void;historyAvailable?:boolean;endContent?:ReactNode}){
  const group=primarySection(section);
  return <WiiWorkspaceTabs mode="navigation" label="会话工作区" tabs={tabs} activeId={group}
    onActiveChange={id=>{const page=tabs.find(tab=>tab.id===id);if(page)onSelect(page.id)}}
    trailing={(group==='terminal'||endContent)&&<div className="workspace-tab-trailing">
      {group==='terminal'&&<WorkspaceToolsMenu capabilities={capabilities} section={section} onSelect={onSelect} historyAvailable={historyAvailable}/>}
      {endContent}
    </div>}/>;
}
