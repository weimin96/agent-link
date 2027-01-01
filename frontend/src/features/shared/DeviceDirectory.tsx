import {useEffect,useState,useRef,useCallback} from 'react';
import {Button,Input} from '../../components/ui';
import type {SharedCliApi,SharedDevice} from '../../lib/types';

export function deviceLabel(row:SharedDevice):string {
  return row.label||row.remote_alias||'设备 '+row.fingerprint.slice(0,12);
}
export function BindCurrentDevice({api,sessionId,deviceId,disabled}:{api:SharedCliApi;sessionId:string;deviceId:string;disabled:boolean}){
  const [row,setRow]=useState<SharedDevice|null>(null);
  const [label,setLabel]=useState('');
  const edited=useRef(false);
  const [notice,setNotice]=useState('');
  const [working,setWorking]=useState(false);
  const version=useRef(0);
  const invalidateBinding=useCallback(()=>{version.current++;},[]);
  const lock=useRef(false);
  const identity=useRef({deviceId,sessionId});
  useEffect(()=>{
    const revision=++version.current;
    if(identity.current.deviceId!==deviceId||identity.current.sessionId!==sessionId){
      identity.current={deviceId,sessionId};edited.current=false;setLabel('');setRow(null);setNotice('');
    }
    lock.current=false;setWorking(false);
    void api.devices?.().then(result=>{
      if(revision!==version.current)return;
      const found=result.devices.find(r=>r.device_id===deviceId);setRow(found??null);
      if(found&&!edited.current)setLabel(found.label??'');
    }).catch(()=>{});
    return invalidateBinding;
  },[api,deviceId,sessionId,invalidateBinding]);
  const bind=async()=>{
    if(lock.current||disabled)return;
    lock.current=true;const revision=++version.current;
    setWorking(true);setNotice('');
    try{if(!api.bindDevice||!api.devices)throw Error('共享核心设备管理不可用');await api.bindDevice(sessionId,label.trim()||null);if(revision!==version.current)return;
      const actual=(await api.devices()).devices.find(r=>r.device_id===deviceId);if(revision!==version.current)return;
      if(!actual?.bound)throw Error('未收到实际绑定回执');setRow(actual);setNotice('已保存设备身份。以后仍需重新授权协助。');}
    catch(e){if(revision===version.current)setNotice('绑定未确认：'+String(e));}
    finally{if(revision===version.current){lock.current=false;setWorking(false);}}
  };
  return <section className="space-y-2 rounded border border-[var(--border-default)] p-3"><h3 className="font-medium text-sm">{row?.bound?'管理设备绑定':'绑定当前已核验设备'}</h3><p className="text-xs text-[var(--text-secondary)]">已绑定的设备会自动核验身份。要一键连接，请在“收藏设备”中添加并保存对方的长期协助码。</p><label className="block text-xs">本机设备名称（可选）<Input className="w-full rounded border border-[var(--border-default)] bg-[var(--bg-canvas)] p-2 text-sm" maxLength={40} value={label} disabled={disabled||working} onChange={e=>{edited.current=true;setLabel(e.target.value);}} /></label><Button variant="secondary" disabled={disabled||working} onClick={()=>void bind()}>{row?.bound?'保存设备名称':'确认绑定当前设备'}</Button>{notice&&<p role="status" className="text-xs break-all">{notice}</p>}</section>
}
