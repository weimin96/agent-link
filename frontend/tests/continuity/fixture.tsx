// Test-only browser entry. Real product components, no native commands or remote resources.
import {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {RemoteWorkspace} from '../../src/features/remote/RemoteWorkspace';
import type {RemoteWorkspaceBridge} from '../../src/lib/bridge';
import {DualPaneTransfer} from '../../src/features/remote/DualPaneTransfer';
import {TransferList} from '../../src/features/tasks/TransferList';
import {TerminalWorkspace} from '../../src/features/remote/TerminalWorkspace';
import {useTheme} from '../../src/lib/theme';
import type {LocalBrowser} from '../../src/lib/localBrowser';
import type {TerminalRequest,TerminalResponse,TransferItem} from '../../src/lib/types';
import '../../src/index.css';

const controls={
  releaseRead:undefined as undefined|(()=>void),holdRead:false,
  releaseResize:undefined as undefined|(()=>void),holdResize:false,opens:0,
  localCount:40,desktopReady:!new URLSearchParams(location.search).has('missingDesktop'),
  failRead:false, remoteCursors:[] as (string|null)[],
};
Object.assign(window,{continuity:controls});
async function localRead(){
  if(controls.holdRead)await new Promise<void>(r=>{controls.releaseRead=r;});
  if(controls.failRead)throw Error('PermissionDenied');
  return {entries:Array.from({length:controls.localCount},(_,i)=>({name:'local-'+i+'.txt',is_dir:false,size_bytes:32,modified_ms:0})),partial:false};
}
const local:LocalBrowser={
  defaultFolder:async()=>controls.desktopReady?{id:'fixture',path:'/fixture'}:null,choose:async()=>null,list:localRead,
  resolve:async()=>{throw Error('No transfers in this test');},close:async()=>{},
};
const list=async(_dir:string,cursor?:string)=>{
  controls.remoteCursors.push(cursor??null);
  return {entries:[{relative_path:cursor?'next.txt':'first.txt',is_dir:false,size_bytes:20}],has_more:!cursor,next_cursor:cursor?null:'page2',partial:false};
};
const noTransfer=async()=>{throw Error('No transfers in this test');};
const acquire=()=>null;
const initialRows:TransferItem[]=Array.from({length:18},(_,i)=>({
  id:'id-'+i,sessionId:'fixture',direction:'push',targetPath:'file-'+i,status:'completed',
  ownerControlled:true,totalBytes:24,transferredBytes:24,error:null,
}));
initialRows.push({...initialRows[0]!,id:'unconfirmed',targetPath:'uncertain.bin',status:'unknown',error:'NetworkFailure'});
const bridge={remoteTerminal:async(r:TerminalRequest):Promise<TerminalResponse>=>{
  const id=r.body.terminal_id;
  if(r.operation==='open'){controls.opens++;return {terminal_id:id,state:'running',cols:r.body.cols,rows:r.body.rows,idle_lease_seconds:12};}
  if(r.operation==='resize'){
    if(controls.holdResize)await new Promise<void>(resolve=>{controls.releaseResize=resolve;});
    return {terminal_id:id,cols:r.body.cols,rows:r.body.rows};
  }
  if(r.operation==='close')return {terminal_id:id,state:'closed',exit_code:0};
  if(r.operation==='input')return {terminal_id:id,accepted_bytes:atob(r.body.data_b64).length};
  return {terminal_id:id,state:'running',start_offset:0,next_offset:0,produced_offset:0,gap:false,data_b64:'',exit_code:null};
}};
// Metadata and commit receipts are synthetic. Browser interactions use the real
// workspace, queue controls, dual-pane lists and folder navigation.
function receivingLists(){
  const disk={local:new Set(['send.txt','more.txt']),remote:new Set(['take.txt'])};
  const sha='a'.repeat(64),loc='/selected/';
  const commit=(side:'local'|'remote',name:string)=>{
    disk[side].add(name);
    return {transfer_id:'receipt-'+name,size_bytes:10,sha256:sha,...(side==='local'?{to:loc+name}:{relative_path:name})};
  };
  const bridge={
    localBrowser:{defaultFolder:async()=>({id:'selected',path:'/selected'}),choose:async()=>null,close:async()=>{},resolve:async(_id:string,name:string)=>loc+name,
      list:async()=>({entries:[...disk.local].map(name=>({name,is_dir:false,size_bytes:10,modified_ms:null})),partial:false})},
    remoteListFiles:async()=>({entries:[...disk.remote].map(relative_path=>({relative_path,is_dir:false,size_bytes:10})),partial:false,next_cursor:null,has_more:false}),
    remotePushAuto:async(_src:string,name:string)=>commit('remote',name),
    remotePullAuto:async(name:string)=>commit('local',name),
    remoteTransferControl:async()=>commit('remote','retried.txt'),
  } as unknown as RemoteWorkspaceBridge;
  return <RemoteWorkspace bridge={bridge} section="transfers" onTask={()=>{}} onTransferRefresh={()=>{}}
    session={{sessionId:'fixture',peerDeviceId:'peer',peerAlias:'peer',state:'active',expiresAt:'',capabilities:['file_read','file_write']}}
    transfers={[{id:'retry',sessionId:'fixture',direction:'push',targetPath:'retried.txt',status:'failed',ownerControlled:true,transferredBytes:0,totalBytes:10,error:null}]}/>;
}
function Fixture(){
  const [rows,setRows]=useState(()=>new URLSearchParams(location.search).has('single')?initialRows.slice(0,1):initialRows);
  const {setPreference}=useTheme();
  if(new URLSearchParams(location.search).has('receipts'))return receivingLists();
  // Keep the real nested scrollport arrangement without mounting native bridges.
  return new URLSearchParams(location.search).has('terminal')?
    <><button onClick={()=>setPreference('dark')}>测试深色</button><TerminalWorkspace bridge={bridge} sessionKey="fixture" disabled={false}/></>:
    <main id="scrollport" style={{height:'100dvh',overflow:'auto',padding:12}}>
      <DualPaneTransfer local={local} list={list} push={noTransfer} pull={noTransfer} read pushable busy={false} acquire={acquire} active/>
      <TransferList transfers={rows} control={async(action,id)=>{if(action==='delete')setRows(old=>old.filter(r=>r.id!==id));}}/>
    </main>;
}
createRoot(document.getElementById('root')!).render(<Fixture/>);
