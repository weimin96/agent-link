import {useCallback,useEffect,useMemo,useRef,useState} from 'react';
import type {SharedChangeBatch,SharedCliApi,TransferItem} from '../../lib/types';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import {useSharedRefresh} from '../shared/sharedEvents';

const RECOVERY_INTERVAL_MS=15000;
const activePhase=(row:TransferItem)=>['preparing','awaiting_approval','streaming','verifying'].includes(row.status);
type Reader=(recover?:boolean)=>Promise<TransferItem[]>;
type View={sessionId:string;rows:TransferItem[]};
const empty:TransferItem[]=[];
function sameRows(a:TransferItem[],b:TransferItem[]){
  if(a===b)return true;
  // Keep the entire real receipt, including explicit byte counters and
  // continuation/retry flags; do not independently infer progress.
  return a.length===b.length&&a.every((row,i)=>{
    const other=b[i];
    return other!==undefined&&(row===other||(Object.keys(row).length===Object.keys(other).length&&Object.entries(row).every(([key,value])=>other[key as keyof TransferItem]===value)));
  });
}

/** Direct desktop snapshots and shared-core invalidations already carry live
 * in-memory progress. SQLite recovery is a separate, infrequent operation,
 * with a fresh cross-process read on entry, foreground, and calibration. */
export function useTransferObservations({sessionId,enabled,read,snapshot,sharedApi,recoveryEnabled=true}:{sessionId:string;enabled:boolean;read?:Reader;snapshot?:TransferItem[];sharedApi?:SharedCliApi;recoveryEnabled?:boolean}){
  const [visible,setVisible]=useState(isWindowVisible);
  const active=enabled&&visible;
  const baseline=useMemo(()=>snapshot?.filter(row=>row.sessionId===sessionId),[snapshot,sessionId]);
  const [view,setView]=useState<View|null>(null);
  const previous=useRef<View|null>(null);
  const lastRead=useRef<View|null>(null);
  const snapshotRevision=useRef(0);
  const request=useRef<(mode:'force'|'event')=>void>(()=>{});
  const refresh=useCallback(()=>request.current('force'),[]);
  const observe=useCallback(async(batch?:SharedChangeBatch)=>request.current(batch?.reset||batch?.scopes.some(scope=>scope.kind==='local_pulls')?'force':'event'),[]);
  useEffect(()=>subscribeWindowActivity(activity=>{
    setVisible(activity!=='hidden');
    if(activity==='foreground')request.current('force');
  }),[]);
  useEffect(()=>{
    if(!active||!baseline)return;
    const prior=previous.current?.sessionId===sessionId?previous.current.rows:empty;
    if(!sameRows(prior,baseline)){
      previous.current={sessionId,rows:baseline};++snapshotRevision.current;
      setView({sessionId,rows:baseline});
      // A final observed phase can change the durable stop index; normal
      // streaming progress never causes a SQLite query.
      if(prior.some(row=>activePhase(row)&&baseline.some(next=>next.id===row.id&&!activePhase(next))))request.current('force');
    }
  },[active,baseline,sessionId]);
  useEffect(()=>{
    if(!active||!read)return;
    const reader=read;
    let alive=true,running=false,pending:0|1|2=0;
    let calibration:number|undefined;
    async function drain(){
      if(running||!alive||!isWindowVisible())return;
      running=true;
      try{
        while(alive&&pending&&isWindowVisible()){
          const kind=pending;pending=0;
          const recover=recoveryEnabled&&kind===2;
          if(recover){
            // Reconcile within 15 seconds of the last actual attempt, not
            // the shared event hub's independent timer phase. On error the
            // same interval is a bounded retry, never a progress-frame loop.
            window.clearTimeout(calibration);
            calibration=window.setTimeout(()=>enqueue('force'),RECOVERY_INTERVAL_MS);
          }
          const revision=snapshotRevision.current;
          try{
            const result=(await reader(recover)).filter(row=>row.sessionId===sessionId);
            if(!alive||!isWindowVisible())return;
            // A direct progress snapshot emitted while SQLite/IPC was in
            // flight is newer. It will include any committed reconciliation.
            if(snapshot!==undefined&&revision!==snapshotRevision.current)continue;
            if(sharedApi&&!recover&&recoveryEnabled&&lastRead.current?.sessionId===sessionId&&lastRead.current.rows.some(row=>activePhase(row)&&result.some(next=>next.id===row.id&&!activePhase(next))))pending=2;
            lastRead.current={sessionId,rows:result};
            setView(old=>old?.sessionId===sessionId&&sameRows(old.rows,result)?old:{sessionId,rows:result});
          }catch{
            // Leave the last real observation intact. Shared progress can
            // still be read without accessing an unavailable recovery DB.
            if(recover&&sharedApi&&alive&&isWindowVisible()){
              try{
                const result=(await reader(false)).filter(row=>row.sessionId===sessionId);
                if(alive&&isWindowVisible())setView(old=>old?.sessionId===sessionId&&sameRows(old.rows,result)?old:{sessionId,rows:result});
              }catch{/* retain last confirmed view */}
            }
          }
        }
      }finally{running=false;}
    }
    const enqueue=(mode:'force'|'event')=>{
      if(!alive||!isWindowVisible())return;
      if(mode==='force')pending=2;
      else if(!pending)pending=1;
      void drain();
    };
    request.current=enqueue;
    enqueue('force');
    return()=>{alive=false;request.current=()=>{};window.clearTimeout(calibration);};
    // The source, exact session, and visibility delimit a read lifetime;
    // replacing a live snapshot must never restart the recovery timer.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  },[active,read,sessionId,sharedApi,recoveryEnabled]);
  useSharedRefresh(sharedApi,observe,batch=>batch.scopes.some(scope=>scope.kind==='transfers'&&(scope.session_id===null||scope.session_id===sessionId)||scope.kind==='local_pulls'),2000,active);
  return {rows:view?.sessionId===sessionId?view.rows:baseline??empty,refresh};
}
