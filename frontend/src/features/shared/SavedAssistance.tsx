import {useCallback,useEffect,useId,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {StatusIndicator} from '@weimin96/wiui';
import {Button,IconButton,Input} from '../../components/ui';
import {Check,Copy,Eye,EyeOff} from 'lucide-react';
import '../assist/assist-home.css';
import {ConnectionNotice} from '../../components/ConnectionNotice';
import {OperationNotice} from '../../components/OperationNotice';
import {formatDeviceInvite,validDeviceId} from '../../lib/deviceInvite';
import type {SharedCliApi} from '../../lib/types';

import {ReadLifecycle} from './readLifecycle';
import {useSharedRefresh} from './sharedEvents';

type HostAction=Extract<Parameters<NonNullable<SharedCliApi['hostCode']>>[0],'listen'|'stop'|'reveal'|'set'>;
type HostStatus={device_id:string;listening:boolean;enabled?:boolean;occupied?:boolean;has_code?:boolean};
export function HostAssistanceCode({api,disabled=false,publicAddress}:{api:SharedCliApi;disabled?:boolean;publicAddress?:string|null}){
  const [state,setState]=useState<HostStatus>();
  const [shown,setShown]=useState('');
  const [draft,setDraft]=useState('');const [editing,setEditing]=useState(false);const [showDraft,setShowDraft]=useState(false);
  const [copied,setCopied]=useState(false);
  const custom=draft.trim().replace(/^DB2-/,'');
  const valid=/^[A-Za-z0-9_-]{6,32}$/.test(custom)&&/[A-Za-z]/.test(custom)&&/\d/.test(custom);
  const editorId=useId();const field=useRef<HTMLInputElement>(null);const editButton=useRef<HTMLButtonElement>(null);
  const editFocus=useRef(false);
  const [error,setError]=useState('');
  const [notice,setNotice]=useState<{message:string;tone:'status'|'error'}|null>(null);
  const [busy,setBusy]=useState(false);
  const owner=useMemo(()=>({api,reads:new ReadLifecycle(),generation:0}),[api]);
  const {reads}=owner;
  const actionRunning=useRef(false);
  const refresh=useCallback(async()=>{
    if(!api.hostCode||actionRunning.current)return;
    await reads.read('host-status',async()=>api.hostCode!('status'),value=>{
      if(!actionRunning.current){setState({device_id:value.device_id,listening:value.listening,occupied:value.occupied,enabled:value.enabled,has_code:value.has_code});
        if(value.has_code===false)setShown('');
      }
    },()=>{if(!actionRunning.current){setState(undefined);setShown('');}});
  },[api,reads]);
  useLayoutEffect(()=>{
    setState(undefined);setBusy(false);setShown('');setDraft('');setEditing(false);setShowDraft(false);setCopied(false);setError('');setNotice(null);editFocus.current=false;
    return ()=>{++owner.generation;actionRunning.current=false;reads.invalidate();};
  },[owner,reads]);
  useLayoutEffect(()=>{if(editing)field.current?.focus();else if(editFocus.current){editFocus.current=false;editButton.current?.focus();}},[editing]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='devices'||scope.kind==='sessions'),2500,!!api.hostCode);
  useEffect(()=>{if(!shown)return;const t=window.setTimeout(()=>setShown(''),30000);return()=>window.clearTimeout(t);},[shown]);
  useEffect(()=>{if(!copied)return;const timer=window.setTimeout(()=>setCopied(false),1800);return()=>window.clearTimeout(timer);},[copied]);
  const copySaved=async(deviceId:string,value:string)=>{
    if(!validDeviceId(deviceId)||!value)return;
    try{await navigator.clipboard.writeText(formatDeviceInvite(publicAddress??deviceId,value));setCopied(true);setNotice(null);}
    catch{setNotice({message:'复制未完成，请显示协助码后手动复制。',tone:'error'});}
  };
  const closeEditor=()=>{editFocus.current=true;setEditing(false);setDraft('');setShowDraft(false);};
  const act=async(action:HostAction,input?:string,copyOnly=false)=>{
    if(!api.hostCode||actionRunning.current||(disabled&&action!=='reveal'))return;
    if(action==='reveal'&&state?.has_code===false)return;
    if(action==='set'&&(!editing||!valid||!state||input!=='DB2-'+custom))return;
    // A mutation retires at most one outstanding pre-mutation query: no
    // stale receipt can overwrite the result and no unbounded duplicate IPC.
    actionRunning.current=true;const generation=++owner.generation;reads.retire('host-status');
    const active=()=>owner.generation===generation;
    setBusy(true);setError('');setNotice(null);setShown('');
    try{const value=await (input?api.hostCode(action,input):api.hostCode(action));if(!active())return;
      if(action==='set')closeEditor();
      setState({device_id:value.device_id,listening:value.listening,occupied:value.occupied,enabled:value.enabled,has_code:value.has_code});
      // Replacing a code does not reveal the new credential unexpectedly.
      if(value.code){if(copyOnly)await copySaved(value.device_id,value.code);else if(action!=='set')setShown(value.code);}
      if(action==='stop'&&value.listening)setNotice({message:'正在关闭长期协助码…',tone:'status'});
    }catch(e){if(active()){setError(String(e));setState(undefined);}}
    finally{if(active()){actionRunning.current=false;setBusy(false);void refresh();}}
  };
  if(!api.hostCode)return null;
  const hasCode=state?.has_code??(!!state?.enabled||!!state?.listening||!!shown);
  const enabled=!!(state?.enabled||state?.listening);
  const status=!state?'状态未确认':state.listening?(state.occupied?'协助中':'已开启'):state.enabled?'暂未接收':state.has_code===false?'未设置':'已关闭';
  const blocked=disabled||busy||!state;
  const startEdit=()=>{if(blocked)return;setShown('');setDraft('');setShowDraft(false);setError('');setEditing(true);};
  return <section aria-label="本机长期协助码" className="assist-identity-cell launch-longterm">
    <header className="assist-cell-heading launch-longterm-heading">
      <div className="long-code-heading-title"><h2>长期协助码</h2><StatusIndicator motion={state?.listening?'pulse':'none'} tone={state?.listening?'success':state?.enabled?'warning':'neutral'} label={status}/></div>
      <div className="launch-code-footer">
        {editing?<><Button className="launch-code-link" size="xs" variant="ghost" disabled={busy} onClick={closeEditor}>取消</Button><Button form={editorId} type="submit" size="xs" variant="primary" disabled={!valid||blocked} aria-label={enabled?'保存长期协助码':'保存并启用'} tooltip={enabled?'保存长期协助码':'保存并启用长期协助码'}>保存</Button></>:<>
          <Button className={enabled?"launch-code-link":undefined} size="xs" variant={enabled?'ghost':'primary'} disabled={blocked} onClick={()=>void act(enabled?'stop':'listen')} aria-label={enabled?'关闭长期码':'启用长期码'}>{enabled?'关闭':'启用'}</Button>
          {state?.enabled&&!state.listening&&<Button size="xs" variant="secondary" disabled={blocked} onClick={()=>void act('listen')}>重试接收</Button>}
          <Button ref={editButton} className="launch-code-link" type="button" size="xs" variant="ghost" disabled={blocked} aria-label="编辑长期协助码" onClick={startEdit}>编辑</Button>
        </>}
      </div>
    </header>
    {editing?<form id={editorId} className="launch-inline-code-editor" onSubmit={e=>{e.preventDefault();if(valid&&!blocked)void act('set','DB2-'+custom);}} onKeyDown={e=>{if(e.key==='Escape'&&!busy){e.preventDefault();e.stopPropagation();closeEditor();}}}>
      <Input ref={field} type={showDraft?'text':'password'} aria-label="新长期协助码" tooltip="6–32 位字母与数字，可包含 - 或 _" autoComplete="new-password" spellCheck={false} maxLength={36} value={draft} disabled={blocked} aria-invalid={!!draft&&!valid} onChange={e=>setDraft(e.target.value)} placeholder="6–32 位字母与数字" suffix={<IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" disabled={blocked||!draft} aria-label={showDraft?'隐藏新协助码':'显示新协助码'} onClick={()=>setShowDraft(v=>!v)}>{showDraft?<EyeOff size={16}/>:<Eye size={16}/>}</IconButton>}/>
      {!!draft&&!valid&&<p className="launch-code-hint">须同时含字母和数字，6–32 位。</p>}
    </form>:<div className="assist-well launch-code-field" data-state={shown?'ready':'idle'}>
      {shown?<code className="launch-code" aria-label="长期协助码">{shown}</code>:<span className="launch-code-placeholder" aria-hidden="true">{hasCode?'•••• •••• ••••':'—'}</span>}
      <div className="launch-code-actions">
        <IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" disabled={busy||!state||(!shown&&!hasCode)} aria-label={shown?'隐藏协助码':'显示协助码'} tooltip={shown?'隐藏':'显示'} onClick={()=>shown?setShown(''):void act('reveal')}>{shown?<EyeOff size={16}/>:<Eye size={16}/>}</IconButton>
        <IconButton type="button" size="xs" shape="rounded" className="launch-icon-button" disabled={busy||!hasCode||!state||!validDeviceId(state.device_id)} aria-label="复制长期连接信息" tooltip={copied?'已复制':'复制 ID 和协助码'} onClick={()=>{if(state&&shown)void copySaved(state.device_id,shown);else void act('reveal',undefined,true);}}>{copied?<Check size={16}/>:<Copy size={16}/>}</IconButton>
      </div>
    </div>}
    <OperationNotice source="host-code-result" message={notice?.message} tone={notice?.tone??"status"}/><ConnectionNotice source="host-code-error" error={error}/>
  </section>;
}
