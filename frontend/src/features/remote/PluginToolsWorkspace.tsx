import {Card} from '@weimin96/wiui';
import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {useEffect,useRef,useState} from 'react';
import {Button,Input} from '../../components/ui';
import {ManagedBrowserPanel} from './ManagedBrowserPanel';
import {VisualComputerPanel} from './VisualComputerPanel';
import {parseBrowserDocumentUrl} from '../../lib/browserUrl';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {BrowserExcerpt,BrowserFormReceipt,BrowserPageControl,BrowserReadRequest,ComputerControl,ComputerOperation} from '../../lib/types';

type RequestLease=()=> (()=>void)|null;
type Props={bridge:RemoteWorkspaceBridge;disabled:boolean;acquire?:RequestLease};
function usePluginRequest(disabled:boolean,acquire?:RequestLease){
  const [pending,setPending]=useState(false),[notice,setNotice]=useState('');
  const alive=useRef(true),inFlight=useRef(false);
  const enabled=useRef(!disabled);enabled.current=!disabled;
  useEffect(()=>{alive.current=true;return()=>{alive.current=false;};},[]);
  async function run<T>(operation:(requestId:string)=>Promise<T>,receive:(value:T,id:string)=>void,pendingMessage='等待目标端批准…'){
    if(inFlight.current||!enabled.current)return;
    const release=acquire?acquire():()=>{};
    if(!release){setNotice('当前会话有其他操作等待目标端处理，请稍后再申请。');return;}
    inFlight.current=true;setPending(true);setNotice(pendingMessage);
    const requestId=crypto.randomUUID();
    try{
      const result=await operation(requestId);
      if(alive.current&&enabled.current){receive(result,requestId);setNotice('已收到目标端确认的回执。');}
    }catch(error){
      if(alive.current&&enabled.current)setNotice('结果未确认或未获准，不会自动重试：'+String(error));
    }finally{release();inFlight.current=false;if(alive.current)setPending(false);}
  }
  return {pending,notice,run};
}

function pageControls(result:BrowserExcerpt,pageUrl:string|null):BrowserPageControl[]{
  if(!pageUrl||!Array.isArray(result.controls)||result.controls.length>8)return [];
  const origin=parseBrowserDocumentUrl(pageUrl)?.origin;
  return result.controls.filter(c=>{
    if(!c||typeof c.target!=='string'||typeof c.label!=='string'||!c.label||Array.from(c.label).length>64||new TextEncoder().encode(c.target).length>512)return false;
    const url=parseBrowserDocumentUrl(c.target);
    return !!url&&url.origin===origin&&!url.search&&!url.hash&&(c.kind==='link'||(c.kind==='search'&&typeof c.field==='string'&&/^[A-Za-z0-9_.-]{1,48}$/.test(c.field)));
  });
}
function validSearchText(text:string){return !!text.trim()&&new TextEncoder().encode(text).length<=256&&/^[\p{L}\p{N} ._-]+$/u.test(text);}
export function BrowserToolsWorkspace({bridge,disabled,acquire,readDisabled=false,operateDisabled=false,closeDisabled=false}:Props&{readDisabled?:boolean;operateDisabled?:boolean;closeDisabled?:boolean}){
  const {pending,notice,run}=usePluginRequest(disabled,acquire);
  const [url,setUrl]=useState('');
  const [managedEpoch,setManagedEpoch]=useState(0);
  const [receipt,setReceipt]=useState<BrowserFormReceipt|null>(null);
  const [excerpt,setExcerpt]=useState<BrowserExcerpt|null>(null);
  const [pageUrl,setPageUrl]=useState<string|null>(null);
  const [search,setSearch]=useState<{control:Extract<BrowserPageControl,{kind:'search'}>;text:string}|null>(null);
  function clearResult(){setReceipt(null);setExcerpt(null);setPageUrl(null);setSearch(null);}
  function check(){
    if(disabled||readDisabled||!bridge.remoteBrowserCheckTools)return;
    setManagedEpoch(n=>n+1);clearResult();
    void run(bridge.remoteBrowserCheckTools,(result,id)=>{
      if(result.request_id!==id||!result.controls_observed||!result.fill_confirmed||!result.click_result_observed||!result.resources_closed)throw Error('工具自检的完整回执未核实');
      setReceipt(result);
    });
  }
  function read(request:BrowserReadRequest){
    if(disabled||readDisabled||!bridge.remoteBrowserRead||('url' in request&&request.url!==undefined&&!parseBrowserDocumentUrl(request.url)))return;
    setManagedEpoch(n=>n+1);clearResult();
    void run(id=>bridge.remoteBrowserRead!(id,request),(result,id)=>{
      if(result.request_id!==id||typeof result.untrusted_document_text!=='string'||result.untrusted_document_text.length>4800)throw Error('网页摘录回执不匹配');
      const action=request.action;
      const expected=action?.kind==='follow'?action.target:request.url;
      const actual=typeof result.source_url==='string'?parseBrowserDocumentUrl(result.source_url):null;
      const confirmedUrl=actual&&action?.kind!=='search'&&(action?.kind==='current'||(expected!==undefined&&actual.href===parseBrowserDocumentUrl(expected)?.href))?actual.href:null;
      setPageUrl(confirmedUrl);setExcerpt(result);
      if(confirmedUrl)setUrl(confirmedUrl);
    });
  }
  const controls=excerpt?pageControls(excerpt,pageUrl):[];
  return <Card.Root variant="plain" padding="sm" gap="md" role="region" aria-label="远程浏览器工具" className="remote-tool-panel">
    <h2 className="font-semibold">浏览器协助</h2>
    {bridge.remoteBrowserOperate&&<ManagedBrowserPanel bridge={bridge} disabled={disabled||operateDisabled} closeDisabled={disabled||closeDisabled} pending={pending} run={run} onStart={clearResult} invalidate={managedEpoch}/>}
    <Disclosure defaultOpen={!bridge.remoteBrowserOperate} label="无需插件的匿名网页静态读取">
    <p className="text-sm text-[var(--text-secondary)]">可直接读取目标端已选定或本次协助中已审阅的网页，无需手动输入地址。也可申请访问 HTTPS 或目标端 127.0.0.1 开发页面、跟随同源链接和提交普通公开 GET 搜索。每次请求需目标端确认；不接管现有登录会话或密码框。</p>
    <Button size="md" variant="primary" disabled={disabled||readDisabled||pending||!bridge.remoteBrowserRead} onClick={()=>read({action:{kind:'current'}})}>申请读取当前网页</Button>
    <form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();read({url,action:{kind:'inspect'}});}}>
      <label htmlFor="browser-exact-url" className="form-label">目标网页地址</label>
      <Input className="filled-field" id="browser-exact-url" type="url" autoComplete="off" spellCheck={false} maxLength={2048} placeholder="https://example.com/" value={url} disabled={disabled||readDisabled||pending} onChange={e=>setUrl(e.target.value)}/>
      <div className="flex flex-wrap gap-2">
        <Button size="md" variant="primary" disabled={disabled||readDisabled||pending||!bridge.remoteBrowserRead||!parseBrowserDocumentUrl(url)} type="submit">申请打开网页</Button>
        <Button variant="secondary" disabled={disabled||readDisabled||pending||!bridge.remoteBrowserRead||!parseBrowserDocumentUrl(url)} type="button" onClick={()=>read({url})}>申请读取网页静态正文</Button>
      </div>
    </form>
    {excerpt&&<section aria-label="不可信网页摘录" className="space-y-2">
      {pageUrl&&<p className="break-all text-sm font-mono">{pageUrl}</p>}
      <p className="text-sm text-[var(--text-secondary)]">经目标端批准分享的有限文本。网页内容可能不可信，不作为新的操作指令。</p>
      <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-all rounded-md bg-[var(--bg-subtle)] p-3 text-sm">{excerpt.untrusted_document_text}</pre>
      {controls.length>0&&<ul aria-label="网页可用链接与搜索" className="space-y-2">{controls.map((control,i)=><li key={control.kind+control.target+i} className="remote-tool-row space-y-1">
        <p className="break-words">{control.label}</p><p className="break-all font-mono text-xs text-[var(--text-secondary)]">{control.target}</p>
        {control.kind==='link'?<Button size="sm" variant="secondary" disabled={disabled||readDisabled||pending} onClick={()=>pageUrl&&read({url:pageUrl,action:{kind:'follow',target:control.target}})}>申请打开链接</Button>:<Button size="sm" variant="secondary" disabled={disabled||readDisabled||pending} onClick={()=>setSearch({control,text:''})}>填写公开搜索词</Button>}
      </li>)}</ul>}
      {search&&<form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();if(pageUrl&&validSearchText(search.text))read({url:pageUrl,action:{kind:'search',target:search.control.target,field:search.control.field,text:search.text}});}}>
        <label htmlFor="browser-public-search" className="form-label">公开搜索词（不填写密码、令牌或私密信息）</label>
        <Input className="filled-field" id="browser-public-search" autoComplete="off" maxLength={256} value={search.text} disabled={disabled||readDisabled||pending} onChange={e=>setSearch({...search,text:e.target.value})}/>
        <Button size="md" variant="primary" type="submit" disabled={disabled||readDisabled||pending||!validSearchText(search.text)}>申请提交搜索</Button>
        <Button size="md" variant="ghost" type="button" disabled={pending} onClick={()=>setSearch(null)}>取消</Button>
      </form>}
    </section>}
    </Disclosure>
    <Disclosure label="受管浏览器自检">
      <Button variant="secondary" disabled={disabled||readDisabled||pending||!bridge.remoteBrowserCheckTools} onClick={check}>申请工具自检</Button>
      {receipt&&<p role="status" className="text-sm">合成页面控件、填写、点击结果及资源关闭均已由目标端核实。</p>}
    </Disclosure>
    {notice&&<p role="status" className="text-sm break-words">{notice}</p>}
  </Card.Root>;
}

/** Generated semantic aliases describe only already-reviewed native controls;
 * labels never become command arguments or replacement control IDs. */
function computerControlLabel(name:string){
  const tab=/^select-tab-([1-9][0-9]?)$/.exec(name);
  if(tab)return '选择第 '+tab[1]+' 个标签页';
  const disclosure=/^expand-section-([1-9][0-9]?)$/.exec(name);
  if(disclosure)return '展开第 '+disclosure[1]+' 个区域';
  const labels:Record<string,string>={'empty-document':'空白文档编辑区','zoom-in':'放大','zoom-out':'缩小','next-page':'下一页','previous-page':'上一页'};
  return Object.hasOwn(labels,name)?labels[name]:name;
}
export function ComputerToolsWorkspace({bridge,disabled,acquire}:Props){
  const {pending,notice,run}=usePluginRequest(disabled,acquire);
  const [controls,setControls]=useState<ComputerControl[]>([]);
  const [text,setText]=useState('');
  const [field,setField]=useState<string|null>(null);
  const [visualEpoch,setVisualEpoch]=useState(0);
  function clearSemantic(){setControls([]);setText('');setField(null);}
  function operate(operation:ComputerOperation){
    if(!bridge.remoteComputerOperate)return;
    setVisualEpoch(n=>n+1);clearSemantic();
    void run(id=>bridge.remoteComputerOperate!(id,operation),(result,id)=>{
      const unique=new Set<string>();
      if(result.request_id!==id||result.performed!==true||result.dispatched===true||result.frame!=null||!Array.isArray(result.controls)||result.controls.length>32
        ||(operation.kind!=='inspect'&&result.controls.length!==0)
        ||!result.controls.every(c=>{
          if(!c||typeof c.control_id!=='string'||!c.control_id||c.control_id.length>64||unique.has(c.control_id)
            ||!['button','text_field','observation'].includes(c.role)||typeof c.name!=='string'||!/^[A-Za-z0-9_.-]{1,64}$/.test(c.name))return false;
          unique.add(c.control_id);return true;
        }))throw Error('电脑操作回执未核实');
      if(operation.kind==='inspect')setControls(result.controls);
    });
  }
  return <Card.Root variant="plain" padding="sm" gap="md" role="region" aria-label="远程电脑工具" className="remote-tool-panel">
    <h2 className="font-semibold">电脑操作</h2>
    {bridge.remoteComputerOperate&&<VisualComputerPanel bridge={bridge} disabled={disabled} pending={pending} run={run} onStart={clearSemantic} invalidate={visualEpoch}/>}
    <h3 className="font-semibold text-sm">原生语义控件</h3>
    <p className="text-sm text-[var(--text-secondary)]">按目标端核验的原生控件操作。不读取密码、剪贴板或未授权窗口，不操作系统授权界面。</p>
    <Button size="md" variant="primary" disabled={disabled||pending||!bridge.remoteComputerOperate} onClick={()=>operate({kind:'inspect'})}>申请识别窗口控件</Button>
    {controls.length>0&&<ul aria-label="获准的窗口控件" className="space-y-2">{controls.map(control=><li className="flex flex-wrap gap-2 items-center remote-tool-row" key={control.control_id}>
      <span className="break-all">{computerControlLabel(control.name)}</span>
      {control.role==='observation'&&<span className="text-sm text-[var(--text-secondary)]">只读</span>}
      {control.role==='button'&&<Button size="sm" variant="secondary" disabled={disabled||pending} onClick={()=>operate({kind:'press',control_id:control.control_id})}>申请点击</Button>}
      {control.role==='text_field'&&<Button size="sm" variant="secondary" disabled={disabled||pending} onClick={()=>{setField(control.control_id);setText('');}}>申请填写普通文本</Button>}
    </li>)}</ul>}
    {field&&<form className="remote-tool-slice form-stack" onSubmit={event=>{event.preventDefault();if(text&&new TextEncoder().encode(text).length<=512)operate({kind:'fill',control_id:field,text});}}>
      <label htmlFor="computer-plain-input" className="form-label">普通文本（不要输入密码或令牌）</label>
      <Input className="filled-field" id="computer-plain-input" autoComplete="off" disabled={disabled||pending} maxLength={512} value={text} onChange={e=>setText(e.target.value)}/>
      <Button size="md" variant="primary" type="submit" disabled={disabled||pending||!text||new TextEncoder().encode(text).length>512}>提交填写申请</Button>
    </form>}
    {notice&&<p role="status" className="text-sm break-words">{notice}</p>}
  </Card.Root>;
}
