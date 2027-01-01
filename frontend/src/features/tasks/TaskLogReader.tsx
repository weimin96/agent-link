import '../../components/filled-field.css';
import {Checkbox} from '@weimin96/wiui';
import {feedbackRole} from '../../lib/desktopFeedback';
import {useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {ArrowDownToLine, ArrowUpFromLine, Copy, Expand, Search, Shrink, X} from 'lucide-react';
import {Button,IconButton,Input} from '../../components/ui';
import {ReadingSize,useReadingSize} from '../../components/ReadingSize';
import './log-reader.css';
import type {TaskLogPage,LogSearchRequest,LogSearchPage} from '../../lib/types';

interface Props {
  page:TaskLogPage;
  label:string;
  enabled?:boolean;
  cacheTruncated?:boolean;
  remoteTruncated?:boolean;
  notice?:string;
  catchup?:boolean;
  readEarlier?:(before:number)=>Promise<TaskLogPage>;
  readNext?:(after:number)=>Promise<TaskLogPage>;
  searchAll?:(request:LogSearchRequest)=>Promise<LogSearchPage>;
  jumpLatest?:()=>void;
}

function findPositions(text:string,query:string):number[]{
  const result:number[]=[];
  if(query)for(let at=text.indexOf(query);at>=0;at=text.indexOf(query,at+query.length))result.push(at);
  return result;
}
// Limit DOM nodes, not search results: navigation still reaches every match.
function highlighted(text:string,query:string,positions:number[],active:number){
  if(!positions.length)return text;
  const parts:Array<string|React.ReactNode>=[];
  const start=Math.max(0,active-64),end=Math.min(positions.length,start+128);
  let cursor=0;
  for(let index=start;index<end;index++){
    const at=positions[index]!;
    parts.push(text.slice(cursor,at),<mark key={at} data-current={index===active}>{text.slice(at,at+query.length)}</mark>);
    cursor=at+query.length;
  }
  parts.push(text.slice(cursor));return parts;
}

/** Live and historical windows are separate: page navigation never moves
 * the live observer's cursor. Caller keys the reader by exact session/task. */
export function TaskLogReader({page,label,enabled=true,cacheTruncated,remoteTruncated,notice,catchup,readEarlier,readNext,searchAll,jumpLatest}:Props){
  const [historical,setHistorical]=useState<TaskLogPage|null>(null);
  const [loading,setLoading]=useState(false);
  const [error,setError]=useState('');
  const [pausedAt,setPausedAt]=useState<number|null>(null);
  const autoScroll=pausedAt===null;
  const [matchIndex,setMatchIndex]=useState(0);
  const [copyNotice,setCopyNotice]=useState('');
  const setFollowing=(value:boolean)=>setPausedAt(old=>value?null:old??page.next_offset);
  const [search,setSearch]=useState('');
  const [searchOpen,setSearchOpen]=useState(true);
  const [expanded,setExpanded]=useState(false);
  const searchRef=useRef<HTMLInputElement>(null);
  const expandRef=useRef<HTMLButtonElement>(null);
  const focusSearch=useRef(false);
  const resizedByUser=useRef(false);
  const fontSize=useReadingSize();
  const openSearch=()=>{
    if(searchOpen){searchRef.current?.focus();searchRef.current?.select();}
    else {focusSearch.current=true;setSearchOpen(true);}
  };
  useLayoutEffect(()=>{
    if(searchOpen&&focusSearch.current){focusSearch.current=false;searchRef.current?.focus();}
  },[searchOpen]);
  const [global,setGlobal]=useState<{positions:number[];count:number;scanned:number;end:number;complete:boolean;truncated:boolean}|null>(null);
  const [searching,setSearching]=useState(false);
  const [searchError,setSearchError]=useState('');
  const searchEpoch=useRef(0);
  const available=useRef(enabled);
  available.current=enabled;
  const cancelSearch=()=>{searchEpoch.current++;setSearching(false);};
  const runSearch=async()=>{
    if(!searchAll||!enabled||!search||searching)return;
    if(new TextEncoder().encode(search).length>256){setSearchError('关键词最多 256 UTF-8 字节。');return;}
    const generation=++searchEpoch.current, query=search;
    setGlobal(null);setSearchError('');setSearching(true);
    let offset=0,end:number|undefined,count=0,positions:number[]=[];
    const active=()=>alive.current&&generation===searchEpoch.current&&available.current;
    try{
      for(;;){
        const result=await searchAll({query,offset,end});
        if(!active())return;
        if(result.offset!==offset||!Number.isSafeInteger(result.end)||result.end<offset||
           (end!==undefined&&result.end!==end)||!Number.isSafeInteger(result.next_offset)||
           result.next_offset<offset||result.next_offset>result.end||
           (result.next_offset===offset&&offset!==result.end))throw new Error('搜索游标异常，无法确认完整结果');
        end=result.end;offset=result.next_offset;count+=result.matches.length;
        positions=[...positions,...result.matches.slice(0,Math.max(0,500-positions.length))];
        setGlobal({positions,count,scanned:offset,end,complete:offset===end,truncated:result.truncated});
        if(offset===end)break;
        await new Promise(resolve=>setTimeout(resolve,0));
        if(!active())return;
      }
    }catch(e){if(active())setSearchError(String(e));}
    finally{if(alive.current&&generation===searchEpoch.current)setSearching(false);}
  };
  const pre=useRef<HTMLPreElement>(null);
  const closeSearch=()=>{
    cancelSearch();setSearchOpen(false);setSearch('');setSearchError('');setGlobal(null);setMatchIndex(0);pre.current?.focus({preventScroll:true});
  };
  const toggleExpanded=()=>{
    resizedByUser.current=true;
    setExpanded(value=>!value);
  };
  useLayoutEffect(()=>{
    if(!resizedByUser.current)return;
    resizedByUser.current=false;
    if(expanded){
      pre.current?.focus({preventScroll:true});pre.current?.scrollIntoView?.({block:'nearest'});
    }else{
      expandRef.current?.focus();
    }
  },[expanded]);
  const epoch=useRef(0);
  const alive=useRef(true);
  useEffect(()=>{alive.current=true;return ()=>{alive.current=false;};},[]);
  const current=historical??page;
  useEffect(()=>{
    if(!historical&&autoScroll&&pre.current)pre.current.scrollTop=pre.current.scrollHeight;
  },[page.next_offset,page.data,autoScroll,historical]);
  const positions=useMemo(()=>findPositions(current.data,search),[current.data,search]);
  const activeMatch=Math.min(matchIndex,Math.max(0,positions.length-1));
  useEffect(()=>{
    const el=pre.current, mark=el?.querySelector('mark[data-current=true]');
    if(!el||!mark)return;
    const pane=el.getBoundingClientRect(),target=mark.getBoundingClientRect();
    if(target.top<pane.top)el.scrollTop+=target.top-pane.top;
    else if(target.bottom>pane.bottom)el.scrollTop+=target.bottom-pane.bottom;
  },[search,current.offset,activeMatch]);
  const copySelection=async()=>{
    const sel=window.getSelection();
    if(!sel?.rangeCount||sel.isCollapsed||!pre.current?.contains(sel.getRangeAt(0).commonAncestorContainer)){setCopyNotice('请先选中日志中的文字。');return;}
    try{await navigator.clipboard.writeText(sel.toString());if(alive.current)setCopyNotice('已复制选中日志。');}
    catch{if(alive.current)setCopyNotice('复制失败，可使用系统复制快捷键。');}
  };
  const load=async(read:()=>Promise<TaskLogPage>)=>{
    if(loading||!enabled)return;
    const seq=++epoch.current;
    setLoading(true);setError('');
    try{const result=await read();if(alive.current&&seq===epoch.current)setHistorical(result);}
    catch(e){if(alive.current&&seq===epoch.current)setError(String(e));}
    finally{if(alive.current&&seq===epoch.current)setLoading(false);}
  };
  const goLive=()=>{epoch.current++;setLoading(false);setHistorical(null);setFollowing(true);setError('');};
  return <div className="task-log-reader" data-expanded={expanded} onKeyDown={event=>{
    if(event.defaultPrevented||event.nativeEvent.isComposing)return;
    if((event.metaKey||event.ctrlKey)&&!event.shiftKey&&!event.altKey&&event.key.toLowerCase()==='f'){
      event.preventDefault();openSearch();
    }else if(event.key==='Escape'){
      if(searchOpen&&((event.target instanceof Element&&event.target.closest('.log-find'))||!!search||!!global)){event.preventDefault();event.stopPropagation();closeSearch();}
      else if(expanded){event.preventDefault();event.stopPropagation();toggleExpanded();}
    }
  }}>
    <pre ref={pre} role="region" tabIndex={0} aria-label={label} aria-keyshortcuts="Control+f Meta+f" style={{fontSize}} className="task-log-output" onScroll={e=>{
      if(historical)return;
      const el=e.currentTarget;
      setFollowing(el.scrollHeight-el.clientHeight-el.scrollTop<=4);
    }}>{current.data?highlighted(current.data,search,positions,activeMatch):(historical?'该区间无输出':'等待输出...')}</pre>
    <div className="log-tools" role="group" aria-label="日志阅读工具">
      {searchOpen?<div className="log-find"><Input className="filled-field" ref={searchRef} aria-label="查找当前日志" placeholder="查找日志" maxLength={256} value={search}
          prefix={<Search size={14} aria-hidden="true"/>}
          suffix={<IconButton size="xs" aria-label="关闭查找" tooltip="关闭查找（Esc）" onClick={closeSearch}><X size={14}/></IconButton>}
          onChange={e=>{cancelSearch();setGlobal(null);setSearchError('');setMatchIndex(0);setSearch(e.target.value);}}/></div>:<IconButton aria-label="查找当前日志" aria-keyshortcuts="Control+f Meta+f" tooltip="查找日志（Ctrl / ⌘ + F）" onClick={openSearch}><Search size={16}/></IconButton>}
      {readEarlier&&<IconButton aria-label={loading?'加载中…':'加载更早日志'} tooltip="加载更早日志" disabled={!enabled||loading||current.offset<=0} onClick={()=>void load(()=>readEarlier(current.offset))}><ArrowUpFromLine size={16}/></IconButton>}
      {jumpLatest&&<IconButton aria-label="跳到最新" tooltip="跳到最新" disabled={!enabled} onClick={()=>{goLive();jumpLatest();}}><ArrowDownToLine size={16}/></IconButton>}
      <Checkbox className="log-follow" checked={autoScroll} onChange={e=>setFollowing(e.target.checked)} label={<>实时滚动</>}/>
      <ReadingSize size={fontSize}/>
      <IconButton ref={expandRef} aria-pressed={expanded} aria-label={expanded?'还原阅读区':'放大阅读'} tooltip={expanded?'还原阅读区（Esc）':'放大阅读'} onClick={toggleExpanded}>{expanded?<Shrink size={16}/>:<Expand size={16}/>}</IconButton>
      <IconButton aria-label="复制选中内容" tooltip="复制选中内容" onMouseDown={e=>e.preventDefault()} onClick={()=>void copySelection()}><Copy size={16}/></IconButton>
    </div>
    {copyNotice&&<span role="status">{copyNotice}</span>}
    {(historical||pausedAt!==null&&page.next_offset>pausedAt||catchup||notice||error)&&<div className="log-tools">
      {pausedAt!==null&&page.next_offset>pausedAt&&!historical&&<Button size="sm" variant="secondary" onClick={goLive}>有新日志 · 继续跟随</Button>}
      {readNext&&historical&&<Button size="sm" variant="secondary" disabled={!enabled||loading||(current.total_output_bytes!=null&&current.next_offset>=current.total_output_bytes)} onClick={()=>void load(()=>readNext(current.next_offset))}>下一页</Button>}
      {historical&&<Button size="sm" variant="secondary" onClick={goLive}>返回实时日志</Button>}
      {catchup&&<span role="status">正在追赶日志…</span>}
      {notice&&<span role="status">{notice}</span>}
      {error&&<span role={feedbackRole(error)} className="break-all">{error}</span>}
    </div>}
    {search&&<div className="log-tools">
      <span role="status">当前窗口 {positions.length} 处匹配</span>
      {positions.length>0&&<span className="task-search-nav">
        <IconButton type="button" aria-label="上一处匹配" disabled={positions.length<2} onClick={()=>setMatchIndex((activeMatch-1+positions.length)%positions.length)}>↑</IconButton>
        <span>{activeMatch+1}/{positions.length}</span>
        <IconButton type="button" aria-label="下一处匹配" disabled={positions.length<2} onClick={()=>setMatchIndex((activeMatch+1)%positions.length)}>↓</IconButton>
      </span>}
      {searchAll&&<Button size="sm" variant="primary" disabled={!enabled||searching} onClick={()=>void runSearch()}>查找完整已保存日志</Button>}
      {searching&&<Button size="sm" variant="ghost" onClick={cancelSearch}>停止搜索</Button>}
    </div>}
    {searchError&&<p role={feedbackRole(searchError)} className="text-xs break-all">{searchError}</p>}
    {global&&<div className="space-y-1 text-xs">
      <p role="status">{global.complete?'已搜索完整快照':'搜索未完成'} · {global.scanned}/{global.end} B · {global.count} 处匹配{global.truncated?'（目标端已截断）':''}</p>
      {global.count>global.positions.length&&<p>仅列出前 {global.positions.length} 个定位结果，统计包含全部已扫描匹配。</p>}
      {readNext&&global.positions.length>0&&<div className="flex flex-wrap gap-1 max-h-28 overflow-auto">{global.positions.map(position=><Button key={position} size="sm" variant="secondary" disabled={!enabled||loading} onClick={()=>void load(()=>readNext(position))}>定位 {position} B</Button>)}</div>}
    </div>}
    {(remoteTruncated||current.truncated)&&<p role="status" className="text-xs text-[var(--warning-text)]">目标端输出已达到保存上限；无法追溯被截断的内容。</p>}
    {(cacheTruncated||page.offset>0)&&<p role="status" className="text-xs text-[var(--warning-text)]">本机仅显示日志窗口；授权有效时可加载更早内容。</p>}
    <p className="text-xs text-[var(--text-secondary)]">{historical?'较早日志':'当前日志'} · {current.offset}–{current.next_offset} B{current.total_output_bytes!=null?' / '+current.total_output_bytes+' B':''}</p>
    {current.total_output_bytes!=null&&current.next_offset<current.total_output_bytes&&<p className="text-xs text-[var(--text-secondary)]">后续日志尚未显示。</p>}
  </div>
}
