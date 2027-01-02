import '../../components/filled-field.css';
import {StatusIndicator,Card,DataTable,Dialog} from '@weimin96/wiui';
import {useEffect,useId,useLayoutEffect,useMemo,useRef,useState,useSyncExternalStore} from 'react';
import {NetworkSession,networkKey,useNetworkSession,type Credential} from './networkSession';
import {readServices,represent,servicesFromRules} from './networkServices';
export {readServices} from './networkServices';
import {Button,IconButton,Input,Select,Textarea} from '../../components/ui';
import {BookmarkPlus,Layers,Plus,RefreshCw,X} from 'lucide-react';
import {OperationNotice} from '../../components/OperationNotice';
import {HelpPopover} from '../../components/HelpPopover';
import './network-workspace.css';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {NetworkMode,NetworkRequest,NetworkRule,NetworkStatus} from '../../lib/types';

function pathLabel(path:string){return ({lan:'局域网直连',public_tcp:'公网直连',routed_private_tcp:'跨网段直连',p2p:'点对点直连',turn:'TURN 中继',relay:'实时中继'} as Record<string,string>)[path]??'未知路径';}
function knownMode(value:unknown):value is NetworkMode{return value==='tcp'||value==='socks5'||value==='browser_socks5';}
const modeNames:Record<NetworkMode,string>={socks5:'远端网络',tcp:'TCP',browser_socks5:'浏览器代理'};
function modeLabel(mode:NetworkMode){return modeNames[mode];}
function NetworkModeHelp(){
  return <HelpPopover label="了解转发模式" title="网络转发模式说明">
    <dl>
      <dt>远端网络</dt><dd>通过需用户名和密码的 SOCKS5 代理访问最多 8 项明确授权的主机与端口。</dd>
      <dt>TCP</dt><dd>一个本机监听端口转发到一个对端服务；服务本身的登录验证仍有效。</dd>
      <dt>浏览器代理</dt><dd>在独立浏览器设置 SOCKS5 地址，再访问服务原网址。不改系统代理。免密模式下，任何本机进程均可访问获准服务。</dd>
    </dl>
  </HelpPopover>;
}
function sameTargets(a:NetworkRule[],b:NetworkRule[]){
  const keys=new Set(a.map(represent));return keys.size===b.length&&b.every(rule=>keys.has(represent(rule)));
}
const browserRisk='本机免密码，任何本机进程均可访问获准服务。';
function formatBytes(bytes:number){if(bytes<1024)return bytes+' B';if(bytes<1024*1024)return (bytes/1024).toFixed(1)+' KB';return (bytes/(1024*1024)).toFixed(1)+' MB';}
function stateLabel(state:string){return state==='active'?'已开启':state==='stopped'?'已停止':state==='pending'?'待审批':state==='stopping'?'关闭中':state==='cleanup_unknown'?'清理待核实':'状态待核实';}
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
    <p>方式：{modeLabel(approval.mode)}{approval.mode==='socks5'?' · SOCKS5 凭据认证':approval.mode==='browser_socks5'?' · SOCKS5 本机免密':''} · {approval.targets.length} 个服务 · 仅本次协助</p>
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
  const [groupDraft,setGroupDraft]=useState<string|null>(null);
  const fieldId=useId(),modeId=useId(),targetField=useRef<HTMLDivElement>(null),restoreGroupFocus=useRef(false);
  useEffect(()=>{
    if(groupDraft!==null||!restoreGroupFocus.current)return;restoreGroupFocus.current=false;
    // The Dialog restores its own opener unless the single/group switch
    // removed it. Do not override a real subsequent user focus.
    if(document.activeElement===document.body||!document.activeElement?.isConnected)targetField.current?.querySelector<HTMLElement>('.network-group-value,input[data-wii-input]')?.focus({preventScroll:true});
  },[groupDraft]);
  const {rows,creating:pending,refreshing,stopping,error,listError,confirmed}=useSyncExternalStore(session.subscribe,session.snapshot);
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
  const cleanupFenced=rows.some(row=>row.state==='cleanup_unknown');
  const startDisabled=disabled||paused||pending||cleanupFenced||session.credentialsFull||session.key===null||!bridge.remoteNetworkStart;
  // Stable persisted per-device presets; do not discard saved configurations.
  const peerKey=deviceId&&/^[a-zA-Z0-9-]{1,128}$/.test(deviceId)?'devbridge.network-presets.v1.'+deviceId:null;
  const [presets,setPresets]=useState<NetworkRequest[]>(()=>readPresets(peerKey)),[notice,setNotice]=useState('');
  useEffect(()=>{setPresets(readPresets(peerKey));setNotice('');},[peerKey]);
  function persist(items:NetworkRequest[]){
    if(!peerKey)return false;
    try{localStorage.setItem(peerKey,JSON.stringify(items));setPresets(items);setNotice('');return true;}
    catch{setNotice('保存失败。');return false;}
  }
  const targets=readServices(services,mode),localPort=port===''?0:Number(port);
  const portValid=(!port||/^\d+$/.test(port))&&Number.isInteger(localPort)&&localPort>=0&&localPort<=65535;
  const valid=!!targets&&portValid;
  const grouped=/[\r\n]/.test(services),groupCount=services.trim().split(/\r?\n/).length;
  const groupTargets=groupDraft===null?null:readServices(groupDraft,mode);
  const serviceError=grouped&&mode==='tcp'?'TCP 一次只支持一个服务，请编辑服务列表。':'地址或端口无效（IPv6 用 [地址]:端口）。不支持网段、通配符或重复地址。';
  function closeGroup(){setGroupDraft(null);}
  function applyGroup(){
    if(startDisabled||!groupTargets)return;
    restoreGroupFocus.current=grouped!==(groupTargets.length>1);
    setServices(groupTargets.map(represent).join('\n'));closeGroup();
  }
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
  const activeRows=confirmed?rows.filter(r=>r.state==='active'):[];
  const connections=activeRows.reduce((n,r)=>n+Math.max(0,r.active_connections),0);
  const paths=[...new Set(activeRows.map(r=>pathLabel(r.path)))];
  const actions=(row:NetworkStatus)=><div className="network-row-actions">
    {row.state==='stopped'?confirmed&&<Button size="sm" variant="primary" className="network-rule-action" disabled={startDisabled} onClick={()=>reapply(row)}>{row.mode==='browser_socks5'?'重新申请免密代理':'重新申请'}</Button>:
     row.state!=='pending'&&<Button size="sm" variant="danger" className="network-rule-action" loading={stopping.has(row.id)||row.state==='stopping'} aria-label="关闭转发" disabled={disabled||stopping.has(row.id)||row.state==='stopping'||row.state==='cleanup_unknown'||!bridge.remoteNetworkStop} onClick={()=>void session.stop(row.id)}>{stopping.has(row.id)||row.state==='stopping'?'关闭中…':'关闭转发'}</Button>}
    {confirmed&&row.state==='active'&&row.mode==='socks5'&&!stopping.has(row.id)&&session.hasCredential(row.id)&&<Button size="sm" variant="secondary" className="network-rule-credential-action" onClick={()=>reveal(row.id)}>显示本次代理凭据</Button>}
    {confirmed&&row.state==='active'&&row.mode==='socks5'&&!stopping.has(row.id)&&shown.has(row.id)&&<div className="network-credential">用户名：<code>{shown.get(row.id)?.user}</code> 密码：<code>{shown.get(row.id)?.password}</code> <Button size="xs" variant="ghost" onClick={()=>dismiss(row.id)}>清除显示</Button></div>}
  </div>;
  return <section aria-label="网络转发" className="network-workbench"><h2 className="sr-only">网络转发</h2>
    <Card.Root variant="plain" className="network-metrics" padding="none" gap="none" aria-label="转发概况">
      <div><span>运行中的转发</span><strong className="network-active-count">{confirmed?activeRows.length+' / '+rows.length:'—'}</strong></div>
      <div><span>活跃连接</span><strong className="network-connection-count">{confirmed?connections:'—'}</strong></div>
      <div><span>转发通道</span><strong>{paths.length?paths.join(' / '):confirmed?'未开启转发':'待核实'}</strong></div>
    </Card.Root>
    <Card.Root variant="plain" className="network-form-panel" padding="sm" gap="none" aria-label="新增转发规则">
      <fieldset className="network-form" disabled={startDisabled}>
        <label className="form-field">本机监听端口<Input className="filled-field" type="text" inputMode="numeric" aria-label="本机监听端口" placeholder="自动分配" value={port} aria-invalid={!portValid} onChange={e=>setPort(e.target.value)}/></label>
        <div className="form-field network-target-field" ref={targetField}>
          <label htmlFor={grouped?undefined:fieldId}>对端目标地址</label>
          {grouped?<Button className="network-group-value" size="md" variant="outline" align="start" fullWidth aria-label={`编辑服务列表：${groupCount} 个服务`} onClick={()=>setGroupDraft(services)}><Layers size={16} aria-hidden="true"/>{groupCount} 个服务 · 编辑</Button>:
            <Input className="filled-field" id={fieldId} aria-label="服务地址" value={services} placeholder="127.0.0.1:8080" aria-invalid={!!services.trim()&&!targets} onChange={e=>setServices(e.target.value)}
              onPaste={e=>{const text=e.clipboardData.getData('text/plain');if(/[\r\n]/.test(text.trim())){e.preventDefault();setGroupDraft(text);}}}
              suffix={mode!=='tcp'?<IconButton type="button" size="xs" aria-label="编辑多个服务" tooltip="编辑多个服务" onClick={()=>setGroupDraft(services)}><Layers size={16} aria-hidden="true"/></IconButton>:undefined}/>}
        </div>
        <div className="form-field network-mode-field">
          <div className="network-mode-label"><label htmlFor={modeId}>模式</label><NetworkModeHelp/></div>
          <Select className="filled-field" id={modeId} value={mode} onChange={e=>{if(knownMode(e.target.value))setMode(e.target.value);}}>{(['socks5','tcp','browser_socks5'] as const).map(value=><option key={value} value={value}>{modeLabel(value)}</option>)}</Select>
        </div>
        <div className="network-form-actions">
          {peerKey&&!editing&&<IconButton className="network-form-secondary" size="sm" variant="secondary" aria-label="保存服务组" tooltip="保存服务组" disabled={!valid||presets.length>=12} onClick={saveGroup}><BookmarkPlus size={16} aria-hidden="true"/></IconButton>}
          {editing&&<IconButton className="network-form-secondary" size="sm" variant="secondary" aria-label="取消编辑" tooltip="取消编辑" onClick={()=>{setEditing(null);setServices('');setMode('socks5');setPort('');}}><X size={16} aria-hidden="true"/></IconButton>}
          {editing?<Button size="md" variant="primary" disabled={!valid||startDisabled} onClick={saveGroup}>保存修改</Button>:<Button size="md" variant="primary" aria-label={requestOnly?'申请网络转发':'开启转发'} loading={pending} disabled={!valid||startDisabled} onClick={()=>start()}><Plus size={16} aria-hidden="true"/>{requestOnly?'申请网络转发':'开启转发'}</Button>}
        </div>
        {mode==='browser_socks5'&&<p className="network-form-hint">{browserRisk}</p>}
        {!portValid&&<p role="status" className="network-form-hint network-form-error">本机端口须为 0–65535，留空由本机自动分配。</p>}
        {!!services.trim()&&!targets&&<p role="status" className="network-form-hint network-form-error">{serviceError}</p>}
      </fieldset>
    </Card.Root>
    {groupDraft!==null&&<Dialog.Root open closeOnOutsideClick={false} onOpenChange={open=>{if(!open)closeGroup();}}>
      <Dialog.Content initialFocus="#network-group-draft" animateSize={false} className="network-group-dialog">
        <Dialog.Header><Dialog.Title>编辑服务列表</Dialog.Title><Dialog.Close><IconButton aria-label="关闭"><X size={16} aria-hidden="true"/></IconButton></Dialog.Close></Dialog.Header>
        <Dialog.Body className="form-stack">
          <label className="form-field">服务列表<Textarea className="filled-field" id="network-group-draft" rows={5} value={groupDraft} placeholder="127.0.0.1:8080" disabled={startDisabled} aria-invalid={!!groupDraft.trim()&&!groupTargets} onChange={e=>setGroupDraft(e.target.value)}/></label>
          <p className="network-form-hint">{mode==='tcp'?'TCP 仅支持一个明确的主机:端口。':'每行一个明确的主机:端口，最多 8 个；开启时由对方一次批准整组服务。'}</p>
          {!!groupDraft.trim()&&!groupTargets&&<p role="status" className="network-form-hint network-form-error">{serviceError}</p>}
        </Dialog.Body>
        <Dialog.Footer><Dialog.Close><Button variant="secondary">取消</Button></Dialog.Close><Button variant="primary" disabled={!groupTargets||startDisabled} onClick={applyGroup}>确认服务列表</Button></Dialog.Footer>
      </Dialog.Content>
    </Dialog.Root>}
    {presets.length>0&&<Card.Root variant="outline" role="region" aria-label="此设备的服务组" className="network-preset-panel" padding="none" gap="none"><Card.Header density="compact" padding="sm" divider className="network-panel-heading"><Card.Heading><Card.Title as="h3">常用服务组</Card.Title></Card.Heading></Card.Header><ul className="network-presets">{presets.map((p,i)=><li key={JSON.stringify(p)}><div><code>{p.targets.map(represent).join('、')}</code><span>{modeLabel(p.mode)} · {p.local_port||'自动端口'}</span>{p.mode==='browser_socks5'&&<span>{browserRisk}</span>}</div>
      <Button size="sm" variant="primary" disabled={startDisabled||rows.some(r=>r.state==='active'&&(p.local_port?r.local_port===p.local_port:r.mode===p.mode&&sameTargets(r.targets,p.targets)))} onClick={()=>start(p)}>{requestOnly?'申请服务组':p.mode==='browser_socks5'?'开启免密代理':'开启服务组'}</Button>
      <Button size="sm" variant="ghost" disabled={startDisabled} onClick={()=>edit(p)}>编辑服务组</Button>
      <Button size="sm" variant="danger" onClick={()=>{if(persist(presets.filter((_,n)=>n!==i))&&editing===p)setEditing(null);}}>移除预设</Button></li>)}</ul></Card.Root>}
    {session.credentialsFull&&<p role="status">已保留 8 条凭据。请先查看凭据或停止不再使用的转发。</p>}
    <OperationNotice source={'network-result:'+(session.key??'none')} message={notice} tone="error"/>
    {pending&&<p role="status">待确认…</p>}<OperationNotice source={'network-operation:'+(session.key??'none')} message={error} tone="error"/>
    <Card.Root variant="plain" role="region" aria-label="端口转发规则列表" className="network-rules-panel" padding="none" gap="none">
      <Card.Header density="compact" padding="sm" className="network-panel-heading"><Card.Heading><Card.Title as="h3">端口转发规则列表</Card.Title></Card.Heading><Card.Actions className="network-heading-actions"><span>{confirmed?rows.length+' 条规则':'规则待核实'}</span><Button size="sm" variant="ghost" aria-label="刷新" loading={refreshing} feedback="rotate" disabled={disabled||!bridge.remoteNetworkList} onClick={()=>void session.refresh()}><RefreshCw size={14} aria-hidden="true" data-wii-feedback-icon=""/>刷新</Button></Card.Actions></Card.Header>
      {listError&&<p role="status" className="network-list-error">{listError}</p>}
      <DataTable className="network-rule-table" resizable={false} rows={rows} getRowKey={row=>row.id} pagination={false} selectable={false} ariaLabel="转发规则" emptyText={confirmed?'暂无转发':'等待转发状态'} columns={[
        {id:'mapping',header:'映射通道',minWidth:240,cell:row=><div className="network-rule-mapping"><code>{'127.0.0.1:'+row.local_port}</code><span aria-hidden="true">→</span><code>{row.targets.map(represent).join('、')}</code>{confirmed&&row.state==='active'&&row.mode==='browser_socks5'&&<small>在独立浏览器配置 SOCKS5，地址栏继续输入服务原网址。不更改系统代理。</small>}</div>},
        {id:'mode',header:'转发模式',minWidth:116,cell:row=><div className="network-rule-mode"><span>{modeLabel(row.mode)}</span><small>{pathLabel(row.path)}</small></div>},
        {id:'traffic',header:'连接 / 流量',minWidth:130,cell:row=><div className="network-rule-traffic"><span>{row.active_connections} 个连接</span><small>发送 {formatBytes(row.bytes_sent)} · 接收 {formatBytes(row.bytes_received)}</small></div>},
        {id:'status',header:'状态',minWidth:100,cell:row=><div className="network-rule-status"><StatusIndicator loading={confirmed&&(row.state==='pending'||row.state==='stopping')} motion={confirmed&&row.state==='active'&&row.active_connections>0?'pulse':'none'} tone={confirmed&&row.state==='active'?'success':confirmed&&(row.state==='pending'||row.state==='cleanup_unknown')?'warning':'neutral'} label={confirmed?stateLabel(row.state):'状态待核实'} description={confirmed&&row.state==='cleanup_unknown'?'关闭结果未确认，本次协助不再创建新的转发。请核实或断开协助。':undefined}/>{confirmed&&row.state==='stopped'&&row.stop_reason&&<small>{reasonLabels[row.stop_reason]??'原因待核实'}</small>}</div>},
        {id:'actions',header:'操作',align:'center',minWidth:176,width:176,cell:actions},
      ]}/>
    </Card.Root>
  </section>;
}
