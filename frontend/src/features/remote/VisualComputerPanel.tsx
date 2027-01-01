import '../../components/filled-field.css';
import './remote-tools.css';
import {useEffect,useState} from 'react';
import {Button,Input,Select} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {ComputerFrame,ComputerKey,ComputerOperation,ComputerReceipt,ComputerScrollDirection} from '../../lib/types';
import {ComputerFrameView,computerKeys,computerOrdinaryText,type FramePoint,parseComputerFrame,validFramePoint} from './ComputerFrameView';

type RunRequest=<T>(operation:(id:string)=>Promise<T>,receive:(value:T,id:string)=>void,pendingMessage?:string)=>Promise<void>;
type Props={bridge:RemoteWorkspaceBridge;disabled:boolean;pending:boolean;run:RunRequest;onStart:()=>void;invalidate:number};
const keyText:Record<ComputerKey,string>={Tab:'Tab（下一项）',ShiftTab:'Shift+Tab（上一项）',Enter:'Enter',Escape:'Escape',ArrowUp:'↑',ArrowDown:'↓',ArrowLeft:'←',ArrowRight:'→',Home:'Home',End:'End',PageUp:'Page Up',PageDown:'Page Down',Backspace:'Backspace',Delete:'Delete'};
function validateVisual(result:ComputerReceipt,id:string,op:ComputerOperation):ComputerFrame|null{
  if(result.request_id!==id||!Array.isArray(result.controls)||result.controls.length!==0)throw Error('窗口视觉操作回执未核实');
  if(op.kind==='snapshot'){
    const frame=parseComputerFrame(result.frame);
    if(!frame||result.performed!==true||result.dispatched===true)throw Error('窗口截图回执未核实');
    return frame;
  }
  if(result.performed!==false||result.dispatched!==true||result.frame!==undefined&&result.frame!==null)throw Error('窗口视觉派发回执未核实');
  return null;
}
export function VisualComputerPanel({bridge,disabled,pending,run,onStart,invalidate}:Props){
  const [frame,setFrame]=useState<ComputerFrame|null>(null),[decoded,setDecoded]=useState(false);
  const [point,setPoint]=useState<FramePoint|null>(null),[x,setX]=useState(''),[y,setY]=useState('');
  const [direction,setDirection]=useState<ComputerScrollDirection>('down'),[lines,setLines]=useState('3');
  const [text,setText]=useState(''),[key,setKey]=useState<ComputerKey>('Tab');
  const [notice,setNotice]=useState('');
  function clearFrame(){setFrame(null);setDecoded(false);setPoint(null);setX('');setY('');setText('');setNotice('');}
  useEffect(()=>{clearFrame();},[invalidate]);
  const blocked=disabled||pending||!bridge.remoteComputerOperate;
  const frameReady=!!frame&&decoded&&!blocked;
  const targetPoint=frameReady&&point&&frame&&validFramePoint(point,frame)?point:null;
  const entered=x.trim()!==''&&y.trim()!==''?{x:Number(x),y:Number(y)}:null;
  const count=Number(lines);
  function choose(next:FramePoint){setPoint(next);setX(String(next.x));setY(String(next.y));}
  function operate(op:ComputerOperation){
    if(!bridge.remoteComputerOperate||blocked)return;
    if(op.kind!=='snapshot'&&(!frameReady||!frame||!('frame_id' in op)||op.frame_id!==frame.frame_id))return;
    onStart();clearFrame();
    void run(id=>bridge.remoteComputerOperate!(id,op),(result,id)=>{
      const next=validateVisual(result,id,op);
      if(next)setFrame(next);
      else setNotice('操作已派发，尚未核实实际效果。请重新申请截图，不自动重复动作。');
    },op.kind==='snapshot'?'等待目标端批准采集并分享窗口截图…':undefined);
  }
  return <section aria-label="选定窗口视觉操作" className="remote-tool-slice space-y-3">
    <h3 className="font-semibold">选定窗口视觉操作</h3>
    <p className="text-sm text-[var(--text-secondary)]">仅目标端选择的普通窗口。截图先由目标端预览批准分享；点击、滚动、普通文字与按键都绑定最新画面的像素坐标并单独审批。不会操作其他窗口。</p>
    <Button size="md" variant="primary" disabled={blocked} onClick={()=>operate({kind:'snapshot'})}>{frame?'申请新窗口截图':'申请窗口截图'}</Button>
    {frame&&<>
      <ComputerFrameView key={frame.frame_id} frame={frame} point={point} onPoint={next=>{if(frameReady)choose(next);}}
        onReady={ready=>setDecoded(ready)} alt="目标端已批准共享的窗口画面"/>
      <p className="text-xs text-[var(--text-secondary)]">点击画面选择位置（不会直接执行），或输入画面像素坐标。</p>
      <div className="flex flex-wrap items-end gap-2">
        <label className="text-sm min-w-0">横坐标<Input className="filled-field" aria-label="横坐标" type="number" min={0} max={frame.width-1} step={1} value={x} disabled={!frameReady}
          onChange={ev=>{setX(ev.target.value);setPoint(null);}}/></label>
        <label className="text-sm min-w-0">纵坐标<Input className="filled-field" aria-label="纵坐标" type="number" min={0} max={frame.height-1} step={1} value={y} disabled={!frameReady}
          onChange={ev=>{setY(ev.target.value);setPoint(null);}}/></label>
        <Button size="md" variant="secondary" disabled={!frameReady||!entered||!validFramePoint(entered,frame)} onClick={()=>entered&&choose(entered)}>确定坐标</Button>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button size="md" variant="primary" disabled={!targetPoint} onClick={()=>targetPoint&&operate({kind:'click',frame_id:frame.frame_id,...targetPoint,click_count:1})}>申请单击</Button>
        <Button size="md" variant="secondary" disabled={!targetPoint} onClick={()=>targetPoint&&operate({kind:'click',frame_id:frame.frame_id,...targetPoint,click_count:2})}>申请双击</Button>
      </div>
      <div className="flex flex-wrap gap-2 items-end">
        <label className="form-field">滚动方向<Select className="block w-full filled-field" value={direction} disabled={!frameReady} onChange={ev=>setDirection(ev.target.value as ComputerScrollDirection)}>
          <option value="up">向上</option><option value="down">向下</option><option value="left">向左</option><option value="right">向右</option>
        </Select></label>
        <label className="form-field">滚动行数<Input className="filled-field" aria-label="滚动行数" type="number" min={1} max={12} step={1} value={lines} disabled={!frameReady} onChange={ev=>setLines(ev.target.value)}/></label>
        <Button variant="secondary" disabled={!targetPoint||!Number.isInteger(count)||count<1||count>12} onClick={()=>targetPoint&&operate({kind:'scroll',frame_id:frame.frame_id,...targetPoint,direction,lines:count})}>申请滚动</Button>
      </div>
      <form className="remote-tool-slice form-stack" onSubmit={ev=>{ev.preventDefault();if(frameReady&&computerOrdinaryText(text))operate({kind:'type_text',frame_id:frame.frame_id,text});}}>
        <label htmlFor="visual-computer-text" className="form-label">普通窗口输入（不含密码或令牌）</label>
        <Input className="filled-field" id="visual-computer-text" autoComplete="off" spellCheck={false} maxLength={512} value={text} disabled={!frameReady} onChange={ev=>setText(ev.target.value)}/>
        <Button size="md" variant="primary" type="submit" disabled={!frameReady||!computerOrdinaryText(text)}>申请窗口输入</Button>
      </form>
      <div className="flex flex-wrap gap-2 items-end">
        <label className="form-field">普通按键<Select className="block w-full filled-field" value={key} disabled={!frameReady} onChange={ev=>setKey(ev.target.value as ComputerKey)}>
          {computerKeys.map(k=><option value={k} key={k}>{keyText[k]}</option>)}
        </Select></label>
        <Button variant="secondary" disabled={!frameReady} onClick={()=>operate({kind:'key',frame_id:frame.frame_id,key})}>申请按键</Button>
      </div>
    </>}
    {notice&&<p role="status" className="text-sm">{notice}</p>}
  </section>;
}
