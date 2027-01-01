import {AppTooltip} from '../../components/AppTooltip';
import {Button,IconButton} from '../../components/ui';
import {Checkbox,Card} from '@weimin96/wiui';
import {useEffect,useRef,useState} from 'react';
import {ArrowLeft,ArrowRight,ArrowUp,FolderOpen,RefreshCw,Monitor,HardDriveDownload} from 'lucide-react';
import type {LocalBrowser,FolderGrant,LocalEntry} from '../../lib/localBrowser';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import {displayPath} from '../../lib/displayPath';
import {TransferFileIcon} from './TransferFileIcon';
import './transfer-panes.css';

type Side='local'|'remote';
type Pane={dir:string;entries:LocalEntry[];hasPage:boolean;partial:boolean;next:string|null;page:number};
const blank:Pane={dir:'',entries:[],hasPage:false,partial:false,next:null,page:1};
const LIMIT=32;
const join=(p:string,n:string)=>p?p+'/'+n:n;
const up=(p:string)=>p.split('/').slice(0,-1).join('/');
function validName(n:string){return n.length>0&&n.length<=255&&!n.startsWith('.')&&!/[. ]$/.test(n)&&!/[<>:"/\\|?*\u202a-\u202e\u2066-\u2069]/u.test(n)&&![...n].some(c=>c.charCodeAt(0)<32||c.charCodeAt(0)===127)&&!/^(CON|PRN|NUL|AUX|CONIN\$|CONOUT\$|CLOCK\$|(?:COM|LPT)[0-9¹²³])(?:\.|$)/i.test(n);}
const size=(bytes:number)=>bytes<1024?`${bytes} B`:bytes<1024*1024?`${(bytes/1024).toFixed(1)} KB`:`${(bytes/(1024*1024)).toFixed(1)} MB`;
type Props={local:LocalBrowser;list:RemoteWorkspaceBridge['remoteListFiles'];push:NonNullable<RemoteWorkspaceBridge['remotePushAuto']>;pull:NonNullable<RemoteWorkspaceBridge['remotePullAuto']>;read:boolean;pullable?:boolean;pushable:boolean;busy:boolean;acquire:()=>null|(()=>void);active?:boolean};
export function DualPaneTransfer({local,list,push,pull,read,pullable=read,pushable,busy,acquire,active=false}:Props){
  const [grant,setGrant]=useState<FolderGrant|null>(null);
  const [panes,setPanes]=useState<Record<Side,Pane>>({local:blank,remote:blank});
  const [selected,setSelected]=useState<Record<Side,string[]>>({local:[],remote:[]});
  const [loading,setLoading]=useState<Record<Side,boolean>>({local:false,remote:false});
  const [sendingSide,setSendingSide]=useState<Side|null>(null),[notice,setNotice]=useState('');
  const sending=sendingSide!==null;
  const [errors,setErrors]=useState<Record<Side,string>>({local:'',remote:''});
  const alive=useRef(false),grantRef=useRef<FolderGrant|null>(null),pending=useRef(false);
  const generations=useRef({local:0,remote:0}),loadingRef=useRef({local:false,remote:false});
  const autoLocal=useRef(false),autoRemote=useRef(false);
  const auth=useRef({read,pullable,pushable});
  useEffect(()=>{
    auth.current={read,pullable,pushable};
    if(!read){generations.current.remote++;loadingRef.current.remote=false;autoRemote.current=false;setPanes(v=>({...v,remote:blank}));setSelected(v=>({...v,remote:[]}));setLoading(v=>({...v,remote:false}));setErrors(v=>({...v,remote:''}));}
  },[read,pullable,pushable]);
  useEffect(()=>{
    alive.current=true;autoLocal.current=false;autoRemote.current=false;
    setGrant(null);setPanes({local:blank,remote:blank});setSelected({local:[],remote:[]});setLoading({local:false,remote:false});setErrors({local:'',remote:''});
    const gens=generations.current,loads=loadingRef.current;
    return ()=>{alive.current=false;gens.local++;gens.remote++;loads.local=false;loads.remote=false;const g=grantRef.current;grantRef.current=null;if(g)void local.close(g.id).catch(()=>{});};
  },[local]);
  function reset(side:Side){setSelected(old=>({...old,[side]:[]}));}
  async function browse(side:Side,dir:string,next?:string,choose:false|'default'|'picker'=false){
    if(pending.current||busy||loadingRef.current[side]||side==='remote'&&!read)return;
    const gen=++generations.current[side];const current=()=>alive.current&&gen===generations.current[side];const previous=panes[side];let changingRoot=false;
    loadingRef.current[side]=true;setLoading(v=>({...v,[side]:true}));setErrors(v=>({...v,[side]:''}));
    try{
      let page:Pane;
      if(side==='local'){
        let g=grantRef.current;
        if(choose){
          g=choose==='default'?await local.defaultFolder?.()??null:await local.choose();
          if(!g){if(current()&&choose==='default')setErrors(v=>({...v,local:'本机桌面不可用，请选择文件夹'}));return;}
          if(!current()){await local.close(g.id);return;}
          changingRoot=true;const old=grantRef.current;grantRef.current=g;setGrant(g);reset(side);
          if(old&&old.id!==g.id)void local.close(old.id).catch(()=>{});
        }
        if(!g)return;
        const data=await local.list(g.id,dir);
        page={dir,entries:data.entries.filter(e=>validName(e.name)),next:null,partial:data.partial,hasPage:true,page:1};
      }else{
        const data=await list(dir||'.',next);
        // Validate that each untrusted returned name is an immediate child of the requested directory.
        const entries:LocalEntry[]=data.entries.flatMap(e=>{
          const parts=e.relative_path.replaceAll('\\','/').split('/');const name=parts.pop()??'';
          if(parts.join('/')!==dir||!validName(name)||!Number.isSafeInteger(e.size_bytes)||e.size_bytes<0)return [];
          return [{name,is_dir:e.is_dir,size_bytes:e.size_bytes,modified_ms:null}];
        });
        page={dir,entries,next:data.next_cursor,partial:data.partial,hasPage:true,page:next?previous.page+1:1};
      }
      if(current()){reset(side);setPanes(v=>({...v,[side]:page}));}
    }catch(e){if(current()){if(changingRoot){setPanes(v=>({...v,local:blank}));if(choose==='default'){const failed=grantRef.current;grantRef.current=null;setGrant(null);if(failed)void local.close(failed.id).catch(()=>{});}}setErrors(v=>({...v,[side]:choose==='default'?'本机桌面不可用，请选择文件夹':String(e)}));}}
    finally{if(current()){loadingRef.current[side]=false;setLoading(v=>({...v,[side]:false}));}}
  }
  const latestBrowse=useRef(browse);latestBrowse.current=browse;
  useEffect(()=>{
    if(!active||busy||pending.current)return;
    if(!autoLocal.current){autoLocal.current=true;if(!grantRef.current)void latestBrowse.current('local','',undefined,'default');}
    if(read&&!autoRemote.current){autoRemote.current=true;void latestBrowse.current('remote','');}
  },[active,busy,read,local]);
  const blocked=busy||sending||loading.local||loading.remote;
  async function transfer(side:Side){
    const g=grantRef.current;const items=selected[side].slice();const upload=side==='local';
    if(blocked||pending.current||!g||!items.length||items.length>LIMIT||!(upload?pushable:pullable))return;
    const release=acquire();if(!release)return;
    pending.current=true;setSendingSide(side);setNotice('');
    let confirmed=0,paused=0,cancelled=0;
    try{
      for(const name of items){
        const admitted=()=>alive.current&&grantRef.current?.id===g.id&&(upload?auth.current.pushable:auth.current.pullable);
        if(!admitted())break;
        const absolute=await local.resolve(g.id,join(panes.local.dir,name),!upload);
        if(!admitted())break;
        const target=join(panes.remote.dir,name);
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
          if(alive.current)setSelected(v=>({...v,[side]:v[side].filter(n=>n!==name)}));
          continue;
        }
        if(data&&typeof data.transfer_id==='string'&&data.transfer_id&&data.suspended===true&&typeof data.confirmed_offset==='number'&&Number.isSafeInteger(data.confirmed_offset)&&data.confirmed_offset>=0&&typeof data.size_bytes==='number'&&Number.isSafeInteger(data.size_bytes)&&data.size_bytes>=data.confirmed_offset){
          if(alive.current)setNotice(`已确认 ${confirmed} / ${items.length}；已保留断点，选择相同文件和目录可重试`);
          return;
        }
        const returnedPath=upload?data?.relative_path:data?.to;
        const exact=typeof returnedPath==='string'&&(upload?returnedPath.replaceAll('\\','/')===target:displayPath(returnedPath)===displayPath(absolute));
        if(!data||!exact||data.dry_run===true||data.suspended===true||typeof data.transfer_id!=='string'||!data.transfer_id||typeof data.size_bytes!=='number'||!Number.isSafeInteger(data.size_bytes)||data.size_bytes<0||typeof data.sha256!=='string'||!/^[a-f0-9]{64}$/i.test(data.sha256))throw Error('传输结果待核实，请检查文件，不要盲目重试');
        confirmed++;
        if(alive.current)setSelected(v=>({...v,[side]:v[side].filter(n=>n!==name)}));
      }
      if(alive.current)setNotice(`已确认 ${confirmed} / ${items.length} 个文件${paused?' · 已暂停 '+paused:''}${cancelled?' · 已取消 '+cancelled:''}`);
    }catch(e){if(alive.current)setNotice(`已确认 ${confirmed} / ${items.length}；已停止后续传输：${String(e)}`);}
    finally{pending.current=false;if(alive.current)setSendingSide(null);release();}
  }
  function toggle(side:Side,name:string){setSelected(s=>{const a=s[side];return {...s,[side]:a.includes(name)?a.filter(n=>n!==name):a.length<LIMIT?[...a,name]:a};});}
  function pane(side:Side){
    const p=panes[side],isLocal=side==='local',caption=isLocal?'本机':'远端',rows=selected[side];
    const label=isLocal?(grant?displayPath(grant.path).replace(/[\\/]$/,'')+(p.dir?'/'+p.dir:''):'未选择目录'):join('授权工作目录',p.dir).replace(/\/$/,'');
    const enabled=!busy&&!sending&&!loading[side]&&(isLocal||read);
    return <Card.Root role="region" className="db-file-pane" padding="none" gap="none" aria-label={caption+'目录'}>
      <Card.Header className="db-pane-heading">
        <span className="db-pane-icon" aria-hidden="true">{isLocal?<Monitor size={20}/>:<HardDriveDownload size={20}/>}</span>
        <div className="db-pane-identity"><strong>{isLocal?'本地':'远程'}</strong><AppTooltip content={label}><span className="db-pane-path" dir="auto">{label}</span></AppTooltip></div>
        <div className="db-pane-actions">
          <div className="db-file-nav">
            {isLocal&&<IconButton size="xs" type="button" disabled={!enabled} aria-label="选择本机目录" tooltip="选择本机目录" onClick={()=>void browse(side,'',undefined,'picker')}><FolderOpen size={16}/></IconButton>}
            <IconButton size="xs" type="button" disabled={!enabled||!p.dir} aria-label={'返回'+caption+'上一级'} tooltip="上一级" onClick={()=>void browse(side,up(p.dir))}><ArrowUp size={16}/></IconButton>
            <IconButton size="xs" type="button" disabled={!enabled||(isLocal&&!grant)} loading={loading[side]} feedback="rotate" aria-label={p.hasPage?'刷新'+caption+'目录':isLocal?'读取本机目录':'浏览远端目录'} tooltip="读取目录" onClick={()=>void browse(side,p.dir)}><RefreshCw size={15} aria-hidden="true" data-wii-feedback-icon=""/></IconButton>
          </div>
          {isLocal?<Button size="sm" variant="primary" className="db-pane-transfer" loading={sendingSide==='local'} aria-label="发送到远端" disabled={blocked||!pushable||!grant||!selected.local.length} onClick={()=>void transfer('local')}><ArrowRight size={15}/>推送到远程</Button>:<Button size="sm" variant="primary" className="db-pane-transfer" tone="neutral" loading={sendingSide==='remote'} aria-label="下载到本机" disabled={blocked||!pullable||!grant||!selected.remote.length} onClick={()=>void transfer('remote')}><ArrowLeft size={15}/>拉取到本机</Button>}
        </div>
      </Card.Header>
      <div className="db-file-scroll"><ul className="db-file-list" aria-label={caption+' 文件列表'}>
        {p.entries.map(e=><li key={e.name} className="db-file-row">
          <div className="db-file-name">{e.is_dir?<div className="db-directory-name"><span className="db-file-checkbox-slot" aria-hidden="true"/><Button variant="ghost" size="xs" align="start" fullWidth className="db-open-folder" tooltip={e.name} disabled={!enabled} onClick={()=>void browse(side,join(p.dir,e.name))}><span className="db-file-entry-label"><TransferFileIcon name={e.name} isDirectory/><bdi>{e.name}</bdi></span></Button></div>:<Checkbox size="sm" block className="db-file-select" aria-label={'选择 '+e.name} checked={rows.includes(e.name)} disabled={!enabled||!(isLocal?pushable:pullable)||rows.length>=LIMIT&&!rows.includes(e.name)} onChange={()=>toggle(side,e.name)} label={<span className="db-file-entry-label"><TransferFileIcon name={e.name}/><bdi>{e.name}</bdi></span>}/>}</div>
          <span className="db-file-size">{e.is_dir?'文件夹':size(e.size_bytes)}</span>
          <span className="db-file-modified">{e.modified_ms==null?'—':new Date(e.modified_ms).toLocaleDateString()}</span>
        </li>)}
      </ul></div>
      {errors[side]&&<p role="status">{errors[side]}</p>}
      {loading[side]?<p>正在读取…</p>:!p.hasPage?<p>{isLocal?<Button variant="ghost" size="sm" onClick={()=>void browse(side,'',undefined,'picker')} disabled={!enabled}>选择文件夹</Button>:read?<Button variant="ghost" size="sm" onClick={()=>void browse(side,'')} disabled={!enabled}>读取已授权目录</Button>:'本次会话未授权浏览'}</p>:!p.entries.length&&<p>没有可显示的文件</p>}
      {(p.partial||p.next||p.page>1)&&<footer>{p.partial&&<span>仅显示部分目录项</span>}{p.page>1&&<Button variant="ghost" size="sm" disabled={!enabled} onClick={()=>void browse(side,p.dir)}>首页</Button>}{p.next&&<Button variant="ghost" size="sm" disabled={!enabled} onClick={()=>void browse(side,p.dir,p.next!)}>下一页</Button>}</footer>}
    </Card.Root>;
  }
  return <section className="db-transfer" aria-label="双栏文件传输"><div className="db-file-panes">{pane('local')}{pane('remote')}</div>{notice&&<p role="status">{notice}</p>}</section>;
}
