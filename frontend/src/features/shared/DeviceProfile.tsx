import {Card,SettingsGroup,SettingsRow} from '@weimin96/wiui';
import {useEffect,useId,useRef,useState} from 'react';
import {Button,Input} from '../../components/ui';
import {Notification} from '../../components/NotificationProvider';
import {describeDesktopError} from '../../lib/desktopFeedback';

const INVALID_DEVICE_NAME=/[\p{Cc}\u061c\u200b-\u200f\u2028-\u202e\u2066-\u2069\ufeff]/u;
function deviceNameError(value:string):string{
  if(!value.trim())return '请输入设备名。';
  if([...value.trim()].length>40||INVALID_DEVICE_NAME.test(value))return '设备名须为 1–40 个可见字符，不能包含换行或方向控制符。';
  return '';
}

export function DeviceNameEditor({name,fingerprint,onSave}:{name:string;fingerprint?:string|null;onSave?:(value:string)=>Promise<string>}){
  const [edit,setEdit]=useState(false),[draft,setDraft]=useState(''),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const [receipt,setReceipt]=useState<{previous:string;saved:string}|null>(null);
  const hintId=useId();
  const inputId=hintId+'-name';
  const flight=useRef(false),baseline=useRef(''),mounted=useRef(true),editing=useRef(false);
  useEffect(()=>{mounted.current=true;return()=>{mounted.current=false;};},[]);
  // Parent retires stale snapshots after a confirmed mutation. Until that
  // receipt appears in props, use the returned native value instead of guessing.
  const displayed=receipt&&name===receipt.previous?receipt.saved:name;
  useEffect(()=>{if(receipt&&name!==receipt.previous)setReceipt(null);},[name,receipt]);
  const formError=edit?deviceNameError(draft):'';
  const close=()=>{
    editing.current=false;setEdit(false);setError('');
  };
  const cancel=()=>{
    if(!flight.current)close();
  };
  const commit=async()=>{
    if(!editing.current||flight.current||!onSave)return;
    const value=draft.trim();
    // A background name refresh must never turn an untouched draft into a write.
    if(value===baseline.current.trim()||value===displayed.trim()){close();return;}
    if(formError)return;
    flight.current=true;setBusy(true);setError('');
    try{
      const saved=await onSave(value);
      if(mounted.current){
        setReceipt({previous:name,saved});close();
      }
    }catch(err){if(mounted.current)setError(err instanceof Error?err.message:'设备名称未保存，请重试。');}
    finally{flight.current=false;if(mounted.current)setBusy(false);}
  };
  return <Card.Root variant="plain" padding="md" role="region" className="settings-section identity-settings" aria-label="本机身份信息">
    <SettingsGroup density="compact" dividers>
      <SettingsRow label="本机设备名" htmlFor={edit?inputId:undefined} controlWidth="min(68%, 580px)">
          {onSave&&edit?<form className="w-full min-w-0"
            onSubmit={e=>{e.preventDefault();void commit();}}
            onBlur={e=>{if(!(e.relatedTarget instanceof Node&&e.currentTarget.contains(e.relatedTarget)))void commit();}}
            onKeyDown={e=>{
              if(e.key==='Escape'){e.preventDefault();e.stopPropagation();cancel();}
              if(e.key==='Enter'&&(e.nativeEvent.isComposing||e.keyCode===229))e.preventDefault();
            }}>
            <div className="settings-input-line">
              <Input className="filled-field" id={inputId} autoFocus aria-label="新设备名" aria-invalid={!!formError} aria-describedby={formError?hintId:undefined} maxLength={80} disabled={busy} value={draft} onChange={e=>{setDraft(e.target.value);setError('');}}/>
              <div className="identity-actions">
                <Button type="button" variant="secondary" disabled={busy}
                  onPointerDown={e=>e.preventDefault()} onMouseDown={e=>e.preventDefault()} onClick={cancel}>取消</Button>
              </div>
            </div>
            {formError&&<p id={hintId} className="settings-feedback" role="alert">{formError}</p>}
            {busy&&<p role="status" className="settings-feedback">正在保存…</p>}
            <Notification source="device-name-error" content={error?{...describeDesktopError(error,'settings'),title:'设备名称保存未确认'}:null}/>
          </form>:<div className="settings-readout identity-readout w-full">
            <strong className="identity-name">{displayed}</strong>
            {onSave&&<Button variant="secondary" onClick={()=>{baseline.current=displayed;editing.current=true;setDraft(displayed);setError('');setEdit(true);}}>编辑设备名</Button>}
          </div>}
      </SettingsRow>
      <SettingsRow label="本机设备指纹" controlWidth="min(68%, 580px)">
        <div className="settings-readout w-full"><code>{fingerprint??'未获取设备指纹'}</code></div>
      </SettingsRow>
    </SettingsGroup>
  </Card.Root>;
}
export function RememberController({sessionId,known,onRemember}:{sessionId:string;known:boolean;onRemember:(id:string)=>Promise<void>}){
  const [saved,setSaved]=useState(false),[busy,setBusy]=useState(false),[error,setError]=useState('');
  const flight=useRef(false),valid=useRef(true);
  useEffect(()=>{valid.current=true;return ()=>{valid.current=false;};},[]);
  return <div>{known||saved?<p role="status">已记住这台协助设备。以后仍需你批准连接。</p>:
    <Button variant="secondary" disabled={busy} onClick={async()=>{
      if(flight.current)return;flight.current=true;setBusy(true);setError('');try{await onRemember(sessionId);if(valid.current)setSaved(true);}
      catch(e){if(valid.current)setError(e instanceof Error?e.message:String(e));}finally{flight.current=false;if(valid.current)setBusy(false);}
    }}>记住这台协助设备</Button>}
    {error&&<p role="alert">{error}</p>}</div>;
}
