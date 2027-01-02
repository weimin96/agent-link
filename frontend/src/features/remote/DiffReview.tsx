import {Disclosure} from '../../components/Disclosure';
import {Checkbox,DiffViewer,List as WiiList,SegmentedControl,type DiffViewerProps} from '@weimin96/wiui';
import '@weimin96/wiui/styles/diff-viewer.css';
import {memo,useEffect,useLayoutEffect,useMemo,useRef,useState} from 'react';
import {Columns2, List} from 'lucide-react';
import {lineDiff} from './lineDiff';
import {ReadingSize,useReadingSize} from '../../components/ReadingSize';
import './file-workspace.css';

export interface DiffFile {path:string;before:string|null;after:string|null;beforeKnown?:boolean}
const PAGE=200;
const kindLabel=(file:DiffFile)=>file.beforeKnown===false?'待核实':file.before===null?'新增':file.after===null?'删除':file.before===file.after?'未变更':'修改';
const FileStat=memo(function FileStat({before,after}:{before:string|null;after:string|null}){
  const {added,removed}=useMemo(()=>lineDiff(before,after),[before,after]);
  return <small aria-label={`新增 ${added} 行，删除 ${removed} 行`}>+{added} / −{removed}</small>;
});
type ViewerPosition=NonNullable<DiffViewerProps['position']>;
type Position=ViewerPosition&{path:string};
const initialPosition:ViewerPosition={page:0,changeIndex:null};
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
  const lines=useMemo(()=>diff?.lines.map(({kind,...line})=>({...line,type:kind}))??[],[diff]);
  const viewKey=JSON.stringify([file?.path??'',split,onlyChanges]);
  const position=positions[viewKey]??initialPosition;
  const scrollKey=viewKey+':'+position.page;
  const pendingJump=useRef(false);
  useLayoutEffect(()=>{
    const box=viewport.current;
    if(!box)return;
    // The shared viewer positions explicit jumps. Restoring a saved view takes
    // precedence when switching files, mode or context filter.
    if(pendingJump.current){pendingJump.current=false;return;}
    box.scrollTop=offsets.current.get(scrollKey)?.top??0;
  },[scrollKey,position]);
  // Only retain navigation within this review; avoid growing a cache of prior plan paths.
  useEffect(()=>{
    const known=new Set(files.map(entry=>entry.path));
    if(Object.values(positions).some(p=>!known.has(p.path))){
      setPositions(previous=>Object.fromEntries(Object.entries(previous).filter(([,p])=>known.has(p.path))));
    }
    for(const [key,offset] of offsets.current)if(!known.has(offset.path))offsets.current.delete(key);
  },[files,positions]);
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
          <DiffViewer lines={lines} fileName={file.path} lineEndings="included" view={split?'split':'unified'}
            showHeader={false} inlineDiff={false} navigation pageSize={PAGE} showChangesToggle={false} changesOnly={onlyChanges}
            position={position} onPositionChange={next=>{pendingJump.current=next.changeIndex!==null;setPositions(old=>({...old,[viewKey]:{path:file.path,...next}}));}}
            viewportRef={viewport} viewportLabel="文件逐行差异" onViewportScroll={event=>offsets.current.set(scrollKey,{path:file.path,top:event.currentTarget.scrollTop})}
            className="diff-review-viewer" style={{fontSize}}/>
          {!diff.added&&!diff.removed&&<p className="diff-hint">内容无变化</p>}
          <Disclosure className="diff-originals" label="查看完整原文和新内容"><div className="diff-original-grid"><section>原内容<pre style={{fontSize}}>{file.before??'（不存在）'}</pre></section><section>新内容<pre style={{fontSize}}>{file.after??'（删除）'}</pre></section></div></Disclosure>
        </>}
      </div>
    </div>
  </div>;
}
