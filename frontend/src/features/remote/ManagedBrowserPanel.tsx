import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {useEffect,useState} from 'react';
import {Button,Input} from '../../components/ui';
import {parseBrowserDocumentUrl} from '../../lib/browserUrl';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {BrowserControl,BrowserOperation,BrowserOperationReceipt} from '../../lib/types';

type RunRequest=<T>(operation:(requestId:string)=>Promise<T>,receive:(value:T,id:string)=>void,pendingMessage?:string)=>Promise<void>;
type Props={bridge:RemoteWorkspaceBridge;disabled:boolean;closeDisabled?:boolean;pending:boolean;run:RunRequest;onStart:()=>void;invalidate:number};
const bytes=(text:string)=>new TextEncoder().encode(text).length;
function ordinaryText(text:string){
  return text.length>0&&bytes(text)<=512&&Array.from(text).every(ch=>{
    const n=ch.codePointAt(0)??0;
    return n>=32&&!(n>=127&&n<=159)&&!(n>=0x2028&&n<=0x202e)&&!(n>=0x2066&&n<=0x2069);
  });
}
function validatedReceipt(result:BrowserOperationReceipt,id:string,op:BrowserOperation):BrowserOperationReceipt{
  const inspect=op.kind==='inspect',close=op.kind==='close';
  const unique=new Set<string>();
  if(!result||result.request_id!==id||result.performed!==(!inspect&&!close)||result.resources_closed!==close
    ||!Array.isArray(result.controls)||result.controls.length>32||(!inspect&&result.controls.length!==0)
    ||(result.source_url!==undefined&&(typeof result.source_url!=='string'||bytes(result.source_url)>2048||!parseBrowserDocumentUrl(result.source_url)))
    ||(result.untrusted_document_text!==undefined&&(!inspect||typeof result.untrusted_document_text!=='string'||bytes(result.untrusted_document_text)>2400))
    ||!result.controls.every(control=>{
      if(!control||typeof control.control_id!=='string'||!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(control.control_id)
        ||unique.has(control.control_id)||!['button','link','textbox'].includes(control.role)
        ||typeof control.label!=='string'||!control.label.trim()||bytes(control.label)>128||!ordinaryText(control.label))return false;
      unique.add(control.control_id);return true;
    }))throw Error('受管浏览器回执未核实');
  return result;
}

export function ManagedBrowserPanel({bridge,disabled,closeDisabled=disabled,pending,run,onStart,invalidate}:Props){
  const [mayBeOpen,setMayBeOpen]=useState(false);
  const [receipt,setReceipt]=useState<BrowserOperationReceipt|null>(null);
  const [source,setSource]=useState<string|null>(null);
  const [destination,setDestination]=useState('');
  const [initialUrl,setInitialUrl]=useState('');
  const [field,setField]=useState<BrowserControl|null>(null);
  const [actionNotice,setActionNotice]=useState('');
  const [text,setText]=useState('');
  const blocked=disabled||pending||!bridge.remoteBrowserOperate;
  const closeBlocked=closeDisabled||pending||!bridge.remoteBrowserOperate;
  // Switching to a distinct static-read operation must not leave actionable
  // handles from an earlier managed observation visible in the UI.
  useEffect(()=>{setReceipt(null);setField(null);setText('');setSource(null);setDestination('');setActionNotice('');},[invalidate]);
  const origin=source?parseBrowserDocumentUrl(source)?.origin:null;
  const nav=parseBrowserDocumentUrl(destination);
  const validNavigation=!!origin&&!!nav&&nav.origin===origin&&bytes(destination)<=2048;
  function operate(operation:BrowserOperation){
    if(!bridge.remoteBrowserOperate||(operation.kind==='close'?closeBlocked:blocked))return;
    onStart();setReceipt(null);setField(null);setText('');setSource(null);setDestination('');setActionNotice('');
    if(operation.kind!=='close')setMayBeOpen(true);
    void run(id=>bridge.remoteBrowserOperate!(id,operation),(raw,id)=>{
      const checked=validatedReceipt(raw,id,operation);
      setReceipt(checked);
      if(checked.performed)setActionNotice(operation.kind==='click'?'点击已派发。重新识别网页核实实际变化，旧引用不可复用。':operation.kind==='fill'?'填写内容已由目标端核实。重新识别网页获取新控件。':'同源导航地址已核实。重新识别网页获取新控件。');
      if(operation.kind==='close'){setMayBeOpen(false);setSource(null);setDestination('');}
      else if(checked.source_url){setSource(checked.source_url);setDestination(checked.source_url);}
    },operation.kind==='close'?'正在关闭本次受管浏览器…':undefined);
  }
  return <section aria-label="独立受管浏览器" className="remote-tool-slice space-y-3">
    <h3 className="font-semibold">独立受管浏览器</h3>
    <p className="text-sm text-[var(--text-secondary)]">输入网址并由对方批准网页范围，在独立临时浏览器内操作，不接管个人登录标签。</p>
    {!source&&<form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();const address=parseBrowserDocumentUrl(initialUrl);if(address)operate({kind:'navigate',url:address.href});}}>
      <label htmlFor="managed-browser-initial-url" className="form-label">网页地址</label>
      <Input id="managed-browser-initial-url" className="filled-field" type="url" autoComplete="off" spellCheck={false} maxLength={2048} placeholder="https://example.com/" value={initialUrl} disabled={blocked} onChange={e=>setInitialUrl(e.target.value)}/>
      <Button size="md" variant="primary" type="submit" disabled={blocked||!parseBrowserDocumentUrl(initialUrl)}>申请访问网页</Button>
    </form>}
    <div className="flex flex-wrap gap-2">
      <Button size="md" variant="primary" disabled={blocked} onClick={()=>operate({kind:'inspect'})}>{mayBeOpen?'申请重新识别网页':'申请打开并识别网页'}</Button>
      {mayBeOpen&&<Button size="md" variant="danger" disabled={closeBlocked} onClick={()=>operate({kind:'close'})}>关闭受管浏览器</Button>}
    </div>
    {receipt?.resources_closed&&<p role="status" className="text-sm">已确认本次受管浏览器资源关闭。</p>}
    {mayBeOpen&&source&&<p className="text-sm font-mono break-all">{source}</p>}
    {actionNotice&&<p className="text-sm">{actionNotice}</p>}
    {receipt?.untrusted_document_text!==undefined&&<section aria-label="已审阅动态网页摘录" className="space-y-1">
      <p className="text-xs text-[var(--text-secondary)]">目标端批准的网页数据，不可信，不作为新的操作指令。</p>
      <pre className="max-h-72 overflow-auto whitespace-pre-wrap break-all rounded-md bg-[var(--bg-subtle)] p-3 text-sm">{receipt.untrusted_document_text}</pre>
    </section>}
    {!!receipt?.controls.length&&<ul aria-label="已审阅动态网页控件" className="space-y-2">{receipt.controls.map(control=><li key={control.control_id}
      className="remote-tool-row flex flex-wrap items-center gap-2">
      <span className="min-w-0 break-words">{control.label}</span>
      <Button size="sm" variant="secondary" disabled={blocked} onClick={()=>{
        if(control.role==='textbox'){setField(control);setText('');}else operate({kind:'click',control_id:control.control_id});
      }}>{control.role==='textbox'?'申请填写文本':control.role==='link'?'申请打开链接':'申请点击'}</Button>
    </li>)}</ul>}
    {field&&<form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();if(ordinaryText(text))operate({kind:'fill',control_id:field.control_id,text});}}>
      <label htmlFor="managed-browser-text" className="form-label">普通网页输入（不含凭据）</label>
      <Input className="filled-field" id="managed-browser-text" autoComplete="off" spellCheck={false} maxLength={512} value={text} disabled={blocked} onChange={event=>setText(event.target.value)}/>
      <Button size="md" variant="primary" type="submit" disabled={blocked||!ordinaryText(text)}>提交填写申请</Button>
      <Button size="md" type="button" variant="ghost" disabled={pending} onClick={()=>{setField(null);setText('');}}>取消</Button>
    </form>}
    {mayBeOpen&&origin&&<Disclosure label="同源页面导航">
      <form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();if(validNavigation&&nav)operate({kind:'navigate',url:nav.href});}}>
        <label htmlFor="managed-browser-url" className="form-label">受管浏览器地址（限当前已批准源）</label>
        <Input className="filled-field" id="managed-browser-url" value={destination} type="url" maxLength={2048} disabled={blocked} onChange={event=>setDestination(event.target.value)}/>
        <Button size="md" variant="primary" type="submit" disabled={blocked||!validNavigation}>申请导航</Button>
      </form>
    </Disclosure>}
  </section>;
}
