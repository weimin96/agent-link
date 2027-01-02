import {File,Terminal,Globe,Network,Monitor,GitBranch,RefreshCw} from 'lucide-react';
import {StatusIndicator,Avatar,Card,SegmentedControl,SearchInput} from '@weimin96/wiui';
import {useEffect,useMemo,useState} from 'react';
import {PageHeader} from '../../components/layout/PageHeader';
import {Button} from '../../components/ui';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import type {IncomingAction,IncomingOperation,IncomingOutcome} from '../../lib/types';
import {groupIncomingRows,incomingActionLabels,incomingOutcomeLabels,incomingRows,incomingDetail} from './incomingHistoryModel';
import '../../components/filled-field.css';
import './incoming-history.css';

const outcomeGroup=(outcome:IncomingOutcome)=>outcome==='confirmed'?'confirmed':outcome==='failed'||outcome==='rejected'?'failed':'other';
const dayLabel=(day:string,now:Date)=>{const local=(d:Date)=>[d.getFullYear(),String(d.getMonth()+1).padStart(2,'0'),String(d.getDate()).padStart(2,'0')].join('-');const yesterday=new Date(now);yesterday.setDate(yesterday.getDate()-1);return day===local(now)?'今天 · '+day:day===local(yesterday)?'昨天 · '+day:day;};
function OperationIcon({action}:{action:IncomingAction}){const Icon=action.startsWith('file_')?File:action.startsWith('terminal_')||action.startsWith('task_')?Terminal:action.startsWith('network_')?Network:action.startsWith('browser_')?Globe:action.startsWith('change_')||action==='project_read'?GitBranch:Monitor;return <Avatar alt="" decorative size="md" shape="rounded" className="incoming-history-icon" fallback={<Icon size={18} strokeWidth={1.75} aria-hidden="true"/>}/>;}

export function IncomingHistory({connected,read}:{connected:boolean;read?:()=>Promise<IncomingOperation[]>}){
  const [records,setRecords]=useState<IncomingOperation[]|null>(null);
  const [error,setError]=useState(false);
  const [now,setNow]=useState(()=>new Date());
  const [query,setQuery]=useState('');
  const [limit,setLimit]=useState(100);
  const [generation,setGeneration]=useState(0);
  const [category,setCategory]=useState<'all'|'confirmed'|'failed'|'other'>('all');
  useEffect(()=>{
    let alive=true,timer:number|undefined,inFlight=false,wakePending=false;
    setRecords(null);setError(false);setNow(new Date());
    if(!connected||!read)return;
    const refresh=async()=>{
      if(!alive||!isWindowVisible()||inFlight)return;
      inFlight=true;
      try{const rows=await read();if(alive){setRecords(rows);setError(false);}}
      catch{if(alive)setError(true);}
      finally{
        inFlight=false;
        if(alive){
          setNow(new Date());
          if(isWindowVisible()){
            if(wakePending){wakePending=false;void refresh();}
            else timer=window.setTimeout(()=>{timer=undefined;void refresh();},5000);
          }
        }
      }
    };
    const stop=subscribeWindowActivity(activity=>{
      if(activity==='visible')return;
      window.clearTimeout(timer);timer=undefined;
      if(activity==='hidden'){wakePending=false;return;}
      if(inFlight)wakePending=true;else void refresh();
    });
    void refresh();
    return()=>{alive=false;window.clearTimeout(timer);stop();};
  },[connected,read,generation]);
  const searched=useMemo(()=>incomingRows(records??[],now,query),[records,now,query]);
  const rows=searched.filter(row=>category==='all'||outcomeGroup(row.outcome)===category);
  const groups=groupIncomingRows(rows.slice(0,limit));
  return <section className="incoming-history" aria-label="远端操作记录">
    <PageHeader title="连接记录与审计日志" actions={<Button size="sm" variant="secondary" disabled={!connected||!read} feedback="rotate" onClick={()=>setGeneration(n=>n+1)}><RefreshCw size={15} aria-hidden="true" data-wii-feedback-icon=""/>刷新</Button>}/>
    <div className="incoming-history-filter">
      <SegmentedControl className="incoming-history-categories" aria-label="记录筛选" size="md" value={category}
        options={([{value:'all',label:'全部记录',count:searched.length},{value:'confirmed',label:'已确认',count:searched.filter(row=>outcomeGroup(row.outcome)==='confirmed').length},{value:'failed',label:'未执行 / 失败',count:searched.filter(row=>outcomeGroup(row.outcome)==='failed').length},{value:'other',label:'其他状态',count:searched.filter(row=>outcomeGroup(row.outcome)==='other').length}] as const).map(item=>({value:item.value,label:`${item.label} (${item.count})`}))}
        onValueChange={value=>{if(value==='all'||value==='confirmed'||value==='failed'||value==='other'){setCategory(value);setLimit(100);}}}/>
      <SearchInput className="incoming-history-search filled-field" aria-label="设备名称" placeholder="搜索设备名称" value={query} onValueChange={value=>{setQuery(value);setLimit(100);}}/>
    </div>
    {!connected?<p className="incoming-history-empty">桌面核心未连接</p>:!read?<p className="incoming-history-empty">当前客户端不支持操作记录</p>:<>
      {error&&<p role="status" className="incoming-history-empty">记录暂时读取失败</p>}
      {!records&&!error?<p className="incoming-history-empty">读取记录中…</p>:records&&rows.length===0?<p className="incoming-history-empty">{query.trim()||category!=='all'?'没有匹配的设备记录':'最近 7 天暂无远端操作'}</p>:null}
      {groups.map(({day,rows})=><Card.Root variant="plain" padding="none" gap="none" className="incoming-history-day" aria-label={day} key={day}>
        <Card.Header density="compact" padding="sm" divider className="incoming-history-date"><Card.Heading><Card.Title as="h2">{dayLabel(day,now)}</Card.Title></Card.Heading><Card.Actions><span className="incoming-history-count">{rows.length} 条记录</span></Card.Actions></Card.Header>
        <ul aria-label={day+' 远端操作'}>{rows.map(row=><li className="incoming-history-row" key={row.event_id}>
          <div className="incoming-history-device"><OperationIcon action={row.action}/><div className="incoming-history-action"><strong>{row.peer_name}</strong><span>{incomingActionLabels[row.action]}</span>{incomingDetail(row)&&<small>{incomingDetail(row)}</small>}</div></div>
          <StatusIndicator tone={row.outcome==='confirmed'?'success':row.outcome==='dispatched'?'primary':row.outcome==='failed'||row.outcome==='rejected'?'danger':row.outcome==='unconfirmed'?'warning':'neutral'} label={incomingOutcomeLabels[row.outcome]}/>
          <time dateTime={row.at}>{new Date(row.timestamp).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit',second:'2-digit',hour12:false})}</time>
        </li>)}</ul>
      </Card.Root>)}
      {rows.length>limit&&<Button variant="secondary" size="sm" onClick={()=>setLimit(n=>n+100)}>加载更多</Button>}
    </>}
  </section>;
}
