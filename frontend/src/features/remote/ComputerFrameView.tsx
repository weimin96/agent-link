import {useState} from 'react';
import type {ComputerFrame,ComputerKey} from '../../lib/types';
export interface FramePoint {x:number;y:number}
export const computerKeys:ComputerKey[]=['Tab','ShiftTab','Enter','Escape','ArrowUp','ArrowDown','ArrowLeft','ArrowRight','Home','End','PageUp','PageDown','Backspace','Delete'];
export function computerOrdinaryText(text:string){
  return text.length>0&&new TextEncoder().encode(text).length<=512&&Array.from(text).every(ch=>{
    const n=ch.codePointAt(0)??0;return n>=32&&!(n>=127&&n<=159)&&!(n>=0x2028&&n<=0x202e)&&!(n>=0x2066&&n<=0x2069);
  });
}
const uuid=/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const maxEncodedBytes=48*1024;
function jpegDimensions(bytes:Uint8Array):[number,number]|null{
  if(bytes[0]!==0xff||bytes[1]!==0xd8)return null;
  const view=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
  for(let i=2;i+3<bytes.length;){
    if(view.getUint8(i++)!==0xff)return null;
    while(i<bytes.length&&view.getUint8(i)===0xff)i++;
    if(i>=bytes.length)return null;
    const marker=view.getUint8(i++);
    if(marker===0xd9||marker===0xda)return null;
    if(marker===0x01||(marker>=0xd0&&marker<=0xd7))continue;
    if(i+2>bytes.length)return null;
    const size=view.getUint16(i);
    if(size<2||i+size>bytes.length)return null;
    if([0xc0,0xc1,0xc2,0xc3,0xc5,0xc6,0xc7,0xc9,0xca,0xcb,0xcd,0xce,0xcf].includes(marker)){
      if(size<8)return null;
      return [view.getUint16(i+5),view.getUint16(i+3)];
    }
    i+=size;
  }
  return null;
}
function pngDimensions(bytes:Uint8Array):[number,number]|null{
  const signature=[137,80,78,71,13,10,26,10];
  if(bytes.length<24||!signature.every((value,i)=>bytes[i]===value)||String.fromCharCode(...bytes.slice(12,16))!=='IHDR')return null;
  const header=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
  return [header.getUint32(16),header.getUint32(20)];
}
/** UI validation is a second line of defense. The target still owns frame identity and permissions. */
export function parseComputerFrame(value:unknown):ComputerFrame|null{
  if(!value||typeof value!=='object')return null;
  const f=value as Partial<ComputerFrame>;
  const {frame_id,width,height,mime_type,data_base64}=f;
  if(typeof frame_id!=='string'||!uuid.test(frame_id)||typeof width!=='number'||typeof height!=='number'
    ||!Number.isInteger(width)||!Number.isInteger(height)||width<1||height<1||width>1200||height>1200
    ||(mime_type!=='image/png'&&mime_type!=='image/jpeg')||typeof data_base64!=='string'||!data_base64
    ||data_base64.length>maxEncodedBytes||data_base64.length%4!==0||!/^[A-Za-z0-9+/]+={0,2}$/.test(data_base64))return null;
  try{
    const bytes=Uint8Array.from(atob(data_base64),c=>c.charCodeAt(0));
    const dims=mime_type==='image/png'?pngDimensions(bytes):jpegDimensions(bytes);
    return dims&&dims[0]===width&&dims[1]===height?{frame_id,width,height,mime_type,data_base64}:null;
  }catch{return null;}
}
export function validFramePoint(point:FramePoint,frame:ComputerFrame){
  return Number.isInteger(point.x)&&Number.isInteger(point.y)&&point.x>=0&&point.y>=0&&point.x<frame.width&&point.y<frame.height;
}
export function ComputerFrameView({frame,point,onPoint,onReady,alt}:{
  frame:ComputerFrame;point?:FramePoint|null;onPoint?:(point:FramePoint)=>void;onReady?:(ready:boolean)=>void;alt:string;
}){
  const [loaded,setLoaded]=useState(false),[invalid,setInvalid]=useState(false);
  function decoded(ok:boolean){setLoaded(ok);setInvalid(!ok);onReady?.(ok);}
  const target=point&&validFramePoint(point,frame)?point:null;
  return <div className="space-y-2">
    <div className="max-h-[60vh] overflow-auto rounded-md border border-[var(--border-default)] bg-[var(--bg-subtle)]">
      <div className="relative inline-block max-w-full align-top">
        <img src={'data:'+frame.mime_type+';base64,'+frame.data_base64} alt={alt} draggable={false}
          className={'block max-w-full h-auto select-none'+(onPoint&&loaded?' cursor-crosshair':'')}
          onLoad={ev=>decoded(ev.currentTarget.naturalWidth===frame.width&&ev.currentTarget.naturalHeight===frame.height)}
          onError={()=>decoded(false)}
          onClick={event=>{
            if(!onPoint||!loaded)return;
            const rect=event.currentTarget.getBoundingClientRect();
            if(rect.width<=0||rect.height<=0||event.clientX<rect.left||event.clientX>=rect.right||event.clientY<rect.top||event.clientY>=rect.bottom)return;
            const next={x:Math.min(frame.width-1,Math.floor((event.clientX-rect.left)*frame.width/rect.width)),y:Math.min(frame.height-1,Math.floor((event.clientY-rect.top)*frame.height/rect.height))};
            if(validFramePoint(next,frame))onPoint(next);
          }}/>
        {target&&loaded&&<span aria-hidden="true" className="pointer-events-none absolute h-5 w-5 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-red-500 ring-2 ring-white"
          style={{left:((target.x+.5)/frame.width*100)+'%',top:((target.y+.5)/frame.height*100)+'%'}}/>}
      </div>
    </div>
    <p className="text-xs text-[var(--text-secondary)]">{frame.width} × {frame.height} 像素{target?' · 位置 '+target.x+', '+target.y:''}</p>
    {invalid&&<p role="alert" className="text-sm">截图像素未核实，禁止操作或批准分享。</p>}
  </div>;
}


interface VisualReview {phase:'capture'|'share'|'operate'|null;valid:boolean;requiresPreview:boolean;frame:ComputerFrame|null;point:FramePoint|null;details:Record<string,unknown>}
/** Validate the local approval shape and always omit the actual image from raw facts. */
export function computerVisualReview(raw:unknown):VisualReview|null{
  if(!raw||typeof raw!=='object'||Array.isArray(raw))return null;
  const {preview,...details}=raw as Record<string,unknown>;
  const operation=details.operation&&typeof details.operation==='object'&&!Array.isArray(details.operation)?details.operation as Record<string,unknown>:null;
  const kind=operation?.kind;
  const visual=typeof kind==='string'&&['snapshot','click','scroll','type_text','key'].includes(kind);
  if(!visual&&preview==null&&details.phase!=='capture'&&details.phase!=='share')return null;
  const phase=details.phase==='capture'||details.phase==='share'||details.phase==='operate'?details.phase:null;
  const frame=parseComputerFrame(preview);
  const requiresPreview=phase!=='capture';
  let valid=false,point:FramePoint|null=null;
  if(phase==='capture'){valid=kind==='snapshot'&&preview==null;}
  else if(phase==='share'){valid=kind==='snapshot'&&!!frame;}
  else if(phase==='operate'&&frame&&operation&&operation.frame_id===frame.frame_id){
    if(kind==='click'||kind==='scroll'){
      if(typeof operation.x==='number'&&typeof operation.y==='number'&&validFramePoint({x:operation.x,y:operation.y},frame)){
        point={x:operation.x,y:operation.y};
        valid=kind==='click'?(operation.click_count===1||operation.click_count===2):
          typeof operation.direction==='string'&&['up','down','left','right'].includes(operation.direction)&&typeof operation.lines==='number'&&Number.isInteger(operation.lines)&&operation.lines>=1&&operation.lines<=12;
      }
    }else if(kind==='type_text')valid=typeof operation.text==='string'&&computerOrdinaryText(operation.text);
    else if(kind==='key')valid=typeof operation.key==='string'&&computerKeys.includes(operation.key as ComputerKey);
  }
  return {phase,valid,requiresPreview,frame,point,details};
}
