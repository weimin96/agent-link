import {useCallback,useEffect,useRef,useState} from 'react';
import type {TransferItem} from '../../lib/types';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';

const WINDOW_MS=2500;
const MIN_SAMPLE_MS=250;
type Sample={at:number;bytes:number};
type Observation={samples:Sample[];total:number|null;seenDelta:boolean;lastPositive?:number;frozen?:boolean};
type Observations=Map<string,Observation>;
type Rates=Map<string,number>;
const identity=(r:TransferItem)=>JSON.stringify([r.sessionId,r.id,r.transferRequestId??null,r.direction]);
const finishing=(r:TransferItem)=>r.status==='verifying'||r.status==='completed';
function continuous(row:TransferItem,prior:Observation,last:Sample){
  return row.transferredBytes>=last.bytes&&(prior.total===null||row.totalBytes===null||prior.total===row.totalBytes);
}

/** Use only the durable acknowledged byte count from the currently selected
 * transfer attempt. Repeated snapshots and inactive/expired attempts cannot
 * manufacture a rate. Monotonic time is supplied by the caller. */
export function observeTransferRates(previous:Observations,rows:TransferItem[],now:number):{observations:Observations;rates:Rates}{
  const observations:Observations=new Map(),rates:Rates=new Map();
  for(const row of rows){
    if((row.status!=='streaming'&&!finishing(row))||!Number.isSafeInteger(row.transferredBytes)||row.transferredBytes<0)continue;
    if(finishing(row)&&previous.size===0)continue;
    const key=identity(row);
    const prior=previous.get(key),last=prior?.samples.at(-1);
    if(finishing(row)){
      // Verification/commit latency is not transfer time. A later stalled
      // 0 B/s tick must not erase the last observed positive throughput.
      if(prior?.lastPositive!==undefined&&last&&now>=last.at&&continuous(row,prior,last)){
        rates.set(key,prior.lastPositive);
        observations.set(key,{samples:[{at:now,bytes:row.transferredBytes}],total:row.totalBytes,seenDelta:true,lastPositive:prior.lastPositive,frozen:true});
      }
      continue;
    }
    if(!prior||prior.frozen||!last||now<last.at||!continuous(row,prior,last)){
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
    let lastPositive=prior.lastPositive;
    if(seenDelta&&elapsed>=MIN_SAMPLE_MS){
      const bps=Math.round((row.transferredBytes-base.bytes)*1000/elapsed);
      rates.set(key,bps);
      if(bps>0)lastPositive=bps;
    }
    observations.set(key,{samples,total:row.totalBytes,seenDelta,lastPositive});
  }
  return {observations,rates};
}

export function formatTransferRate(rate:number|undefined){
  if(rate===undefined)return '—';
  if(rate>=1024*1024)return (rate/(1024*1024)).toFixed(1)+' MB/s';
  if(rate>=1024)return (rate/1024).toFixed(1)+' KB/s';
  return Math.round(rate)+' B/s';
}

// Window-scoped history, not a transfer journal. Store only bounded confirmed
// receipts, never file paths, live timers, or bytes from unfinished attempts.
type CompletedRate=[bytes:number,total:number|null,bps:number];
const historyKey='agentlink:completed-transfer-rates:v1';
const historyLimit=100;
function readCompletedRates(){
  const history=new Map<string,CompletedRate>();
  try{
    const entries:unknown=JSON.parse(window.sessionStorage.getItem(historyKey)??'[]');
    if(Array.isArray(entries))for(const entry of entries.slice(-historyLimit)){
      if(!Array.isArray(entry)||typeof entry[0]!=='string'||!Array.isArray(entry[1]))continue;
      const [bytes,total,bps]=entry[1];
      if(Number.isSafeInteger(bytes)&&bytes>=0&&(total===null||Number.isSafeInteger(total)&&total>=0)&&Number.isFinite(bps)&&bps>0)history.set(entry[0],[bytes,total,bps]);
    }
  }catch{/* Storage can be unavailable: keep working in window memory. */}
  return history;
}

export function useTransferRates(rows:TransferItem[]){
  const observations=useRef<Observations>(new Map());
  const [history]=useState(readCompletedRates);
  const latest=useRef(rows);latest.current=rows;
  const [rates,setRates]=useState<Rates>(new Map());
  const [visible,setVisible]=useState(isWindowVisible);
  const measure=useCallback(()=>{
    if(!isWindowVisible())return;
    const next=observeTransferRates(observations.current,latest.current,performance.now());
    observations.current=next.observations;
    let changed=false;
    if(history.size||next.rates.size)for(const row of latest.current){
      const key=identity(row),old=history.get(key);
      if(row.status!=='completed'){
        if(old){history.delete(key);changed=true;}
        continue;
      }
      const bps=next.rates.get(key);
      if(bps!==undefined){
        if(old&&old[0]===row.transferredBytes&&old[1]===row.totalBytes&&old[2]===bps)continue;
        history.set(key,[row.transferredBytes,row.totalBytes,bps]);changed=true;
        if(history.size>historyLimit)history.delete(history.keys().next().value!);
      }else if(old&&(old[0]!==row.transferredBytes||old[1]!==row.totalBytes)){
        history.delete(key);changed=true;
      }
    }
    if(changed)try{window.sessionStorage.setItem(historyKey,JSON.stringify([...history]));}catch{/* Retain the measured value in memory. */}
    setRates(prior=>prior.size===next.rates.size&&[...prior].every(([key,rate])=>next.rates.get(key)===rate)?prior:next.rates);
  },[history]);
  useEffect(()=>subscribeWindowActivity(activity=>{
    if(activity==='hidden'){
      // Do not include hidden time/bytes in a rate printed after resumption.
      for(const [key,prior] of observations.current)if(!prior.frozen)observations.current.delete(key);
      setRates(new Map());setVisible(false);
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
    // Native callbacks see even tiny transfers completed between UI snapshots.
    if(finishing(row)&&typeof row.measuredBytesPerSecond==='number'&&Number.isSafeInteger(row.measuredBytesPerSecond)&&row.measuredBytesPerSecond>0)return row.measuredBytesPerSecond;
    const key=identity(row),prior=observations.current.get(key);
    const last=prior?.samples.at(-1);
    if((row.status==='streaming'||finishing(row))&&prior&&last&&continuous(row,prior,last)){
      if(finishing(row))return prior.lastPositive;
      if(!prior.frozen)return rates.get(key);
    }
    const stored=row.status==='completed'?history.get(key):undefined;
    return stored&&stored[0]===row.transferredBytes&&stored[1]===row.totalBytes?stored[2]:undefined;
  };
}
