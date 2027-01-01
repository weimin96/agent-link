import {useSyncExternalStore} from 'react';
import {Select} from './ui';

// Stable user preference key across desktop upgrades.
const KEY='devbridge.reading-size';
const SIZES=[12,13,14,16,18,20] as const;
function parse(raw:unknown){
  return SIZES.find(size=>String(size)===raw)??13;
}
let volatileSize=13;
let volatileOnly=false;
function snapshot(){
  try{return volatileOnly?volatileSize:parse(localStorage.getItem(KEY));}
  catch{return volatileSize;}
}
function subscribe(notify:()=>void){
  const onStorage=(event:StorageEvent)=>{
    if(event.key===KEY||event.key===null){volatileOnly=false;notify();}
  };
  window.addEventListener('storage',onStorage);
  window.addEventListener(KEY,notify);
  return ()=>{window.removeEventListener('storage',onStorage);window.removeEventListener(KEY,notify);};
}
export function useReadingSize(){return useSyncExternalStore(subscribe,snapshot,()=>13);}
export function ReadingSize({size}:{size:number}){
  return <label className="reading-size-field inline-flex items-center gap-1 text-[13px]">
    字号<Select aria-label="阅读字号" className="!min-h-0 !h-8 !w-auto !py-0" value={size} onChange={e=>{
      volatileSize=parse(e.target.value);
      try{localStorage.setItem(KEY,String(volatileSize));volatileOnly=false;}catch{volatileOnly=true;}
      window.dispatchEvent(new Event(KEY));
    }}>{SIZES.map(value=><option key={value} value={value}>{value}</option>)}</Select>
  </label>;
}
