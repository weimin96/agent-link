import {Popover,StatusIndicator,Toolbar} from '@weimin96/wiui';
import '@weimin96/wiui/styles/popover.css';
import '@weimin96/wiui/styles/toolbar.css';
import {lazy,Suspense,useCallback,useEffect,useLayoutEffect,useRef,useState} from 'react';
import {Eraser,Power,RefreshCw,Settings2,Terminal as TerminalIcon} from 'lucide-react';
import {Button,IconButton} from '../../components/ui';
import {ReadingSize,useReadingSize} from '../../components/ReadingSize';
import {describeDesktopError} from '../../lib/desktopFeedback';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {TerminalState} from '../../lib/types';
import type {TerminalHandle} from '@weimin96/wiui/terminal';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import {TerminalReadPolicy,TERMINAL_MAX_READ} from './terminalReadPolicy';

const NativeTerminalViewport=lazy(()=>import('./NativeTerminalViewport'));
const MAX_INPUT=8192;
const MAX_READ=TERMINAL_MAX_READ;
// Retain attempts, never credentials or input/output, across workbench remounts.
const attemptedSessions=new Set<string>();
const encode=(bytes:Uint8Array)=>btoa(Array.from(bytes,b=>String.fromCharCode(b)).join(''));
const decode=(data:string)=>Uint8Array.from(atob(data),c=>c.charCodeAt(0));
const errorTitle=(error:unknown)=>describeDesktopError(error).title;
type Props={bridge:Pick<RemoteWorkspaceBridge,'remoteTerminal'>;disabled:boolean;visible?:boolean;sessionKey?:string;autoOpenAllowed?:boolean;connected?:boolean;openDisabled?:boolean;inputDisabled?:boolean;closeDisabled?:boolean};
type OwnedTerminal={id:string;state:TerminalState};
type Dimensions={cols:number;rows:number};
type ConfirmedDimensions=Dimensions&{terminalId:string};
type Flight='open'|'input'|'resize'|'close';
const validSize=({cols,rows}:Dimensions)=>Number.isInteger(cols)&&cols>=1&&cols<=500&&Number.isInteger(rows)&&rows>=1&&rows<=200;
const sameSize=(a:Dimensions|null,b:Dimensions|null)=>!!a&&!!b&&a.cols===b.cols&&a.rows===b.rows;
const validState=(state:unknown):state is TerminalState=>state==='running'||state==='exited'||state==='closed'||state==='cleanup_unknown';

export function TerminalWorkspace(props:Props){
  // Scope retained display/ownership and late replies to the exact session,
  // even when a host reuses this workspace element for a different peer.
  return <TerminalSessionWorkspace key={props.sessionKey??''} {...props}/>;
}
function TerminalSessionWorkspace({bridge,disabled,visible=true,sessionKey,autoOpenAllowed=true,connected=true,openDisabled=false,inputDisabled=false,closeDisabled=false}:Props){
  const fontSize=useReadingSize();
  const [mounted,setMounted]=useState(visible);
  const [ready,setReady]=useState(false);
  const [measured,setMeasured]=useState(false);
  const [viewportFailure,setViewportFailure]=useState(false);
  const [viewportEpoch,setViewportEpoch]=useState(0);
  const [confirmedSize,setConfirmedSize]=useState<ConfirmedDimensions|null>(null);
  const [terminal,setTerminal]=useState<OwnedTerminal|null>(null);
  const [notice,setNotice]=useState('');
  const [inputFailure,setInputFailure]=useState('');
  const [busy,setBusy]=useState<Flight|null>(null);
  const emulator=useRef<TerminalHandle>(null);
  const owned=useRef<OwnedTerminal|null>(null);
  const attempted=useRef(!!sessionKey&&attemptedSessions.has(sessionKey));
  const flight=useRef<Flight|null>(null);
  const alive=useRef(false);
  const cursor=useRef(0);
  const readFlight=useRef(false);
  const wakeRead=useRef<()=>void>(()=>{});
  const decoder=useRef(new TextDecoder());
  const failed=useRef(false);
  const pending=useRef<Uint8Array[]>([]);
  const pendingBytes=useRef(0);
  const inflightBytes=useRef(0);
  const inputTimer=useRef<ReturnType<typeof setTimeout>|null>(null);
  const resizeTimer=useRef<ReturnType<typeof setTimeout>|null>(null);
  const latestSize=useRef<Dimensions>({cols:80,rows:24});
  const dimensionEpoch=useRef(0);
  const reportedSize=useRef<Dimensions|null>(null);
  const requestedSize=useRef<Dimensions|null>(null);
  const latest=useRef({bridge,disabled,visible,connected,openDisabled,inputDisabled,closeDisabled});
  latest.current={bridge,disabled,visible,connected,openDisabled,inputDisabled,closeDisabled};
  const updateOwned=useCallback((next:OwnedTerminal|null)=>{owned.current=next;setTerminal(next);},[]);
  const discardPending=useCallback(()=>{
    if(inputTimer.current){clearTimeout(inputTimer.current);inputTimer.current=null;}
    const count=pendingBytes.current;pending.current=[];pendingBytes.current=0;
    return count;
  },[]);
  const cancelResize=useCallback(()=>{
    if(resizeTimer.current){clearTimeout(resizeTimer.current);resizeTimer.current=null;}
    requestedSize.current=null;
  },[]);
  const permitted=useCallback(()=>{
    const scope=latest.current;
    return alive.current&&owned.current?.state==='running'&&scope.visible&&scope.connected&&!scope.disabled&&!scope.inputDisabled&&!failed.current&&flight.current!=='close'&&flight.current!=='open';
  },[]);
  // Both keystrokes and resizes share one ordered writer. A slow target may
  // queue at most 8 KiB (including in-flight bytes), never unbounded promises.
  // A lost ACK is ambiguous; never resend it or continue queued commands.
  const pump=useRef<()=>void>(()=>{});
  const scheduleInput=useCallback(()=>{
    if(inputTimer.current||!pendingBytes.current)return;
    inputTimer.current=setTimeout(()=>{inputTimer.current=null;pump.current();},12);
  },[]);
  pump.current=async()=>{
    if(flight.current)return;
    const current=owned.current;
    if(!permitted()||!current){
      if(discardPending()&&alive.current){failed.current=true;setInputFailure('连接状态变化，未发送的按键已丢弃。请重新连接终端。');}
      cancelResize();return;
    }
    const id=current.id;
    const scope=latest.current;
    if(pendingBytes.current){
      const bytes=new Uint8Array(pendingBytes.current);let offset=0;
      for(const chunk of pending.current){bytes.set(chunk,offset);offset+=chunk.length;}
      discardPending();inflightBytes.current=bytes.length;flight.current='input';setBusy('input');
      try{
        const result=await scope.bridge.remoteTerminal({operation:'input',body:{terminal_id:id,data_b64:encode(bytes)}});
        if(!('accepted_bytes' in result)||result.terminal_id!==id||result.accepted_bytes!==bytes.length)throw new Error('输入队列回执不匹配');
        if(alive.current&&owned.current?.id===id&&owned.current.state==='running'){
          setNotice(previous=>previous.startsWith('粘贴内容')?'':previous);
          // The confirmed input may now be echoed or produce output.
          wakeRead.current();
        }
      }catch(e){
        if(alive.current&&owned.current?.id===id){
          failed.current=true;discardPending();cancelResize();
          setInputFailure('输入未确认，后续按键未发送。请核实输出并重新连接终端 · '+errorTitle(e));
        }
      }finally{
        inflightBytes.current=0;flight.current=null;
        if(alive.current){setBusy(null);pump.current();}
      }
      return;
    }
    const dims=requestedSize.current;
    requestedSize.current=null;
    if(!dims||sameSize(dims,reportedSize.current))return;
    const epoch=dimensionEpoch.current;
    flight.current='resize';setBusy('resize');
    try{
      const reply=await scope.bridge.remoteTerminal({operation:'resize',body:{terminal_id:id,...dims}});
      if(reply.terminal_id!==id||!('cols' in reply)||reply.cols!==dims.cols||reply.rows!==dims.rows)throw new Error('终端尺寸回执不匹配');
      if(alive.current&&latest.current.connected&&owned.current?.id===id&&owned.current.state==='running'&&epoch===dimensionEpoch.current){
        reportedSize.current=dims;setConfirmedSize({...dims,terminalId:id});
        setNotice(previous=>previous.startsWith('尺寸未确认')?'':previous);
      }
    }catch(e){
      if(alive.current&&latest.current.connected&&owned.current?.id===id&&owned.current.state==='running'&&epoch===dimensionEpoch.current)setNotice('尺寸未确认 · '+errorTitle(e));
    }finally{
      flight.current=null;
      if(alive.current){setBusy(null);pump.current();}
    }
  };
  const queueInput=useCallback((data:string)=>{
    if(!permitted()||!data)return;
    // Raw PTY input, not a line adapter: native Enter is CR on both
    // platforms; Unix's normal PTY ICRNL handles it. No synthetic commands.
    const remaining=MAX_INPUT-pendingBytes.current-inflightBytes.current;
    const bytes=data.length<=remaining?new TextEncoder().encode(data):null;
    if(!bytes||bytes.length>remaining){
      failed.current=true;discardPending();cancelResize();
      setInputFailure('输入队列已满（8 KiB），后续按键未发送。请核实输出并重新连接终端。');
      return;
    }
    pending.current.push(bytes);pendingBytes.current+=bytes.length;scheduleInput();wakeRead.current();
  },[permitted,scheduleInput,discardPending,cancelResize]);
  const resized=useCallback((dims:Dimensions)=>{
    if(!latest.current.visible||!validSize(dims))return;
    setMeasured(true);
    latestSize.current=dims;
    if(!permitted())return;
    // Fit locally immediately, debounce target resizing during splitter/window
    // drags. Recheck visibility/grant and exact terminal again before the RPC.
    if(resizeTimer.current){clearTimeout(resizeTimer.current);resizeTimer.current=null;}
    if(sameSize(dims,reportedSize.current)&&flight.current!=='resize'){requestedSize.current=null;return;}
    resizeTimer.current=setTimeout(()=>{
      resizeTimer.current=null;
      if(!permitted())return;
      requestedSize.current=latestSize.current;pump.current();
    },120);
  },[permitted]);
  const onReady=useCallback((handle:TerminalHandle)=>{
    setReady(true);setViewportFailure(false);setNotice('');
    const dims=handle.fit();
    if(dims)resized(dims);
  },[resized]);
  useEffect(()=>{if(visible)setMounted(true);},[visible]);
  useEffect(()=>{
    alive.current=true;
    return ()=>{
      alive.current=false;discardPending();cancelResize();
      const previous=owned.current;owned.current=null;
      if(previous)void latest.current.bridge.remoteTerminal({operation:'close',body:{terminal_id:previous.id}}).catch(()=>{});
    };
  },[discardPending,cancelResize]);
  const id=terminal?.id;
  const state=terminal?.state;
  useLayoutEffect(()=>{
    if(!connected||(state!==undefined&&state!=='running')){
      // A lost read grant/terminal ends the confirmation epoch. Do not allow
      // an outstanding resize from that epoch to repopulate the dimensions.
      dimensionEpoch.current++;
      reportedSize.current=null;
      setConfirmedSize(null);
    }
  },[connected,state]);
  useEffect(()=>{
    if(!connected||!visible||disabled||inputDisabled||state!=='running'){
      if(discardPending()){failed.current=true;setInputFailure('连接状态变化，未发送的按键已丢弃。请重新连接终端。');}
      cancelResize();
    }else if(ready){
      const dims=emulator.current?.fit();
      if(dims)resized(dims);
    }
  },[connected,visible,disabled,inputDisabled,state,ready,discardPending,cancelResize,resized]);
  useEffect(()=>{
    if(!visible||!connected||!id||state!=='running'||!ready)return;
    let cancelled=false;
    let timer:ReturnType<typeof setTimeout>|undefined;
    let urgent=false;
    const policy=new TerminalReadPolicy();
    const allowed=()=>!cancelled&&latest.current.visible&&latest.current.connected&&owned.current?.id===id&&owned.current.state==='running';
    const schedule=(delay:number)=>{
      if(timer!==undefined)clearTimeout(timer);
      timer=allowed()?setTimeout(()=>{timer=undefined;void poll();},delay):undefined;
    };
    const wake=()=>{
      if(!allowed())return;
      policy.wake();
      if(readFlight.current){urgent=true;return;}
      schedule(0);
    };
    const poll=async()=>{
      if(!allowed()||readFlight.current)return;
      readFlight.current=true;
      let delay:number|null=null;
      try{
        const result=await latest.current.bridge.remoteTerminal({operation:'read',body:{terminal_id:id,cursor:cursor.current,limit:MAX_READ}});
        if(cancelled||owned.current?.id!==id||owned.current.state!=='running')return;
        if(!('data_b64' in result)||result.terminal_id!==id||typeof result.data_b64!=='string'||result.data_b64.length>MAX_READ/3*4||!validState(result.state)||
          result.exit_code!==null&&(!Number.isInteger(result.exit_code)||result.exit_code<0||result.exit_code>0xffffffff))throw new Error('终端回执不匹配');
        const bytes=decode(result.data_b64);
        if(!Number.isSafeInteger(result.start_offset)||!Number.isSafeInteger(result.next_offset)||!Number.isSafeInteger(result.produced_offset)||
          result.start_offset<cursor.current||result.gap!==(result.start_offset>cursor.current)||
          bytes.length>MAX_READ||result.next_offset!==result.start_offset+bytes.length||result.next_offset>result.produced_offset)
          throw new Error('终端输出回执无效');
        if(result.gap){
          // The missing bytes may contain the beginning of a control string.
          // Never interpret its unknown tail as text or terminal instructions.
          discardPending();cancelResize();updateOwned({id,state:'cleanup_unknown'});
          setNotice('远程输出丢失 '+(result.start_offset-cursor.current)+' 字节，请核实关闭后重新连接。');return;
        }
        const drained=result.state!=='running'&&result.next_offset===result.produced_offset;
        const text=decoder.current.decode(bytes,{stream:!drained});
        cursor.current=result.next_offset;
        const viewport=emulator.current;
        if(!viewport)throw new Error('终端显示不可用');
        // WiUI applies its streaming VT safety filter, then resolves only once
        // xterm has parsed the write. Do not outrun the bounded render buffer.
        if(text)await viewport.write(text);
        if(cancelled||owned.current?.id!==id)return;
        if(drained){
          discardPending();cancelResize();updateOwned({id,state:result.state});
          if(result.state==='cleanup_unknown')setNotice('终端状态待确认，请核实关闭。');
          else if(result.state==='exited'&&result.exit_code!==null&&result.exit_code!==0)setNotice('退出码 '+result.exit_code);
          return;
        }
        delay=policy.next(bytes.length,bytes.length===MAX_READ||result.next_offset<result.produced_offset,isWindowVisible());
      }catch(e){
        if(!cancelled&&owned.current?.id===id){
          discardPending();cancelResize();updateOwned({id,state:'cleanup_unknown'});setNotice('输出未确认 · '+errorTitle(e));
        }
      }finally{
        readFlight.current=false;
        // When the tab/session visibility changed during an outstanding
        // read/write, the new effect may be waiting for this exact operation.
        // Never issue overlapping reads or outrun xterm's bounded write queue.
        if(cancelled)wakeRead.current();
        else if(delay!==null&&allowed()){
          schedule(urgent?0:delay);urgent=false;
        }
      }
    };
    wakeRead.current=wake;
    const stopActivity=subscribeWindowActivity(activity=>{
      if(activity==='foreground')wake();
      // Minimized terminals retain bounded output and gap detection. An
      // already scheduled/active read can complete; subsequent idle reads
      // use 1s while hidden, backlogged output still drains without delay.
    });
    wake();
    return ()=>{
      cancelled=true;
      if(timer!==undefined)clearTimeout(timer);
      stopActivity();
      if(wakeRead.current===wake)wakeRead.current=()=>{};
    };
  },[id,state,connected,visible,ready,discardPending,cancelResize,updateOwned]);

  const open=useCallback(async()=>{
    const scope=latest.current;
    if(flight.current||owned.current||!scope.visible||scope.disabled||!scope.connected||scope.openDisabled||!emulator.current||!ready||!measured)return;
    const dims=latestSize.current;if(!validSize(dims))return;
    attempted.current=true;if(sessionKey)attemptedSessions.add(sessionKey);flight.current='open';setBusy('open');setNotice('');setInputFailure('');
    const newId=crypto.randomUUID();
    const epoch=dimensionEpoch.current;
    let claimed=false;
    const cleanup=()=>void scope.bridge.remoteTerminal({operation:'close',body:{terminal_id:newId}}).catch(()=>{});
    try{
      const response=await scope.bridge.remoteTerminal({operation:'open',body:{terminal_id:newId,...dims}});
      if(response.terminal_id!==newId||!('state' in response)||response.state!=='running'||!('cols' in response)||response.cols!==dims.cols||response.rows!==dims.rows)throw new Error('终端打开回执无效');
      if(!alive.current){cleanup();return;}
      // Install ownership before awaiting reset so unmount can close the exact
      // terminal even if the emulator is still flushing its previous session.
      owned.current={id:newId,state:'running'};claimed=true;
      cursor.current=0;decoder.current=new TextDecoder();await emulator.current.reset();
      if(!alive.current||owned.current?.id!==newId)return;
      failed.current=false;discardPending();cancelResize();
      const accepted=latest.current.connected&&epoch===dimensionEpoch.current;
      reportedSize.current=accepted?dims:null;
      setConfirmedSize(accepted?{...dims,terminalId:newId}:null);
      if(!latest.current.connected){updateOwned({id:newId,state:'cleanup_unknown'});setNotice('连接已中断，终端状态待确认。');return;}
      updateOwned({id:newId,state:'running'});
    }catch(e){
      const failure=describeDesktopError(e);
      const rejected=failure.code==='PERMISSION_DENIED'||failure.code==='CAPABILITY_UNAVAILABLE'||failure.code==='INVALID_ARGUMENT';
      if(!alive.current){if(!rejected&&!claimed)cleanup();return;}
      if(!rejected)updateOwned({id:newId,state:'cleanup_unknown'});
      setNotice(rejected?failure.title:'开启未确认 · '+failure.title+'。请先核实关闭。');
    }finally{flight.current=null;if(alive.current){setBusy(null);if(!sameSize(reportedSize.current,latestSize.current))resized(latestSize.current);}}
  },[ready,measured,sessionKey,discardPending,cancelResize,resized,updateOwned]);
  useEffect(()=>{
    if(!attempted.current&&autoOpenAllowed&&visible&&connected&&!disabled&&!openDisabled)void open();
  },[visible,connected,disabled,openDisabled,autoOpenAllowed,open]);
  const close=async()=>{
    const current=owned.current;
    const scope=latest.current;
    if(!current||flight.current||scope.closeDisabled)return false;
    discardPending();cancelResize();flight.current='close';setBusy('close');
    try{
      const result=await scope.bridge.remoteTerminal({operation:'close',body:{terminal_id:current.id}});
      if(result.terminal_id!==current.id||!('state' in result)||result.state!=='closed')throw new Error('目标端关闭回执无效');
      if(alive.current&&owned.current?.id===current.id){failed.current=false;reportedSize.current=null;setConfirmedSize(null);updateOwned(null);setNotice('');setInputFailure('');}
      return true;
    }catch(e){
      if(alive.current&&owned.current?.id===current.id){updateOwned({id:current.id,state:'cleanup_unknown'});setNotice('关闭未确认，请核实目标端或断开协助 · '+errorTitle(e));}
      return false;
    }finally{flight.current=null;if(alive.current)setBusy(null);}
  };
  const displaySize=connected&&state==='running'&&confirmedSize?.terminalId===id?confirmedSize:null;
  const canInput=!!id&&state==='running'&&!failed.current&&busy!=='close'&&!disabled&&!inputDisabled&&connected&&visible&&ready;
  useEffect(()=>{if(visible&&ready&&id&&state==='running'&&connected&&!disabled&&!inputDisabled&&!failed.current)emulator.current?.focus();},[id,state,visible,ready,connected,disabled,inputDisabled]);
  const canOpen=ready&&measured&&visible&&connected&&!disabled&&!openDisabled&&!busy;
  const status=viewportFailure?'加载失败':busy==='open'?'连接中':busy==='close'?'关闭中':state==='cleanup_unknown'?'状态待确认':!connected?'连接不可用':state==='running'?(inputDisabled||failed.current?'已暂停':'已连接'):state==='exited'?'已退出':!attempted.current?(canOpen?(autoOpenAllowed?'连接中':'待核实'):'暂不可用'):'未连接';
  const tone=state==='cleanup_unknown'||failed.current?'warning':state==='running'&&connected&&!inputDisabled?'success':busy==='open'?'primary':'neutral';
  return <section aria-label="命令行" className="remote-console">
    <div className="remote-console-surface">
      <header className="remote-console-toolbar">
        <div className="remote-console-state" role="status"><TerminalIcon aria-hidden="true" size={15}/><span>{id?'远程终端':'命令行'}</span><StatusIndicator tone={tone} label={status} loading={status==='连接中'||status==='关闭中'}/></div>
        <Toolbar.Root variant="plain" size="sm" aria-label="终端操作" className="remote-console-controls">
          <Button size="sm" variant="ghost" disabled={!canInput} onClick={()=>queueInput('\u0003')}>Ctrl+C</Button>
          <Button size="sm" variant="ghost" disabled={!canInput} onClick={()=>queueInput('\u0004')}>Ctrl+D</Button>
          <IconButton size="sm" aria-label="清屏显示" tooltip="清屏显示" disabled={!ready} onClick={()=>void emulator.current?.clear().then(()=>{if(visible)emulator.current?.focus();}).catch(()=>setNotice('清屏未完成。'))}><Eraser size={15}/></IconButton>
          <Popover.Root>
            <Popover.Trigger><Button className="remote-console-settings-trigger" variant="ghost" size="sm" aria-label="终端设置"><Settings2 size={15} aria-hidden="true"/><span className="remote-console-settings-label">设置</span></Button></Popover.Trigger>
            <Popover.Content className="remote-console-settings-content" aria-label="终端设置">
              <ReadingSize size={fontSize}/>
              <div className="remote-console-setting-row"><span>终端尺寸</span><output className="remote-console-dimensions" aria-label="终端尺寸">
                {displaySize?`${displaySize.cols} × ${displaySize.rows}`:id?'未确认':'未连接'}
              </output></div>
            </Popover.Content>
          </Popover.Root>
          {id?<>{(state==='exited'||state==='closed')&&<IconButton size="sm" tooltip="重新连接终端" aria-label="重新连接终端" disabled={!canOpen||closeDisabled} onClick={()=>void close().then(confirmed=>{if(confirmed)void open();})}><RefreshCw size={16}/></IconButton>}<IconButton size="sm" tooltip={state==='cleanup_unknown'?'核实关闭终端':'关闭远程终端'} aria-label={state==='cleanup_unknown'?'核实关闭终端':'关闭远程终端'} className="remote-console-stop" disabled={!!busy||closeDisabled} onClick={()=>void close()}><Power size={16}/></IconButton></>:viewportFailure?<IconButton size="sm" tooltip="重新加载终端" aria-label="重新加载终端" disabled={!visible} onClick={()=>{setReady(false);setMeasured(false);setViewportFailure(false);setNotice('');setViewportEpoch(epoch=>epoch+1);}}><RefreshCw size={16}/></IconButton>:(attempted.current||!autoOpenAllowed)&&<IconButton size="sm" tooltip={attempted.current?'重新连接终端':'连接终端'} aria-label={attempted.current?'重新连接终端':'连接终端'} disabled={!canOpen} onClick={()=>void open()}><RefreshCw size={16}/></IconButton>}
        </Toolbar.Root>
      </header>
      <div className="remote-console-output" aria-label="真实终端输出" onFocus={()=>wakeRead.current()}>
        {mounted&&<Suspense fallback={<div role="status" className="remote-console-loading">正在加载终端…</div>}>
          <NativeTerminalViewport key={viewportEpoch} ref={emulator} aria-label="终端输入" fontSize={fontSize} scrollback={1000}
            theme="dark" readOnly={!canInput} onReady={onReady} onResize={resized} onData={queueInput}
            onError={()=>{setReady(false);setViewportFailure(true);setNotice('终端显示加载失败。');}}
            onInputRejected={reason=>setNotice(reason==='too-large'?'粘贴内容超过 8 KiB，未发送。':'粘贴内容未发送：仅允许单行普通文本。')}/>
        </Suspense>}
      </div>
      {inputFailure&&<p role="alert" className="remote-console-notice">{inputFailure}</p>}
      {notice&&<p role="alert" className="remote-console-notice">{notice}</p>}
    </div>
  </section>;
}
