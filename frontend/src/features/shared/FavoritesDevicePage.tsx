import {PageHeader} from '../../components/layout/PageHeader';
import {DataTable,Badge,Checkbox,Card} from '@weimin96/wiui';
import {useCallback,useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import type {ClipboardEvent} from 'react';
import {Plus,Search,Star} from 'lucide-react';
import {Button,Field,InlineAlert,Input} from '../../components/ui';
import {describeDesktopError} from '../../lib/desktopFeedback';
import {Notification} from '../../components/NotificationProvider';
import {isLongTermReaderCode} from '../../lib/assistanceCode';
import {displayDeviceId,normalizeDeviceId,parseDeviceInvite,validDeviceId} from '../../lib/deviceInvite';
import type {SharedCliApi,SharedDevice} from '../../lib/types';
import type {FavoriteApi,FavoriteDevice,FavoriteInput} from '../../lib/favorites';
import {connectFavoriteFromSnapshot,favoriteDisplayName,sameFavoriteTarget} from '../../lib/favorites';
import {ReadLifecycle} from './readLifecycle';
import {useSharedRefresh} from './sharedEvents';
import {FavoriteDeviceIdentity,favoriteDeviceFact} from './FavoriteDeviceIdentity';
import './favorites-device-page.css';

interface Props {
  api:SharedCliApi&Partial<FavoriteApi>;
  onInspect:(sessionId:string)=>void;
  onConnect?:()=>void;
  onConnecting:()=>void;
  connectionDisabled?:boolean;
}
type Panel={kind:'add'}|{kind:'edit'|'remove'|'connect'|'unbind';row:FavoriteDevice};
type Feedback=ReturnType<typeof describeDesktopError>;
const name=favoriteDisplayName;

export function FavoritesDevicePage({api,onInspect,onConnecting,connectionDisabled=false}:Props){
  const [directory,setDirectory]=useState<ReadonlyMap<string,SharedDevice>>(()=>new Map());
  const [rows,setRows]=useState<FavoriteDevice[]|null>(null);
  const [filter,setFilter]=useState('');
  const [category,setCategory]=useState<'all'|'active'|'saved'|'verified'|'unverified'>('all');
  const [panel,setPanel]=useState<Panel|null>(null);
  const [address,setAddress]=useState('');
  const [label,setLabel]=useState('');
  const [code,setCode]=useState('');
  const [clearCode,setClearCode]=useState(false);
  const [busy,setBusy]=useState(false);
  const [failure,setFailure]=useState<Feedback|null>(null);
  const [readFailure,setReadFailure]=useState<Feedback|null>(null);
  const [fieldError,setFieldError]=useState('');
  const owner=useMemo(()=>({api,reads:new ReadLifecycle(),generation:0}),[api]);
  const locked=useRef(false),blocked=useRef(connectionDisabled);
  blocked.current=connectionDisabled;
  const supported=!!api.favoriteList&&!!api.favoriteSave&&!!api.favoriteConnect&&!!api.favoriteRemove;
  const reset=useCallback(()=>{
    setPanel(null);setAddress('');setLabel('');setCode('');setClearCode(false);setFailure(null);setFieldError('');
  },[]);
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
  const paste=(event:ClipboardEvent<HTMLInputElement>)=>{
    const text=event.clipboardData.getData('text/plain'),pair=parseDeviceInvite(text);
    if(!pair)return;
    event.preventDefault();
    if(panel?.kind==='add'){setAddress(pair.deviceId);setCode(pair.inviteCode);setFieldError('');return;}
    if(panel&&'row' in panel){
      if(normalizeDeviceId(pair.deviceId).toLowerCase()!==normalizeDeviceId(panel.row.address).toLowerCase()&&pair.deviceId.toLowerCase()!==panel.row.device_id?.toLowerCase()){
        setCode('');setFieldError('设备 ID 不一致，请核对后重试。');return;
      }
      setCode(pair.inviteCode);setFieldError('');
    }
  };
  const perform=async(action:'save'|'connect'|'remove'|'unbind',row?:FavoriteDevice)=>{
    if(!supported||locked.current||!api.favoriteList||!rows||(action==='connect'&&blocked.current))return;
    if(action==='save'&&code.trim()&&!isLongTermReaderCode(code))return;
    if(action==='save'&&!row&&!validDeviceId(address))return;
    if(action==='connect'&&row&&!row.has_code&&!code.trim())return;
    const value=code.trim(),savedName=label.trim(),savedAddress=normalizeDeviceId(address);
    locked.current=true;setBusy(true);setFailure(null);setFieldError('');setCode('');
    owner.reads.invalidate('favorites');const generation=++owner.generation;
    const active=()=>generation===owner.generation;
    try{
      const fresh=await api.favoriteList();if(!active())return;
      setRows(fresh);
      if(row&&!fresh.some(item=>sameFavoriteTarget(item,row)))throw Error('RequestConflict');
      if(action==='connect'){
        if(!row||blocked.current)throw Error('RequestConflict');
        await connectFavoriteFromSnapshot({favoriteConnect:api.favoriteConnect!},row,fresh,value||undefined,()=>active()&&!blocked.current);
        if(active()){reset();onConnecting();}
        return;
      }
      let result:FavoriteDevice|undefined;
      if(action==='save'){
        const input:FavoriteInput={...(row?{id:row.id}:{address:savedAddress}),label:savedName,...(clearCode?{code:''}:value?{code:value}:{})};
        result=await api.favoriteSave!(input);
        if(!result?.id||!result.address)throw Error('StateUnknown');
      }else if(action==='remove'){
        if(!row)throw Error('RequestConflict');
        await api.favoriteRemove!(row.id);
      }else{
        if(!row?.bound||!row.device_id||!api.unbindDevice||row.active_sessions.length)throw Error('RequestConflict');
        await api.unbindDevice(row.device_id);
      }
      const next=await api.favoriteList();if(!active())return;
      setRows(next);
      if(action==='save'&&(!result||!next.some(r=>r.id===result!.id&&r.address===result!.address&&r.device_id===result!.device_id&&r.has_code===result!.has_code)))throw Error('StateUnknown');
      if(action==='remove'&&next.some(r=>r.id===row?.id))throw Error('StateUnknown');
      if(action==='unbind'&&next.some(r=>r.id===row?.id&&r.bound))throw Error('StateUnknown');
      reset();
    }catch(cause){if(active())setFailure(describeDesktopError(cause,action==='connect'?'connection':'settings'));}
    finally{if(active()){locked.current=false;setBusy(false);}}
  };
  const codeField=(longOnly:boolean)=><Field label={longOnly?'长期协助码（可选）':'协助码'} htmlFor="favorite-code">
    <Input id="favorite-code" type="password" autoComplete="off" placeholder={longOnly?'下次连接时也可填写':'输入临时或长期协助码'} value={code} disabled={busy||clearCode} onChange={event=>{setCode(event.target.value);setFieldError('');}} onPaste={paste}/>
  </Field>;
  const editor=(row?:FavoriteDevice)=><form className="favorite-editor form-stack" onSubmit={event=>{event.preventDefault();void perform('save',row);}}>
    {!row&&<Field label="设备 ID" htmlFor="favorite-address"><Input id="favorite-address" placeholder="9 位 ID 或完整 UUID" value={address} disabled={busy} onChange={e=>setAddress(e.target.value)} onPaste={paste}/></Field>}
    {row&&<p className="favorite-id">设备 ID：{displayDeviceId(row.address)}</p>}
    <Field label="名称（可选）" htmlFor="favorite-label"><Input id="favorite-label" placeholder="设备名称" maxLength={80} value={label} disabled={busy} onChange={e=>setLabel(e.target.value)}/></Field>
    {codeField(true)}
    {row?.has_code&&<Checkbox className="favorite-check" checked={clearCode} disabled={busy} onChange={e=>{setClearCode(e.target.checked);setCode('');}} label="删除已保存的长期协助码"/>}
    {fieldError&&<InlineAlert tone="warning">{fieldError}</InlineAlert>}
    <div className="form-actions"><Button size="sm" type="button" disabled={busy} onClick={()=>open(null)}>取消</Button><Button variant="primary" size="sm" type="submit" disabled={busy||(!row&&!validDeviceId(address))||!!code.trim()&&!isLongTermReaderCode(code)}>保存收藏</Button></div>
  </form>;
  const matchingRows=(rows??[]).filter(row=>panel&&'row' in panel&&panel.row.id===row.id||((category==='all'||category==='active'&&row.active_sessions.length>0||category==='saved'&&row.has_code||category==='verified'&&row.verified||category==='unverified'&&!row.verified)&&(name(row).toLocaleLowerCase().includes(filter.trim().toLocaleLowerCase())||row.address.includes(filter.replace(/\s+/g,'')))));
  return <section className="favorite-device-page" aria-label="收藏设备">
    <PageHeader title="收藏设备管理" actions={<Button variant="primary" size="sm" disabled={!supported||!rows||busy} onClick={()=>open({kind:'add'})}><Plus size={16} aria-hidden="true"/>添加收藏</Button>}/>
    {failure&&<Notification source="favorites-action" content={failure}/>}
    {readFailure&&<InlineAlert tone="warning">收藏读取失败。<Button size="sm" variant="ghost" onClick={()=>void refresh()}>重试</Button></InlineAlert>}
    {!supported&&<InlineAlert tone="warning">当前版本不支持收藏管理，请更新 AgentLink。</InlineAlert>}
    {supported&&!rows&&!readFailure&&<p role="status" className="favorite-empty">正在读取收藏…</p>}
    {!!rows?.length&&<><Card.Root className="favorite-summary" aria-label="收藏概况"><dl className="favorite-summary-list"><div><dt>全部收藏</dt><dd>{rows.length}</dd></div><div><dt>协助中</dt><dd>{rows.filter(row=>row.active_sessions.length>0).length}</dd></div><div><dt>已核验身份</dt><dd>{rows.filter(row=>row.verified).length}</dd></div><div><dt>未核验身份</dt><dd>{rows.filter(row=>!row.verified).length}</dd></div></dl></Card.Root>
    <div className="favorite-filterbar"><div className="favorite-category" role="group" aria-label="收藏筛选">{([{id:'all',label:'全部',count:rows.length},{id:'active',label:'协助中',count:rows.filter(row=>row.active_sessions.length>0).length},{id:'verified',label:'已核验',count:rows.filter(row=>row.verified).length},{id:'unverified',label:'未核验',count:rows.filter(row=>!row.verified).length},{id:'saved',label:'已保存协助码',count:rows.filter(row=>row.has_code).length}] as const).map(item=><Button key={item.id} variant="ghost" size="sm" aria-label={item.label} aria-pressed={category===item.id} onClick={()=>setCategory(item.id)}>{item.label} ({item.count})</Button>)}</div><Input type="search" aria-label="搜索收藏设备" placeholder="搜索设备名称或 ID" suffix={<Search size={15} aria-hidden="true"/>} value={filter} onChange={event=>setFilter(event.target.value)}/></div></>}
    {panel?.kind==='add'&&rows&&<Card.Root className="favorite-add-panel form-panel" role="group" aria-label="添加收藏">{editor()}</Card.Root>}
    {rows?.length===0&&panel?.kind!=='add'&&<div className="favorite-empty"><Star size={26} strokeWidth={1.5} aria-hidden="true"/><p>还没有收藏设备</p></div>}
    {!!rows?.length&&!matchingRows.length&&<p className="favorite-empty">没有匹配的收藏设备</p>}
    {!!matchingRows.length&&<DataTable resizable={false} rows={matchingRows} getRowKey={row=>row.id} selectable={false} pagination={false}
      ariaLabel="收藏设备列表" className="favorites-table" showExpandControl={false}
      expandedRowKeys={panel&&'row' in panel?[panel.row.id]:[]}
      columns={[
        {id:'device',header:'设备名称与系统',minWidth:210,cell:row=><FavoriteDeviceIdentity className="favorite-table-identity" row={row} device={favoriteDeviceFact(row,directory)} showDetails/>},
        {id:'address',header:'设备 ID',minWidth:126,cell:row=><code title={row.address}>{displayDeviceId(row.address)}</code>},
        {id:'status',header:'连接与身份',minWidth:120,cell:row=><Badge tone={row.active_sessions.length?'primary':row.verified?'success':'warning'}>{row.active_sessions.length?'协助中':row.verified?'已核验':'未核验'}</Badge>},
        {id:'last',header:'最近确认',minWidth:110,cell:row=>{const fact=favoriteDeviceFact(row,directory);return row.active_sessions.length?'当前会话':fact&&Number.isFinite(fact.last_seen_ms)&&fact.last_seen_ms>0?new Date(fact.last_seen_ms).toLocaleDateString():'—';}},
        {id:'actions',header:'操作',minWidth:250,cell:row=><div className="favorite-table-actions">
          <Button size="sm" className="favorite-connect-action" variant="primary" disabled={busy||(!row.active_sessions.length&&connectionDisabled)} onClick={()=>row.active_sessions.length?onInspect(row.active_sessions[0]!):row.has_code?void perform('connect',row):open({kind:'connect',row})}>{row.active_sessions.length?'查看协助':'连接'}</Button>
          <Button size="sm" variant="ghost" aria-label={name(row)+' 编辑收藏'} disabled={busy} onClick={()=>open({kind:'edit',row})}>编辑</Button>
          {row.bound&&api.unbindDevice&&<Button size="sm" variant="ghost" aria-label={name(row)+' 忘记身份'} disabled={busy||!!row.active_sessions.length} onClick={()=>open({kind:'unbind',row})}>忘记身份</Button>}
          <Button size="sm" variant="ghost" className="favorite-remove-action" aria-label={name(row)+' 移除收藏'} disabled={busy} onClick={()=>open({kind:'remove',row})}>移除</Button>
        </div>},
      ]}
      renderExpandedRow={row=>panel&&'row' in panel&&panel.row.id===row.id?<div className="favorite-settings">
        {panel.kind==='edit'&&editor(row)}
        {panel.kind==='connect'&&<form className="favorite-editor form-stack" onSubmit={e=>{e.preventDefault();void perform('connect',row);}}>{codeField(false)}{fieldError&&<InlineAlert tone="warning">{fieldError}</InlineAlert>}<div className="form-actions"><Button type="button" size="sm" onClick={()=>open(null)}>取消</Button><Button type="submit" size="sm" variant="primary" disabled={busy||connectionDisabled||!code.trim()}>连接设备</Button></div></form>}
        {(panel.kind==='remove'||panel.kind==='unbind')&&<><p>{panel.kind==='remove'?'移除此收藏？':'忘记此设备的信任身份？'}</p><div className="form-actions"><Button size="sm" disabled={busy} onClick={()=>open(null)}>取消</Button><Button size="sm" variant="danger" disabled={busy} onClick={()=>void perform(panel.kind==='remove'?'remove':'unbind',row)}>确认{panel.kind==='remove'?'移除':'忘记'}</Button></div></>}
      </div>:null}/>}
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
