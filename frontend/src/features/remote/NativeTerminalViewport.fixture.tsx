// JSDOM has no terminal layout/canvas. These tests isolate the product's RPC
// adapter; WiUI's real renderer and streaming filter have their own tests.
import {forwardRef,useEffect,useImperativeHandle,useMemo,useRef,useState} from 'react';
import type {TerminalHandle,TerminalSize} from '@weimin96/wiui/terminal';
type FixtureProps={
  'aria-label'?:string;onReady?:(handle:TerminalHandle)=>void;
  onResize?:(size:TerminalSize)=>void;onData?:(data:string)=>void;
  onInputRejected?:(reason:'unsafe-paste'|'too-large')=>void;readOnly?:boolean;
};
export default forwardRef<TerminalHandle,FixtureProps>(function FixtureViewport(props,ref){
  const [output,setOutput]=useState('');
  const input=useRef<HTMLTextAreaElement>(null);
  const size=useRef<TerminalSize>({cols:80,rows:24});
  const latest=useRef(props);latest.current=props;
  const handle=useMemo<TerminalHandle>(()=>({
    async write(data){setOutput(previous=>previous+(typeof data==='string'?data:new TextDecoder().decode(data)));},
    async reset(){setOutput('');},async clear(){setOutput('');},focus(){input.current?.focus();},
    fit(){return size.current;},getSize(){return size.current;},
    resize(next){size.current=next;return next;},getSelection(){return '';},selectAll(){},
  }),[]);
  useImperativeHandle(ref,()=>handle,[handle]);
  useEffect(()=>{
    latest.current.onReady?.(handle);
    const element=input.current;
    const resize=(event:Event)=>{
      size.current=(event as CustomEvent<TerminalSize>).detail;latest.current.onResize?.(size.current);
    };
    const reject=(event:Event)=>latest.current.onInputRejected?.((event as CustomEvent<'unsafe-paste'|'too-large'>).detail);
    element?.addEventListener('fixture-resize',resize);element?.addEventListener('fixture-reject',reject);
    return ()=>{element?.removeEventListener('fixture-resize',resize);element?.removeEventListener('fixture-reject',reject);};
  },[handle]);
  return <><pre>{output}</pre><textarea ref={input} aria-label={props['aria-label']} disabled={props.readOnly}
    value="" onChange={event=>props.onData?.(event.target.value)}
    onKeyDown={event=>{
      const data=event.key==='Enter'?'\r':event.key==='ArrowUp'?'\u001b[A':event.key==='Tab'?'\t':event.ctrlKey&&event.key.toLowerCase()==='c'?'\u0003':null;
      if(data){event.preventDefault();props.onData?.(data);}
    }}/></>;
});
