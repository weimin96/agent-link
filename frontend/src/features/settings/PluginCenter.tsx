import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import {AppTooltip} from '../../components/AppTooltip';
import {PageHeader} from '../../components/layout/PageHeader';
import {Card,Switch,StatusIndicator,Radio,Avatar,Progress} from '@weimin96/wiui';
import {ReadLifecycle} from '../shared/readLifecycle';
import {DesktopOperationError} from '../../lib/desktopFeedback';
import {OperationNotice} from '../../components/OperationNotice';
import {useCallback,useEffect,useId,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Button,Input} from '../../components/ui';
import {Globe, Monitor, CircleCheck, CircleAlert, Circle, RefreshCw} from 'lucide-react';
import '../../components/filled-field.css';
import './plugin-center.css';
import type {ComputerWindowCandidate, CuaPreflight,LocalPlugin,PluginCenterApi,PluginOperation} from '../../lib/plugins';

const sourceName = {github:'GitHub',mirror:'国内镜像'};
const descriptions:Record<LocalPlugin['id'],string>={
  'agent-browser':'网页读取、搜索及受管浏览器操作。',
  'cua-driver':'指定窗口的控件识别、截图与操作。',
};
const phaseName:Record<string,string> = {
  queued:'等待处理',downloading:'下载中',verifying:'核验中',extracting:'解包中',probing:'检查版本',
  committing:'保存中',installing:'安装中',cancelling:'正在取消',preflight:'检查宿主权限',
};
function permissionLabel(value:boolean|null) { return value===null?'未核实':value?'已授权':'未授权'; }
function size(n:number) {
  if(n<1024)return n+' B';
  return n<1024*1024?(n/1024).toFixed(1)+' KiB':(n/(1024*1024)).toFixed(1)+' MiB';
}
type Props={api:PluginCenterApi;networkAllowed:boolean;remoteAllowed?:boolean};
type Feedback={error:unknown}|{message:string;tone?:'success'|'status'}|null;
const failed=(error:unknown):Feedback=>({error:error||Error('')});
const unconfirmed=(title:string)=>new DesktopOperationError({title,description:'请刷新插件中心核实实际状态，不要重复提交。',tone:'status',code:'STATE_UNKNOWN'});
const resultTitle:Record<PluginOperation,string>={install:'插件已安装',enable:'扩展已启用',disable:'扩展已停用',update:'插件已更新',rollback:'已回退插件版本',uninstall:'插件已卸载',recover:'已核实并恢复插件'};
function PluginNotice({source,feedback,snapshot=false}:{source:string;feedback:Feedback;snapshot?:boolean}){
  return feedback&&'error'in feedback
    ?<OperationNotice source={source} error={feedback.error} context="plugin" snapshot={snapshot}/>
    :<OperationNotice source={source} message={feedback?.message??null} tone={feedback?.tone??'success'} snapshot={snapshot}/>;
}


/** Poll the local catalog, not a download source. A slow snapshot must not erase a newer receipt. */
export function PluginCenter({api,networkAllowed}:Props) {
  const [rows,setRows]=useState<LocalPlugin[]|null>(null);
  const [error,setError]=useState<Feedback>(null);
  const [uncertain,setUncertain]=useState<Set<LocalPlugin['id']>>(new Set());
  const [refresh,setRefresh]=useState(0);
  const [reading,setReading]=useState(false);
  const owner=useMemo(()=>({api,reads:new ReadLifecycle()}),[api]);
  const {reads}=owner;
  const fastUntil=useRef(0);
  useLayoutEffect(()=>{
    setRows(null);setError(null);setUncertain(new Set());setReading(false);
    return ()=>reads.invalidate();
  },[reads]);
  const refreshSoon=useCallback(()=>{
    reads.retire('catalog');fastUntil.current=Date.now()+3000;setRefresh(n=>n+1);
  },[reads]);
  useEffect(()=>{
    let alive=true,polling=false,wakePending=false;
    let timer:ReturnType<typeof setTimeout>|undefined;
    async function poll(){
      if(!alive||polling||!isWindowVisible())return;
      polling=true;setReading(true);
      let busy=false;
      await reads.read('catalog',()=>api.list(),next=>{
        if(alive){setRows(next);setError(null);setUncertain(new Set());busy=next.some(p=>p.progress!==null);}
      },e=>{if(alive)setError(failed(e));});
      polling=false;
      if(alive){
        setReading(false);
        if(isWindowVisible()){
          const interval=busy||Date.now()<fastUntil.current?450:4000;
          if(wakePending){wakePending=false;void poll();}
          else timer=setTimeout(()=>{timer=undefined;void poll();},interval);
        }
      }
    }
    const stop=subscribeWindowActivity(activity=>{
      if(activity==='visible')return;
      clearTimeout(timer);timer=undefined;
      if(activity==='hidden'){wakePending=false;return;}
      if(polling)wakePending=true;else void poll();
    });
    void poll();
    return ()=>{alive=false;clearTimeout(timer);stop();};
  },[api,refresh,reads]);
  function receipt(next:LocalPlugin) {
    reads.invalidate('catalog');
    setRows(current=>current?.some(p=>p.id===next.id)?current.map(p=>p.id===next.id?next:p):[...(current??[]),next]);
    setUncertain(ids=>{const nextIds=new Set(ids);nextIds.delete(next.id);return nextIds;});
  }
  function markUncertain(id:LocalPlugin['id']) {
    reads.invalidate('catalog');
    setUncertain(ids=>new Set(ids).add(id));
  }
  return <section aria-label="本机插件" className="plugin-center">
    <PageHeader title="插件中心" actions={<Button size="sm" variant="secondary" aria-label="刷新插件" loading={reading} feedback="rotate" onClick={refreshSoon}><RefreshCw size={14} aria-hidden="true" data-wii-feedback-icon=""/>刷新</Button>}/>
    {!networkAllowed&&<p className="plugin-notice">当前网络策略禁止下载插件。</p>}
    <PluginNotice source="plugin:catalog" feedback={error} snapshot/>
    {error&&<div className="plugin-notice"><p>本机插件状态待核实</p><Button size="sm" onClick={refreshSoon}>重新读取</Button></div>}
    {!rows&&!error&&<p role="status" className="plugin-notice">正在读取本机插件…</p>}
    {rows?.length===0&&<p className="plugin-notice">暂无可管理的插件。</p>}
    {rows?.map(row=><PluginRow key={row.id} row={row} api={api} networkAllowed={networkAllowed}
      stale={!!error||uncertain.has(row.id)} onStart={refreshSoon} onReceipt={receipt} onUncertain={()=>markUncertain(row.id)}/>)}
  </section>;
}

function PluginRow({row,api,networkAllowed,stale,onStart,onReceipt,onUncertain}:Props & {
  row:LocalPlugin;stale:boolean;onStart:()=>void;onReceipt:(next:LocalPlugin)=>void;onUncertain:()=>void;
}) {
  const statusId=useId();
  const [scopePickerOpen,setScopePickerOpen]=useState(false);
  const [browserPickerOpen,setBrowserPickerOpen]=useState(false);
  const [browserUrl,setBrowserUrl]=useState('');
  const [browserWorking,setBrowserWorking]=useState(false);
  const browserInput=useRef<HTMLInputElement>(null);
  const [pending,setPending]=useState<PluginOperation|null>(null);
  const [cancelPending,setCancelPending]=useState(false);
  const [confirmRemove,setConfirmRemove]=useState(false);
  const [confirmUnsigned,setConfirmUnsigned]=useState<PluginOperation|null>(null);
  const [checking,setChecking]=useState(false);
  const [preflight,setPreflight]=useState<CuaPreflight|null>(null);
  const [feedback,setFeedback]=useState<Feedback>(null);
  const opLock=useRef(false);
  const mounted=useRef(true);
  useEffect(()=>{mounted.current=true;return ()=>{mounted.current=false;};},[]);
  const installed=row.current_version!==null;
  const offered=!!row.available_version&&(row.sources.github||row.sources.mirror);
  const canDownload=offered&&!row.unavailable_reason&&!row.cleanup_pending&&!row.management_blocked&&networkAllowed&&!stale;
  const preflighting=checking||row.progress?.phase==='preflight';
  const baseBusy=!!row.progress||pending!==null||preflighting;
  const windowPlugin=row.id==='cua-driver';
  const builtin=row.remote_access?.builtin===true;
  const localScopeSelected=windowPlugin&&!!row.computer_scope?.selection_supported&&!!row.computer_scope.scope_label;
  const scopeAvailable=windowPlugin&&!!row.computer_scope?.selection_supported&&!!api.computerCandidates&&!!api.computerSelect&&!!api.computerClear;
  const allowSelection=scopeAvailable&&!baseBusy&&!stale&&!row.health_error&&!row.cleanup_pending&&!row.management_blocked;
  // Clearing a last known selection is a safety action even if a read failed.
  const allowScopeClear=scopeAvailable&&!baseBusy&&localScopeSelected;
  const scope=useComputerScope({api,allowSelection,allowClear:allowScopeClear,opLock,onReceipt,
    onStart:()=>{setFeedback(null);onStart();},
    onError:(e,mutation)=>{setFeedback(failed(e));if(mutation)onUncertain();},onSuccess:message=>{setFeedback({message});setScopePickerOpen(false);},onFinish:onStart});
  const scopePanel=useRef<HTMLElement>(null);
  const [scopeIntent,setScopeIntent]=useState(0);
  useLayoutEffect(()=>{if(scopeIntent)scopePanel.current?.focus();},[scopeIntent]);
  const busy=baseBusy||scope.working||browserWorking;
  const browserScopeAvailable=!windowPlugin&&!!row.browser_scope?.selection_supported&&!!api.browserSelect;
  const browserScopeSelected=browserScopeAvailable&&row.browser_scope?.selected===true;
  useLayoutEffect(()=>{if(browserPickerOpen)browserInput.current?.focus();},[browserPickerOpen]);
  const transfer=!preflighting&&(pending==='install'||pending==='update'||(pending===null&&row.progress!==null));
  const canEnable=installed&&!row.enabled&&!busy&&!stale&&!row.unavailable_reason&&!row.enable_unavailable_reason&&!row.cleanup_pending&&!row.health_error&&!row.management_blocked;
  // Preserve a way to turn off the most recently confirmed enabled extension even
  // if its health cannot be read. Native cleanup/management blocks still apply.
  const canDisable=installed&&row.enabled&&!busy&&!row.unavailable_reason&&!row.cleanup_pending&&!row.management_blocked;
  // Agent Browser uses the optional extension preference. CUA never enables
  // a global driver: its switch represents a verified, revocable window scope.
  const switchChecked=windowPlugin?localScopeSelected:installed&&row.enabled;
  const switchAllowed=windowPlugin?!busy&&(localScopeSelected?allowScopeClear:allowSelection&&(installed&&!row.unavailable_reason||builtin)):switchChecked?canDisable:canEnable;
  function toggle(){
    if(!switchAllowed)return;
    if(windowPlugin){
      if(localScopeSelected){scope.clear();return;}
      setScopePickerOpen(true);setScopeIntent(n=>n+1);scope.list();
    }else if(switchChecked){setBrowserPickerOpen(false);void change('disable');}
    else if(browserScopeAvailable){openBrowserPicker();}
    else void change('enable');
  }
  function openBrowserPicker(){
    setFeedback(null);setBrowserUrl('');setBrowserPickerOpen(true);
  }
  async function saveBrowserScope(event:React.FormEvent){
    event.preventDefault();
    // Friendly spelling of a bare origin; do not normalize any other path,
    // credential, query or fragment (native validation is authoritative).
    const input=browserUrl.trim();
    const url=/^https?:\/\/[^/?#]+$/.test(input)?input+'/':input;
    if(opLock.current||!url||!api.browserSelect||!browserScopeAvailable||busy||stale||(!row.enabled&&!canEnable))return;
    opLock.current=true;setBrowserWorking(true);setFeedback(null);onStart();
    try{
      if(!row.enabled){
        const enabled=await api.change(row.id,'enable',null);
        if(enabled.id!==row.id||!enabled.current_version||!enabled.enabled||enabled.progress||enabled.health_error||enabled.management_blocked||enabled.cleanup_pending)throw unconfirmed('开启状态未确认');
        if(mounted.current)onReceipt(enabled);
      }
      const selection=await api.browserSelect(url);
      if(!selection.selected||selection.url!==url)throw unconfirmed('网页范围未确认');
      const verified=(await api.list()).find(p=>p.id===row.id);
      if(!verified?.enabled||verified.browser_scope?.selected!==true)throw unconfirmed('网页范围回读未确认');
      if(mounted.current){onReceipt(verified);setBrowserPickerOpen(false);setFeedback({message:row.name+'：已选定网页范围'});}
    }catch(e){if(mounted.current){setFeedback(failed(e));onUncertain();}}
    finally{opLock.current=false;if(mounted.current){setBrowserWorking(false);onStart();}}
  }
  const unverified=stale||!!row.health_error||!!row.management_blocked||!!row.cleanup_pending||(installed&&!!row.unavailable_reason);
  async function change(op:PluginOperation,confirmed=false) {
    if(opLock.current||row.progress)return;
    if(row.unsigned_package_confirmation&&['install','update','rollback'].includes(op)&&!confirmed){setConfirmUnsigned(op);return;}
    opLock.current=true;
    setPending(op);setFeedback(null);setConfirmRemove(false);setConfirmUnsigned(null);setPreflight(null);onStart();
    try{
      const chosen=op==='install'||op==='update'?'auto':null;
      const result=confirmed?await api.change(row.id,op,chosen,true):await api.change(row.id,op,chosen);
      if(result.id!==row.id||result.progress)throw unconfirmed('插件操作回执未核实');
      if(op==='enable'&&(!result.current_version||result.enabled!==true||result.health_error||result.management_blocked||result.cleanup_pending))throw unconfirmed('开启状态未确认');
      if(op==='disable'&&result.enabled!==false)throw unconfirmed('关闭状态未确认');
      if((op==='install'||op==='update')&&(!result.current_version||result.current_version!==row.available_version||result.enabled))throw unconfirmed('安装版本未确认');
      if(op==='rollback'&&(!result.current_version||result.current_version!==row.previous_version||result.enabled))throw unconfirmed('回退版本未确认');
      if(op==='uninstall'&&(result.current_version!==null||result.enabled||result.cleanup_pending))throw unconfirmed('卸载状态未确认');
      if(op==='recover'&&result.management_blocked)throw unconfirmed('恢复状态未确认');
      if(mounted.current){onReceipt(result);setFeedback({message:row.name+'：'+resultTitle[op]});onStart();}
    }catch(e){if(mounted.current){setFeedback(failed(e));onUncertain();onStart();}}
    finally{opLock.current=false;if(mounted.current){setPending(null);setCancelPending(false);}}
  }
  async function checkHost(){
    if(opLock.current||row.progress||!api.preflight)return;
    opLock.current=true;setChecking(true);setFeedback(null);setPreflight(null);onStart();
    try{const result=await api.preflight(row.id);if(mounted.current)setPreflight(result);}
    catch(e){if(mounted.current)setFeedback(failed(e));}
    finally{opLock.current=false;if(mounted.current){setChecking(false);setCancelPending(false);onStart();}}
  }
  async function cancel(){
    if(cancelPending)return;
    setCancelPending(true);setFeedback(null);
    try{await api.cancel(row.id);if(mounted.current)setFeedback({message:row.name+'：已请求取消',tone:'status'});}
    catch(e){if(mounted.current)setFeedback(failed(e));}
    finally{if(mounted.current){setCancelPending(false);onStart();}}
  }
  const showSource=!row.enabled&&offered&&(!installed||row.current_version!==row.available_version);
  const status=stale?'状态待核实':row.management_blocked?'检查清理待核实':row.cleanup_pending?'卸载待重试':row.health_error?'状态待核实':localScopeSelected?'已选择窗口':builtin&&!installed?(row.id==='cua-driver'?'内置 · 待选窗口':'未安装'):installed?(row.unavailable_reason?'不可用':row.id==='cua-driver'&&row.enable_unavailable_reason&&row.computer_scope?.selection_supported?'按窗口启用':row.enabled?(browserScopeAvailable?(browserScopeSelected?'已启用 · 已选网页':'已启用 · 待选网页'):'已启用'):'已停用'):row.unavailable_reason?'不可用':'未安装';
  const tone=unverified?'warning':localScopeSelected||switchChecked?'success':'neutral';
  const switchTitle=busy?'正在处理':stale?'状态待核实':row.management_blocked?'检查清理待核实':row.cleanup_pending?'卸载待重试':windowPlugin?(scopeAvailable?(localScopeSelected?'清除本机窗口范围':'选择本机窗口'):row.enable_unavailable_reason||'本机窗口选择不可用'):!installed?'扩展未安装':row.enable_unavailable_reason&&!switchChecked?row.enable_unavailable_reason:row.health_error||row.unavailable_reason||(switchChecked?'停用扩展':'启用扩展');
  const StateIcon=tone==='warning'?CircleAlert:tone==='success'?CircleCheck:Circle;
  const PluginIcon=row.id==='cua-driver'?Monitor:Globe;
  const canRemove=installed&&!row.enabled&&!localScopeSelected&&!busy&&!stale&&!row.management_blocked;
  const recovering=row.id==='cua-driver'&&row.management_blocked;
  return <Card.Root aria-label={row.name} variant="plain" padding="md" gap="none" className="plugin-list-item">
    <div className="plugin-summary">
      <div className="plugin-identity">
        <Avatar alt="" decorative shape="rounded" size="lg" className="plugin-icon" fallback={<PluginIcon size={23} strokeWidth={1.6} aria-hidden="true"/>}/>
        <div className="plugin-heading">
          <div className="plugin-title">
            <h2>{row.name}</h2>
            <StatusIndicator size="sm" id={statusId} className="plugin-status" tone={tone} loading={row.progress!==null} icon={<StateIcon size={14} aria-hidden="true"/>} label={status}/>
          </div>
          <p className="plugin-description">{descriptions[row.id]}</p>
          <div className="plugin-metadata">
            {installed&&<span>已装版本 {row.current_version}</span>}
            {installed&&builtin&&windowPlugin&&<span>内置窗口操作</span>}
            {row.available_version&&row.available_version!==row.current_version&&<span>可用版本 {row.available_version}</span>}
            {localScopeSelected&&<span>窗口：{row.computer_scope?.scope_label}</span>}
          </div>
        </div>
      </div>
      <div className="plugin-actions">
        {preflighting?<Button size="sm" variant="secondary" disabled={cancelPending} onClick={()=>void cancel()}>{cancelPending?'正在取消…':'取消检查'}</Button>:transfer&&busy?<Button size="sm" variant="secondary" disabled={cancelPending} onClick={()=>void cancel()}>{cancelPending?'正在取消…':'取消下载'}</Button>:<>
          {recovering&&<Button size="sm" variant="primary" disabled={busy||stale} onClick={()=>void change('recover')}>核实并恢复</Button>}
          {!recovering&&row.cleanup_pending&&installed&&!row.enabled&&<Button size="sm" variant="danger" disabled={!canRemove} onClick={()=>setConfirmRemove(true)}>重试卸载</Button>}
          {!recovering&&!row.cleanup_pending&&<>
            {!installed&&offered&&<Button size="sm" variant="primary" disabled={busy||!canDownload} onClick={()=>void change('install')}>安装</Button>}
            {installed&&showSource&&<Button size="sm" variant="primary" disabled={busy||!canDownload} onClick={()=>void change('update')}>更新</Button>}
            {installed&&!row.enabled&&!localScopeSelected&&<>
              {row.id==='cua-driver'&&api.preflight&&<Button size="sm" variant="ghost" disabled={busy||stale||!!row.health_error} onClick={()=>void checkHost()}>检查宿主权限</Button>}
              {row.previous_version&&<Button size="sm" variant="ghost" disabled={busy||stale} onClick={()=>void change('rollback')}>回退至 {row.previous_version}</Button>}
              {!confirmRemove&&<Button size="sm" variant="danger" disabled={!canRemove} onClick={()=>setConfirmRemove(true)}>卸载</Button>}
            </>}
            {windowPlugin&&row.enabled&&<Button size="sm" variant="ghost" disabled={!canDisable} onClick={()=>void change('disable')}>停用旧版扩展</Button>}
          </>}
        </>}
        <AppTooltip content={switchTitle}><Switch className="plugin-switch" checked={switchChecked} aria-label={row.name+(windowPlugin?' 窗口范围':' 扩展')} aria-describedby={statusId} aria-busy={pending==='enable'||pending==='disable'||scope.working||browserWorking||undefined} data-unverified={unverified}
          disabled={!switchAllowed||pending==='enable'||pending==='disable'||scope.working||browserWorking} onCheckedChange={()=>toggle()}/></AppTooltip>
      </div>
    </div>
    {row.unavailable_reason&&<p className="plugin-notice">{row.unavailable_reason}</p>}
    {row.health_error&&<p role="alert" className="plugin-notice">{row.health_error}</p>}
    {installed&&!row.enabled&&row.enable_unavailable_reason&&(row.id!=='cua-driver'||!row.computer_scope?.selection_supported)&&<p className="plugin-notice">{row.enable_unavailable_reason}</p>}
    {row.management_blocked&&<p role="alert" className="plugin-notice">上次驱动检查未完成。</p>}
    {row.cleanup_pending&&<p role="alert" className="plugin-notice">上次卸载未完成，请重试卸载。</p>}
    {preflighting&&<p role="status" className="plugin-notice">正在检查本机权限…</p>}
    {row.progress&&row.progress.phase!=='preflight'?<div className="plugin-progress">
      <div className="plugin-progress-meta">
        <span role="status" className="plugin-progress-phase">{phaseName[row.progress.phase]??'正在处理'}{row.progress.source&&<span className="plugin-progress-source"> · {sourceName[row.progress.source]}</span>}</span>
        {(row.progress.received>0||row.progress.total!==null)&&<span className="plugin-progress-bytes">{size(row.progress.received)}{row.progress.total!==null?' / '+size(row.progress.total):''}</span>}
      </div>
      <Progress className="w-full" label={row.name+' 下载进度'} max={row.progress.total!==null&&row.progress.total>0?row.progress.total:undefined} value={row.progress.total!==null&&row.progress.total>0?row.progress.received:undefined}/>
    </div>:pending&&!preflighting&&<p role="status" className="plugin-notice">正在处理…</p>}
    <PluginNotice source={'plugin:'+row.id} feedback={feedback}/>
    {confirmUnsigned&&<div role="group" aria-label="未签名插件确认" className="plugin-confirm">
      <p>官方包未嵌入 Authenticode 签名。安装会核验 SHA-256 并在私有临时目录检查版本，不打开浏览器或启用远程操作，不绕过系统安全策略。</p>
      <div className="flex flex-wrap gap-2"><Button variant="primary" disabled={busy||stale||(confirmUnsigned!=='rollback'&&!canDownload)} onClick={()=>void change(confirmUnsigned,true)}>确认并检查版本</Button><Button onClick={()=>setConfirmUnsigned(null)}>取消安装确认</Button></div>
    </div>}
    {confirmRemove&&<div role="group" aria-label="卸载确认" className="plugin-confirm">
      <p>移除本机受管版本？</p>
      <div className="flex flex-wrap gap-2"><Button onClick={()=>setConfirmRemove(false)}>保留</Button><Button variant="danger" disabled={!canRemove} onClick={()=>void change('uninstall')}>确认卸载</Button></div>
    </div>}
    {preflight&&<div className="plugin-confirm" role="status">
      <p>{preflight.reason}</p><p>宿主：{preflight.host_verified?'已核实':'未确认'} · 辅助功能：{permissionLabel(preflight.accessibility)} · 屏幕录制：{permissionLabel(preflight.screen_recording)}</p>
      <div className="form-actions"><Button size="md" variant="secondary" onClick={()=>setPreflight(null)}>关闭</Button></div>
    </div>}
    {browserScopeAvailable&&row.enabled&&!browserPickerOpen&&<div className="plugin-scope-action"><Button size="sm" variant="secondary" disabled={busy||stale||!!row.health_error} onClick={openBrowserPicker}>{browserScopeSelected?'更换网页范围':'选择网页范围'}</Button></div>}
    {browserPickerOpen&&browserScopeAvailable&&<form aria-label="本机网页范围" className="plugin-confirm plugin-browser-scope" onSubmit={saveBrowserScope}>
      <label htmlFor={statusId+'-browser-url'}>网页地址</label>
      <Input className="filled-field" ref={browserInput} id={statusId+'-browser-url'} type="url" autoComplete="off" spellCheck={false} maxLength={2048} placeholder="https://example.com/ 或本机回环地址" value={browserUrl} disabled={browserWorking} onChange={event=>setBrowserUrl(event.target.value)}/>
      <p>已批准协助内，仅此网站同源操作免逐次确认。</p>
      <div className="form-actions"><Button type="submit" variant="primary" disabled={busy||stale||!browserUrl.trim()}>{browserWorking?'正在核实…':row.enabled?'确认范围':'开启并确认'}</Button><Button type="button" disabled={browserWorking} variant="secondary" onClick={()=>setBrowserPickerOpen(false)}>取消</Button></div>
    </form>}
    {scopePickerOpen&&scopeAvailable&&<LocalComputerScope panelRef={scopePanel} scope={scope} disabled={!allowSelection} onClose={()=>{scope.reset();setScopePickerOpen(false);}}/>}
  </Card.Root>;
}

/** This is a target-local user action. No window lookup runs on mount; no
 * remote route or front-end-supplied PID/window ID is accepted. Candidates
 * are short-lived opaque handles returned by the native picker. */
function useComputerScope({api,allowSelection,allowClear,opLock,onReceipt,onStart,onFinish,onError,onSuccess}:{
  api:PluginCenterApi;allowSelection:boolean;allowClear:boolean;opLock:{current:boolean};
  onReceipt:(next:LocalPlugin)=>void;onStart:()=>void;onFinish:()=>void;onError:(error:unknown,mutation:boolean)=>void;onSuccess:(message:string)=>void;
}){
  const [candidates,setCandidates]=useState<ComputerWindowCandidate[]|null>(null);
  const [chosen,setChosen]=useState<string|null>(null);
  const [working,setWorking]=useState(false);
  const [feedback,setFeedback]=useState('');
  const alive=useRef(true);
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;};},[]);
  const reset=()=>{setCandidates(null);setChosen(null);};
  const run=async(allowed:boolean,mutation:boolean,work:()=>Promise<void>)=>{
    if(opLock.current||!allowed)return;
    opLock.current=true;setWorking(true);setFeedback('');onStart();
    try{await work();}catch(error){if(alive.current)onError(error,mutation);}
    finally{opLock.current=false;if(alive.current){setWorking(false);onFinish();}}
  };
  // Selection or clear resolves at the native boundary; confirm that an
  // independently read native catalog reflects that exact local scope before
  // accepting the switch transition. Never fabricate a global enabled bit.
  async function verify(expected:string|null){
    const result=(await api.list()).find(row=>row.id==='cua-driver');
    if(!result?.computer_scope||(result.computer_scope.scope_label??null)!==expected||expected!==null&&!result.computer_scope.selection_supported)
      throw unconfirmed(expected===null?'窗口清除回执未核实':'窗口选择回执未核实');
    if(alive.current)onReceipt(result);
  }
  const list=()=>void run(allowSelection,false,async()=>{
    reset();
    const result=await api.computerCandidates!();
    if(alive.current){setCandidates(result.candidates);setFeedback(result.reason??'');}
  });
  const select=()=>void run(allowSelection,true,async()=>{
    const candidate=candidates?.find(row=>row.candidate_id===chosen);
    if(!candidate||candidate.expires_at_ms<=Date.now()){setFeedback('窗口选择已过期，请重新读取。');reset();return;}
    const result=await api.computerSelect!(candidate.candidate_id);
    if(alive.current)reset();
    if(result.selected!==true||!result.scope_label||result.scope_label!==candidate.scope_label)throw unconfirmed('窗口选择回执未核实');
    await verify(result.scope_label);
    if(alive.current)onSuccess('已选定窗口，本次已批准协助内免逐次确认。');
  });
  const clear=()=>void run(allowClear,true,async()=>{
    await api.computerClear!();
    if(alive.current)reset();
    await verify(null);
    if(alive.current)onSuccess('已清除本机窗口选择。');
  });
  return {candidates,chosen,working,feedback,list,select,clear,reset,setChosen};
}
function LocalComputerScope({scope,disabled,panelRef,onClose}:{
  scope:ReturnType<typeof useComputerScope>;disabled:boolean;panelRef:React.RefObject<HTMLElement|null>;onClose:()=>void;
}){
  const {candidates,chosen,working,feedback,list,select,setChosen}=scope;
  return <Card.Root role="region" aria-label="电脑操作窗口范围" variant="outline" padding="md" ref={panelRef} tabIndex={-1} className="form-stack plugin-scope text-sm">
    <h4 className="font-semibold">选择本机窗口</h4>
    <p className="text-[var(--text-secondary)]">本次已批准协助内，仅限所选窗口。</p>
    {working&&candidates===null?<p role="status">正在读取窗口…</p>:candidates!==null&&<Radio.Group name="local-computer-window" aria-label="本机窗口候选" className="form-stack" value={chosen??''} disabled={disabled||working} onValueChange={setChosen}>
      {candidates.length===0?<p>没有可核实的窗口。</p>:candidates.map(row=><Radio.Item key={row.candidate_id} value={row.candidate_id} disabled={row.expires_at_ms<=Date.now()} label={<span className="break-all">{row.scope_label}</span>}/>)}
    </Radio.Group>}
    {feedback&&<p role="status" className="break-words">{feedback}</p>}
    <div className="form-actions"><Button size="md" variant="ghost" disabled={disabled||working} onClick={list}>重新读取</Button>
      <Button variant="primary" size="md" disabled={disabled||working||!chosen} onClick={select}>确认本机窗口</Button>
      <Button size="md" variant="secondary" disabled={working} onClick={onClose}>取消</Button></div>
  </Card.Root>;
}
