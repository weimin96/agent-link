import {useId,useState} from 'react';
import {displayPath} from '../lib/displayPath';
import {Button,Field,Input} from './ui';
import type {DesktopBridge,LocalPickerKind} from '../lib/bridge';
interface Choice {kind:LocalPickerKind;label:string;}
export function LocalPathField({label,value,onChange,onPick,picker,choices,disabled,placeholder,compact=false,hideLabel=false}:{label:string;value:string;onChange:(value:string)=>void;onPick?:(value:string,kind:LocalPickerKind)=>void;picker?:DesktopBridge['pickLocalPath'];choices:Choice[];disabled?:boolean;placeholder?:string;compact?:boolean;hideLabel?:boolean}){
  const fieldId=useId();
  const [busy,setBusy]=useState(false),[notice,setNotice]=useState('');
  const pick=async(kind:LocalPickerKind)=>{
    if(!picker||disabled||busy)return;
    setBusy(true);setNotice('');
    try{const selected=await picker(kind);if(selected!==null){if(onPick)onPick(selected,kind);else onChange(selected);}}catch(e){setNotice(String(e));}finally{setBusy(false);}
  };
  const field=<Field hideLabel={hideLabel} label={label} htmlFor={fieldId} error={notice||undefined}><Input id={fieldId} className="w-full" value={displayPath(value)} title={displayPath(value)!==value?value:undefined} disabled={disabled||busy} placeholder={placeholder} aria-describedby={notice?fieldId+'-error':undefined} onChange={e=>onChange(e.target.value)}/></Field>;
  return <div className={compact?"flex flex-wrap items-end gap-2":"space-y-1"}>
    {compact?<div className="min-w-0 flex-1">{field}</div>:field}
    {picker&&<div className="flex flex-wrap gap-2">{choices.map(choice=><Button key={choice.kind} variant="secondary" disabled={disabled||busy} onClick={()=>void pick(choice.kind)}>{choice.label}</Button>)}</div>}
  </div>
}
