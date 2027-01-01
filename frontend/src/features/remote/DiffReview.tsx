import {Disclosure} from '../../components/Disclosure';
import {Checkbox,List as WiiList,SegmentedControl} from '@weimin96/wiui';
import {memo,useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Columns2, List} from 'lucide-react';
import {lineDiff,splitDiffRows,type DiffLine} from './lineDiff';
import {Button} from '../../components/ui';
import {ReadingSize,useReadingSize} from '../../components/ReadingSize';
import './file-workspace.css';

export interface DiffFile {path:string;before:string|null;after:string|null;beforeKnown?:boolean}
const PAGE=200;
const kindLabel=(file:DiffFile)=>file.beforeKnown===false?'待核实':file.before===null?'新增':file.after===null?'删除':file.before===file.after?'未变更':'修改';
const FileStat=memo(function FileStat({before,after}:{before:string|null;after:string|null}){
  const {added,removed}=useMemo(()=>lineDiff(before,after),[before,after]);
  return <small aria-label={`新增 ${added} 行，删除 ${removed} 行`}>+{added} / −{removed}</small>;
});
function contextLines(lines:DiffLine[],changesOnly:boolean){
  if(!changesOnly)return lines;
  const indices=new Set<number>();
  lines.forEach((line,i)=>{
    if(line.kind!=='context')for(let j=Math.max(0,i-3);j<=Math.min(lines.length-1,i+3);j++)indices.add(j);
  });
  return lines.filter((_,i)=>indices.has(i));
}
function boundaries(changed:boolean[]){
  return changed.flatMap((isChange,index)=>isChange && !changed[index-1]?[index]:[]);
}
type Position={path:string;page:number;change:number|null};
export function DiffReview({files}:{files:DiffFile[]}){
  const fontSize=useReadingSize();
  const [selected,setSelected]=useState<string|null>(null);
  const [layout,setLayout]=useState<'split'|'unified'|null>(null);
  const [wide,setWide]=useState(false);
  const [horizontalRail,setHorizontalRail]=useState(false);
  const [onlyChanges,setOnlyChanges]=useState(false);
  const [positions,setPositions]=useState<Record<string,Position>>({});
  const offsets=useRef(new Map<string,{path:string;top:number}>());
  const root=useRef<HTMLDivElement>(null);
  const viewport=useRef<HTMLDivElement>(null);
  const file=files.find(f=>f.path===selected)??files[0];
  const hasFile=!!file;
  useLayoutEffect(()=>{
    const node=root.current;
    if(!node||typeof ResizeObserver==='undefined')return;
    const resized=()=>{setWide(node.clientWidth>=850);setHorizontalRail(node.clientWidth<=650)};
    resized();
    const observer=new ResizeObserver(resized);
    observer.observe(node);
    return ()=>observer.disconnect();
  },[hasFile]);
  // A user's explicit mode always wins. Otherwise use the panel width, including inside an approval dialog.
  const split=layout?layout==='split':wide;
  const diff=useMemo(()=>file&&file.beforeKnown!==false?lineDiff(file.before,file.after):null,[file]);
  const visible=useMemo(()=>contextLines(diff?.lines??[],onlyChanges),[diff,onlyChanges]);
  const paired=useMemo(()=>split?splitDiffRows(visible):[],[split,visible]);
  const count=split?paired.length:visible.length;
  const total=Math.max(1,Math.ceil(count/PAGE));
  const changes=useMemo(()=>boundaries(split?paired.map(row=>row.old?.kind==='remove'||row.next?.kind==='add'):visible.map(line=>line.kind!=='context')),[paired,visible,split]);
  const viewKey=JSON.stringify([file?.path??'',split,onlyChanges]);
  const position=positions[viewKey];
  const page=Math.min(position?.page??0,total-1);
  const change=position?.change??null;
  const scrollKey=viewKey+':'+page;
  const pendingFocusRow=useRef<number|null>(null);
  useLayoutEffect(()=>{
    const box=viewport.current;
    if(!box)return;
    if(pendingFocusRow.current!==null){
      const row=box.querySelector<HTMLElement>(`[data-diff-row="${pendingFocusRow.current}"]`);
      if(row)box.scrollTop+=row.getBoundingClientRect().top-box.getBoundingClientRect().top-box.clientHeight*0.25;
      pendingFocusRow.current=null;
    }else box.scrollTop=offsets.current.get(scrollKey)?.top??0;
  },[scrollKey,position]);
  // Only retain navigation within this review; avoid growing a cache of prior plan paths.
  useEffect(()=>{
    const known=new Set(files.map(entry=>entry.path));
    if(Object.values(positions).some(p=>!known.has(p.path))){
      setPositions(previous=>Object.fromEntries(Object.entries(previous).filter(([,p])=>known.has(p.path))));
    }
    for(const [key,offset] of offsets.current)if(!known.has(offset.path))offsets.current.delete(key);
  },[files,positions]);
  function move(pageNumber:number,index:number|null=null){
    if(!file)return;
    if(index!==null)pendingFocusRow.current=changes[index]??null;
    setPositions(old=>({...old,[viewKey]:{path:file.path,page:pageNumber,change:index}}));
  }
  const jump=(i:number)=>move(Math.floor(changes[i]!/PAGE),i);
  const prev=change!==null?change-1:changes.reduce((last,row,index)=>row<page*PAGE?index:last,-1);
  const next=change!==null?change+1:changes.findIndex(row=>row>=page*PAGE);
  if(!file)return <p className="text-sm text-[var(--text-secondary)]">暂无变更文件。</p>;
  return <div ref={root} className="diff-review" aria-label="逐行变更审阅">
    <div className="diff-layout">
      <nav aria-label="变更文件" className="diff-files">
        <WiiList.Root className="diff-file-list" density="compact" orientation={horizontalRail?'horizontal':'vertical'} dividers>
          {files.map(f=><WiiList.Item key={f.path} selected={file.path===f.path} aria-label={kindLabel(f)+' '+f.path} aria-current={file.path===f.path?'true':undefined}
            className="diff-file-row" onClick={()=>setSelected(f.path)}>
            <WiiList.Content><WiiList.Title wrap>{f.path}</WiiList.Title><WiiList.Meta>{kindLabel(f)}{f.beforeKnown!==false&&<> · <FileStat before={f.before} after={f.after}/></>}</WiiList.Meta></WiiList.Content>
          </WiiList.Item>)}
        </WiiList.Root>
      </nav>
      <div className="diff-pane">
        <header className="diff-title flex-wrap"><strong>{file.path}</strong><ReadingSize size={fontSize}/>{diff&&<span aria-label="变更行统计">+{diff.added} / −{diff.removed}</span>}</header>
        {file.beforeKnown===false?<div className="diff-note"><p>原版本尚未获取；以下仅为计划中的新内容，目标端完整差异以实际审阅为准。</p><pre style={{fontSize}}>{file.after??'拟删除文件'}</pre></div>:diff&&<>
          <div className="diff-actions">
            <SegmentedControl aria-label="差异视图" size="sm" value={split?'split':'unified'}
              options={[{value:'unified',label:'统一视图',icon:<List size={15}/>},{value:'split',label:'并排对照',icon:<Columns2 size={15}/> }]}
              onValueChange={value=>{if(value==='unified'||value==='split')setLayout(value)}}/>
            <Checkbox checked={onlyChanges} onChange={e=>setOnlyChanges(e.target.checked)} label={<>只看变更及上下文</>}/>
          </div>
          {onlyChanges&&<p className="diff-hint">保留变更前后三行，其他未修改行省略；行号仍为真实原文位置。</p>}
          {diff.coarse&&<p className="diff-hint">大段变更按完整替换展示，未计算最小行差异。</p>}
          <div ref={viewport} className="diff-code" style={{fontSize}} role="table" tabIndex={0} aria-label="文件逐行差异" onScroll={event=>offsets.current.set(scrollKey,{path:file.path,top:event.currentTarget.scrollTop})}>
            {split&&<div role="row" className="diff-columns diff-head"><span role="columnheader">原版本</span><span role="columnheader">修改后</span></div>}
            {split?paired.slice(page*PAGE,(page+1)*PAGE).map((row,i)=><div role="row" key={page*PAGE+i} data-diff-row={page*PAGE+i} className="diff-columns">
              <SplitCell line={row.old} side="old"/><SplitCell line={row.next} side="next"/>
            </div>):visible.slice(page*PAGE,(page+1)*PAGE).map((line,i)=><div role="row" key={page*PAGE+i} data-diff-row={page*PAGE+i} data-kind={line.kind} className="diff-unified">
              <span role="cell" className="diff-num">{line.oldLine??''}</span><span role="cell" className="diff-num">{line.newLine??''}</span>
              <span role="cell" className="diff-sign" aria-label={line.kind==='add'?'新增':line.kind==='remove'?'删除':'不变'}>{sign(line)}</span>
              <code role="cell">{renderLine(line.text)}</code>
            </div>)}
            {!visible.length&&<p className="diff-hint">{onlyChanges?'没有变更行':'空文件，无文本行。'}</p>}
          </div>
          {changes.length>0&&<div className="diff-paging" aria-label="变更定位">
            <Button variant="ghost" size="sm" onClick={()=>jump(0)}>首处变更</Button>
            <Button variant="ghost" size="sm" disabled={prev<0} onClick={()=>jump(prev)}>上一处变更</Button>
            <Button variant="ghost" size="sm" disabled={next<0||next>=changes.length} onClick={()=>jump(next)}>下一处变更</Button>
            <span role="status">{change!==null&&change<changes.length?`第 ${change+1} / ${changes.length} 处`:`共 ${changes.length} 处`}</span>
          </div>}
          {!diff.added&&!diff.removed&&<p className="diff-hint">内容无变化</p>}
          {total>1&&<div className="diff-paging"><Button variant="ghost" size="sm" disabled={page===0} onClick={()=>move(page-1)}>上一页</Button><span>{page+1} / {total}</span><Button variant="ghost" size="sm" disabled={page===total-1} onClick={()=>move(page+1)}>下一页</Button></div>}
          <Disclosure className="diff-originals" label="查看完整原文和新内容"><div className="diff-original-grid"><section>原内容<pre style={{fontSize}}>{file.before??'（不存在）'}</pre></section><section>新内容<pre style={{fontSize}}>{file.after??'（删除）'}</pre></section></div></Disclosure>
        </>}
      </div>
    </div>
  </div>;
}
function sign(line:DiffLine){return line.kind==='remove'?'−':line.kind==='add'?'+':' ';}
function renderLine(text:string){
  const crlf=text.endsWith('\r\n');
  return <>{text.replace(/\r?\n$/,'')}{crlf?<span className="diff-eol"> ⟨CRLF⟩</span>:!text.endsWith('\n')?<span className="diff-eol"> ⟨无行尾换行⟩</span>:null}</>;
}
function SplitCell({line,side}:{line:DiffLine|null;side:'old'|'next'}){
  return <div role="cell" data-kind={line?.kind} className="diff-half">
    <span className="diff-num">{side==='old'?line?.oldLine:line?.newLine}</span>
    <span className="diff-sign" aria-label={line?.kind==='remove'?'删除':line?.kind==='add'?'新增':undefined}>{line?sign(line):''}</span>
    <code>{line&&renderLine(line.text)}</code>
  </div>;
}
