import {AppTooltip} from '../../components/AppTooltip';
import {useCallback,useEffect,useRef,useState} from 'react';
import {CornerDownLeft,Eraser,Power,RefreshCw,Settings2,Terminal as TerminalIcon} from 'lucide-react';
import {Button,IconButton,Input,Textarea} from '../../components/ui';
import {ReadingSize,useReadingSize} from '../../components/ReadingSize';
import {describeDesktopError} from '../../lib/desktopFeedback';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {TerminalState} from '../../lib/types';
import {TerminalTextFilter} from './terminalText';

const MAX_DISPLAY=64*1024;
// Sidebar navigation can destroy the whole workbench. Keep only a session key
// for each actual attempt in this app lifetime so an ordinary remount never
// starts another shell. No output, credentials or permission is retained.
const attemptedSessions=new Set<string>();
const encode=(bytes:Uint8Array)=>btoa(Array.from(bytes,b=>String.fromCharCode(b)).join(''));
const decode=(data:string)=>Uint8Array.from(atob(data),c=>c.charCodeAt(0));
const errorTitle=(error:unknown)=>describeDesktopError(error).title;
type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteTerminal'>;disabled:boolean;visible?:boolean;sessionKey?:string;autoOpenAllowed?:boolean;connected?:boolean;openDisabled?:boolean;inputDisabled?:boolean;closeDisabled?:boolean};
type OwnedTerminal={id:string;state:TerminalState};

export function TerminalWorkspace({bridge,disabled,visible=true,sessionKey,autoOpenAllowed=true,connected=true,openDisabled=false,inputDisabled=false,closeDisabled=false}:Props){
  const fontSize=useReadingSize();
  const [terminal,setTerminal]=useState<OwnedTerminal|null>(null);
  const [cols,setCols]=useState(80);
  const [rows,setRows]=useState(24);
  const [line,setLine]=useState('');
  const [display,setDisplay]=useState({text:'',truncated:false});
  const [notice,setNotice]=useState('');
  const [busy,setBusy]=useState<'open'|'input'|'resize'|'close'|null>(null);
  const activeId=useRef<string|null>(null);
  const attempted=useRef(!!sessionKey&&attemptedSessions.has(sessionKey));
  const flight=useRef(false);
  const alive=useRef(false);
  const cursor=useRef(0);
  const decoder=useRef(new TextDecoder());
  const filter=useRef(new TerminalTextFilter());
  const lineEnding=useRef<'lf'|'cr'>('lf');
  const latest=useRef({bridge,disabled,visible,connected,openDisabled,inputDisabled,closeDisabled});
  latest.current={bridge,disabled,visible,connected,openDisabled,inputDisabled,closeDisabled};
  const dimensions=Number.isInteger(cols)&&cols>=1&&cols<=500&&Number.isInteger(rows)&&rows>=1&&rows<=200;
  const inputLine=()=>{const eol=lineEnding.current==='cr'?'\r':'\n';return new TextEncoder().encode(line.replace(/\r\n|\r|\n/g,eol)+eol);};
  // Component ownership is keyed by the exact session in RemoteWorkspace. React
  // StrictMode/repeated snapshots must not duplicate a pending open or close a
  // healthy terminal merely because the bridge facade object was recreated.
  useEffect(()=>{
    alive.current=true;
    return ()=>{
      alive.current=false;
      const id=activeId.current;
      activeId.current=null;
      if(id)void latest.current.bridge.remoteTerminal({operation:'close',body:{terminal_id:id}}).catch(()=>{});
    };
  },[]);
  const id=terminal?.id;
  const state=terminal?.state;
  useEffect(()=>{
    if(!visible||!connected||!id||state!=='running')return;
    let cancelled=false;
    let timer:ReturnType<typeof setTimeout>|undefined;
    const poll=async()=>{
      try{
        const result=await latest.current.bridge.remoteTerminal({operation:'read',body:{terminal_id:id,cursor:cursor.current,limit:24576}});
        if(cancelled||activeId.current!==id)return;
        if(!('data_b64' in result)||result.terminal_id!==id)throw new Error('终端回执不匹配');
        const bytes=decode(result.data_b64);
        if(!Number.isSafeInteger(result.start_offset)||!Number.isSafeInteger(result.next_offset)||!Number.isSafeInteger(result.produced_offset)||
          result.start_offset<cursor.current||result.gap!==(result.start_offset>cursor.current)||
          bytes.length>24576||result.next_offset!==result.start_offset+bytes.length||result.next_offset>result.produced_offset)
          throw new Error('终端输出回执无效');
        let prefix='';
        if(result.gap){
          prefix='\n[远程输出丢失 '+(result.start_offset-cursor.current)+' 字节]\n';
          decoder.current=new TextDecoder();filter.current.reset();
        }
        cursor.current=result.next_offset;
        const drained=result.state!=='running'&&result.next_offset===result.produced_offset;
        const text=prefix+filter.current.write(decoder.current.decode(bytes,{stream:!drained}),drained);
        if(text)setDisplay(previous=>{
          const merged=previous.text+text;
          return {text:merged.length>MAX_DISPLAY?merged.slice(-MAX_DISPLAY):merged,truncated:previous.truncated||merged.length>MAX_DISPLAY};
        });
        if(drained){
          setTerminal({id,state:result.state});
          if(result.state==='cleanup_unknown')setNotice('终端状态待确认，请核实关闭。');
          else if(result.state==='exited'&&result.exit_code!==null&&result.exit_code!==0)setNotice('退出码 '+result.exit_code);
          return;
        }
        timer=setTimeout(()=>void poll(),125);
      }catch(e){
        if(!cancelled&&activeId.current===id){setTerminal({id,state:'cleanup_unknown'});setNotice('输出未确认 · '+errorTitle(e));}
      }
    };
    timer=setTimeout(()=>void poll(),0);
    return ()=>{cancelled=true;if(timer)clearTimeout(timer);};
  },[id,state,connected,visible]);

  const open=useCallback(async()=>{
    const scope=latest.current;
    if(flight.current||activeId.current||!scope.visible||scope.disabled||!scope.connected||scope.openDisabled||!dimensions)return;
    attempted.current=true;if(sessionKey)attemptedSessions.add(sessionKey);flight.current=true;setBusy('open');setNotice('');
    const newId=crypto.randomUUID();
    const cleanup=()=>void scope.bridge.remoteTerminal({operation:'close',body:{terminal_id:newId}}).catch(()=>{});
    try{
      const response=await scope.bridge.remoteTerminal({operation:'open',body:{terminal_id:newId,cols,rows}});
      if(response.terminal_id!==newId||!('state' in response)||response.state!=='running'||!('cols' in response)||response.cols!==cols||response.rows!==rows)throw new Error('终端打开回执无效');
      if(!alive.current){cleanup();return;}
      activeId.current=newId;cursor.current=0;decoder.current=new TextDecoder();filter.current.reset();
      if(!latest.current.connected){setTerminal({id:newId,state:'cleanup_unknown'});setNotice('连接已中断，终端状态待确认。');return;}
      lineEnding.current='line_ending' in response&&response.line_ending==='cr'?'cr':'lf';
      setDisplay({text:'',truncated:false});setLine('');setTerminal({id:newId,state:'running'});
    }catch(e){
      const failure=describeDesktopError(e);
      // Only an explicit rejection/unavailable precondition may be retried
      // manually. A lost/malformed receipt might have launched the exact PTY.
      const rejected=failure.code==='PERMISSION_DENIED'||failure.code==='CAPABILITY_UNAVAILABLE'||failure.code==='INVALID_ARGUMENT';
      if(!alive.current){if(!rejected)cleanup();return;}
      if(!rejected){activeId.current=newId;setTerminal({id:newId,state:'cleanup_unknown'});}
      setNotice(rejected?failure.title:'开启未确认 · '+failure.title+'。请先核实关闭。');
    }finally{flight.current=false;if(alive.current)setBusy(null);}
  },[cols,rows,dimensions,sessionKey]);
  useEffect(()=>{
    if(!attempted.current&&autoOpenAllowed&&visible&&connected&&!disabled&&!openDisabled)void open();
  },[visible,connected,disabled,openDisabled,autoOpenAllowed,open]);

  const send=async(bytes:Uint8Array)=>{
    if(!id||activeId.current!==id||state!=='running'||flight.current||disabled||inputDisabled||!visible||!connected)return;
    if(!bytes.length||bytes.length>8192){setNotice('单次输入限制 8192 字节');return;}
    flight.current=true;setBusy('input');
    try{
      const result=await bridge.remoteTerminal({operation:'input',body:{terminal_id:id,data_b64:encode(bytes)}});
      if(!('accepted_bytes' in result)||result.terminal_id!==id||result.accepted_bytes!==bytes.length)throw new Error('输入队列回执不匹配');
      if(alive.current&&activeId.current===id){setNotice('');setLine('');}
    }catch(e){if(alive.current&&activeId.current===id)setNotice('输入未确认，请先核实输出 · '+errorTitle(e));}
    finally{flight.current=false;if(alive.current)setBusy(null);}
  };
  const resize=async()=>{
    if(!id||activeId.current!==id||flight.current||disabled||inputDisabled||!connected||!dimensions||state!=='running')return;
    flight.current=true;setBusy('resize');
    try{
      const reply=await bridge.remoteTerminal({operation:'resize',body:{terminal_id:id,cols,rows}});
      if(reply.terminal_id!==id||!('cols' in reply)||reply.cols!==cols||reply.rows!==rows)throw new Error('终端尺寸回执不匹配');
      if(alive.current&&activeId.current===id)setNotice('');
    }catch(e){if(alive.current&&activeId.current===id)setNotice('尺寸未确认 · '+errorTitle(e));}
    finally{flight.current=false;if(alive.current)setBusy(null);}
  };
  const close=async()=>{
    if(!id||activeId.current!==id||flight.current||closeDisabled)return false;
    flight.current=true;setBusy('close');
    try{
      const result=await bridge.remoteTerminal({operation:'close',body:{terminal_id:id}});
      if(result.terminal_id!==id||!('state' in result)||result.state!=='closed')throw new Error('目标端关闭回执无效');
      if(alive.current&&activeId.current===id){activeId.current=null;setTerminal(null);setNotice('');}
      return true;
    }catch(e){
      if(alive.current&&activeId.current===id){setTerminal({id,state:'cleanup_unknown'});setNotice('关闭未确认，请核实目标端或断开协助 · '+errorTitle(e));}
      return false;
    }finally{flight.current=false;if(alive.current)setBusy(null);}
  };
  const outputRef=useRef<HTMLPreElement>(null);
  const inputRef=useRef<HTMLTextAreaElement>(null);
  useEffect(()=>{
    if(visible&&id&&state==='running'&&inputRef.current?.offsetParent)inputRef.current.focus();
  },[id,state,visible]);
  useEffect(()=>{if(outputRef.current&&visible)outputRef.current.scrollTop=outputRef.current.scrollHeight;},[display,visible]);
  const canInput=!!id&&state==='running'&&!busy&&!disabled&&!inputDisabled&&connected&&visible;
  const canOpen=visible&&connected&&!disabled&&!openDisabled&&dimensions&&!busy;
  const status=busy==='open'?'连接中':busy==='close'?'关闭中':state==='cleanup_unknown'?'状态待确认':!connected?'连接不可用':state==='running'?(inputDisabled?'已暂停':'已连接'):state==='exited'?'已退出':!attempted.current?(canOpen?(autoOpenAllowed?'连接中':'待核实'):'暂不可用'):'未连接';
  const tone=state==='cleanup_unknown'?'warning':state==='running'&&connected&&!inputDisabled?'online':busy==='open'?'waiting':'offline';
  return <section aria-label="命令行" className="remote-console">
    <div className="remote-console-surface">
      <header className="remote-console-toolbar">
        <div className="remote-console-state" role="status" data-tone={tone}><TerminalIcon aria-hidden="true" size={15}/><i aria-hidden="true"/><span>{id?'远程终端':'命令行'}</span><span className="remote-console-status-label">{status}</span></div>
        <div className="remote-console-controls">
          <Button size="sm" variant="ghost" disabled={!canInput} onClick={()=>void send(Uint8Array.of(3))}>Ctrl+C</Button>
          <Button size="sm" variant="ghost" disabled={!canInput} onClick={()=>void send(Uint8Array.of(4))}>Ctrl+D</Button>
          <IconButton aria-label="清屏显示" tooltip="清屏显示" onClick={()=>setDisplay({text:'',truncated:false})}><Eraser size={15}/></IconButton>
          <details className="remote-console-settings"><AppTooltip content="设置"><summary aria-label="设置"><Settings2 size={15} aria-hidden="true"/><span>设置</span></summary></AppTooltip>
            <div className="remote-console-settings-content">
              <label>列数<Input aria-label="终端列数" type="number" min="1" max="500" value={cols} onChange={e=>setCols(Number(e.target.value))}/></label>
              <label>行数<Input aria-label="终端行数" type="number" min="1" max="200" value={rows} onChange={e=>setRows(Number(e.target.value))}/></label>
              <ReadingSize size={fontSize}/>
              {id&&<Button variant="secondary" size="sm" disabled={!canInput||!dimensions} onClick={()=>void resize()}>调整尺寸</Button>}
            </div>
          </details>
          {id?<>{(state==='exited'||state==='closed')&&<IconButton tooltip="重新连接终端" aria-label="重新连接终端" disabled={!canOpen||closeDisabled} onClick={()=>void close().then(confirmed=>{if(confirmed)void open();})}><RefreshCw size={16}/></IconButton>}<IconButton tooltip={state==='cleanup_unknown'?'核实关闭终端':'关闭远程终端'} aria-label={state==='cleanup_unknown'?'核实关闭终端':'关闭远程终端'} className="remote-console-stop" disabled={!!busy||closeDisabled} onClick={()=>void close()}><Power size={16}/></IconButton></>:(attempted.current||!autoOpenAllowed)&&<IconButton tooltip={attempted.current?'重新连接终端':'连接终端'} aria-label={attempted.current?'重新连接终端':'连接终端'} disabled={!canOpen} onClick={()=>void open()}><RefreshCw size={16}/></IconButton>}
        </div>
      </header>
      <pre ref={outputRef} style={{fontSize}} aria-label="真实终端输出" className="remote-console-output font-mono" tabIndex={0}>{display.text}</pre>
      {display.truncated&&<p className="remote-console-meta">旧输出已截断</p>}
      {notice&&<p role="alert" className="remote-console-notice">{notice}</p>}
      <form className="remote-console-command" onSubmit={e=>{e.preventDefault();void send(inputLine());}}>
        <span aria-hidden="true" className="remote-console-cursor">›</span>
        <Textarea ref={inputRef} aria-label="终端输入" placeholder={canInput?'输入命令，Enter 执行':''} style={{fontSize}} className="remote-console-input font-mono" rows={1} disabled={!canInput} value={line} onChange={e=>setLine(e.target.value)} onKeyDown={e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.nativeEvent.isComposing){e.preventDefault();if(!e.repeat)void send(inputLine());}}}/>
        <Button type="submit" size="sm" variant="primary" disabled={!canInput} aria-label="发送输入行" tooltip="执行"><CornerDownLeft size={15}/>执行</Button>
      </form>
    </div>
  </section>;
}
