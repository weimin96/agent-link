import {createContext,useContext,useLayoutEffect,useMemo} from 'react';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import {describeDesktopError,desktopMessage} from '../../lib/desktopFeedback';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import type {NetworkRequest,NetworkStatus} from '../../lib/types';

export function networkKey(sessionId:string,deviceId:string){return JSON.stringify([sessionId,deviceId]);}
export interface Credential {id:string;user:string;password:string}
export function networkError(error:unknown){
  const d=describeDesktopError(error,'workspace');
  const raw=typeof error==='string'?error:error instanceof Error?error.message:'';
  if(raw.includes('本地端口不可用'))return '本地端口不可用，留空自动分配或更换端口。';
  if(d.code==='CAPABILITY_UNAVAILABLE')return '网络转发不可用，请检查两端版本、中继及本次授权。';
  if(d.code==='PERMISSION_DENIED')return '转发未获授权，请核对服务地址。';
  return d.code?desktopMessage(d):'未确认转发结果，请刷新。';
}
const maxGrants=8;
interface Snapshot {
  rows:NetworkStatus[]; confirmed:boolean; creating:boolean; refreshing:boolean; stopping:ReadonlySet<string>; error:string; listError:string;
}
const empty=():Snapshot=>({rows:[],confirmed:false,creating:false,refreshing:false,stopping:new Set(),error:'',listError:''});

// Owned by the selected authenticated session, not by a mounted tab. No secret is
// in a snapshot, persisted, returned by list, or copied to the system clipboard.
export class NetworkSession {
  constructor(readonly key:string|null,readonly paused=false){}
  private value=empty();
  private secrets=new Map<string,Credential>();
  private subscribers=new Set<()=>void>();
  private generation=0;
  private revision=0;
  private bridge?:RemoteWorkspaceBridge;
  private timer?:number;
  private read?:symbol;
  private observing=false;
  private live=false;
  snapshot=()=>this.value;
  subscribe=(listener:()=>void)=>{this.subscribers.add(listener);return ()=>{this.subscribers.delete(listener);};};
  private update(patch:Partial<Snapshot>){
    this.value={...this.value,...patch};
    for(const listener of this.subscribers)listener();
  }
  activate=()=>{
    this.live=this.key!==null;
    const unsubscribe=subscribeWindowActivity(activity=>{
      if(!this.live)return;
      if(activity==='hidden'){this.manageTimer();}
      else if(activity==='foreground'){
        this.manageTimer();
        if(this.observing){
          // Reconcile the old list before showing actionable status again.
          ++this.revision;this.update({confirmed:false});void this.refresh();
        }
      }
    });
    return ()=>{
      unsubscribe();
      this.live=false;++this.generation;++this.revision;this.secrets.clear();
      this.observing=false;this.read=undefined;this.bridge=undefined;
      this.manageTimer();this.update(empty());
    };
  };
  private manageTimer(){
    const needed=this.live&&!!this.bridge?.remoteNetworkList&&((this.observing&&isWindowVisible())||this.secrets.size>0);
    if(needed&&this.timer===undefined)this.timer=window.setInterval(()=>void this.refresh(),4000);
    if(!needed&&this.timer!==undefined){window.clearInterval(this.timer);this.timer=undefined;}
  }
  observe(bridge:RemoteWorkspaceBridge){
    if(!this.live)return;
    this.bridge=bridge;this.observing=true;
    // Don't disclose previous secrets/offer active actions on an unverified, reopened view.
    ++this.revision;this.update({confirmed:false});
    this.manageTimer();if(isWindowVisible()||this.secrets.size>0)void this.refresh();
    return ()=>{
      this.observing=false;this.update({confirmed:false});this.manageTimer();
    };
  }
  refresh=async()=>{
    const bridge=this.bridge;
    if(!this.live||this.read||!bridge?.remoteNetworkList)return;
    const read=Symbol(),revision=this.revision;this.read=read;this.update({refreshing:true});
    try{
      const rows=await bridge.remoteNetworkList();
      if(this.read!==read||this.revision!==revision)return;
      const active=new Set(rows.filter(r=>r.state==='active').map(r=>r.id));
      for(const id of this.secrets.keys())if(!active.has(id))this.secrets.delete(id);
      this.update({rows,confirmed:this.observing,listError:''});this.manageTimer();
    }catch{
      if(this.read===read&&this.revision===revision)this.update({confirmed:false,listError:'状态获取失败。'});
    }finally{
      if(this.read===read){
        this.read=undefined;this.update({refreshing:false});
        // A receipt or re-attachment invalidated this list; collapse all of them into one read.
        if(this.live&&this.revision!==revision)void this.refresh();
      }
    }
  };
  get credentialsFull(){return this.secrets.size>=maxGrants;}
  hasCredential(id:string){return this.value.confirmed&&this.secrets.has(id);}
  take(id:string){
    if(!this.live||!this.observing||!this.hasCredential(id)||this.value.stopping.has(id)||
       !this.value.rows.some(r=>r.id===id&&r.state==='active'))return null;
    const secret=this.secrets.get(id);this.secrets.delete(id);this.manageTimer();this.update({});
    return secret??null;
  }
  async start(request:NetworkRequest){
    const bridge=this.bridge;
    if(!this.live||this.paused||!this.observing||this.credentialsFull||this.value.creating||!bridge?.remoteNetworkStart)return;
    const gen=this.generation;this.update({creating:true,error:''});
    try{
      const {socks_username,socks_password,...row}=await bridge.remoteNetworkStart(request);
      if(gen!==this.generation)return;
      ++this.revision;
      if(row.state==='active'&&row.mode==='socks5'&&socks_username&&socks_password){
        this.secrets.set(row.id,{id:row.id,user:socks_username,password:socks_password});
      }
      this.update({rows:[...this.value.rows.filter(r=>r.id!==row.id),row]});this.manageTimer();
    }catch(e){if(gen===this.generation)this.update({error:networkError(e)});}
    finally{if(gen===this.generation){this.update({creating:false});void this.refresh();}}
  }
  async stop(id:string){
    const bridge=this.bridge;
    if(!this.live||!this.observing||this.value.stopping.has(id)||!bridge?.remoteNetworkStop)return;
    const gen=this.generation,stopping=new Set(this.value.stopping);stopping.add(id);
    this.update({stopping,error:''});
    try{
      await bridge.remoteNetworkStop(id);
      if(gen!==this.generation)return;
      ++this.revision;this.secrets.delete(id);this.manageTimer();this.update({rows:this.value.rows.filter(r=>r.id!==id)});
    }catch(e){if(gen===this.generation)this.update({error:networkError(e),confirmed:false});}
    finally{
      if(gen===this.generation){
        const left=new Set(this.value.stopping);left.delete(id);this.update({stopping:left});void this.refresh();
      }
    }
  }
}
export const NetworkSessionContext=createContext<NetworkSession|undefined>(undefined);
export function useNetworkSessionOwner(key:string|null,policyGeneration=false){
  // Policy changes invalidate in-flight writes, even if the session ID stays constant.
  const session=useMemo(()=>new NetworkSession(key,policyGeneration),[key,policyGeneration]);
  useLayoutEffect(()=>session.activate(),[session]);return session;
}
export function useNetworkSession(key:string|null,policyGeneration=false){
  const existing=useContext(NetworkSessionContext);
  const local=useNetworkSessionOwner(existing===undefined?key:null,policyGeneration);
  return existing?.key===key?existing:existing===undefined?local:null;
}
