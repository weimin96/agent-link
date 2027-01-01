import {useEffect,useMemo,useSyncExternalStore} from 'react';
import type {DesktopBridge,OnlineUpdateCheck,UpdateProgress} from '../../lib/bridge';
import {describeDesktopError,desktopMessage} from '../../lib/desktopFeedback';

type UpdateBridge=Pick<DesktopBridge,'checkUpdate'|'downloadUpdate'|'installUpdate'|'subscribeUpdateProgress'>;
type Phase='idle'|'checking'|'downloading'|'ready'|'installing';
type State={result:OnlineUpdateCheck|null;checkedAt:Date|null;phase:Phase;error:string;progress:UpdateProgress|null};
const HOUR=60*60*1000;
const errorText=(e:unknown)=>desktopMessage(describeDesktopError(e,'update'));

// One state machine per desktop bridge, shared by Settings and the global rail.
function createUpdateModel(bridge:UpdateBridge){
  let state:State={result:null,checkedAt:null,phase:'idle',error:'',progress:null};
  let lastAttempt:number|null=null, enabled=false;
  const listeners=new Set<()=>void>();
  const set=(patch:Partial<State>)=>{state={...state,...patch};listeners.forEach(fn=>fn());};
  const check=async(silent=false)=>{
    if(!enabled||!bridge.checkUpdate||state.phase!=='idle')return;
    lastAttempt=Date.now();
    set({phase:'checking',error:'',...(!silent&&{result:null})});
    try{
      const result=await bridge.checkUpdate();
      set({result,checkedAt:result.status==='not_configured'?null:new Date(),phase:result.downloaded?'ready':'idle',progress:null});
    }catch(e){set({phase:'idle',...(!silent&&{error:errorText(e)})});}
  };
  return {
    subscribe:(fn:()=>void)=>{listeners.add(fn);return ()=>{listeners.delete(fn);};},
    snapshot:()=>state,
    schedule:(allow:boolean)=>{
      enabled=allow;
      if(!allow||!bridge.checkUpdate)return;
      let timer=0,closed=false;
      const dueIn=()=>lastAttempt===null||Date.now()<lastAttempt?0:Math.max(0,HOUR-(Date.now()-lastAttempt));
      const tick=()=>{
        if(closed)return;
        window.clearTimeout(timer);
        if(dueIn()===0&&state.result?.status!=='not_configured')void check(true);
        timer=window.setTimeout(tick,dueIn()||HOUR);
      };
      const wake=()=>{if(document.visibilityState!=='hidden')tick();};
      // Defer one turn so StrictMode's effect probe does not make another request.
      timer=window.setTimeout(tick,dueIn());
      document.addEventListener('visibilitychange',wake);
      window.addEventListener('focus',wake);
      return ()=>{enabled=false;closed=true;window.clearTimeout(timer);document.removeEventListener('visibilitychange',wake);window.removeEventListener('focus',wake);};
    },
    check:()=>check(false),
    download:async()=>{
      const token=state.result?.token;
      if(!enabled||state.phase!=='idle'||!bridge.downloadUpdate||!token)return;
      set({phase:'downloading',error:'',progress:null});
      let stop:(()=>void)|undefined,accept=true;
      try{
        stop=await bridge.subscribeUpdateProgress?.(progress=>{
          if(accept&&(!progress.token||progress.token===token))set({progress});
        });
        if(!enabled)throw Error('离线模式下无法下载更新');
        await bridge.downloadUpdate(token);
        set({phase:'ready',progress:null});
      }catch(e){set({phase:'idle',error:errorText(e),progress:null});}
      finally{accept=false;stop?.();}
    },
    install:async()=>{
      if(!enabled||state.phase!=='ready'||!state.result?.token||!bridge.installUpdate)return;
      const token=state.result.token;
      set({phase:'installing',error:''});
      try{await bridge.installUpdate(token);} // Only the new process can prove restart success.
      catch(e){set({phase:'ready',error:errorText(e)});}
    },
  };
}
export function useOnlineUpdate(bridge:UpdateBridge,enabled:boolean){
  const model=useMemo(()=>createUpdateModel(bridge),[bridge]);
  const state=useSyncExternalStore(model.subscribe,model.snapshot,model.snapshot);
  useEffect(()=>model.schedule(enabled),[model,enabled]);
  const p=state.progress;
  const percent=state.phase==='ready'||state.phase==='installing'?100:
    p&&p.total&&p.total>0?Math.min(99,Math.max(0,Math.floor(100*p.received/p.total))):null;
  return {...state,percent,enabled,check:model.check,download:model.download,install:model.install};
}
export type OnlineUpdate=ReturnType<typeof useOnlineUpdate>;
