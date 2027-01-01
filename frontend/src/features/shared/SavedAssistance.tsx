import {useCallback,useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Button,Input} from '../../components/ui';
import {Check,Copy,Ellipsis,Eye,EyeOff} from 'lucide-react';
import '../assist/assist-home.css';
import {ConnectionNotice} from '../../components/ConnectionNotice';
import {OperationNotice} from '../../components/OperationNotice';
import {formatDeviceInvite,validDeviceId} from '../../lib/deviceInvite';
import type {SharedCliApi} from '../../lib/types';

import {ReadLifecycle} from './readLifecycle';
import {useSharedRefresh} from './sharedEvents';

type HostAction=Parameters<NonNullable<SharedCliApi['hostCode']>>[0];
type HostStatus={device_id:string;listening:boolean;enabled?:boolean;occupied?:boolean;has_code?:boolean};
export function HostAssistanceCode({api,disabled=false,publicAddress}:{api:SharedCliApi;disabled?:boolean;publicAddress?:string|null}){
  const [state,setState]=useState<HostStatus>();
  const [shown,setShown]=useState('');
  const [draft,setDraft]=useState('');const [editing,setEditing]=useState(false);const [managing,setManaging]=useState(false);
  const [copied,setCopied]=useState(false);
  const custom=draft.trim().replace(/^DB2-/,'');
  const valid=/^[A-Za-z0-9_-]{6,32}$/.test(custom)&&/[A-Za-z]/.test(custom)&&/\d/.test(custom);
  const [error,setError]=useState('');
  const [notice,setNotice]=useState('');
  const [busy,setBusy]=useState(false);
  const [confirm,setConfirm]=useState<'rotate'|'forget'|null>(null);
  const owner=useMemo(()=>({api,reads:new ReadLifecycle(),generation:0}),[api]);
  const {reads}=owner;
  const actionRunning=useRef(false);
  const refresh=useCallback(async()=>{
    if(!api.hostCode||actionRunning.current)return;
    await reads.read('host-status',async()=>api.hostCode!('status'),value=>{
      if(!actionRunning.current){setState({device_id:value.device_id,listening:value.listening,occupied:value.occupied,enabled:value.enabled,has_code:value.has_code});
        if(value.has_code===false){setShown('');setConfirm(null);}
      }
    },()=>{if(!actionRunning.current){setState(undefined);setConfirm(null);setShown('');}});
  },[api,reads]);
  useLayoutEffect(()=>{
    setState(undefined);setBusy(false);setShown('');setDraft('');setEditing(false);setManaging(false);setCopied(false);setConfirm(null);setError('');setNotice('');
    return ()=>{++owner.generation;actionRunning.current=false;reads.invalidate();};
  },[owner,reads]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='devices'||scope.kind==='sessions'),2500,!!api.hostCode);
  useEffect(()=>{if(!shown)return;const t=window.setTimeout(()=>setShown(''),30000);return()=>window.clearTimeout(t);},[shown]);
  useEffect(()=>{if(!copied)return;const timer=window.setTimeout(()=>setCopied(false),1800);return()=>window.clearTimeout(timer);},[copied]);
  const copySaved=async(deviceId:string,value:string)=>{
    if(!validDeviceId(deviceId)||!value)return;
    try{await navigator.clipboard.writeText(formatDeviceInvite(publicAddress??deviceId,value));setCopied(true);setNotice('');}
    catch{setNotice('复制未完成，请显示协助码后手动复制。');}
  };
  const act=async(action:HostAction,input?:string,copyOnly=false)=>{
    if(!api.hostCode||actionRunning.current||(disabled&&action!=='reveal'))return;
    if((action==='reveal'||action==='rotate'||action==='forget')&&state?.has_code===false)return;
    // A mutation retires at most one outstanding pre-mutation query: no
    // stale receipt can overwrite the result and no unbounded duplicate IPC.
    actionRunning.current=true;const generation=++owner.generation;reads.retire('host-status');
    const active=()=>owner.generation===generation;
    setBusy(true);setError('');setNotice('');setConfirm(null);setShown('');
    try{const value=await (input?api.hostCode(action,input):api.hostCode(action));if(!active())return;
      if(action==='set'){setEditing(false);setManaging(false);setDraft('');}
      if(action==='rotate'||action==='forget')setManaging(false);
      setState({device_id:value.device_id,listening:value.listening,occupied:value.occupied,enabled:value.enabled,has_code:value.has_code});if(value.code){if(copyOnly)await copySaved(value.device_id,value.code);else setShown(value.code);}
      if(action==='stop'&&value.listening)setNotice('正在关闭长期协助码…');
      if(action==='forget')setNotice('本机长期协助码已删除。');
    }catch(e){if(active()){setError(String(e));setState(undefined);}}
    finally{if(active()){actionRunning.current=false;setBusy(false);void refresh();}}
  };
  if(!api.hostCode)return null;
  const hasCode=state?.has_code??(!!state?.enabled||!!state?.listening||!!shown);
  const enabled=!!(state?.enabled||state?.listening);
  const status=!state?'状态未确认':state.listening?(state.occupied?'协助中':'已开启'):state.enabled?'暂未接收':state.has_code===false?'未设置':'已关闭';
  const blocked=disabled||busy||!state;
  const manageToggle=()=>{setManaging(v=>!v);setEditing(false);setDraft('');setConfirm(null);setError('');};
  const toggleCustom=()=>{setEditing(v=>!v);setDraft('');setConfirm(null);setError('');};
  return <section aria-label="本机长期协助码" className="launch-code-tile launch-longterm">
    <div className="launch-code-heading"><h3>长期协助码</h3><span className={`launch-state${state?.listening?' is-active':''}`}>{status}</span></div>
    <div className="launch-code-field" data-state={shown?'ready':'idle'}>
      {shown?<code className="launch-code" aria-label="长期协助码">{shown}</code>:<span className="launch-code-placeholder" aria-hidden="true">{hasCode?'•••• •••• ••••':'—'}</span>}
      <div className="launch-code-actions">
        <button type="button" className="launch-icon-button" disabled={busy||!state||(!shown&&!hasCode)} aria-label={shown?'隐藏协助码':'显示协助码'} title={shown?'隐藏':'显示'} onClick={()=>shown?setShown(''):void act('reveal')}>{shown?<EyeOff size={16}/>:<Eye size={16}/>}</button>
        <button type="button" className="launch-icon-button" disabled={busy||!hasCode||!state||!validDeviceId(state.device_id)} aria-label="复制长期连接信息" title={copied?'已复制':'复制 ID 和协助码'} onClick={()=>{if(state&&shown)void copySaved(state.device_id,shown);else void act('reveal',undefined,true);}}>{copied?<Check size={16}/>:<Copy size={16}/>}</button>
      </div>
    </div>
    <div className="launch-code-footer">
      <Button size="sm" disabled={blocked} variant={enabled?'secondary':'primary'} aria-pressed={enabled} onClick={()=>void act(enabled?'stop':'listen')} aria-label={enabled?'关闭长期码':'启用长期码'}>{enabled?'关闭':'启用'}</Button>
      {state?.enabled&&!state.listening&&<Button size="sm" variant="secondary" disabled={blocked} onClick={()=>void act('listen')}>重试接收</Button>}
      {!hasCode?<button type="button" className="launch-text-action" disabled={blocked} aria-label={editing?'取消自定义':'自定义长期码'} onClick={toggleCustom}>{editing?'取消':'自定义'}</button>:
        <button type="button" className="launch-text-action" disabled={busy||!state} aria-expanded={managing} aria-label="管理协助码" onClick={manageToggle}><Ellipsis size={16} aria-hidden="true"/>管理</button>}
    </div>
    {managing&&hasCode&&<div className="launch-code-management" aria-label="长期码管理">
      <div className="launch-manage-actions">
        <button type="button" className="launch-text-action" disabled={blocked} aria-label={editing?'取消自定义':'自定义长期码'} onClick={toggleCustom}>{editing?'取消自定义':'自定义'}</button>
        <button type="button" className="launch-text-action" disabled={blocked} aria-label="更换协助码" onClick={()=>{setEditing(false);setConfirm('rotate');}}>更换</button>
        <button type="button" className="launch-text-action launch-delete" disabled={blocked} aria-label="删除协助码" onClick={()=>{setEditing(false);setConfirm('forget');}}>删除</button>
      </div>
    </div>}
    {editing&&<form className="launch-code-editor" onSubmit={e=>{e.preventDefault();if(valid&&!disabled&&!busy)void act('set','DB2-'+custom);}}>
      <label className="launch-peer-field form-field">自定义协助码<Input type="password" autoComplete="new-password" spellCheck={false} maxLength={36} value={draft} onChange={e=>setDraft(e.target.value)} aria-describedby="host-code-format" placeholder="6–32 位字母与数字"/></label>
      <p id="host-code-format" className="launch-code-hint">可包含 - 或 _，分享时自动加 DB2- 前缀。</p>
      <div className="launch-manage-actions"><Button variant="secondary" size="sm" onClick={()=>{setEditing(false);setDraft('');}}>取消</Button><Button type="submit" size="sm" disabled={!valid||disabled||busy}>保存并启用</Button></div>
    </form>}
    {confirm&&<div className="launch-code-editor"><p className="launch-code-hint">{confirm==='rotate'?'更换后原协助码失效。':'删除后需重新设置长期码。'}</p><div className="launch-manage-actions"><Button variant="secondary" size="sm" onClick={()=>setConfirm(null)}>取消</Button><Button variant="danger" size="sm" disabled={blocked||!hasCode} onClick={()=>void act(confirm)}>确认{confirm==='rotate'?'更换':'删除'}</Button></div></div>}
    <OperationNotice source="host-code-result" message={notice} tone={notice==='本机长期协助码已删除。'?'success':'status'}/><ConnectionNotice source="host-code-error" error={error}/>
  </section>;
}
