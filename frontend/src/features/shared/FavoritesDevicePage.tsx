import {AppTooltip} from '../../components/AppTooltip';
import {EmptyState} from '../../components/EmptyState';
import {PageHeader} from '../../components/layout/PageHeader';
import {DataTable,Dialog,AlertDialog,SegmentedControl,SearchInput} from '@weimin96/wiui';
import {useCallback,useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import type {ClipboardEvent,MouseEvent} from 'react';
import {Eye,EyeOff,Plus,Star,TriangleAlert,Undo2,X} from 'lucide-react';
import {Button,Field,IconButton,InlineAlert,Input} from '../../components/ui';
import {describeDesktopError} from '../../lib/desktopFeedback';
import {Notification} from '../../components/NotificationProvider';
import {isLongTermReaderCode} from '../../lib/assistanceCode';
import {displayDeviceId,normalizeDeviceId,parseDeviceInvite,validDeviceId} from '../../lib/deviceInvite';
import type {SharedCliApi,SharedDevice} from '../../lib/types';
import type {FavoriteApi,FavoriteConnectionDraft,FavoriteDevice,FavoriteInput} from '../../lib/favorites';
import {connectFavoriteFromSnapshot,favoriteDisplayName,sameFavoriteTarget} from '../../lib/favorites';
import {ReadLifecycle} from './readLifecycle';
import {useSharedRefresh} from './sharedEvents';
import {FavoriteDeviceIdentity,FavoriteConnectionTime,favoriteDeviceFact,favoriteDevicePlatform,type FavoriteDevicePlatform} from './FavoriteDeviceIdentity';
import '../../components/filled-field.css';
import './favorites-device-page.css';

interface Props {
  api:SharedCliApi&Partial<FavoriteApi>;
  onInspect:(sessionId:string)=>void;
  onConnecting:(draft?:FavoriteConnectionDraft)=>void;
  connectionDisabled?:boolean;
}
type Panel={kind:'add'}|{kind:'edit'|'remove'|'connect';row:FavoriteDevice};
type Feedback=ReturnType<typeof describeDesktopError>;
const name=favoriteDisplayName;

export function FavoritesDevicePage({api,onInspect,onConnecting,connectionDisabled=false}:Props){
  const [directory,setDirectory]=useState<ReadonlyMap<string,SharedDevice>>(()=>new Map());
  const [rows,setRows]=useState<FavoriteDevice[]|null>(null);
  const [filter,setFilter]=useState('');
  const [platform,setPlatform]=useState<'all'|Exclude<FavoriteDevicePlatform,'unknown'>>('all');
  const [panel,setPanel]=useState<Panel|null>(null);
  const [address,setAddress]=useState('');
  const [label,setLabel]=useState('');
  const [code,setCode]=useState('');
  const [revealedCode,setRevealedCode]=useState('');
  const [showCode,setShowCode]=useState(false);
  const [revealing,setRevealing]=useState(false);
  const revealGeneration=useRef(0);
  const [clearSavedCode,setClearSavedCode]=useState(false);
  const [busy,setBusy]=useState(false);
  const [failure,setFailure]=useState<Feedback|null>(null);
  const [readFailure,setReadFailure]=useState<Feedback|null>(null);
  const [fieldError,setFieldError]=useState('');
  const owner=useMemo(()=>({api,reads:new ReadLifecycle(),generation:0}),[api]);
  const locked=useRef(false),blocked=useRef(connectionDisabled),codeRef=useRef<HTMLInputElement>(null),addButtonRef=useRef<HTMLButtonElement>(null);
  blocked.current=connectionDisabled;
  const supported=!!api.favoriteList&&!!api.favoriteSave&&!!api.favoriteConnect&&!!api.favoriteRemove;
  const hideCode=useCallback(()=>{++revealGeneration.current;setRevealedCode('');setShowCode(false);setRevealing(false);},[]);
  useEffect(()=>{const lifetime=revealGeneration;window.addEventListener('blur',hideCode);return()=>{window.removeEventListener('blur',hideCode);++lifetime.current;};},[hideCode]);
  const reset=useCallback(()=>{
    hideCode();
    setPanel(null);setAddress('');setLabel('');setCode('');setClearSavedCode(false);setFailure(null);setFieldError('');
  },[hideCode]);
  useLayoutEffect(()=>{
    reset();setRows(null);setDirectory(new Map());setBusy(false);setReadFailure(null);
    return()=>{owner.reads.invalidate();++owner.generation;locked.current=false;};
  },[owner,reset]);
  const refresh=useCallback(async()=>{
    if(locked.current||!api.favoriteList)return;
    await Promise.all([owner.reads.read('favorites',api.favoriteList,value=>{
      if(!locked.current){setRows(value);setReadFailure(null);}
    },cause=>{if(!locked.current){setRows(null);setReadFailure(describeDesktopError(cause,'settings'));}}),
    api.devices&&owner.reads.read('favorite-directory',()=>api.devices!(),value=>setDirectory(new Map(value.devices.map(row=>[row.device_id,row]))),()=>setDirectory(new Map()))]);
  },[api,owner]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='devices'||scope.kind==='sessions'),3000);
  useEffect(()=>{
    if(busy||!panel||panel.kind==='add')return;
    if(!rows?.some(row=>row.id===panel.row.id&&row.address===panel.row.address&&row.device_id===panel.row.device_id))reset();
  },[rows,panel,busy,reset]);
  const open=(next:Panel|null)=>{
    reset();setPanel(next);
    if(next?.kind==='edit')setLabel(next.row.label??'');
  };
  const openFromTrigger=(event:MouseEvent<HTMLButtonElement>,next:Panel)=>{
    // WebKit does not always focus a clicked button. Give WiUI the actual
    // invoking control so keyboard cancellation restores the correct focus.
    event.currentTarget.focus({preventScroll:true});open(next);
  };
  const paste=(event:ClipboardEvent<HTMLInputElement>)=>{
    const text=event.clipboardData.getData('text/plain'),pair=parseDeviceInvite(text);
    if(!pair)return;
    event.preventDefault();hideCode();
    if(panel?.kind==='add'){setAddress(pair.deviceId);setCode(pair.inviteCode);setClearSavedCode(false);setFieldError('');return;}
    if(panel&&'row' in panel){
      if(normalizeDeviceId(pair.deviceId).toLowerCase()!==normalizeDeviceId(panel.row.address).toLowerCase()&&pair.deviceId.toLowerCase()!==panel.row.device_id?.toLowerCase()){
        setCode('');setClearSavedCode(false);setFieldError('设备 ID 不一致，请核对后重试。');return;
      }
      setCode(pair.inviteCode);setClearSavedCode(false);setFieldError('');
    }
  };
  const perform=async(action:'save'|'connect'|'remove',row?:FavoriteDevice)=>{
    if(!supported||locked.current||!api.favoriteList||!rows||(action==='connect'&&blocked.current))return;
    if(action==='save'&&code.trim()&&!isLongTermReaderCode(code))return;
    if(action==='save'&&!row&&!validDeviceId(address))return;
    if(action==='connect'&&row&&!row.has_code&&!code.trim())return;
    const value=code.trim(),savedName=label.trim(),savedAddress=normalizeDeviceId(address);
    hideCode();locked.current=true;setBusy(true);setFailure(null);setFieldError('');if(action!=='connect')setCode('');
    owner.reads.invalidate('favorites');const generation=++owner.generation;
    const active=()=>generation===owner.generation;
    try{
      const fresh=await api.favoriteList();if(!active())return;
      setRows(fresh);
      if(row&&!fresh.some(item=>sameFavoriteTarget(item,row)))throw Error('RequestConflict');
      if(action==='connect'){
        if(!row||blocked.current)throw Error('RequestConflict');
        await connectFavoriteFromSnapshot({favoriteConnect:api.favoriteConnect!},row,fresh,value||undefined,()=>active()&&!blocked.current);
        if(active()){
          const draft=value?{row,code}:undefined;
          reset();onConnecting(draft);
        }
        return;
      }
      let result:FavoriteDevice|undefined;
      if(action==='save'){
        const target=row?fresh.find(item=>sameFavoriteTarget(item,row)):undefined;
        if(clearSavedCode&&(!row?.has_code||!target?.has_code))throw Error('RequestConflict');
        // An empty draft is omission (preserve existing code), never deletion.
        // Only the explicit inline clear action sends an empty string.
        const input:FavoriteInput={...(row?{id:row.id}:{address:savedAddress}),label:savedName,...(value?{code:value}:clearSavedCode?{code:''}:{})};
        const expectedHasCode=value?true:clearSavedCode?false:target?.has_code;
        result=await api.favoriteSave!(input);
        if(!result?.id||!result.address||(expectedHasCode!==undefined&&result.has_code!==expectedHasCode))throw Error('StateUnknown');
      }else{
        if(!row)throw Error('RequestConflict');
        await api.favoriteRemove!(row.id);
      }
      const next=await api.favoriteList();if(!active())return;
      setRows(next);
      if(action==='save'&&(!result||!next.some(r=>r.id===result!.id&&r.address===result!.address&&r.device_id===result!.device_id&&r.has_code===result!.has_code)))throw Error('StateUnknown');
      if(action==='remove'&&next.some(r=>r.id===row?.id))throw Error('StateUnknown');
      reset();
      if(action==='remove')requestAnimationFrame(()=>addButtonRef.current?.focus({preventScroll:true}));
    }catch(cause){if(active())setFailure(describeDesktopError(cause,action==='connect'?'connection':'settings'));}
    finally{if(active()){locked.current=false;setBusy(false);}}
  };
  const toggleCode=async(row?:FavoriteDevice)=>{
    if(showCode||revealing){hideCode();return;}
    if(code){setShowCode(true);return;}
    if(!row?.has_code||clearSavedCode||!api.favoriteRevealCode)return;
    const generation=++revealGeneration.current;
    setRevealing(true);setFieldError('');
    try{
      const value=await api.favoriteRevealCode(row.id,row.address,row.device_id);
      if(generation!==revealGeneration.current)return;
      if(!value||!isLongTermReaderCode(value))throw Error('StateUnknown');
      setRevealedCode(value);setShowCode(true);
    }catch{if(generation===revealGeneration.current)setFieldError('无法读取已保存的协助码，请重试。');}
    finally{if(generation===revealGeneration.current)setRevealing(false);}
  };
  const codeField=(longOnly:boolean,row?:FavoriteDevice)=>{
    const saved=longOnly&&!!row?.has_code;
    const actionLabel=code?'清空新输入':clearSavedCode?'保留已保存协助码':'清空已保存协助码';
    const eyeLabel=showCode?'隐藏协助码':'显示协助码';
    return <Field label={longOnly?'长期协助码（可选）':'协助码'} htmlFor="favorite-code">
      <Input className="filled-field" ref={codeRef} id="favorite-code" type={showCode?'text':'password'} autoComplete="off" spellCheck={false}
        placeholder={saved?(clearSavedCode?'保存后清空':'已保存 · 留空保留'):longOnly?'下次连接时也可填写':'输入临时或长期协助码'}
        value={code||revealedCode} disabled={busy}
        onChange={event=>{++revealGeneration.current;setRevealing(false);setRevealedCode('');setCode(event.target.value);setClearSavedCode(false);setFieldError('');}} onPaste={paste}
        suffix={<>
          <IconButton type="button" size="xs" aria-label={eyeLabel} tooltip={eyeLabel} disabled={busy||(!code&&(!saved||clearSavedCode||!api.favoriteRevealCode))} loading={revealing} onClick={()=>void toggleCode(row)}>{showCode?<EyeOff size={16} aria-hidden="true"/>:<Eye size={16} aria-hidden="true"/>}</IconButton>
          {saved&&<IconButton type="button" size="xs" aria-label={actionLabel} tooltip={actionLabel} disabled={busy} onClick={()=>{
            hideCode();if(code){setCode('');setClearSavedCode(false);}
            else setClearSavedCode(previous=>!previous);
            setFieldError('');codeRef.current?.focus();
          }}>{clearSavedCode&&!code?<Undo2 size={15} aria-hidden="true"/>:<X size={15} aria-hidden="true"/>}</IconButton>}
        </>}/>
    </Field>;
  };
  const modalError=failure?<InlineAlert tone={failure.tone==='error'?'danger':'warning'}>{failure.title}。{failure.description}</InlineAlert>:null;
  const editor=(row?:FavoriteDevice)=><form className="favorite-dialog-form" onSubmit={event=>{event.preventDefault();void perform('save',row);}}>
    <Dialog.Body className="favorite-editor form-stack">
      {!row&&<Field label="设备 ID" htmlFor="favorite-address"><Input className="filled-field" id="favorite-address" placeholder="9 位 ID 或完整 UUID" value={address} disabled={busy} onChange={e=>setAddress(e.target.value)} onPaste={paste}/></Field>}
      {row&&<p className="favorite-id">设备 ID：{displayDeviceId(row.address)}</p>}
      <Field label="名称（可选）" htmlFor="favorite-label"><Input className="filled-field" id="favorite-label" placeholder="设备名称" maxLength={80} value={label} disabled={busy} onChange={e=>setLabel(e.target.value)}/></Field>
      {codeField(true,row)}
      {fieldError&&<InlineAlert tone="warning">{fieldError}</InlineAlert>}
      {modalError}
    </Dialog.Body>
    <Dialog.Footer><Dialog.Close><Button size="md" type="button" disabled={busy}>取消</Button></Dialog.Close><Button variant="primary" size="md" type="submit" loading={busy} disabled={busy||(!row&&!validDeviceId(address))||!!code.trim()&&!isLongTermReaderCode(code)}>保存收藏</Button></Dialog.Footer>
  </form>;
  const search=filter.trim().toLocaleLowerCase();
  const matchingRows=(rows??[]).filter(row=>(platform==='all'||favoriteDevicePlatform(favoriteDeviceFact(row,directory))===platform)&&(name(row).toLocaleLowerCase().includes(search)||row.address.toLocaleLowerCase().includes(search.replace(/\s+/g,''))));
  const closePanel=(next:boolean)=>{if(!next&&!busy&&!locked.current)open(null);};
  return <section className="favorite-device-page" aria-label="收藏设备">
    <PageHeader title="收藏设备管理"/>
    <div className="favorite-toolbar">
      <SegmentedControl className="favorite-platforms" aria-label="设备系统筛选" size="md" value={platform}
        options={[{value:'all',label:'全部'},{value:'mac',label:'Mac'},{value:'windows',label:'Windows'},{value:'linux',label:'Linux'}]}
        onValueChange={value=>{if(value==='all'||value==='mac'||value==='windows'||value==='linux')setPlatform(value);}}/>
      <div className="favorite-toolbar-actions"><SearchInput className="favorite-search filled-field" aria-label="搜索收藏设备" placeholder="搜索设备名称或 ID" value={filter} onValueChange={setFilter}/>
      <Button ref={addButtonRef} variant="primary" size="sm" disabled={!supported||!rows||busy} onClick={event=>openFromTrigger(event,{kind:'add'})}><Plus size={16} aria-hidden="true"/>添加收藏</Button></div>
    </div>
    {!panel&&failure&&<Notification source="favorites-action" content={failure}/>}
    {readFailure&&<InlineAlert tone="warning">收藏读取失败。<Button size="xs" variant="ghost" onClick={()=>void refresh()}>重试</Button></InlineAlert>}
    {!supported&&<InlineAlert tone="warning">当前版本不支持收藏管理，请更新 AgentLink。</InlineAlert>}
    {supported&&!rows&&!readFailure&&<p role="status" className="favorite-empty">正在读取收藏…</p>}
    {rows?.length===0&&<EmptyState icon={Star} title="还没有收藏设备"/>}
    {!!rows?.length&&!matchingRows.length&&<EmptyState icon={Star} title="没有匹配的收藏设备"/>}
    {!!matchingRows.length&&<DataTable resizable={false} rows={matchingRows} getRowKey={row=>row.id} selectable={false} pagination={false}
      ariaLabel="收藏设备列表" className="favorites-table"
      columns={[
        {id:'device',header:'设备名称与系统',minWidth:210,cell:row=><FavoriteDeviceIdentity className="favorite-table-identity" row={row} device={favoriteDeviceFact(row,directory)} sessionState={row.active_sessions.length?'active':'unknown'} showDetails/>},
        {id:'address',header:'设备 ID',minWidth:126,cell:row=><AppTooltip content={row.address.length>9?row.address:undefined}><code tabIndex={row.address.length>9?0:undefined}>{displayDeviceId(row.address)}</code></AppTooltip>},
        {id:'lastConnected',header:'最近连接',minWidth:136,cell:row=><FavoriteConnectionTime value={row.last_connected_at_ms}/>},
        {id:'actions',header:'操作',align:'center',width:248,minWidth:248,cell:row=><div className="favorite-table-actions">
          <Button size="sm" fullWidth className="favorite-connect-action" variant={row.active_sessions.length?'secondary':'primary'} tone="neutral" disabled={busy||(!row.active_sessions.length&&connectionDisabled)} onClick={event=>row.active_sessions.length?onInspect(row.active_sessions[0]!):row.has_code?void perform('connect',row):openFromTrigger(event,{kind:'connect',row})}>{row.active_sessions.length?'查看协助':'连接'}</Button>
          <Button size="sm" fullWidth variant="ghost" aria-label={name(row)+' 编辑收藏'} disabled={busy} onClick={event=>openFromTrigger(event,{kind:'edit',row})}>编辑</Button>
          <Button size="sm" fullWidth variant="danger" aria-label={name(row)+' 移除收藏'} disabled={busy} onClick={event=>openFromTrigger(event,{kind:'remove',row})}>移除</Button>
        </div>},
      ]}/>}
    {panel&&(panel.kind==='add'||panel.kind==='edit'||panel.kind==='connect')&&<Dialog.Root key={panel.kind} open closeOnOutsideClick={false} onOpenChange={closePanel}>
      <Dialog.Content className="favorite-form-dialog" initialFocus={panel.kind==='add'?'#favorite-address':panel.kind==='edit'?'#favorite-label':'#favorite-code'} animateSize={false}>
        <Dialog.Header><Dialog.Title>{panel.kind==='add'?'添加收藏':panel.kind==='edit'?'编辑收藏':'连接设备'}</Dialog.Title><Dialog.Close><IconButton aria-label="关闭" disabled={busy}><X size={16} aria-hidden="true"/></IconButton></Dialog.Close></Dialog.Header>
        {panel.kind==='add'?editor():panel.kind==='edit'?editor(panel.row):<form className="favorite-dialog-form" onSubmit={e=>{e.preventDefault();void perform('connect',panel.row);}}>
          <Dialog.Body className="favorite-editor form-stack"><p className="favorite-id">{name(panel.row)} · {displayDeviceId(panel.row.address)}</p>{codeField(false)}{fieldError&&<InlineAlert tone="warning">{fieldError}</InlineAlert>}{modalError}</Dialog.Body>
          <Dialog.Footer><Dialog.Close><Button type="button" size="md" disabled={busy}>取消</Button></Dialog.Close><Button type="submit" size="md" variant="primary" tone="neutral" loading={busy} disabled={busy||connectionDisabled||!code.trim()}>连接设备</Button></Dialog.Footer>
        </form>}
      </Dialog.Content>
    </Dialog.Root>}
    {panel?.kind==='remove'&&<AlertDialog.Root key={panel.kind} open onOpenChange={closePanel}>
      <AlertDialog.Content className="favorite-warning-dialog" initialFocus="[data-favorite-cancel]" animateSize={false}>
        <AlertDialog.Header><AlertDialog.Title className="favorite-warning-title"><TriangleAlert size={20} aria-hidden="true"/>移除收藏</AlertDialog.Title></AlertDialog.Header>
        <AlertDialog.Description>确认移除「{name(panel.row)}」的收藏？{panel.row.has_code?'本机保存的协助码也将清除。':''}</AlertDialog.Description>
        {modalError&&<AlertDialog.Body>{modalError}</AlertDialog.Body>}
        <AlertDialog.Footer><AlertDialog.Cancel><Button data-favorite-cancel size="md" disabled={busy}>取消</Button></AlertDialog.Cancel><Button size="md" variant="danger" loading={busy} disabled={busy} onClick={()=>void perform('remove',panel.row)}>确认移除</Button></AlertDialog.Footer>
      </AlertDialog.Content>
    </AlertDialog.Root>}
  </section>;
}

/** Available only for an actual active session. The native receipt chooses the
 * verified peer and any reusable long code; the UI supplies neither. */
export function CurrentFavoriteButton({api,sessionId,deviceId}:{api:Partial<FavoriteApi>;sessionId:string;deviceId:string}){
  const [saved,setSaved]=useState(false);
  const [busy,setBusy]=useState(false);
  const [failure,setFailure]=useState<Feedback|null>(null);
  const lock=useRef(false);
  const generation=useRef(0);
  useEffect(()=>{
    const id=++generation.current;setSaved(false);setFailure(null);setBusy(false);lock.current=false;
    void api.favoriteList?.().then(rows=>{if(generation.current===id&&!lock.current)setSaved(rows.some(r=>r.device_id===deviceId&&r.has_code));},()=>{});
    const lifetime=generation;
    return()=>{lifetime.current+=1;};
  },[api,sessionId,deviceId]);
  if(!api.favoriteSave||!api.favoriteList)return null;
  const save=async()=>{
    if(lock.current||!api.favoriteSave||!api.favoriteList)return;
    lock.current=true;setBusy(true);setFailure(null);
    const current=++generation.current;
    try{
      const receipt=await api.favoriteSave({session_id:sessionId});
      const rows=await api.favoriteList();
      if(generation.current!==current)return;
      if(receipt.device_id!==deviceId||!rows.some(row=>row.id===receipt.id&&row.device_id===deviceId))throw Error('StateUnknown');
      setSaved(true);
    }catch(error){if(generation.current===current)setFailure(describeDesktopError(error,'settings'));}
    finally{if(generation.current===current){lock.current=false;setBusy(false);}}
  };
  return <><Button size="sm" variant="secondary" disabled={busy||saved} onClick={()=>void save()}><Star size={15} fill={saved?'currentColor':'none'} aria-hidden="true"/>{saved?'已收藏':busy?'保存中…':'收藏设备'}</Button><Notification source={'current-favorite:'+sessionId} content={failure}/></>;
}
