import {Card,Progress,Spinner} from '@weimin96/wiui';
import {useState} from 'react';
import {ArrowDownToLine, ArrowUpFromLine, ArrowLeftRight, CheckCircle2, CircleHelp, CircleX, Clock3, FileCheck2, PauseCircle} from 'lucide-react';
import {EmptyState} from '../../components/EmptyState';
import {Button} from '../../components/ui';
import {TRANSFER_STATUS_LABELS,type TransferItem,type TransferState} from '../../lib/types';
import '../remote/file-workspace.css';

const statusIcon={
  preparing:Clock3,awaiting_approval:Clock3,streaming:ArrowLeftRight,verifying:FileCheck2,
  completed:CheckCircle2,suspended:PauseCircle,failed:CircleX,unknown:CircleHelp,
} satisfies Record<TransferState,typeof Clock3>;

export function TransferList({transfers,title='文件传输'}:{transfers:TransferItem[];title?:string}){
  const [requestedPage,setPage]=useState(0);
  const pageSize=25;
  const pageCount=Math.max(1,Math.ceil(transfers.length/pageSize));
  const page=Math.min(requestedPage,pageCount-1);
  const end=Math.max(0,transfers.length-page*pageSize);
  const rows=transfers.slice(Math.max(0,end-pageSize),end).reverse();
  const completed=transfers.reduce((count,row)=>count+Number(row.status==='completed'),0);
  return <Card.Root role="region" className="transfer-workspace" aria-label="文件传输进度">
    <Card.Header className="transfer-head"><h2>{title}</h2>{transfers.length>0&&<span>{transfers.filter(row=>['preparing','awaiting_approval','streaming','verifying'].includes(row.status)).length} 项进行中 · {completed} 项已完成</span>}</Card.Header>
    {!transfers.length?<EmptyState icon={ArrowLeftRight} title="暂无本机桌面传输记录。"/>:
      <ul aria-label="传输列表">{rows.map(row=>{
        const send=row.direction==='push';
        const Direction=send?ArrowUpFromLine:ArrowDownToLine;
        const Status=statusIcon[row.status];
        const percentage=row.status==='completed'?100:row.totalBytes===null||row.totalBytes===0?null:Math.min(99,Math.floor(row.transferredBytes/row.totalBytes*100));
        return <li key={row.id} className="transfer-row">
          <span className="transfer-direction"><Direction size={18} aria-hidden="true"/></span>
          <div className="transfer-main"><strong className="transfer-path">{row.targetPath} <span>（{send?'推送到远端':'下载到本机'}）</span></strong>
            <span className="transfer-bytes">{send?'目标端已确认':'本机已接收'} {row.transferredBytes.toLocaleString()}{row.totalBytes===null?'':' / '+row.totalBytes.toLocaleString()} B{row.dataPath&&<> · <span>{row.dataPath==="lan_direct"?"局域网直连":row.dataPath==="p2p_direct"?"P2P 直连":row.dataPath==="turn_relay"?"TURN 中继":row.dataPath==="public_tcp_direct"?"公网 TCP 直连":row.dataPath==="routed_private_tcp_direct"?"跨网段直连":row.dataPath==="mixed"?"直连 / 中继":"中继"}</span></>}</span>
          </div>
          <div className="transfer-measure">
            {(percentage!==null||row.status==='streaming'||row.status==='verifying')&&<Progress label={row.targetPath+' 传输进度'} value={percentage??undefined} tone={row.status==='completed'?'success':'primary'} className="transfer-progress"/>}
            {percentage!==null&&<span className="transfer-percent">{percentage}%</span>}
          </div>
          <span className="transfer-state" data-state={row.status}>{['preparing','streaming','verifying'].includes(row.status)?<span aria-hidden="true"><Spinner size="sm" label={TRANSFER_STATUS_LABELS[row.status]}/></span>:<Status size={15} aria-hidden="true"/>}{TRANSFER_STATUS_LABELS[row.status]}</span>
          {send&&row.sentBytes!==undefined&&row.sentBytes>row.transferredBytes&&<p className="transfer-message">本机已提交发送 {row.sentBytes.toLocaleString()} B · {row.status==='streaming'?'等待目标持久确认':'未获目标持久确认'}</p>}
          {(row.status==='streaming'||row.status==='verifying')&&row.totalBytes!==null&&row.transferredBytes===row.totalBytes&&<p className="transfer-message">{send?'目标端已持久确认全部数据':'本机已接收全部数据'}，仍待校验及最终提交确认。</p>}
          {row.status==='suspended'&&<p className="transfer-message">{send?'目标端已持久确认部分内容，重新选择同一文件和目录可核对断点。':'本机已保留下载断点，重新选择同一文件和目录可核对继续。'}</p>}
          {row.status==='unknown'&&<p className="transfer-message" data-caution>连接中断后不能确认是否已提交；请核实{send?'目标':'本机'}文件，勿盲目重试覆盖。</p>}
          {row.error&&<p className="transfer-message" data-caution>错误：{row.error}</p>}
          <details className="transfer-detail"><summary>传输详情</summary><dl><dt>完整项目路径</dt><dd>{row.targetPath}</dd>{row.transferRequestId&&<><dt>传输编号</dt><dd>{row.transferRequestId}</dd></>}</dl></details>
        </li>;
      })}</ul>}
    {pageCount>1&&<nav aria-label="传输记录分页">
      <Button variant="secondary" disabled={page===0} onClick={()=>setPage(page-1)}>上一页</Button>
      <span aria-live="polite">第 {page+1} / {pageCount} 页 · 已完成 {completed} / {transfers.length}</span>
      <Button variant="secondary" disabled={page+1>=pageCount} onClick={()=>setPage(page+1)}>下一页</Button>
    </nav>}
  </Card.Root>;
}
