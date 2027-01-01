import {useEffect,useLayoutEffect,useMemo,useState,useSyncExternalStore} from 'react';
import {NetworkSession,networkKey,useNetworkSession,type Credential} from './networkSession';
import {readServices,represent,servicesFromRules} from './networkServices';
export {readServices} from './networkServices';
import {Button,Input,Select,Textarea} from '../../components/ui';
import {OperationNotice} from '../../components/OperationNotice';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {NetworkMode,NetworkRequest,NetworkRule} from '../../lib/types';

const card='form-panel form-stack';
const input='ui-field';
function pathLabel(path:string){return ({lan:'局域网直连',public_tcp:'公网直连',routed_private_tcp:'跨网段直连',p2p:'点对点直连',turn:'TURN 中继',relay:'实时中继'} as Record<string,string>)[path]??'未知路径';}
function knownMode(value:unknown):value is NetworkMode{return value==='tcp'||value==='socks5'||value==='browser_socks5';}
function modeLabel(mode:NetworkMode){return mode==='tcp'?'TCP':mode==='socks5'?'SOCKS5（认证）':'浏览器代理（免密）';}
function sameTargets(a:NetworkRule[],b:NetworkRule[]){
  const keys=new Set(a.map(represent));return keys.size===b.length&&b.every(rule=>keys.has(represent(rule)));
}
const browserRisk='本机免密码，任何本机进程均可访问获准服务。';
function formatBytes(bytes:number){if(bytes<1024)return bytes+' B';if(bytes<1024*1024)return (bytes/1024).toFixed(1)+' KB';return (bytes/(1024*1024)).toFixed(1)+' MB';}
function stateLabel(state:string){return state==='active'?'已开启':state==='stopped'?'已停止':state==='pending'?'待审批':'状态待核实';}
interface Approval {peer:string;session:string;mode:NetworkMode;targets:NetworkRule[]}
export function readNetworkApproval(details:unknown):Approval|null{
  if(!details||typeof details!=='object')return null;
  const d=details as Partial<Approval>;
  if(![d.peer,d.session].every(id=>typeof id==='string'&&id.length>0&&id.length<=128&&!/[^a-zA-Z0-9-]/.test(id as string))
    ||!knownMode(d.mode)||!Array.isArray(d.targets)||!d.targets.length||d.targets.length>(d.mode==='tcp'?1:8)
    ||!servicesFromRules(d.targets,d.mode))return null;
  return d as Approval;
}
export function NetworkApprovalDetails({approval}:{approval:Approval|null}){
  if(!approval)return <p role="alert">服务或设备无法核实，请重新申请。</p>;
  return <section aria-label="实际申请范围" className="space-y-2 text-sm"><p>申请设备：<code>{approval.peer}</code></p>
    <p>方式：{modeLabel(approval.mode)} · {approval.targets.length} 个服务 · 仅本次协助</p>
    {approval.mode==='browser_socks5'&&<p className="font-medium">主控端免密，其任何本机进程均可访问获准服务。</p>}
    {approval.mode==='tcp'&&<p>主控端程序可连接转发端口，服务登录验证仍有效。</p>}
    <ul>{approval.targets.map((r,i)=><li key={i}><code>{represent(r)}</code></li>)}</ul></section>;
}
// Each bookmark contains only the selected device's service settings, never the
// grant, listener state, session ID, traffic or credentials. Loading is passive.
function readPresets(key:string|null):NetworkRequest[]{
  if(!key)return [];
  try{
    const raw=localStorage.getItem(key);if(!raw||raw.length>32768)return [];
    const data:unknown=JSON.parse(raw);if(!Array.isArray(data)||data.length>12)return [];
    return data.flatMap(v=>{
      if(!v||typeof v!=='object'||!knownMode(v.mode)||!Array.isArray(v.targets)||v.targets.length>8||!Number.isInteger(v.local_port)||v.local_port<0||v.local_port>65535)return [];
      const rules=servicesFromRules(v.targets,v.mode);
      return rules?[{mode:v.mode,targets:rules,local_port:v.local_port}]:[];
    });
  }catch{return [];}
}
const reasonLabels:Record<string,string>={local_stop:'已手动停止',session_ended:'协助已结束',authorization_expired:'授权已到期',transport_lost:'连接已中断',stream_limit:'已达连接次数上限',channel_error:'转发通道异常',unknown:'原因待核实'};
type Props={bridge:RemoteWorkspaceBridge;disabled:boolean;deviceId?:string;sessionId?:string;paused?:boolean;allowList?:boolean;allowStop?:boolean;requestOnly?:boolean};
export function NetworkWorkspace(props:Props){
  const {bridge:source,allowList=true,allowStop=true}=props;
  const bridge=useMemo(()=>({...source,remoteNetworkList:allowList?source.remoteNetworkList:undefined,
    remoteNetworkStop:allowStop?source.remoteNetworkStop:undefined}),[source,allowList,allowStop]);
  const key=networkKey(props.sessionId??'',props.deviceId??'');
  const session=useNetworkSession(props.disabled?null:key,props.paused);
  return <NetworkView key={key+':'+(props.disabled?'closed':props.paused?'paused':'open')} {...props} bridge={bridge} session={session??undefined}/>;
}
const unavailable=new NetworkSession(null);
function NetworkView({bridge,disabled,deviceId,paused=false,requestOnly=false,session=unavailable}:Props&{session?:NetworkSession}){
  const [mode,setMode]=useState<NetworkMode>('socks5'),[services,setServices]=useState(''),[port,setPort]=useState('');
  const [editing,setEditing]=useState<NetworkRequest|null>(null);
  const {rows,creating:pending,stopping,error,listError,confirmed}=useSyncExternalStore(session.subscribe,session.snapshot);
  // Only the open view owns disclosed values; navigating away drops them all.
  const [shown,setShown]=useState(()=>new Map<string,Credential>());
  useEffect(()=>disabled?undefined:session.observe(bridge),[bridge,disabled,session]);
  useLayoutEffect(()=>{
    setShown(prior=>{
      const live=new Set(rows.filter(r=>r.state==='active'&&!stopping.has(r.id)).map(r=>r.id));
      const next=new Map([...prior].filter(([id])=>confirmed&&live.has(id)));
      return next.size===prior.size?prior:next;
    });
  },[rows,stopping,confirmed]);
  function reveal(id:string){
    const value=session.take(id);if(value)setShown(prior=>new Map(prior).set(id,value));
  }
  function dismiss(id:string){setShown(prior=>{const next=new Map(prior);next.delete(id);return next;});}
  const startDisabled=disabled||paused||pending||session.credentialsFull||session.key===null||!bridge.remoteNetworkStart;
  // Stable persisted per-device presets; do not discard saved configurations.
  const peerKey=deviceId&&/^[a-zA-Z0-9-]{1,128}$/.test(deviceId)?'devbridge.network-presets.v1.'+deviceId:null;
  const [presets,setPresets]=useState<NetworkRequest[]>(()=>readPresets(peerKey)),[notice,setNotice]=useState('');
  const [copiedId,setCopiedId]=useState('');
  useEffect(()=>{setPresets(readPresets(peerKey));setNotice('');setCopiedId('');},[peerKey]);
  useEffect(()=>{if(!copiedId)return;const timer=window.setTimeout(()=>setCopiedId(''),1800);return()=>window.clearTimeout(timer);},[copiedId]);
  function persist(items:NetworkRequest[]){
    if(!peerKey)return false;
    try{localStorage.setItem(peerKey,JSON.stringify(items));setPresets(items);setNotice('');return true;}
    catch{setNotice('保存失败。');return false;}
  }
  const targets=readServices(services,mode),localPort=port===''?0:Number(port);
  const valid=!!targets&&(!port||/^\d+$/.test(port))&&Number.isInteger(localPort)&&localPort>=0&&localPort<=65535;
  function edit(p:NetworkRequest){
    setMode(p.mode);setPort(p.local_port?String(p.local_port):'');setServices(p.targets.map(represent).join('\n'));setEditing(p);setNotice('');
  }
  function saveGroup(){
    if(!valid||!targets||!peerKey)return;
    const draft={mode,targets,local_port:localPort};
    if(presets.some(p=>p!==editing&&p.mode===mode&&p.local_port===localPort&&sameTargets(p.targets,targets))){
      setNotice('');return;
    }
    if(!editing&&presets.length>=12)return;
    if(persist(editing?presets.map(p=>p===editing?draft:p):[...presets,draft]))setEditing(null);
  }
  function start(preset?:NetworkRequest){
    const request=preset??(targets&&valid?{mode,targets,local_port:localPort}:null);
    if(!startDisabled&&request)void session.start(request);
  }
  function reapply(row:NetworkRequest){start({mode:row.mode,local_port:row.local_port,targets:row.targets.map(({host,port})=>({host,port}))});}
  return <section aria-label="网络转发" className={card}><h2 className="font-semibold">网络转发</h2>
    <fieldset className="form-stack text-sm" disabled={startDisabled}>
      <label className="form-field">服务地址<Textarea className={input} rows={mode==='tcp'?1:3} value={services} placeholder={mode==='tcp'?'主机:端口':'每行一个主机:端口，最多 8 个'} onChange={e=>setServices(e.target.value)}/></label>
      <p className="text-[var(--text-secondary)]">{mode==='tcp'?'本机程序可访问，服务登录验证仍有效。':mode==='socks5'?'使用认证 SOCKS5，由对方一次批准整组服务。':browserRisk}</p>
      <details><summary className="cursor-pointer">连接选项</summary><div className="mt-2 form-grid">
        <label className="form-field">模式<Select className={input} value={mode} onChange={e=>{if(knownMode(e.target.value))setMode(e.target.value);}}><option value="socks5">SOCKS5（认证）</option><option value="tcp">TCP（单服务）</option><option value="browser_socks5">浏览器代理（本机免密）</option></Select></label>
        <label className="form-field">本地端口（可选）<Input className={input} type="text" inputMode="numeric" placeholder="自动分配" value={port} onChange={e=>setPort(e.target.value)}/></label>
      </div></details>
      {!!services.trim()&&!targets&&<p role="status">地址或端口无效（IPv6 用 [地址]:端口）。不支持网段、通配符或重复地址。</p>}
      <div className="form-actions">{!editing&&<Button disabled={!valid||startDisabled} onClick={()=>start()}>{requestOnly?'申请网络转发':'开启转发'}</Button>}
        {peerKey&&<Button variant="secondary" disabled={!valid||(!editing&&presets.length>=12)} onClick={saveGroup}>{editing?'保存修改':'保存服务组'}</Button>}
        {editing&&<Button variant="secondary" onClick={()=>{setEditing(null);setServices('');setMode('socks5');setPort('');}}>取消编辑</Button>}
      </div>
    </fieldset>
    {presets.length>0&&<section aria-label="此设备的服务组"><h3 className="font-medium">常用服务组</h3><ul>{presets.map((p,i)=><li key={JSON.stringify(p)} className="flex flex-wrap items-center gap-2 text-sm"><code>{p.targets.map(represent).join('、')}</code> · {modeLabel(p.mode)} · {p.local_port||'自动端口'}
      <Button variant="secondary" disabled={startDisabled||rows.some(r=>r.state==='active'&&(p.local_port?r.local_port===p.local_port:r.mode===p.mode&&sameTargets(r.targets,p.targets)))} onClick={()=>start(p)}>{requestOnly?'申请服务组':p.mode==='browser_socks5'?'开启免密代理':'开启服务组'}</Button>
      {p.mode==='browser_socks5'&&<span>{browserRisk}</span>}<Button variant="secondary" disabled={startDisabled} onClick={()=>edit(p)}>编辑服务组</Button>
      <Button variant="secondary" onClick={()=>{if(persist(presets.filter((_,n)=>n!==i))&&editing===p)setEditing(null);}}>移除预设</Button></li>)}</ul></section>}
    {session.credentialsFull&&<p role="status">已保留 8 条凭据。请先查看凭据或停止不再使用的转发。</p>}
    <OperationNotice source={'network-result:'+(session.key??'none')} message={notice} tone="status"/>
    {pending&&<p role="status">待确认…</p>}<OperationNotice source={'network-operation:'+(session.key??'none')} message={error} tone="error"/>
    <div className="flex items-center gap-2"><h3 className="font-medium">本次转发</h3><Button variant="secondary" disabled={disabled||!bridge.remoteNetworkList} onClick={()=>void session.refresh()}>刷新</Button></div>
    {listError&&<p role="status">{listError}</p>}
    {session.key!==null&&confirmed&&!rows.length&&!listError&&<p className="text-sm">暂无转发</p>}
    <ul className="space-y-2">{rows.map(row=><li className="space-y-1 text-sm" key={row.id}>
      <div>{row.mode==='tcp'?'本地入口':'本地代理'}：<code>{'127.0.0.1:'+row.local_port}</code> · {modeLabel(row.mode)} · {confirmed?stateLabel(row.state):'状态待核实'}{confirmed&&row.state==='stopped'&&row.stop_reason&&' · '+(reasonLabels[row.stop_reason]??'原因待核实')}</div>
      <div>{row.targets.map(represent).join('、')}</div>
      <div>{pathLabel(row.path)} · {row.active_connections} 个连接 · 发送 {formatBytes(row.bytes_sent)} · 接收 {formatBytes(row.bytes_received)}</div>
      {confirmed&&row.state==='active'&&row.mode==='browser_socks5'&&<p>在独立浏览器配置 SOCKS5，地址栏继续输入服务原网址。不更改系统代理。</p>}
      {confirmed&&row.state==='active'&&row.mode==='socks5'&&!stopping.has(row.id)&&<>
        {session.hasCredential(row.id)&&<Button variant="secondary" onClick={()=>reveal(row.id)}>显示本次代理凭据</Button>}
        {shown.has(row.id)&&<div>用户名：<code>{shown.get(row.id)?.user}</code> 密码：<code>{shown.get(row.id)?.password}</code> <Button variant="secondary" onClick={()=>dismiss(row.id)}>清除显示</Button></div>}
      </>}
      {confirmed&&row.state==='active'&&!stopping.has(row.id)&&<Button variant="secondary" aria-label="复制本地地址" title={copiedId===row.id?'已复制':'复制地址'} onClick={()=>{setCopiedId('');setNotice('');if(!navigator.clipboard){setNotice('请手动复制地址。');return;}void navigator.clipboard.writeText('127.0.0.1:'+row.local_port).then(()=>setCopiedId(row.id),()=>setNotice('复制失败，请手动复制。'));}}>{copiedId===row.id?'已复制':'复制地址'}</Button>}
      {peerKey&&confirmed&&!stopping.has(row.id)&&row.state==='active'&&<Button variant="secondary" aria-label="保存为常用转发" disabled={presets.length>=12} onClick={()=>{
        const preset:NetworkRequest={mode:row.mode,targets:row.targets.map(({host,port})=>({host,port})),local_port:row.local_port};
        const existing=presets.some(p=>JSON.stringify(p)===JSON.stringify(preset));
        if(existing){setNotice('');return;}persist([...presets,preset]);
      }}>收藏</Button>}
      {row.state==='stopped'?confirmed&&<Button variant="secondary" disabled={startDisabled} onClick={()=>reapply(row)}>{row.mode==='browser_socks5'?'重新申请免密代理':'重新申请'}</Button>:
        row.state!=='pending'&&<Button variant="secondary" aria-label="关闭转发" disabled={disabled||stopping.has(row.id)||!bridge.remoteNetworkStop} onClick={()=>void session.stop(row.id)}>{stopping.has(row.id)?'关闭中…':'关闭转发'}</Button>}
    </li>)}</ul>
  </section>;
}
