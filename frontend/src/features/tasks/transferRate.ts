import {useCallback,useEffect,useRef,useState} from 'react';
import type {TransferItem} from '../../lib/types';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';

const WINDOW_MS=2500;
const MIN_SAMPLE_MS=250;
type Sample={at:number;bytes:number};
type Observation={samples:Sample[];total:number|null;seenDelta:boolean};
type Observations=Map<string,Observation>;
type Rates=Map<string,number>;
const identity=(r:TransferItem)=>JSON.stringify([r.sessionId,r.id,r.transferRequestId??null]);

/** Use only the durable acknowledged byte count from the currently selected
 * transfer attempt. Repeated snapshots and inactive/expired attempts cannot
 * manufacture a rate. Monotonic time is supplied by the caller. */
export function observeTransferRates(previous:Observations,rows:TransferItem[],now:number):{observations:Observations;rates:Rates}{
  const observations:Observations=new Map(),rates:Rates=new Map();
  for(const row of rows){
    if(row.status!=='streaming'||!Number.isSafeInteger(row.transferredBytes)||row.transferredBytes<0)continue;
    const key=identity(row);
    const prior=previous.get(key),last=prior?.samples.at(-1);
    if(!prior||!last||now<last.at||row.transferredBytes<last.bytes||(prior.total!==null&&row.totalBytes!==null&&prior.total!==row.totalBytes)){
      observations.set(key,{samples:[{at:now,bytes:row.transferredBytes}],total:row.totalBytes,seenDelta:false});
      continue;
    }
    // Keep a sample on or immediately before the window boundary, including
    // unchanged progress so a stalled transfer naturally decays to zero.
    const samples=prior.samples.slice();
    while(samples.length>1&&(samples[1]?.at??now)<=now-WINDOW_MS)samples.shift();
    const seenDelta=prior.seenDelta||row.transferredBytes>last.bytes;
    if(now===last.at)samples[samples.length-1]={at:now,bytes:row.transferredBytes};
    else samples.push({at:now,bytes:row.transferredBytes});
    // Frequent render bursts should not retain an unbounded sample history.
    if(samples.length>32)samples.splice(1,samples.length-32);
    const base=samples[0]??{at:now,bytes:row.transferredBytes},elapsed=now-base.at;
    if(seenDelta&&elapsed>=MIN_SAMPLE_MS)rates.set(key,Math.max(0,Math.round((row.transferredBytes-base.bytes)*1000/elapsed)));
    observations.set(key,{samples,total:row.totalBytes,seenDelta});
  }
  return {observations,rates};
}

export function formatTransferRate(rate:number|undefined){
  if(rate===undefined)return '—';
  if(rate>=1024*1024)return (rate/(1024*1024)).toFixed(1)+' MB/s';
  if(rate>=1024)return (rate/1024).toFixed(1)+' KB/s';
  return Math.round(rate)+' B/s';
}

export function useTransferRates(rows:TransferItem[]){
  const observations=useRef<Observations>(new Map());
  const latest=useRef(rows);latest.current=rows;
  const [rates,setRates]=useState<Rates>(new Map());
  const [visible,setVisible]=useState(isWindowVisible);
  const measure=useCallback(()=>{
    if(!isWindowVisible())return;
    const next=observeTransferRates(observations.current,latest.current,performance.now());
    observations.current=next.observations;
    setRates(prior=>prior.size===next.rates.size&&[...prior].every(([key,rate])=>next.rates.get(key)===rate)?prior:next.rates);
  },[]);
  useEffect(()=>subscribeWindowActivity(activity=>{
    if(activity==='hidden'){
      // Do not include hidden time/bytes in a rate printed after resumption.
      observations.current=new Map();setRates(new Map());setVisible(false);
    }else{
      setVisible(true);if(activity==='foreground')measure();
    }
  }),[measure]);
  useEffect(()=>{if(visible)measure();},[rows,measure,visible]);
  // A stalled transfer must decay even if its bridge stops producing snapshots.
  const active=rows.some(row=>row.status==='streaming');
  useEffect(()=>{
    if(!active||!visible)return;
    const timer=window.setInterval(measure,500);
    return()=>window.clearInterval(timer);
  },[active,measure,visible]);
  return (row:TransferItem)=>{
    const key=identity(row),prior=observations.current.get(key);
    return row.status==='streaming'&&prior&&(prior.samples.at(-1)?.bytes??0)<=row.transferredBytes&&(prior.total===null||row.totalBytes===null||prior.total===row.totalBytes)?rates.get(key):undefined;
  };
}
