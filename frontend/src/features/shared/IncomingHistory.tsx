import {Monitor,Search} from 'lucide-react';
import {Badge} from '@weimin96/wiui';
import {useEffect,useMemo,useState} from 'react';
import {Button,Input} from '../../components/ui';
import type {IncomingOperation} from '../../lib/types';
import {groupIncomingRows,incomingActionLabels,incomingOutcomeLabels,incomingRows} from './incomingHistoryModel';
import './incoming-history.css';

export function IncomingHistory({connected,read}:{connected:boolean;read?:()=>Promise<IncomingOperation[]>}){
  const [records,setRecords]=useState<IncomingOperation[]|null>(null);
  const [error,setError]=useState(false);
  const [now,setNow]=useState(()=>new Date());
  const [query,setQuery]=useState('');
  const [limit,setLimit]=useState(100);
  useEffect(()=>{
    let alive=true,timer:number|undefined;
    setRecords(null);setError(false);setNow(new Date());
    if(!connected||!read)return;
    const refresh=async()=>{
      try{const rows=await read();if(alive){setRecords(rows);setError(false);}}
      catch{if(alive)setError(true);}
      finally{if(alive){setNow(new Date());timer=window.setTimeout(()=>void refresh(),5000);}}
    };
    void refresh();
    return()=>{alive=false;window.clearTimeout(timer);};
  },[connected,read]);
  const rows=useMemo(()=>incomingRows(records??[],now,query),[records,now,query]);
  const groups=groupIncomingRows(rows.slice(0,limit));
  return <section className="incoming-history" aria-label="远端操作记录">
    <header className="desk-header-line incoming-history-heading"><h1 className="page-heading">记录</h1></header><div className="incoming-history-filter">
      <Input type="search" aria-label="设备名称" placeholder="搜索设备名称" className="ui-field" suffix={<Search size={14} aria-hidden="true"/>} value={query} onChange={e=>{setQuery(e.target.value);setLimit(100);}}/>
    </div>
    {!connected?<p className="incoming-history-empty">桌面核心未连接</p>:!read?<p className="incoming-history-empty">当前客户端不支持操作记录</p>:<>
      {error&&<p role="status" className="incoming-history-empty">记录暂时读取失败</p>}
      {!records&&!error?<p className="incoming-history-empty">读取记录中…</p>:records&&rows.length===0?<p className="incoming-history-empty">{query.trim()?'没有匹配的设备记录':'最近 7 天暂无远端操作'}</p>:null}
      {groups.map(({day,rows})=><section className="incoming-history-day" aria-label={day} key={day}>
        <header className="incoming-history-date"><h2>{day}</h2></header>
        <ul aria-label={day+' 远端操作'}>{rows.map(row=><li className="incoming-history-row" key={row.event_id}>
          <div className="incoming-history-device"><span className="incoming-history-icon"><Monitor size={18} strokeWidth={1.75} aria-hidden="true"/></span><div className="incoming-history-action"><strong>{row.peer_name}</strong><span>{incomingActionLabels[row.action]}</span></div></div>
          <Badge tone={row.outcome==='confirmed'||row.outcome==='dispatched'?'success':row.outcome==='failed'||row.outcome==='rejected'?'danger':row.outcome==='unconfirmed'?'warning':'neutral'}>{incomingOutcomeLabels[row.outcome]}</Badge>
          <time dateTime={row.at}>{new Date(row.timestamp).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit',second:'2-digit',hour12:false})}</time>
        </li>)}</ul>
      </section>)}
      {rows.length>limit&&<Button variant="secondary" size="sm" onClick={()=>setLimit(n=>n+100)}>加载更多</Button>}
    </>}
  </section>;
}
