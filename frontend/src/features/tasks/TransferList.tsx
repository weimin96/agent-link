import {Disclosure} from '../../components/Disclosure';
import {AlertDialog,Card,Progress,SegmentedControl} from '@weimin96/wiui';
import {useEffect,useRef,useState} from 'react';
import {ArrowDownToLine, ArrowUpFromLine, ArrowLeftRight, CheckCircle2, CircleHelp, CircleX, Clock3, FileCheck2, PauseCircle,Pause,Play,Square,Trash2,RotateCcw} from 'lucide-react';
import {EmptyState} from '../../components/EmptyState';
import {TransferFeedback,TransferStatusIndicator} from '../remote/TransferFeedback';
import {Button,IconButton} from '../../components/ui';
import {desktopMessage,describeDesktopError} from '../../lib/desktopFeedback';
import {TRANSFER_STATUS_LABELS,type TransferAction,type TransferItem,type TransferState} from '../../lib/types';
import {formatTransferRate,useTransferRates} from './transferRate';
import '../remote/file-workspace.css';

const statusIcon={
  preparing:Clock3,awaiting_approval:Clock3,streaming:ArrowLeftRight,verifying:FileCheck2,
  completed:CheckCircle2,suspended:PauseCircle,failed:CircleX,unknown:CircleHelp,paused:PauseCircle,cancelled:Square,
} satisfies Record<TransferState,typeof Clock3>;

const actionLabel={pause:'暂停',continue:'继续',cancel:'取消传输',retry:'重试',delete:'删除记录'} as const;
const actionIcon={pause:Pause,continue:Play,cancel:Square,retry:RotateCcw,delete:Trash2};
type PendingAction={action:TransferAction;status:TransferState};

// The queue follows the two file panes in one workspace scrollport. When a
// direction filter removes most rows, the browser can otherwise clamp that
// scrollport's offset almost to zero. Reserve only the part of the viewport
// already occupied by the visible queue, not its previous (possibly 25-row)
// height. Never write a scroll offset or move focus.
function queueScrollport(queue:HTMLElement|null):HTMLElement|null{
  let scrollport=queue?.parentElement??null;
  while(scrollport&&!/^(auto|scroll|overlay)$/.test(getComputedStyle(scrollport).overflowY))scrollport=scrollport.parentElement;
  return scrollport;
}
function visibleQueueFloor(queue:HTMLElement|null):number|undefined{
  if(!queue)return;
  const scrollport=queueScrollport(queue);
  if(!scrollport||scrollport.scrollTop<=0||!scrollport.clientHeight)return;
  const top=scrollport.getBoundingClientRect().top+scrollport.clientTop;
  const bottom=top+scrollport.clientHeight;
  const header=queue.querySelector('.transfer-head')?.getBoundingClientRect();
  if(!header||header.bottom<=top||header.top>=bottom)return;
  return Math.ceil(Math.min(scrollport.clientHeight,Math.max(0,bottom-queue.getBoundingClientRect().top)));
}

export function TransferList({transfers,title='文件传输',control,onRefresh,canRestart=()=>true}:{transfers:TransferItem[];title?:string;control?:(action:TransferAction,id:string)=>Promise<unknown>;onRefresh?:()=>void;canRestart?:(row:TransferItem)=>boolean}){
  const [pending,setPending]=useState<Record<string,PendingAction>>({});
  const pendingRef=useRef<Record<string,PendingAction>>({});
  const [confirmation,setConfirmation]=useState<{row:TransferItem;action:'cancel'|'delete'}|null>(null);
  const [error,setError]=useState('');
  const returnFocus=useRef<HTMLElement|null>(null);
  const mounted=useRef(true);
  useEffect(()=>{mounted.current=true;return()=>{mounted.current=false;};},[]);
  function updatePending(next:Record<string,PendingAction>){pendingRef.current=next;setPending(next);}
  useEffect(()=>{
    const next={...pendingRef.current};
    let changed=false;
    for(const [id,entry] of Object.entries(next)){
      const row=transfers.find(item=>item.id===id);
      // A stop request stays pending until the actual transfer state leaves
      // its live window; an advance from preparing to streaming is not ACK.
      const waiting=(entry.action==='pause'||entry.action==='cancel')&&entry.status!=='paused';
      const stillActive=row&&['preparing','awaiting_approval','streaming'].includes(row.status);
      if(!row||(waiting?!stillActive:row.status!==entry.status)){delete next[id];changed=true;}
    }
    if(changed){pendingRef.current=next;setPending(next);}
  },[transfers]);
  async function perform(row:TransferItem,action:TransferAction){
    if(!control||pendingRef.current[row.id])return;
    const entry={action,status:row.status};
    updatePending({...pendingRef.current,[row.id]:entry});setError('');
    if(action==='cancel'||action==='delete'){
      // The action becomes disabled or disappears. Return to non-destructive
      // details in reading order (or the active filter if the last row goes).
      const source=returnFocus.current?.closest('.transfer-row');
      const neighbor=action==='cancel'?source:source?.nextElementSibling??source?.previousElementSibling;
      returnFocus.current=neighbor?.querySelector<HTMLElement>('.transfer-detail button')??
        queueRef.current?.querySelector<HTMLElement>('.transfer-direction-filter [aria-checked="true"]')??null;
    }
    setConfirmation(null);
    try{
      const receipt=await control(action,row.id);
      if(!mounted.current)return;
      // "requested" is accepted intent, not a completed pause/cancel.
      const waiting=receipt&&typeof receipt==='object'&&'requested' in receipt&&receipt.requested===true;
      if(!waiting&&pendingRef.current[row.id]===entry){const next={...pendingRef.current};delete next[row.id];updatePending(next);}
    }catch(e){
      if(mounted.current&&pendingRef.current[row.id]===entry){const next={...pendingRef.current};delete next[row.id];updatePending(next);setError(desktopMessage(describeDesktopError(e,'file')));}
    }finally{if(mounted.current)onRefresh?.();}
  }
  function actions(row:TransferItem):TransferAction[]{
    const owned=row.ownerControlled===true;
    if(!control)return [];
    if(owned&&row.status==='streaming')return ['pause','cancel'];
    if(owned&&['preparing','awaiting_approval'].includes(row.status))return ['cancel'];
    if(owned&&row.status==='paused')return row.canContinue&&canRestart(row)?['continue','cancel']:['cancel'];
    if(row.status==='failed')return owned&&canRestart(row)&&(row.entryKind!=='directory'||row.canRetry===true)?['retry','delete']:['delete'];
    if(['completed','cancelled'].includes(row.status))return ['delete'];
    return [];
  }

  const confirmedRow=confirmation&&transfers.find(item=>item.id===confirmation.row.id&&item.sessionId===confirmation.row.sessionId&&
    item.direction===confirmation.row.direction&&item.targetPath===confirmation.row.targetPath&&actions(item).includes(confirmation.action));
  const transferRate=useTransferRates(transfers);
  const queueRef=useRef<HTMLElement>(null);
  const [queueFloor,setQueueFloor]=useState<number>();
  const preservingViewport=queueFloor!==undefined;
  useEffect(()=>{
    if(!preservingViewport||typeof ResizeObserver==='undefined')return;
    const queue=queueRef.current,scrollport=queueScrollport(queue);
    if(!scrollport)return;
    let height=scrollport.clientHeight,width=scrollport.clientWidth;
    const observer=new ResizeObserver(()=>{
      if(height===scrollport.clientHeight&&width===scrollport.clientWidth)return;
      height=scrollport.clientHeight;width=scrollport.clientWidth;
      setQueueFloor(visibleQueueFloor(queue));
    });
    observer.observe(scrollport);
    return()=>observer.disconnect();
  },[preservingViewport]);
  const [direction,setDirection]=useState<'all'|TransferItem['direction']>('all');
  const [requestedPage,setPage]=useState(0);
  function selectDirection(value:string){
    if(value!=='all'&&value!=='push'&&value!=='pull')return;
    const queue=queueRef.current,floor=visibleQueueFloor(queue);
    // Apply the reservation before React replaces the list with an empty
    // state. Chromium may recalculate scroll range during that replacement,
    // before the declarative parent style is committed. The same value stays
    // controlled by React for viewport resizes.
    if(queue)queue.style.minBlockSize=floor?floor+'px':'';
    setQueueFloor(floor);
    setDirection(value);setPage(0);
  }

  const filtered=direction==='all'?transfers:transfers.filter(row=>row.direction===direction);
  const pageSize=25;
  const pageCount=Math.max(1,Math.ceil(filtered.length/pageSize));
  const page=Math.min(requestedPage,pageCount-1);
  const end=Math.max(0,filtered.length-page*pageSize);
  const rows=filtered.slice(Math.max(0,end-pageSize),end).reverse();
  const completed=filtered.reduce((count,row)=>count+Number(row.status==='completed'),0);
  return <Card.Root ref={queueRef} style={queueFloor?{minBlockSize:queueFloor}:undefined} variant="outline" role="region" className="transfer-workspace" padding="none" gap="none" data-controls={!!control} aria-label="文件传输进度">
    <Card.Header appearance="subtle" density="compact" divider className="transfer-head">
      <Card.Title as="h2">{title}</Card.Title>
      <SegmentedControl aria-label="传输方向筛选" className="transfer-direction-filter" size="sm" value={direction} options={[{value:'all',label:'全部'},{value:'push',label:'上传'},{value:'pull',label:'下载'}]} onValueChange={selectDirection}/>
      {filtered.length>0&&<span aria-live="polite" className="transfer-count">{filtered.filter(row=>['preparing','awaiting_approval','streaming','verifying'].includes(row.status)).length} 项进行中 · {completed} 项已完成</span>}
    </Card.Header>
    {error&&<TransferFeedback summary="传输操作未确认" reason={error}/>}
    {!filtered.length?<EmptyState icon={ArrowLeftRight} title={direction==='all'?'暂无本机桌面传输记录。':direction==='push'?'暂无上传记录。':'暂无下载记录。'}/>:
      <ul aria-label="传输列表">{rows.map(row=>{
        const send=row.direction==='push',directory=row.entryKind==='directory';
        const Direction=send?ArrowUpFromLine:ArrowDownToLine;
        const Status=statusIcon[row.status];
        const statusLabel=directory&&row.status==='preparing'?'准备文件夹':TRANSFER_STATUS_LABELS[row.status];
        const guidance=row.status==='suspended'?`${send?'目标端已持久确认部分内容，重新选择同一':'本机已保留下载断点，重新选择同一'}${directory?'文件夹':'文件'}和目录可核对${send?'断点':'继续'}。`:row.status==='unknown'?`连接中断后不能确认是否已提交；请核实${send?'目标':'本机'}${directory?'目录':'文件'}，勿盲目重试覆盖。`:'';
        const reason=[row.error?desktopMessage(describeDesktopError(row.error,'file')):'',guidance].filter(Boolean).join(' ')||undefined;
        const percentage=row.status==='completed'?100:row.totalBytes===null||row.totalBytes===0?null:Math.min(99,Math.floor(row.transferredBytes/row.totalBytes*100));
        return <li key={row.id} className="transfer-row">
          <span className="transfer-direction"><Direction size={18} aria-hidden="true"/></span>
          <div className="transfer-main"><strong className="transfer-path">{row.targetPath} <span>（{directory?'文件夹 · ':''}{send?'推送到远端':'下载到本机'}）</span></strong>
            <span className="transfer-bytes">{send?'目标端已确认':'本机已接收'}{directory?'传输流':''} {row.transferredBytes.toLocaleString()}{row.totalBytes===null?'':' / '+row.totalBytes.toLocaleString()} B{row.dataPath&&<> · <span>{row.dataPath==="lan_direct"?"局域网直连":row.dataPath==="p2p_direct"?"P2P 直连":row.dataPath==="turn_relay"?"TURN 中继":row.dataPath==="public_tcp_direct"?"公网 TCP 直连":row.dataPath==="routed_private_tcp_direct"?"跨网段直连":row.dataPath==="mixed"?"直连 / 中继":"中继"}</span></>}</span>
          </div>
          <div className="transfer-measure">
            {(percentage!==null||row.status==='streaming'||row.status==='verifying')&&<Progress label={row.targetPath+' 传输进度'} value={percentage??undefined} tone={row.status==='completed'?'success':'primary'} className="transfer-progress" thickness={6} radius={999}/>}
            {percentage!==null&&<span className="transfer-percent">{percentage}%</span>}
            <span className="transfer-rate" role="group" aria-label={row.targetPath+(row.status==='completed'||row.status==='verifying'?' 最近实测传输速度':' 传输速度')+'（已确认字节）'}>{formatTransferRate(transferRate(row))}</span>
          </div>
          <TransferStatusIndicator label={statusLabel} reason={reason} state={row.status} loading={['preparing','streaming','verifying'].includes(row.status)} icon={<Status size={16} aria-hidden="true"/>}/>
          {control&&<div className="transfer-actions" aria-label={row.targetPath+' 操作'}>{actions(row).map(action=>{
            const Icon=actionIcon[action];const busy=!!pending[row.id];
            return <IconButton key={action} variant={action==='cancel'||action==='delete'?'danger':'ghost'} size="sm" aria-label={actionLabel[action]+' '+row.targetPath} tooltip={actionLabel[action]} disabled={busy} loading={pending[row.id]?.action===action} onClick={event=>{if(action==='cancel'||action==='delete'){returnFocus.current=event.currentTarget;setConfirmation({row,action});}else void perform(row,action);}}><Icon size={14} aria-hidden="true"/></IconButton>;
          })}</div>}
          {row.status==='unknown'&&<p className="transfer-message">提交结果待核实，请先检查{send?'目标':'本机'}{directory?'目录':'文件'}，不要重复传输。</p>}
          {send&&row.sentBytes!==undefined&&row.sentBytes>row.transferredBytes&&<p className="transfer-message">本机已提交发送 {row.sentBytes.toLocaleString()} B · {row.status==='streaming'?'等待目标持久确认':'未获目标持久确认'}</p>}
          {(row.status==='streaming'||row.status==='verifying')&&row.totalBytes!==null&&row.transferredBytes===row.totalBytes&&<p className="transfer-message">{send?'目标端已持久确认全部数据':'本机已接收全部数据'}，仍待{directory?'文件夹完整校验及最终提交确认':'校验及最终提交确认'}。</p>}
          <Disclosure inline className="transfer-detail" label="传输详情"><dl><dt>{directory?'完整目录路径':'完整项目路径'}</dt><dd>{row.targetPath}</dd>{row.transferRequestId&&<><dt>传输编号</dt><dd>{row.transferRequestId}</dd></>}</dl></Disclosure>
        </li>;
      })}</ul>}
    {confirmation&&<AlertDialog.Root open onOpenChange={open=>{if(!open){
      if(!returnFocus.current?.isConnected||returnFocus.current.matches(':disabled'))returnFocus.current=queueRef.current?.querySelector<HTMLElement>('.transfer-direction-filter [aria-checked="true"]')??null;
      setConfirmation(null);
    }}}>
      <AlertDialog.Content returnFocusRef={returnFocus} initialFocus="[data-transfer-keep]" animateSize={false}>
        <AlertDialog.Header><AlertDialog.Title>{confirmation.action==='delete'?'删除传输记录':confirmation.row.entryKind==='directory'?'取消文件夹传输':'取消文件传输'}</AlertDialog.Title></AlertDialog.Header>
        <AlertDialog.Description>{!confirmedRow?'任务状态已变化，请返回查看最新记录。':confirmation.action==='delete'?(confirmation.row.entryKind==='directory'?'仅删除本机任务记录，不会删除文件夹；审计记录保留。':'仅删除本机任务记录，不会删除文件；审计记录保留。'):(confirmation.row.entryKind==='directory'?'停止该项文件夹传输，已提交的目录不会被删除。其它任务和连接不受影响。':'停止该项传输，已提交的文件不会被删除。其它任务和连接不受影响。')}</AlertDialog.Description>
        <AlertDialog.Footer><AlertDialog.Cancel><Button data-transfer-keep>返回</Button></AlertDialog.Cancel><Button variant="danger" disabled={!confirmedRow} onClick={()=>{if(confirmedRow)void perform(confirmedRow,confirmation.action);}}>{confirmation.action==='delete'?'确认删除':'确认取消'}</Button></AlertDialog.Footer>
      </AlertDialog.Content>
    </AlertDialog.Root>}
    {pageCount>1&&<nav aria-label="传输记录分页">
      <Button size="sm" variant="secondary" disabled={page===0} onClick={()=>setPage(page-1)}>上一页</Button>
      <span aria-live="polite">第 {page+1} / {pageCount} 页 · 已完成 {completed} / {filtered.length}</span>
      <Button size="sm" variant="secondary" disabled={page+1>=pageCount} onClick={()=>setPage(page+1)}>下一页</Button>
    </nav>}
  </Card.Root>;
}
