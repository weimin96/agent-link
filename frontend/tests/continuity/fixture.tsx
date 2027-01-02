// Test-only browser entry. Real product components, no native commands or remote resources.
import {useState} from 'react';
import {createRoot} from 'react-dom/client';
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
  failRead:false, remoteCursors:[] as (string|null)[],
};
Object.assign(window,{continuity:controls});
async function localRead(){
  if(controls.holdRead)await new Promise<void>(r=>{controls.releaseRead=r;});
  if(controls.failRead)throw Error('PermissionDenied');
  return {entries:Array.from({length:40},(_,i)=>({name:'local-'+i+'.txt',is_dir:false,size_bytes:32,modified_ms:0})),partial:false};
}
const local:LocalBrowser={
  defaultFolder:async()=>({id:'fixture',path:'/fixture'}),choose:async()=>null,list:localRead,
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
function Fixture(){
  const [rows,setRows]=useState(()=>new URLSearchParams(location.search).has('single')?initialRows.slice(0,1):initialRows);
  const {setPreference}=useTheme();
  // Keep the real nested scrollport arrangement without mounting native bridges.
  return new URLSearchParams(location.search).has('terminal')?
    <><button onClick={()=>setPreference('dark')}>测试深色</button><TerminalWorkspace bridge={bridge} sessionKey="fixture" disabled={false}/></>:
    <main id="scrollport" style={{height:'100dvh',overflow:'auto',padding:12}}>
      <DualPaneTransfer local={local} list={list} push={noTransfer} pull={noTransfer} read pushable busy={false} acquire={acquire} active/>
      <TransferList transfers={rows} control={async(action,id)=>{if(action==='delete')setRows(old=>old.filter(r=>r.id!==id));}}/>
    </main>;
}
createRoot(document.getElementById('root')!).render(<Fixture/>);
