import {fireEvent,render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {BrowserToolsWorkspace,ComputerToolsWorkspace} from './PluginToolsWorkspace';
import {parseComputerFrame} from './ComputerFrameView';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {BrowserReadRequest} from '../../lib/types';

it('never auto-runs a browser action and binds receipt to explicit request',async()=>{
  const remoteBrowserRead=vi.fn(async(id:string,request:BrowserReadRequest)=>({request_id:id,untrusted_document_text:'<script>untrusted</script> '+request.url}));
  const remoteBrowserCheckTools=vi.fn(async(id:string)=>({request_id:id,controls_observed:true,fill_confirmed:true,click_result_observed:true,resources_closed:true}));
  const bridge={remoteBrowserRead,remoteBrowserCheckTools} as unknown as RemoteWorkspaceBridge;
  render(<BrowserToolsWorkspace bridge={bridge} disabled={false}/>);
  const u=userEvent.setup();
  expect(remoteBrowserRead).not.toHaveBeenCalled();expect(remoteBrowserCheckTools).not.toHaveBeenCalled();
  await u.type(screen.getByLabelText('目标网页地址'),'https://fixture.test/');
  await u.click(screen.getByRole('button',{name:'申请读取网页静态正文'}));
  const region=await screen.findByRole('region',{name:'不可信网页摘录'});
  expect(region).toHaveTextContent('<script>untrusted</script>');
  expect(region.querySelector('script')).toBeNull();
  expect(remoteBrowserRead).toHaveBeenCalledWith(expect.any(String),{url:'https://fixture.test/'});
  await u.click(screen.getByText('受管浏览器自检'));
  await u.click(screen.getByRole('button',{name:'申请工具自检'}));
  expect(await screen.findByText(/控件、填写、点击结果及资源关闭均/)).toBeVisible();
  expect(screen.queryByRole('region',{name:'不可信网页摘录'})).toBeNull();
});

it('requires inspect then uses only the opaque exact control reference once',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string,operation:{kind:string})=>({request_id:id,performed:true,controls:operation.kind==='inspect'?[{control_id:'fixture-control',role:'button',name:'digit-2'}]:[]}));
  const bridge={remoteComputerOperate} as unknown as RemoteWorkspaceBridge;
  const {rerender}=render(<ComputerToolsWorkspace bridge={bridge} disabled={false}/>);
  const u=userEvent.setup();
  expect(remoteComputerOperate).not.toHaveBeenCalled();expect(screen.queryByRole('button',{name:'申请点击'})).toBeNull();
  await u.click(screen.getByRole('button',{name:'申请识别窗口控件'}));
  const press=await screen.findByRole('button',{name:'申请点击'});
  rerender(<ComputerToolsWorkspace bridge={bridge} disabled/>);expect(press).toBeDisabled();
  rerender(<ComputerToolsWorkspace bridge={bridge} disabled={false}/>);
  await u.click(press);
  await waitFor(()=>expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'press',control_id:'fixture-control'}));
  expect(screen.queryByRole('button',{name:'申请点击'})).toBeNull();
  expect(remoteComputerOperate).toHaveBeenCalledTimes(2);
});

it('shows observation-only controls without offering click or fill',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string)=>({request_id:id,performed:true,controls:[{control_id:'readonly-control',role:'observation',name:'editor-structure'}]}));
  const bridge={remoteComputerOperate} as unknown as RemoteWorkspaceBridge;
  render(<ComputerToolsWorkspace bridge={bridge} disabled={false}/>);
  const u=userEvent.setup();
  await u.click(screen.getByRole('button',{name:'申请识别窗口控件'}));
  expect(await screen.findByText('只读')).toBeVisible();
  expect(screen.queryByRole('button',{name:'申请点击'})).toBeNull();
  expect(screen.queryByRole('button',{name:'申请填写普通文本'})).toBeNull();
  expect(remoteComputerOperate).toHaveBeenCalledTimes(1);
});

it('only offers approved same-origin controls from a matching page and dispatches explicit follow/search requests',async()=>{
  const first='https://fixture.test/start', next='https://fixture.test/next', search='https://fixture.test/search';
  const remoteBrowserRead=vi.fn(async(id:string,{action}:BrowserReadRequest)=>{
    if(action?.kind==='inspect')return {request_id:id,source_url:first,untrusted_document_text:'page text',controls:[
      {kind:'link',label:'下一页',target:next},
      {kind:'link',label:'越界链接',target:'https://other.test/not-authorized'},
      {kind:'search',label:'公开搜索',target:search,field:'q'}]};
    if(action?.kind==='follow')return {request_id:id,source_url:next,untrusted_document_text:'next page',controls:[{kind:'search',label:'公开搜索',target:search,field:'q'}]};
    return {request_id:id,untrusted_document_text:'搜索结果（无后续控件）'};
  });
  const bridge={remoteBrowserRead} as unknown as RemoteWorkspaceBridge;
  render(<BrowserToolsWorkspace bridge={bridge} disabled={false}/>);
  const u=userEvent.setup();
  await u.type(screen.getByLabelText('目标网页地址'),first);
  await u.click(screen.getByRole('button',{name:'申请打开网页'}));
  expect(await screen.findByText('下一页')).toBeVisible();
  expect(screen.queryByText('越界链接')).toBeNull();
  expect(remoteBrowserRead).toHaveBeenCalledTimes(1);
  await u.click(screen.getByRole('button',{name:'申请打开链接'}));
  await screen.findByText('next page');
  expect(remoteBrowserRead).toHaveBeenLastCalledWith(expect.any(String),{url:first,action:{kind:'follow',target:next}});
  await u.click(screen.getByRole('button',{name:'填写公开搜索词'}));
  const input=screen.getByLabelText('公开搜索词（不填写密码、令牌或私密信息）');
  await u.type(input,'public docs');
  await u.click(screen.getByRole('button',{name:'申请提交搜索'}));
  expect(await screen.findByText('搜索结果（无后续控件）')).toBeVisible();
  expect(remoteBrowserRead).toHaveBeenLastCalledWith(expect.any(String),{url:next,action:{kind:'search',target:search,field:'q',text:'public docs'}});
  expect(screen.queryByRole('button',{name:'填写公开搜索词'})).toBeNull();
});
it('does not create actionable controls when target receipt lacks a verified page URL',async()=>{
  const remoteBrowserRead=vi.fn(async(id:string)=>({request_id:id,untrusted_document_text:'legacy text',controls:[{kind:'link',label:'不可猜测来源',target:'https://fixture.test/next'}]}));
  render(<BrowserToolsWorkspace bridge={{remoteBrowserRead} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const u=userEvent.setup();
  await u.type(screen.getByLabelText('目标网页地址'),'https://fixture.test/');
  await u.click(screen.getByRole('button',{name:'申请打开网页'}));
  expect(await screen.findByText('legacy text')).toBeVisible();
  expect(screen.queryByRole('button',{name:'申请打开链接'})).toBeNull();
});

it('accepts literal target loopback HTTP with a port, without accepting arbitrary HTTP or cross-origin controls',async()=>{
  const first='http://127.0.0.1:5173/start',next='http://127.0.0.1:5173/next';
  const remoteBrowserRead=vi.fn(async(id:string,request:BrowserReadRequest)=>({request_id:id,source_url:request.url,untrusted_document_text:'local development page',controls:[{kind:'link',label:'同源链接',target:next},{kind:'link',label:'跨端口链接',target:'http://127.0.0.1:5174/next'}]}));
  render(<BrowserToolsWorkspace bridge={{remoteBrowserRead} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const u=userEvent.setup(),input=screen.getByLabelText('目标网页地址'),open=screen.getByRole('button',{name:'申请打开网页'});
  for(const bad of ['http://192.168.1.1:5173/start','http://localhost:5173/start','http://2130706433:5173/start']){await u.clear(input);await u.type(input,bad);expect(open).toBeDisabled();}
  await u.clear(input);await u.type(input,first);await u.click(open);
  expect(await screen.findByText('同源链接')).toBeVisible();expect(screen.queryByText('跨端口链接')).toBeNull();
  expect(remoteBrowserRead).toHaveBeenCalledWith(expect.any(String),{url:first,action:{kind:'inspect'}});
});

it('keeps a pending tool request scoped to the session across workspace navigation',async()=>{
  let complete:((value:{request_id:string;untrusted_document_text:string})=>void)|undefined;
  let requestId='';
  const remoteBrowserRead=vi.fn((id:string)=>new Promise<{request_id:string;untrusted_document_text:string}>(resolve=>{requestId=id;complete=resolve;}));
  const remoteComputerOperate=vi.fn(async(id:string)=>({request_id:id,performed:true,controls:[]}));
  const {RemoteWorkspace}=await import('./RemoteWorkspace');
  const session={sessionId:'fixture-session',peerDeviceId:'peer',peerAlias:'Fixture',state:'active' as const,capabilities:['browser','computer'] as ('browser'|'computer')[],expiresAt:''};
  const bridge={remoteBrowserRead,remoteComputerOperate} as unknown as RemoteWorkspaceBridge;
  const props={bridge,session,onTask:()=>{},transfers:[]};
  const {rerender}=render(<RemoteWorkspace {...props} section="browser"/>);
  const u=userEvent.setup();
  await u.type(await screen.findByLabelText('目标网页地址'),'https://fixture.test/');
  await u.click(screen.getByRole('button',{name:'申请读取网页静态正文'}));
  expect(remoteBrowserRead).toHaveBeenCalledTimes(1);
  rerender(<RemoteWorkspace {...props} section="computer"/>);
  expect(await screen.findByRole('button',{name:'申请识别窗口控件'})).toBeDisabled();
  expect(screen.getByText(/浏览器操作仍在等待目标端处理/)).toBeVisible();
  expect(remoteComputerOperate).not.toHaveBeenCalled();
  complete?.({request_id:requestId,untrusted_document_text:'retained result'});
  await waitFor(()=>expect(screen.getByRole('button',{name:'申请识别窗口控件'})).toBeEnabled());
  rerender(<RemoteWorkspace {...props} section="browser"/>);
  expect(await screen.findByText('retained result')).toBeVisible();
  expect(remoteBrowserRead).toHaveBeenCalledTimes(1);
});

it('does not present malformed or repeated computer handles as actionable controls',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string)=>({request_id:id,performed:true,controls:[
    {control_id:'fixture-control',role:'button',name:'One'},
    {control_id:'fixture-control',role:'button',name:'Two'},
  ]}));
  render(<ComputerToolsWorkspace bridge={{remoteComputerOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  await userEvent.setup().click(screen.getByRole('button',{name:'申请识别窗口控件'}));
  expect(await screen.findByText(/电脑操作回执未核实/)).toBeVisible();
  expect(screen.queryByRole('button',{name:'申请点击'})).toBeNull();
});

it('can read the target-selected current page without inventing or sending a URL',async()=>{
  const current='http://127.0.0.1:5173/start',next='http://127.0.0.1:5173/next';
  const remoteBrowserRead=vi.fn(async(id:string,{action}:BrowserReadRequest)=>({
    request_id:id,source_url:action?.kind==='current'?current:next,
    untrusted_document_text:action?.kind==='current'?'selected target page':'next page',
    controls:action?.kind==='current'?[{kind:'link',label:'进入下一页',target:next}]:[]
  }));
  const bridge={remoteBrowserRead} as unknown as RemoteWorkspaceBridge;
  render(<BrowserToolsWorkspace bridge={bridge} disabled={false}/>);
  const u=userEvent.setup();
  expect(screen.getByLabelText('目标网页地址')).toHaveValue('');
  expect(remoteBrowserRead).not.toHaveBeenCalled();
  await u.click(screen.getByRole('button',{name:'申请读取当前网页'}));
  expect(remoteBrowserRead).toHaveBeenCalledWith(expect.any(String),{action:{kind:'current'}});
  expect(await screen.findByText('selected target page')).toBeVisible();
  expect(screen.getByLabelText('目标网页地址')).toHaveValue(current);
  await u.click(screen.getByRole('button',{name:'申请打开链接'}));
  expect(remoteBrowserRead).toHaveBeenLastCalledWith(expect.any(String),{url:current,action:{kind:'follow',target:next}});
  expect(await screen.findByText('next page')).toBeVisible();
});

it('presents native semantic control names in Chinese without replacing their opaque references',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string,operation:{kind:string})=>({
    request_id:id,performed:true,controls:operation.kind==='inspect'?[
      {control_id:'opaque-tab',role:'button',name:'select-tab-2'},
      {control_id:'opaque-doc',role:'text_field',name:'empty-document'},
      {control_id:'opaque-next',role:'button',name:'next-page'},
    ]:[]
  }));
  render(<ComputerToolsWorkspace bridge={{remoteComputerOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const u=userEvent.setup();
  await u.click(screen.getByRole('button',{name:'申请识别窗口控件'}));
  expect(await screen.findByText('选择第 2 个标签页')).toBeVisible();
  expect(screen.getByText('空白文档编辑区')).toBeVisible();
  const next=screen.getByText('下一页').closest('li');
  expect(next).not.toBeNull();
  await u.click(next!.querySelector('button')!);
  expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'press',control_id:'opaque-next'});
});

it('operates only reviewed managed-browser control IDs and requires a fresh inspect after actions',async()=>{
  const page='http://127.0.0.1:5173/project';
  const clickId='7d31e505-3c2c-486e-9366-e880aa400001';
  const fillId='7d31e505-3c2c-486e-9366-e880aa400002';
  const remoteBrowserOperate=vi.fn(async(id:string,op:{kind:string;control_id?:string;text?:string;url?:string})=>{
    if(op.kind==='inspect')return {request_id:id,source_url:page,untrusted_document_text:'<script>untrusted</script>',performed:false,resources_closed:false,controls:[
      {control_id:clickId,role:'button',label:'刷新结果'},
      {control_id:fillId,role:'textbox',label:'搜索词'},
    ]};
    return {request_id:id,source_url:op.kind==='close'?undefined:page,performed:op.kind!=='close',resources_closed:op.kind==='close',controls:[]};
  });
  render(<BrowserToolsWorkspace bridge={{remoteBrowserOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const panel=within(screen.getByRole('region',{name:'独立受管浏览器'}));
  const u=userEvent.setup();
  expect(remoteBrowserOperate).not.toHaveBeenCalled();
  await u.click(panel.getByRole('button',{name:'申请打开并识别网页'}));
  expect(remoteBrowserOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'inspect'});
  expect(await panel.findByText('<script>untrusted</script>')).toBeVisible();
  await u.click(screen.getByRole('button',{name:'无需插件的匿名网页静态读取'}));
  expect(screen.getByRole('button',{name:'申请读取当前网页'})).toBeDisabled();
  await u.click(panel.getByRole('button',{name:'申请点击'}));
  await waitFor(()=>expect(remoteBrowserOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'click',control_id:clickId}));
  expect(panel.queryByRole('button',{name:'申请点击'})).toBeNull();
  expect(await panel.findByText(/点击已派发/)).toBeVisible();
  expect(panel.queryByRole('button',{name:'申请填写文本'})).toBeNull();
  await u.click(panel.getByRole('button',{name:'申请重新识别网页'}));
  await u.click(await panel.findByRole('button',{name:'申请填写文本'}));
  await u.type(panel.getByLabelText('普通网页输入（不含凭据）'),'test text');
  await u.click(panel.getByRole('button',{name:'提交填写申请'}));
  await waitFor(()=>expect(remoteBrowserOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'fill',control_id:fillId,text:'test text'}));
  await u.click(panel.getByRole('button',{name:'关闭受管浏览器'}));
  await waitFor(()=>expect(remoteBrowserOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'close'}));
  expect(await panel.findByText('已确认本次受管浏览器资源关闭。')).toBeVisible();
  expect(remoteBrowserOperate).toHaveBeenCalledTimes(5);
});

it('rejects malformed dynamic handles before offering any actions',async()=>{
  const page='https://fixture.test/current';
  const remoteBrowserOperate=vi.fn(async(id:string,op:{kind:string;url?:string})=>({
    request_id:id,source_url:page,untrusted_document_text:'own approved page',
    performed:op.kind!=='inspect',resources_closed:false,
    controls:op.kind==='inspect'?[{control_id:'not-a-uuid',role:'button',label:'不可信'}]:[]
  }));
  render(<BrowserToolsWorkspace bridge={{remoteBrowserOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const u=userEvent.setup();
  const panel=within(screen.getByRole('region',{name:'独立受管浏览器'}));
  await u.click(panel.getByRole('button',{name:'申请打开并识别网页'}));
  expect(await screen.findByText(/受管浏览器回执未核实/)).toBeVisible();
  expect(panel.queryByRole('button',{name:'申请点击'})).toBeNull();
  expect(remoteBrowserOperate).toHaveBeenCalledTimes(1);
});

it('allows explicit navigation within the observed origin and rejects a different scheme or host in the UI',async()=>{
  const page='https://fixture.test/start',destination='https://fixture.test/detail';
  const remoteBrowserOperate=vi.fn(async(id:string,op:{kind:string;url?:string})=>({
    request_id:id,source_url:op.kind==='navigate'?op.url:page,
    ...(op.kind==='inspect'?{untrusted_document_text:'target page'}:{}),
    performed:op.kind==='navigate',resources_closed:false,controls:[]
  }));
  render(<BrowserToolsWorkspace bridge={{remoteBrowserOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const panel=within(screen.getByRole('region',{name:'独立受管浏览器'}));
  const u=userEvent.setup();
  await u.click(panel.getByRole('button',{name:'申请打开并识别网页'}));
  await panel.findByText('target page');
  await u.click(panel.getByText('同源页面导航'));
  const field=panel.getByLabelText('受管浏览器地址（限当前已批准源）');
  const navigate=panel.getByRole('button',{name:'申请导航'});
  for(const bad of ['https://other.test/detail','http://fixture.test/detail','https://fixture.test/detail?token=secret']){
    await u.clear(field);await u.type(field,bad);expect(navigate).toBeDisabled();
  }
  expect(remoteBrowserOperate).toHaveBeenCalledTimes(1);
  await u.clear(field);await u.type(field,destination);
  await u.click(navigate);
  expect(remoteBrowserOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'navigate',url:destination});
  expect(await panel.findByText(/同源导航地址已核实/)).toBeVisible();
});

it('never retries a managed browser action with an uncertain effect and keeps explicit shutdown available',async()=>{
  const page='https://fixture.test/start';
  const remoteBrowserOperate=vi.fn(async(id:string,op:{kind:string})=>{
    if(op.kind==='inspect')return {request_id:id,source_url:page,untrusted_document_text:'target review',performed:false,resources_closed:false,controls:[
      {control_id:'7d31e505-3c2c-486e-9366-e880aa400010',role:'button',label:'执行操作'},
    ]};
    if(op.kind==='click')throw Error('StateUnknown: target effect could not be confirmed');
    return {request_id:id,performed:false,resources_closed:true,controls:[]};
  });
  render(<BrowserToolsWorkspace bridge={{remoteBrowserOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const u=userEvent.setup(),panel=within(screen.getByRole('region',{name:'独立受管浏览器'}));
  await u.click(panel.getByRole('button',{name:'申请打开并识别网页'}));
  await u.click(await panel.findByRole('button',{name:'申请点击'}));
  expect(await screen.findByText(/结果未确认或未获准，不会自动重试/)).toBeVisible();
  expect(panel.queryByRole('button',{name:'申请点击'})).toBeNull();
  expect(remoteBrowserOperate).toHaveBeenCalledTimes(2);
  await u.click(panel.getByRole('button',{name:'关闭受管浏览器'}));
  expect(await panel.findByText('已确认本次受管浏览器资源关闭。')).toBeVisible();
  expect(remoteBrowserOperate).toHaveBeenCalledTimes(3);
});


const syntheticWindowFrame={frame_id:'b161505d-fb3a-43e4-9e88-58319de60001',width:100,height:50,mime_type:'image/png' as const,data_base64:'iVBORw0KGgoAAAANSUhEUgAAAGQAAAAyCAIAAAAlV+npAAAAa0lEQVR4nO3QUQkAIBTAwBfBiEYxuhX8G8LBAoybtY8em/zgo2DBgpUHCxasPFiwYOXBggUrDxYsWHmwYMHKgwULVh4sWLDyYMGClQcLFqw8WLBg5cGCBSsPFixYebBgwcqDBQtWHixYsPIuF5hQj84KMLEAAAAASUVORK5CYII='};
function loadFrameImage(img:HTMLElement){
  Object.defineProperty(img,'naturalWidth',{configurable:true,value:100});
  Object.defineProperty(img,'naturalHeight',{configurable:true,value:50});
  vi.spyOn(img,'getBoundingClientRect').mockReturnValue(new DOMRect(10,20,200,100));
  fireEvent.load(img);
}

it('maps pointer position to the exact approved screenshot and never reuses a dispatched visual frame',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string,op:{kind:string})=>
    op.kind==='snapshot'?{request_id:id,performed:true,controls:[],frame:syntheticWindowFrame}:
      {request_id:id,performed:false,dispatched:true,controls:[]});
  render(<ComputerToolsWorkspace bridge={{remoteComputerOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const visual=within(screen.getByRole('region',{name:'选定窗口视觉操作'}));
  const u=userEvent.setup();
  expect(remoteComputerOperate).not.toHaveBeenCalled();
  await u.click(visual.getByRole('button',{name:'申请窗口截图'}));
  const img=await visual.findByAltText('目标端已批准共享的窗口画面');
  expect(visual.getByRole('button',{name:'申请单击'})).toBeDisabled();
  loadFrameImage(img);
  fireEvent.click(img,{clientX:110,clientY:70});
  expect(visual.getByLabelText('横坐标')).toHaveValue(50);
  expect(visual.getByLabelText('纵坐标')).toHaveValue(25);
  expect(remoteComputerOperate).toHaveBeenCalledTimes(1);
  await u.click(visual.getByRole('button',{name:'申请双击'}));
  expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'click',frame_id:syntheticWindowFrame.frame_id,x:50,y:25,click_count:2});
  expect(await visual.findByText(/操作已派发，尚未核实实际效果/)).toBeVisible();
  expect(visual.queryByAltText('目标端已批准共享的窗口画面')).toBeNull();
  expect(visual.queryByRole('button',{name:'申请双击'})).toBeNull();
});

it('supports fresh frame-bound scroll, ordinary text and key actions without exposing global coordinates',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string,op:{kind:string})=>
    op.kind==='snapshot'?{request_id:id,performed:true,controls:[],frame:syntheticWindowFrame}:
      {request_id:id,performed:false,dispatched:true,controls:[]});
  render(<ComputerToolsWorkspace bridge={{remoteComputerOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const visual=within(screen.getByRole('region',{name:'选定窗口视觉操作'}));
  const u=userEvent.setup();
  const snapshot=async()=>{await u.click(visual.getByRole('button',{name:'申请窗口截图'}));loadFrameImage(await visual.findByAltText('目标端已批准共享的窗口画面'));};
  await snapshot();
  fireEvent.change(visual.getByLabelText('横坐标'),{target:{value:'15'}});
  fireEvent.change(visual.getByLabelText('纵坐标'),{target:{value:'8'}});
  await u.click(visual.getByRole('button',{name:'确定坐标'}));
  await u.selectOptions(visual.getByLabelText('滚动方向'),'right');
  fireEvent.change(visual.getByLabelText('滚动行数'),{target:{value:'4'}});
  await u.click(visual.getByRole('button',{name:'申请滚动'}));
  expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'scroll',frame_id:syntheticWindowFrame.frame_id,x:15,y:8,direction:'right',lines:4});
  await snapshot();await u.type(visual.getByLabelText('普通窗口输入（不含密码或令牌）'),'sample');
  await u.click(visual.getByRole('button',{name:'申请窗口输入'}));
  expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'type_text',frame_id:syntheticWindowFrame.frame_id,text:'sample'});
  await snapshot();await u.selectOptions(visual.getByLabelText('普通按键'),'PageDown');
  await u.click(visual.getByRole('button',{name:'申请按键'}));
  expect(remoteComputerOperate).toHaveBeenLastCalledWith(expect.any(String),{kind:'key',frame_id:syntheticWindowFrame.frame_id,key:'PageDown'});
  expect(remoteComputerOperate).toHaveBeenCalledTimes(6);
});

it('rejects unexpected screenshot dimensions without rendering or allowing visual actions',async()=>{
  const remoteComputerOperate=vi.fn(async(id:string)=>({request_id:id,performed:true,controls:[],frame:{...syntheticWindowFrame,width:101}}));
  render(<ComputerToolsWorkspace bridge={{remoteComputerOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
  const visual=within(screen.getByRole('region',{name:'选定窗口视觉操作'}));
  await userEvent.setup().click(visual.getByRole('button',{name:'申请窗口截图'}));
  expect(await screen.findByText(/窗口截图回执未核实/)).toBeVisible();
  expect(visual.queryByAltText('目标端已批准共享的窗口画面')).toBeNull();
});


it('validates dimensions before decoding a bounded JPEG screenshot',()=>{
  const jpeg={...syntheticWindowFrame,mime_type:'image/jpeg',data_base64:'/9j/4AAQSkZJRgABAQAASABIAAD/4QBMRXhpZgAATU0AKgAAAAgAAYdpAAQAAAABAAAAGgAAAAAAA6ABAAMAAAABAAEAAKACAAQAAAABAAAAZKADAAQAAAABAAAAMgAAAAD/7QA4UGhvdG9zaG9wIDMuMAA4QklNBAQAAAAAAAA4QklNBCUAAAAAABDUHYzZjwCyBOmACZjs+EJ+/8AAEQgAMgBkAwEiAAIRAQMRAf/EAB8AAAEFAQEBAQEBAAAAAAAAAAABAgMEBQYHCAkKC//EALUQAAIBAwMCBAMFBQQEAAABfQECAwAEEQUSITFBBhNRYQcicRQygZGhCCNCscEVUtHwJDNicoIJChYXGBkaJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6g4SFhoeIiYqSk5SVlpeYmZqio6Slpqeoqaqys7S1tre4ubrCw8TFxsfIycrS09TV1tfY2drh4uPk5ebn6Onq8fLz9PX29/j5+v/EAB8BAAMBAQEBAQEBAQEAAAAAAAABAgMEBQYHCAkKC//EALURAAIBAgQEAwQHBQQEAAECdwABAgMRBAUhMQYSQVEHYXETIjKBCBRCkaGxwQkjM1LwFWJy0QoWJDThJfEXGBkaJicoKSo1Njc4OTpDREVGR0hJSlNUVVZXWFlaY2RlZmdoaWpzdHV2d3h5eoKDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uLj5OXm5+jp6vLz9PX29/j5+v/bAEMAAwMDAwMDBQMDBQcFBQUHCQcHBwcJDAkJCQkJDA4MDAwMDAwODg4ODg4ODhERERERERQUFBQUFhYWFhYWFhYWFv/bAEMBAwQEBgUGCgUFChcQDRAXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXF//dAAQAB//aAAwDAQACEQMRAD8A+dKKKK/TT8MCiiigAooooAKKKKACiiigAooooAKKKKAP/9D50ooor9NPwwKKKKACiiigAooooAKKKKACiiigAooooA//0fnSiiiv00/DAooooAKKKKACiiigAooooAKKKKACiiigD//S+dKKKK/TT8MCiiigAooooAKKKKACiiigAooooAKKKKAP/9k='};
  expect(parseComputerFrame(jpeg)?.width).toBe(100);
  expect(parseComputerFrame(jpeg)?.height).toBe(50);
  expect(parseComputerFrame({...jpeg,width:101})).toBeNull();
  expect(parseComputerFrame({...jpeg,mime_type:'image/png'})).toBeNull();
  expect(parseComputerFrame({...jpeg,data_base64:jpeg.data_base64.repeat(100)})).toBeNull();
});

it('allows a verified browser close after target pauses new browser actions',async()=>{
 const {RemoteWorkspace}=await import('./RemoteWorkspace');
 const browser=vi.fn(async(id:string,operation:import('../../lib/types').BrowserOperation)=>({request_id:id,source_url:operation.kind==='inspect'?'https://fixture.test/':undefined,controls:[],performed:false,resources_closed:operation.kind==='close'}));
 const bridge={remoteBrowserOperate:browser} as unknown as RemoteWorkspaceBridge;
 const session:import('../../lib/types').ActiveSession={sessionId:'s',peerDeviceId:'d',peerAlias:'Fixture',state:'active',capabilities:['browser'],expiresAt:'',readiness:{state:'active',target_admission:'open',operations:{'browser.operate':'target_check','browser.read':'target_check','browser.close':'target_check'}}};
 const props={bridge,session,section:'browser' as const,onTask:vi.fn(),transfers:[]};
 const v=render(<RemoteWorkspace {...props}/>);const u=userEvent.setup();
 await u.click(await screen.findByRole('button',{name:'申请打开并识别网页'}));
 await screen.findByRole('button',{name:'关闭受管浏览器'});
 v.rerender(<RemoteWorkspace {...props} session={{...session,readiness:{state:'active',target_admission:'paused',operations:{'browser.operate':'paused','browser.read':'paused','browser.close':'target_check'}}}}/>);
 expect(screen.getByRole('button',{name:'申请重新识别网页'})).toBeDisabled();
 await u.click(screen.getByRole('button',{name:'无需插件的匿名网页静态读取'}));
  expect(screen.getByRole('button',{name:'申请读取当前网页'})).toBeDisabled();
 await u.click(screen.getByRole('button',{name:'关闭受管浏览器'}));
 expect(await screen.findByText('已确认本次受管浏览器资源关闭。')).toBeVisible();
 expect(browser).toHaveBeenLastCalledWith(expect.any(String),{kind:'close'});
});

it('requests an exact initial webpage from the controller only after the user supplies its address',async()=>{
 const url='https://example.test/project';
 const remoteBrowserOperate=vi.fn(async(id:string)=>({request_id:id,source_url:url,performed:true,resources_closed:false,controls:[]}));
 render(<BrowserToolsWorkspace bridge={{remoteBrowserOperate} as unknown as RemoteWorkspaceBridge} disabled={false}/>);
 const panel=within(screen.getByRole('region',{name:'独立受管浏览器'}));
 const user=userEvent.setup();
 expect(panel.getByRole('button',{name:'申请访问网页'})).toBeDisabled();
 await user.type(panel.getByLabelText('网页地址'),url);
 await user.click(panel.getByRole('button',{name:'申请访问网页'}));
 await waitFor(()=>expect(remoteBrowserOperate).toHaveBeenCalledWith(expect.any(String),{kind:'navigate',url}));
 expect(await panel.findByText(url)).toBeVisible();
});
