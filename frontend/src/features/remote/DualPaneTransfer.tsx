import {AppTooltip} from '../../components/AppTooltip';
import {Button,IconButton} from '../../components/ui';
import {Card,FileList,Toolbar} from '@weimin96/wiui';
import '@weimin96/wiui/styles/file-list.css';
import '@weimin96/wiui/styles/toolbar.css';
import {useEffect,useImperativeHandle,useRef,useState,type Ref} from 'react';
import {ArrowLeft,ArrowRight,ArrowUp,FolderOpen,RefreshCw,Monitor,HardDriveDownload} from 'lucide-react';
import type {LocalBrowser,FolderGrant,LocalEntry} from '../../lib/localBrowser';
import type {TransferItem} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import {displayPath} from '../../lib/displayPath';
import {TransferFeedback} from './TransferFeedback';
import {desktopMessage,describeDesktopError} from '../../lib/desktopFeedback';
import {TransferFileIcon} from './TransferFileIcon';
import './transfer-panes.css';

type Side='local'|'remote';
type TransferNotice={summary:string;reason?:string};
const desktopUnavailable={summary:'本机桌面不可用',reason:'可以重新读取桌面，或选择文件夹'};
type Pane={dir:string;entries:LocalEntry[];hasPage:boolean;partial:boolean;next:string|null;page:number};
type SelectedEntry=Pick<LocalEntry,'name'|'is_dir'>;
const blank:Pane={dir:'',entries:[],hasPage:false,partial:false,next:null,page:1};
const LIMIT=32;
// One manual refresh starts a new directory snapshot. Seek only within the
// previously visited pages, bounded even on a very large remote directory.
const MAX_REFRESH_PAGES=8;
const join=(p:string,n:string)=>p?p+'/'+n:n;
const up=(p:string)=>p.split('/').slice(0,-1).join('/');
function validName(n:string){return n.length>0&&n.length<=255&&!n.startsWith('.')&&!/[. ]$/.test(n)&&!/[<>:"/\\|?*\u202a-\u202e\u2066-\u2069]/u.test(n)&&![...n].some(c=>c.charCodeAt(0)<32||c.charCodeAt(0)===127)&&!/^(CON|PRN|NUL|AUX|CONIN\$|CONOUT\$|CLOCK\$|(?:COM|LPT)[0-9¹²³])(?:\.|$)/i.test(n);}
const size=(bytes:number)=>bytes<1024?`${bytes} B`:bytes<1024*1024?`${(bytes/1024).toFixed(1)} KB`:`${(bytes/(1024*1024)).toFixed(1)} MB`;
type DirectoryOutcome='completed'|'paused'|'cancelled'|'suspended';
function safeCount(value:unknown):value is number{return typeof value==='number'&&Number.isSafeInteger(value)&&value>=0;}
// Folder bytes are a data-only stream, not the sum of member file sizes.
// Nothing counts as a completed directory until the native atomic tree receipt.
function committedDirectory(r:Record<string,unknown>){
  return r.dry_run!==true&&r.state==='completed'&&r.completed===true&&safeCount(r.archive_bytes)&&r.archive_bytes>0&&
    r.confirmed_offset===r.archive_bytes&&safeCount(r.files_count)&&safeCount(r.directories_count)&&r.directories_count>=1&&
    safeCount(r.size_bytes)&&r.size_bytes<=r.archive_bytes&&digest(r.sha256);
}
function directoryOutcome(receipt:unknown,localRelative:string,remote:string):DirectoryOutcome{
  const uncertain=()=>Error('文件夹传输结果待核实，请检查目标目录，不要盲目重试');
  if(!receipt||typeof receipt!=='object')throw uncertain();
  const r=receipt as Record<string,unknown>;
  if(r.entry_kind!=='directory'||r.local_relative!==localRelative||r.relative_path!==remote||typeof r.transfer_id!=='string'||!r.transfer_id||!safeCount(r.confirmed_offset)||r.dry_run===true)throw uncertain();
  const durable=safeCount(r.archive_bytes)&&r.archive_bytes>0&&r.confirmed_offset<=r.archive_bytes;
  if(committedDirectory(r))return 'completed';
  if(r.completed!==true&&r.state==='cancelled'&&(durable||r.confirmed_offset===0))return 'cancelled';
  if(r.completed!==true&&durable&&(r.state==='paused'||r.state==='suspended'))return r.state;
  throw uncertain();
}
type DestinationView={side:Side;dir:string;page:number;grantId:string};
export type WatchQueueRestart=(row:TransferItem)=>((receipt:unknown)=>void)|undefined;
const digest=(sha:unknown)=>typeof sha==='string'&&/^[a-f0-9]{64}$/i.test(sha);
function completeFile(r:Record<string,unknown>){
  return r.dry_run!==true&&r.suspended!==true&&r.cancelled!==true&&r.paused!==true&&r.requested!==true&&
    (r.state===undefined||r.state==='completed')&&r.completed!==false&&typeof r.transfer_id==='string'&&!!r.transfer_id&&safeCount(r.size_bytes)&&digest(r.sha256);
}
type Props={watchQueueRestart?:Ref<WatchQueueRestart>;local:LocalBrowser;list:RemoteWorkspaceBridge['remoteListFiles'];push:NonNullable<RemoteWorkspaceBridge['remotePushAuto']>;pull:NonNullable<RemoteWorkspaceBridge['remotePullAuto']>;pushDirectory?:RemoteWorkspaceBridge['remotePushDirectoryAuto'];pullDirectory?:RemoteWorkspaceBridge['remotePullDirectoryAuto'];read:boolean;pullable?:boolean;pushable:boolean;busy:boolean;acquire:()=>null|(()=>void);active?:boolean};
export function DualPaneTransfer({watchQueueRestart,local,list,push,pull,pushDirectory,pullDirectory,read,pullable=read,pushable,busy,acquire,active=false}:Props){
  const [grant,setGrant]=useState<FolderGrant|null>(null);
  const [panes,setPanes]=useState<Record<Side,Pane>>({local:blank,remote:blank});
  const [selected,setSelected]=useState<Record<Side,SelectedEntry[]>>({local:[],remote:[]});
  const [loading,setLoading]=useState<Record<Side,boolean>>({local:false,remote:false});
  const [sendingSide,setSendingSide]=useState<Side|null>(null),[notice,setNotice]=useState<TransferNotice|null>(null);
  const sending=sendingSide!==null;
  const [errors,setErrors]=useState<Record<Side,{summary:string;reason:string}|null>>({local:null,remote:null});
  const alive=useRef(false),grantRef=useRef<FolderGrant|null>(null),pending=useRef(false);
  const generations=useRef({local:0,remote:0}),loadingRef=useRef({local:false,remote:false});
  const autoLocal=useRef(false),autoRemote=useRef(false);
  const [refreshes,setRefreshes]=useState<Partial<Record<Side,DestinationView>>>({});
  const auth=useRef({read,pullable,pushable,pushDirectory,pullDirectory});
  useEffect(()=>{
    auth.current={read,pullable,pushable,pushDirectory,pullDirectory};
    if(!read){generations.current.remote++;loadingRef.current.remote=false;autoRemote.current=false;setPanes(v=>({...v,remote:blank}));setSelected(v=>({...v,remote:[]}));setLoading(v=>({...v,remote:false}));setErrors(v=>({...v,remote:null}));}
  },[read,pullable,pushable,pushDirectory,pullDirectory]);
  useEffect(()=>{
    alive.current=true;autoLocal.current=false;autoRemote.current=false;setRefreshes({});
    setGrant(null);setPanes({local:blank,remote:blank});setSelected({local:[],remote:[]});setLoading({local:false,remote:false});setErrors({local:null,remote:null});
    const gens=generations.current,loads=loadingRef.current;
    return ()=>{alive.current=false;gens.local++;gens.remote++;loads.local=false;loads.remote=false;const g=grantRef.current;grantRef.current=null;if(g)void local.close(g.id).catch(()=>{});};
  },[local]);
  function reset(side:Side){setSelected(old=>({...old,[side]:[]}));}
  const sameEntry=(a:SelectedEntry,b:SelectedEntry)=>a.name===b.name&&a.is_dir===b.is_dir;
  const entryKey=(entry:SelectedEntry)=>`${entry.is_dir?'directory':'file'}:${entry.name}`;
  function forget(side:Side,entry:SelectedEntry){if(alive.current)setSelected(v=>({...v,[side]:v[side].filter(n=>!sameEntry(n,entry))}));}
  const directoryOperation=(side:Side)=>side==='local'?pushDirectory:pullDirectory;
  const canSelect=(side:Side,entry:SelectedEntry)=>(side==='local'?pushable:pullable)&&(!entry.is_dir||!!directoryOperation(side));
  async function browse(side:Side,dir:string,next?:string,choose:false|'default'|'picker'=false,preserveSelection=false){
    if(pending.current||busy||loadingRef.current[side]||side==='remote'&&!read)return;
    const gen=++generations.current[side];const current=()=>alive.current&&gen===generations.current[side];const previous=panes[side];let changingRoot=false;
    loadingRef.current[side]=true;setLoading(v=>({...v,[side]:true}));
    try{
      let page:Pane;
      if(side==='local'){
        let g=grantRef.current;
        if(choose){
          g=choose==='default'?await local.defaultFolder?.()??null:await local.choose();
          if(!g){if(current()&&choose==='default')setErrors(v=>({...v,local:desktopUnavailable}));return;}
          if(!current()){await local.close(g.id);return;}
          changingRoot=true;const old=grantRef.current;grantRef.current=g;setGrant(g);reset(side);
          if(old&&old.id!==g.id)void local.close(old.id).catch(()=>{});
        }
        if(!g)return;
        const data=await local.list(g.id,dir);
        page={dir,entries:data.entries.filter(e=>validName(e.name)),next:null,partial:data.partial,hasPage:true,page:1};
      }else{
        let pageNumber=next?previous.page+1:1;
        let restarted=false;
        const readPage=async(cursor?:string)=>{
          try{return await list(dir||'.',cursor);}
          catch(error){
            // Restart only for the target's specific stale snapshot receipt.
            // Never retry permission denials, disconnects, or arbitrary errors.
            if(!cursor||restarted||!current()||!auth.current.read||describeDesktopError(error,'file').reason!=='DIRECTORY_CURSOR_EXPIRED')throw error;
            restarted=true;pageNumber=1;
            return list(dir||'.');
          }
        };
        let data=await readPage(next);
        if(preserveSelection&&previous.dir===dir&&previous.page>1){
          // Cursors are opaque and refer to immutable snapshots: only use the
          // continuation returned by this refresh, never yesterday's cursor.
          const seen=new Set<string>();
          const target=Math.min(previous.page,MAX_REFRESH_PAGES);
          while(!restarted&&current()&&auth.current.read&&pageNumber<target&&data.next_cursor){
            const cursor=data.next_cursor;
            if(seen.has(cursor))throw Error('目录分页未确认，请重新刷新');
            seen.add(cursor);
            pageNumber++;
            data=await readPage(cursor);
          }
          if(!current()||!auth.current.read)return;
          if(!restarted&&pageNumber!==previous.page)setNotice({summary:`目录已刷新，当前显示第 ${pageNumber} 页`});
        }
        if(!current()||!auth.current.read)return;
        if(restarted)setNotice({summary:'目录列表已过期，已返回最新首页'});
        // Validate that each untrusted returned name is an immediate child of the requested directory.
        const entries:LocalEntry[]=data.entries.flatMap(e=>{
          if(typeof e.relative_path!=='string'||typeof e.is_dir!=='boolean')return [];
          const parts=e.relative_path.replaceAll('\\','/').split('/');const name=parts.pop()??'';
          if(parts.join('/')!==dir||!validName(name)||!Number.isSafeInteger(e.size_bytes)||e.size_bytes<0)return [];
          return [{name,is_dir:e.is_dir,size_bytes:e.size_bytes,modified_ms:null}];
        });
        // Ambiguous names are not eligible for either file or directory dispatch.
        const names=new Map<string,number>();for(const entry of entries)names.set(entry.name,(names.get(entry.name)??0)+1);
        const unique=entries.filter(entry=>names.get(entry.name)===1);
        page={dir,entries:unique,next:data.next_cursor,partial:data.partial||unique.length!==entries.length,hasPage:true,page:pageNumber};
      }
      if(current()){
        if(preserveSelection&&!changingRoot&&previous.dir===dir&&previous.page===page.page){
          // Preserve only still-selectable entries of the same visible identity.
          // A newly replaced, resized, renamed or removed entry is not selected.
          const before=new Map(previous.entries.map(entry=>[entryKey(entry),entry]));
          const after=new Map(page.entries.map(entry=>[entryKey(entry),entry]));
          setSelected(v=>({...v,[side]:v[side].filter(entry=>{
            const old=before.get(entryKey(entry)),now=after.get(entryKey(entry));
            const permits=auth.current;
            const selectable=(side==='local'?permits.pushable:permits.pullable)&&(!entry.is_dir||!!(side==='local'?permits.pushDirectory:permits.pullDirectory));
            return !!old&&!!now&&old.size_bytes===now.size_bytes&&old.modified_ms===now.modified_ms&&selectable;
          })}));
        }
        else reset(side);
        setErrors(v=>({...v,[side]:null}));setPanes(v=>({...v,[side]:page}));
      }
    }catch(e){if(current()){if(changingRoot){setPanes(v=>({...v,local:blank}));if(choose==='default'){const failed=grantRef.current;grantRef.current=null;setGrant(null);if(failed)void local.close(failed.id).catch(()=>{});}}setErrors(v=>({...v,[side]:choose==='default'?desktopUnavailable:{summary:previous.hasPage?'目录刷新失败，请刷新后再传输':'目录读取未确认',reason:desktopMessage(describeDesktopError(e,'file'))}}));}}
    finally{if(current()){loadingRef.current[side]=false;setLoading(v=>({...v,[side]:false}));}}
  }
  const latestBrowse=useRef(browse);latestBrowse.current=browse;
  useEffect(()=>{
    if(!active){autoLocal.current=false;return;}
    if(busy||pending.current)return;
    // A discarded mount must not reserve the native window's single folder handle.
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled)return;
      if(!autoLocal.current){autoLocal.current=true;if(!grantRef.current)void latestBrowse.current('local','',undefined,'default');}
      if(read&&!autoRemote.current){autoRemote.current=true;void latestBrowse.current('remote','');}
    });
    return ()=>{cancelled=true;};
  },[active,busy,read,local]);
  const blocked=busy||sending||loading.local||loading.remote;
  function scheduleRefresh(view:DestinationView){
    if(alive.current)setRefreshes(v=>({...v,[view.side]:view}));
  }
  function destinationView(side:Side):DestinationView|undefined{
    if(!grant||!panes[side].hasPage||panes[side].page>MAX_REFRESH_PAGES)return;
    return {side,dir:panes[side].dir,page:panes[side].page,grantId:grant.id};
  }
  useEffect(()=>{
    if(!active||blocked||pending.current||!Object.keys(refreshes).length)return;
    setRefreshes({});
    for(const view of Object.values(refreshes)){
      if(view&&grantRef.current?.id===view.grantId&&panes[view.side].dir===view.dir&&panes[view.side].page===view.page&&(view.side==='local'||read)){
        void latestBrowse.current(view.side,view.dir,undefined,false,true);
      }
    }
  },[active,blocked,read,panes,refreshes]);
  // Queue retry/continue returns the native operation receipt, not just the
  // queue's display state. Bind it to the directory visible at request time.
  useImperativeHandle(watchQueueRestart,()=>row=>{
    const upload=row.direction==='push',view=destinationView(upload?'remote':'local');
    if(!view||!grant)return;
    const normal=(path:string)=>displayPath(path).replaceAll('\\','/');
    const dir=upload?view.dir:join(normal(grant.path).replace(/\/$/,''),view.dir).replace(/\/$/,'');
    return receipt=>{
      if(!receipt||typeof receipt!=='object')return;
      const r=receipt as Record<string,unknown>,path=upload?r.relative_path:r.to;
      if(typeof path!=='string'||up(normal(path))!==dir||!validName(normal(path).split('/').at(-1)??''))return;
      if(upload&&normal(path)!==normal(row.targetPath))return;
      if(row.entryKind==='directory'){
        if(r.entry_kind!=='directory'||r.relative_path!==row.targetPath||typeof r.transfer_id!=='string'||!r.transfer_id||!committedDirectory(r))return;
      }else if(r.entry_kind==='directory'||!completeFile(r))return;
      scheduleRefresh(view);
    };
  });
  async function transfer(side:Side){
    const g=grantRef.current;const items=selected[side].slice();const upload=side==='local';
    if(blocked||errors[side]||pending.current||!g||!items.length||items.length>LIMIT||!items.every(entry=>canSelect(side,entry)))return;
    const release=acquire();if(!release)return;
    pending.current=true;setSendingSide(side);setNotice(null);
    let confirmed=0,paused=0,cancelled=0;
    const destination=destinationView(upload?'remote':'local');
    const stopCounts=()=>`${paused?' · 已暂停 '+paused:''}${cancelled?' · 已取消 '+cancelled:''}`;
    try{
      for(const entry of items){
        const {name}=entry;
        const admitted=()=>alive.current&&grantRef.current?.id===g.id&&(upload?auth.current.pushable:auth.current.pullable)&&(!entry.is_dir||!!(upload?auth.current.pushDirectory:auth.current.pullDirectory));
        if(!admitted())throw Error('会话或目录授权已变更');
        const localRelative=join(panes.local.dir,name),target=join(panes.remote.dir,name);
        if(entry.is_dir){
          const directory=upload?auth.current.pushDirectory:auth.current.pullDirectory;
          if(!directory)throw Error('当前连接暂不支持文件夹传输');
          const receipt=upload?await directory(g.id,localRelative,target):await directory(target,g.id,localRelative);
          switch(directoryOutcome(receipt,localRelative,target)){
            case 'completed':confirmed++;break;
            case 'paused':paused++;break;
            case 'cancelled':cancelled++;break;
            case 'suspended':
              if(alive.current)setNotice({summary:`已确认 ${confirmed} / ${items.length}${stopCounts()}；已保留断点，选择相同文件夹和目录可重试`});
              return;
          }
          forget(side,entry);
          continue;
        }
        const absolute=await local.resolve(g.id,localRelative,!upload);
        if(!admitted())throw Error('会话或目录授权已变更');
        const receipt=upload?await push(absolute,target):await pull(target,absolute);
        const data=receipt as {transfer_id?:unknown;confirmed_offset?:unknown;suspended?:unknown;paused?:unknown;cancelled?:unknown;dry_run?:unknown;relative_path?:unknown;to?:unknown;size_bytes?:unknown;sha256?:unknown}|null;
        // Only a complete verified native receipt counts. Missing/unknown
        // responses stop the batch; no legacy request or automatic replay.
        const validStop=data&&typeof data.transfer_id==='string'&&data.transfer_id&&Number.isSafeInteger(data.confirmed_offset)&&typeof data.confirmed_offset==='number'&&data.confirmed_offset>=0;
        const durableWindow=validStop&&typeof data.confirmed_offset==='number'&&typeof data.size_bytes==='number'&&Number.isSafeInteger(data.size_bytes)&&data.confirmed_offset<=data.size_bytes;
        // These owner-confirmed outcomes are specific to this task. Preserve
        // its row/checkpoint while letting other selected items proceed.
        if(validStop&&((data.cancelled===true&&data.suspended!==true&&(durableWindow||data.confirmed_offset===0))||(data.paused===true&&data.suspended===true&&durableWindow))){
          if(data.cancelled===true)cancelled++;else paused++;
          forget(side,entry);
          continue;
        }
        if(data&&typeof data.transfer_id==='string'&&data.transfer_id&&data.suspended===true&&typeof data.confirmed_offset==='number'&&Number.isSafeInteger(data.confirmed_offset)&&data.confirmed_offset>=0&&typeof data.size_bytes==='number'&&Number.isSafeInteger(data.size_bytes)&&data.size_bytes>=data.confirmed_offset){
          if(alive.current)setNotice({summary:`已确认 ${confirmed} / ${items.length}${stopCounts()}；已保留断点，选择相同文件和目录可重试`});
          return;
        }
        const returnedPath=upload?data?.relative_path:data?.to;
        const exact=typeof returnedPath==='string'&&(upload?returnedPath.replaceAll('\\','/')===target:displayPath(returnedPath)===displayPath(absolute));
        if(!data||!exact||!completeFile(data))throw Error('传输结果待核实，请检查文件，不要盲目重试');
        confirmed++;
        forget(side,entry);
      }
      if(alive.current)setNotice({summary:`已确认 ${confirmed} / ${items.length} ${items.some(item=>item.is_dir)?'项':'个文件'}${stopCounts()}`});
    }catch(e){if(alive.current){setNotice({summary:`已确认 ${confirmed} / ${items.length}${stopCounts()}；已停止后续传输`,reason:desktopMessage(describeDesktopError(e,'file'))});}}
    finally{
      pending.current=false;
      if(alive.current){
        // Also refresh a partial batch if at least one earlier item was committed.
        if(confirmed&&destination)scheduleRefresh(destination);
        setSendingSide(null);
      }
      release();
    }
  }
  function toggle(side:Side,entry:SelectedEntry){setSelected(s=>{const a=s[side];return {...s,[side]:a.some(row=>sameEntry(row,entry))?a.filter(n=>!sameEntry(n,entry)):a.length<LIMIT&&canSelect(side,entry)?[...a,{name:entry.name,is_dir:entry.is_dir}]:a};});}
  function pane(side:Side){
    const p=panes[side],isLocal=side==='local',caption=isLocal?'本机':'远端',rows=selected[side],failure=errors[side];
    const label=isLocal?(grant?displayPath(grant.path).replace(/[\\/]$/,'')+(p.dir?'/'+p.dir:''):'未选择目录'):join('授权工作目录',p.dir).replace(/\/$/,'');
    const enabled=!busy&&!sending&&!loading[side]&&(isLocal||read);
    const retryDesktop=isLocal&&!grant;
    const refreshLabel=retryDesktop?'重新读取桌面':p.hasPage?'刷新'+caption+'目录':isLocal?'读取本机目录':'浏览远端目录';
    const directoryUnavailable=(isLocal?pushable:pullable)&&!directoryOperation(side)&&p.entries.some(e=>e.is_dir);
    const canTransfer=!!grant&&!failure&&rows.length>0&&rows.every(entry=>canSelect(side,entry));
    return <Card.Root variant="outline" role="region" className="db-file-pane" padding="none" gap="none" aria-label={caption+'目录'}>
      <Card.Header appearance="subtle" density="compact" divider className="db-pane-heading">
        <Card.Heading leading={isLocal?<Monitor size={20}/>:<HardDriveDownload size={20}/>}><Card.Title as="h2">{isLocal?'本地':'远程'}</Card.Title><AppTooltip content={label}><Card.Description truncate className="db-pane-path" dir="auto">{label}</Card.Description></AppTooltip></Card.Heading>
        <Card.Actions className="db-pane-actions">
          <Toolbar.Root variant="plain" size="sm" aria-label={caption+'目录操作'} className="db-file-nav">
            {isLocal&&<IconButton size="sm" type="button" disabled={!enabled} aria-label="选择本机目录" tooltip="选择本机目录" onClick={()=>void browse(side,'',undefined,'picker')}><FolderOpen size={16}/></IconButton>}
            <IconButton size="sm" type="button" disabled={!enabled||!p.dir} aria-label={'返回'+caption+'上一级'} tooltip="上一级" onClick={()=>void browse(side,up(p.dir))}><ArrowUp size={16}/></IconButton>
            <IconButton size="sm" type="button" disabled={!enabled||(retryDesktop&&!local.defaultFolder)} loading={loading[side]} feedback="rotate" aria-label={refreshLabel} tooltip={refreshLabel} onClick={()=>void browse(side,p.dir,undefined,retryDesktop?'default':false,true)}><RefreshCw size={15} aria-hidden="true" data-wii-feedback-icon=""/></IconButton>
          </Toolbar.Root>
          {isLocal?<Button size="sm" variant="primary" className="db-pane-transfer" loading={sendingSide==='local'} aria-label="发送到远端" disabled={blocked||!canTransfer} onClick={()=>void transfer('local')}><ArrowRight size={15}/>推送到远程{rows.length>0?` · ${rows.length}`:''}</Button>:<Button size="sm" variant="primary" className="db-pane-transfer" loading={sendingSide==='remote'} aria-label="下载到本机" disabled={blocked||!canTransfer} onClick={()=>void transfer('remote')}><ArrowLeft size={15}/>拉取到本机{rows.length>0?` · ${rows.length}`:''}</Button>}
        </Card.Actions>
      </Card.Header>
      <div className="db-file-scroll" aria-busy={loading[side]}>
      {failure&&<TransferFeedback {...failure}/>}
      {p.entries.length>0&&<FileList density="compact" aria-label={caption+' 文件列表'}
        rows={p.entries.map(e=>({key:entryKey(e),name:e.name,kind:e.is_dir?'folder' as const:'file' as const,entry:e,
          icon:<TransferFileIcon name={e.name} isDirectory={e.is_dir}/>,size:e.is_dir?'文件夹':size(e.size_bytes),
          modified:e.modified_ms==null?'—':new Date(e.modified_ms).toLocaleDateString(),
          selectionDisabled:!enabled||!rows.some(row=>sameEntry(row,e))&&(!canSelect(side,e)||rows.length>=LIMIT),openDisabled:!enabled}))}
        selectedKeys={rows.map(entryKey)} getSelectionLabel={row=>'选择 '+row.name}
        onSelectionChange={keys=>{if(!enabled)return;const next=new Set(keys);const changed=p.entries.filter(e=>next.has(entryKey(e))!==rows.some(row=>sameEntry(row,e)));const entry=changed[0];if(changed.length===1&&entry)toggle(side,entry);}}
        onOpen={row=>{if(enabled&&row.entry.is_dir)void browse(side,join(p.dir,row.entry.name));}}
        columns={[{key:'size',label:'大小',width:'22%',align:'end',render:row=>row.size},{key:'modified',label:'修改时间',width:'25%',align:'end',render:row=>row.modified}]}/>}
      {directoryUnavailable&&<p role="status">当前连接暂不支持文件夹传输</p>}
      {loading[side]?(!p.hasPage&&<p role="status">正在读取…</p>):!p.hasPage?<p>{isLocal?<Button variant="ghost" size="sm" onClick={()=>void browse(side,'',undefined,'picker')} disabled={!enabled}>选择文件夹</Button>:read?<Button variant="ghost" size="sm" onClick={()=>void browse(side,'')} disabled={!enabled}>读取已授权目录</Button>:'本次会话未授权浏览'}</p>:!p.entries.length&&<p>没有可显示的文件</p>}
      {(p.partial||p.next||p.page>1)&&<Card.Footer divider padding="sm" className="db-pane-footer">{p.partial&&<span>仅显示部分目录项</span>}{p.page>1&&<Button variant="ghost" size="sm" disabled={!enabled} onClick={()=>void browse(side,p.dir)}>首页</Button>}{p.next&&<Button variant="ghost" size="sm" disabled={!enabled} onClick={()=>void browse(side,p.dir,p.next!)}>下一页</Button>}</Card.Footer>}
      </div>
    </Card.Root>;
  }
  return <section className="db-transfer" aria-label="双栏文件传输"><div className="db-file-panes">{pane('local')}{pane('remote')}</div>{notice&&(notice.reason?<TransferFeedback summary={notice.summary} reason={notice.reason}/>:<p role="status">{notice.summary}</p>)}</section>;
}
