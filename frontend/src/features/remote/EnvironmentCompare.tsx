import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import {Card,Checkbox,Table} from '@weimin96/wiui';
import {EnvironmentBaselinePanel} from './EnvironmentBaselinePanel';
import type {TaskLinks} from '../tasks/LinkedTask';
import {useState} from 'react';
import {Button,Input} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {ChangeStatus,EnvironmentComparison} from '../../lib/types';
const labels:Record<string,string>={platform:'操作系统',architecture:'架构',pointer_bits:'位数',app_version:'AgentLink 版本','config.env':'.env 存在性','config.env_example':'.env.example 存在性','artifact.dist':'dist 目录','artifact.build':'build 目录','artifact.target':'target 目录'};
const portLabel:Record<string,string>={reachable:'可连接',refused:'拒绝连接',timeout:'超时',unavailable:'未核实'};
const statusLabels:Record<string,string>={not_requested:'未请求采集',unavailable:'不可用/未核实',failed:'探测失败',timeout:'探测超时',unrecognized:'无法识别版本',missing:'不存在',present:'存在',too_large:'超出检查大小上限'};
function display(value:unknown):string{
 if(value===null||value===undefined)return '未采集';
 if(typeof value==='boolean')return value?'存在':'不存在';
 if(typeof value==='string'||typeof value==='number')return String(value);
 if(typeof value==='object'&&'ipv4' in value&&'ipv6' in value)return 'IPv4 '+(portLabel[String(value.ipv4)]??'未知')+' / IPv6 '+(portLabel[String(value.ipv6)]??'未知');
 if(typeof value==='object'&&'status' in value){
  const v=value as {status:string;value?:string;sha256?:string};
  if(v.status==='version')return v.value??'版本未核实';
  if(v.status==='fingerprint')return v.sha256?'SHA '+v.sha256.slice(0,12)+'…':'摘要未知';
  return statusLabels[v.status]??'状态未知';
 }
 return '未知';
}
function comparable(value:unknown):boolean{
 if(value===null||value===undefined)return false;
 if(typeof value==='object'&&'ipv4' in value&&'ipv6' in value)return [value.ipv4,value.ipv6].every(v=>v==='reachable'||v==='refused');
 if(typeof value==='object'&&'status' in value)return ['version','present','missing','fingerprint'].includes(String(value.status));
 return true;
}
const labelItem=(key:string)=>labels[key]??key.replace(/^tool\./,'工具 · ').replace(/^lock\./,'依赖锁 · ').replace(/^project\./,'项目 · ').replace(/^loopback\./,'回环TCP · ');
export function EnvironmentCompare({bridge,canProject,disabled,sessionId,deviceId,taskLinks,changes,onReviewCandidate,onOpenTasks}:{onOpenTasks?:()=>void;onReviewCandidate?:(candidate:ChangeStatus)=>void;bridge:Pick<RemoteWorkspaceBridge,'remoteCompareEnvironment'|'pickLocalPath'|'remoteEnvironmentBaseline'|'remoteExportEngineeringSupport'>;canProject:boolean;disabled:boolean;sessionId?:string;deviceId?:string;taskLinks?:TaskLinks;changes?:ChangeStatus[]}){
 const [tools,setTools]=useState(false),[targetProject,setTargetProject]=useState(false);
 const [localProject,setLocalProject]=useState('');
 const [portsText,setPortsText]=useState('');
 const rawPorts=portsText.trim()?portsText.split(/[,，\s]+/).filter(Boolean):[];
 const ports=rawPorts.map(Number);
 const portsValid=rawPorts.length<=8&&rawPorts.every(v=>/^\d+$/.test(v))&&ports.every(v=>Number.isInteger(v)&&v>0&&v<=65535)&&new Set(ports).size===ports.length;
 const [busy,setBusy]=useState(false),[error,setError]=useState('');
 const [result,setResult]=useState<EnvironmentComparison|null>(null);
 const run=async()=>{
  if(!bridge.remoteCompareEnvironment||!portsValid)return;
  setBusy(true);setError('');setResult(null);
  try{setResult(await bridge.remoteCompareEnvironment({probe_tools:tools,include_project:canProject&&targetProject,...(ports.length?{loopback_ports:ports}:{})},localProject||null));}
  catch(e){setError(String(e));}finally{setBusy(false);}
 };
 const rows=result?(()=>{
  const a=result.local.content,b=result.target.content;
  const rows:{key:string;left:unknown;right:unknown}[]=[
   {key:'platform',left:a.platform,right:b.platform},{key:'architecture',left:a.architecture,right:b.architecture},{key:'pointer_bits',left:a.pointer_bits,right:b.pointer_bits},{key:'app_version',left:a.app_version,right:b.app_version},
  ];
  for(const key of new Set([...Object.keys(a.tool_versions),...Object.keys(b.tool_versions)]))rows.push({key:'tool.'+key,left:a.tool_versions[key],right:b.tool_versions[key]});
  for(const [left,right,prefix] of [[a.project_markers,b.project_markers,'project.'],[a.project_facts,b.project_facts,'']] as const)for(const key of new Set([...Object.keys(left??{}),...Object.keys(right??{})]))rows.push({key:prefix+key,left:left?.[key],right:right?.[key]});
  for(const port of new Set([...Object.keys(a.loopback_ports??{}),...Object.keys(b.loopback_ports??{})]))rows.push({key:'loopback.'+port,left:a.loopback_ports?.[port],right:b.loopback_ports?.[port]});
  return rows;
 })():[];
 if(!bridge.remoteCompareEnvironment)return null;
 return <Card.Root variant="plain" padding="sm" gap="sm" role="region" aria-label="跨设备环境对比" className="remote-tool-panel">
  <h3 className="font-semibold">跨设备环境对比</h3><p className="text-xs text-[var(--text-secondary)]">固定版本探测及已授权项目的依赖锁摘要、配置/产物存在性可另外批准。不会发送原文件或环境变量。可选回环 TCP 连接检查不等同于服务健康检查。</p>
  <Checkbox className="flex gap-2 text-sm" checked={tools} disabled={disabled||busy} onChange={e=>setTools(e.target.checked)} label={<>对比固定开发工具版本（目标端再次批准）</>}/>
  <Checkbox className="flex gap-2 text-sm" checked={targetProject&&canProject} disabled={!canProject||disabled||busy} onChange={e=>setTargetProject(e.target.checked)} label={<>读取已授权目标项目摘要{!canProject?'（需要项目读取授权）':''}</>}/>
  <div className="flex flex-wrap gap-2 items-center text-xs"><span className="min-w-0 break-all">{localProject||'未选择本机项目'}</span>{bridge.pickLocalPath&&<Button variant="secondary" disabled={disabled||busy} onClick={async()=>{try{const p=await bridge.pickLocalPath?.('directory');if(p)setLocalProject(p);}catch(e){setError(String(e));}}}>选择本机项目</Button>}{localProject&&<Button size="sm" variant="ghost" disabled={disabled||busy} onClick={()=>setLocalProject('')}>取消选择</Button>}</div>
  <label className="form-field">本机及目标端回环端口（可选，最多8个明确端口）<Input aria-label="回环端口" placeholder="例如 3000,8080" value={portsText} disabled={disabled||busy} onChange={e=>setPortsText(e.target.value)} className="block w-full filled-field"/></label>
  {!portsValid&&<p role="alert" className="text-xs">请输入不重复的1–65535端口，不支持范围。</p>}
  <Button size="md" variant="primary" disabled={disabled||busy||!portsValid} onClick={()=>void run()}>{busy?'等待批准和采集…':'开始环境对比'}</Button>
  {error&&<p role="alert" className="text-xs break-all">本次对比未完成：{error}</p>}
  {result&&<><p className="text-xs">本机 {new Date(result.local.content.collected_at).toLocaleString()} · 目标 {new Date(result.target.content.collected_at).toLocaleString()}</p>
  <Table.Root aria-label="真实环境差异"><Table.Header><Table.Row><Table.Head scope="col">检查项</Table.Head><Table.Head scope="col">本机</Table.Head><Table.Head scope="col">目标设备</Table.Head><Table.Head scope="col">判断</Table.Head></Table.Row></Table.Header><Table.Body>{rows.map(({key,left,right})=><Table.Row key={key}><Table.Head scope="row" className="break-words">{labels[key]??key.replace(/^tool\./,'工具 · ').replace(/^lock\./,'依赖锁 · ').replace(/^project\./,'项目 · ').replace(/^loopback\./,'回环TCP · ')}</Table.Head><Table.Cell className="break-all">{display(left)}</Table.Cell><Table.Cell className="break-all">{display(right)}</Table.Cell><Table.Cell>{comparable(left)&&comparable(right)?JSON.stringify(left)===JSON.stringify(right)?'一致':'有差异':'待核实'}</Table.Cell></Table.Row>)}</Table.Body></Table.Root>
  <Disclosure className="text-xs" keepMounted={false} label="高级：本次脱敏报告及校验摘要"><EvidenceCode value={result}/></Disclosure></>}
 {sessionId&&deviceId&&<EnvironmentBaselinePanel onOpenTasks={onOpenTasks} onReviewCandidate={onReviewCandidate} bridge={bridge} sessionId={sessionId} deviceId={deviceId} request={{probe_tools:tools,include_project:canProject&&targetProject,loopback_ports:ports}} requestValid={portsValid} disabled={disabled||busy} taskLinks={taskLinks} changes={changes} display={display} labelItem={labelItem}/>}
 </Card.Root>;
}
