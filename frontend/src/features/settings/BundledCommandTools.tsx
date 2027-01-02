/// <reference types="vite/client" />
import {Card,Tabs,CopyButton} from '@weimin96/wiui';
import {useEffect,useState,type ReactNode} from 'react';
import {isTauri} from '@tauri-apps/api/core';
import {resolveExternalBin} from '@tauri-apps/api/path';
import {Terminal,Braces} from 'lucide-react';
import {PageHeader} from '../../components/layout/PageHeader';
import {Button,Textarea} from '../../components/ui';
import {OperationNotice} from '../../components/OperationNotice';
import {Notification} from '../../components/NotificationProvider';
import {describeDesktopError} from '../../lib/desktopFeedback';
import {invoke} from '../../lib/desktopFeedbackInvoke';

export type Tools={cli:string;mcp:string};
export type ToolAccess={native:boolean;bundled:boolean;resolve:()=>Promise<Tools>;check:()=>Promise<{sessions:number;readable:number}>};
const native:ToolAccess={
  get native(){return isTauri();},
  get bundled(){return import.meta.env.VITE_AGENTLINK_BUNDLED_TOOLS==='1'&&isTauri();},
  async resolve(){const [cli,mcp]=await Promise.all([resolveExternalBin('agentlink'),resolveExternalBin('agentlink-mcp')]);return {cli,mcp};},
  check:()=>invoke('ai_connection_check'),
};
const shellPath=(path:string)=>path.toLowerCase().endsWith('.exe')?"'"+path.replaceAll("'","''")+"'":"'"+path.replaceAll("'","'\\''")+"'";
const executableCommand=(path:string)=>(path.toLowerCase().endsWith('.exe')?'& ':'')+shellPath(path);
export const versionCommand=(path:string)=>executableCommand(path)+' --version';
const configJson=(path:string)=>JSON.stringify({mcpServers:{agentlink:{command:path,args:[]}}},null,2);
const clients={
  codex:{name:'Codex',location:'~/.codex/config.toml',snippet:(path:string)=>'[mcp_servers.agentlink]\ncommand = '+JSON.stringify(path).replaceAll('\u007f','\\u007F')+'\nargs = []'},
  claude:{name:'Claude Code',location:'终端执行（本机用户范围）',snippet:(path:string)=>'claude mcp add --scope user --transport stdio agentlink -- '+shellPath(path)},
  cursor:{name:'Cursor',location:'~/.cursor/mcp.json',snippet:configJson},
  gemini:{name:'Gemini CLI',location:'~/.gemini/settings.json',snippet:configJson},
  opencode:{name:'OpenCode',location:'opencode.json（当前版本）',snippet:(path:string)=>JSON.stringify({$schema:'https://opencode.ai/config.json',mcp:{servers:{agentlink:{type:'local',command:[path],protocol:'legacy'}}}},null,2)},
  antigravity:{name:'Antigravity',location:'MCP Servers → 复制配置文件路径',snippet:configJson},
};
export type AgentClient=keyof typeof clients;

export function BundledCommandTools({access=native,heading,leadingCard}:{access?:ToolAccess;heading?:string;leadingCard?:ReactNode}){
  const [tools,setTools]=useState<Tools|null>(null);
  const [busy,setBusy]=useState(false);
  const [loadError,setLoadError]=useState(false);
  const [retry,setRetry]=useState(0);
  const [client,setClient]=useState<AgentClient>('codex');
  const [check,setCheck]=useState<{ok:true}|{ok:false;error:unknown}|null>(null);
  const [checkAttempt,setCheckAttempt]=useState(0);
  const [checking,setChecking]=useState(false);
  const [notice,setNotice]=useState('');
  useEffect(()=>{
    let alive=true;setTools(null);setLoadError(false);setBusy(access.bundled);
    if(access.bundled){void access.resolve().then(value=>{if(alive){setTools(value);setBusy(false);}}).catch(()=>{if(alive){setLoadError(true);setBusy(false);}});}
    return()=>{alive=false;};
  },[access,retry]);
  const selected=clients[client];
  const config=tools?selected.snippet(tools.mcp):'';
  async function checkLocal(){
    if(checking)return;
    setChecking(true);setCheck(null);setCheckAttempt(n=>n+1);
    try{await access.check();setCheck({ok:true});}
    catch(e){setCheck({ok:false,error:e});}
    finally{setChecking(false);}
  }
  const checkAction=access.native&&<Button variant="secondary" loading={checking} onClick={()=>void checkLocal()}>检查服务</Button>;
  return <>
    {heading&&<PageHeader title={heading} actions={checkAction}/>}
    {leadingCard}
    <Card.Root variant="plain" padding="md" aria-label="内置 CLI 工具" className="form-stack ai-cli-card">
      <div className="flex flex-wrap items-center justify-between gap-2"><h2 className="ai-card-heading"><Terminal size={18} aria-hidden="true"/>内置 CLI 工具</h2>{!heading&&checkAction}</div>
      {tools?<><div className="ai-cli-command"><code className="ai-path-field"><span>agentlink</span>{' '}<span className="ai-cli-flag">--version</span></code><CopyButton key={tools.cli} size="sm" shape="rounded" variant="secondary" aria-label="CLI" label="复制命令" copiedLabel="已复制" value="agentlink --version" onCopy={()=>setNotice('')} onError={()=>setNotice('剪贴板不可用，请手动复制')}/></div><details className="text-sm"><summary>完整路径</summary><p className="text-[var(--text-secondary)]">新终端里找不到命令时，直接运行下面这条</p><div className="ai-cli-command"><code className="ai-path-field">{versionCommand(tools.cli)}</code><CopyButton size="sm" shape="rounded" variant="secondary" aria-label="复制完整路径命令" label="复制命令" copiedLabel="已复制" value={versionCommand(tools.cli)} onError={()=>setNotice('剪贴板不可用，请手动复制')}/></div></details></>:<span className="text-sm text-[var(--text-secondary)]">{access.bundled?(busy?'正在读取安装位置…':loadError?'未找到内置工具。':'等待读取'):'仅桌面安装包'}</span>}
    </Card.Root>
    <Card.Root variant="plain" padding="none" gap="none" aria-label="MCP 接入" className="form-stack ai-mcp-card">
      <header className="ai-mcp-header"><h2 className="ai-card-heading"><Braces size={18} aria-hidden="true"/>MCP 接入</h2>{tools&&<CopyButton key={config} size="md" shape="rounded" variant="primary" aria-label="复制配置" label="复制配置" copiedLabel="已复制" value={config} onCopy={()=>setNotice('')} onError={()=>setNotice('剪贴板不可用，请手动复制')}/>}</header>
      <Tabs.Root value={client} onValueChange={value=>setClient(value as AgentClient)} className="ai-client-tabs">
        <Tabs.List className="ai-client-tab-list" aria-label="客户端">{Object.entries(clients).map(([id,c])=><Tabs.Trigger key={id} value={id}>{c.name}</Tabs.Trigger>)}</Tabs.List>
        <Tabs.Content value={client}>
          {!access.bundled?<p className="text-sm text-[var(--text-secondary)]">请在桌面安装包中查看本机配置。</p>:busy?<p role="status" className="text-sm">正在读取安装位置…</p>:loadError?<div className="flex flex-wrap gap-2 items-center"><p>未找到内置工具。</p><Button onClick={()=>setRetry(n=>n+1)}>重试</Button></div>:tools&&<>
            <label htmlFor="ai-mcp-config" className="ai-config-location">{selected.location}</label>
            <Textarea id="ai-mcp-config" aria-label="MCP 配置" className="filled-field ai-config-field w-full min-w-0 font-mono text-xs" readOnly rows={Math.max(10,config.split('\n').length+1)} value={config}/>
          </>}
        </Tabs.Content>
      </Tabs.Root>
    </Card.Root>
    <Notification key={checkAttempt} source="ai-mcp-check-result" clearOnUnmount content={check?(check.ok?{title:'本地服务已响应',tone:'success'}:describeDesktopError(check.error,'settings')):null}/>
    <OperationNotice source="ai-mcp-copy-error" message={notice} tone="error"/>
  </>;
}
