import {Disclosure} from '../../components/Disclosure';
const labels:Record<string,string>={
  request:'本次请求',query:'查询',pattern:'匹配模式',offset:'跳过结果数',limit:'最多返回条数',
  url:'目标网址',source_url:'当前网页地址',operation:'具体操作',phase:'批准阶段',kind:'操作类型',request_id:'请求编号',control_label:'已审核控件',controls:'拟分享控件',label:'显示标签',role:'控件角色',scope_label:'本机窗口范围',frame_id:'画面标识',x:'横坐标（像素）',y:'纵坐标（像素）',click_count:'点击次数',direction:'滚动方向',lines:'滚动行数',key:'按键',control_id:'控件标识',text:'本次普通文字输入',untrusted_document_text:'不可信网页摘录（待批准分享）',window:'目标窗口',window_id:'窗口标识',app_id:'应用标识',pid:'进程编号',process_start:'进程启动标识',reference:'控件引用',
  peer:'请求设备',peer_device_id:'请求设备',fingerprint:'设备指纹',session:'会话',root:'共享范围',project_directory:'项目目录',
  entry_kind:'传输对象',files_count:'文件数',directories_count:'目录数（含根目录）',content_bytes:'内容大小（字节）',archive_bytes:'传输流大小（字节）',manifest_sha256:'目录清单摘要',local_relative:'本机相对路径',
  path:'文件路径',relative_path:'相对路径',preview:'文件变更预览',checkpoint:'来源与断点',resuming:'是否恢复',confirmed_offset:'已确认字节',
  prefix_sha256:'断点摘要',transfer_id:'传输编号',action_name:'执行动作',program:'程序',args:'参数（逐项）',fixed_args:'固定参数',
  working_dir:'执行目录',timeout_seconds:'最长运行时间（秒）',is_high_privilege:'高权限',scope:'授权范围',retention:'断点保留规则',
  config:'终端配置',terminal_id:'终端编号',rows:'行数',cols:'列数',task_id:'任务编号',original_session_id:'原会话',state:'任务状态',
  expected_size:'预计大小（字节）',incoming_size:'接收大小（字节）',total_size:'总大小（字节）',size_bytes:'大小（字节）',expected_sha256:'文件摘要',new_sha256:'新内容摘要',
  existing_sha256:'已有文件摘要',existing_size:'已有文件大小',target_exists:'目标已存在',source_sha256:'来源摘要',target_path:'目标路径',overwrite:'覆盖原件'
};
const label=(key:string,directory:boolean)=>directory&&['incoming_size','total_size','expected_size'].includes(key)?'传输流大小（字节）':directory&&['expected_sha256','incoming_sha256','sha256'].includes(key)?'传输流摘要':labels[key]??key;
function Value({value,depth=0,directory=false}:{value:unknown;depth?:number;directory?:boolean}){
  if(value===null||value===undefined)return <span className="text-[var(--text-secondary)]">无</span>;
  if(typeof value==='boolean')return <span>{value?'是':'否'}</span>;
  if(typeof value==='number'||typeof value==='string')return <code className="whitespace-pre-wrap break-all">{String(value)}</code>;
  if(depth>=5)return <pre className="whitespace-pre-wrap break-all">{JSON.stringify(value,null,2)}</pre>;
  if(Array.isArray(value))return value.length?<ol className="pl-4 list-decimal space-y-1">{value.map((v,i)=><li key={i}>{typeof v==='string'?<code className="whitespace-pre-wrap break-all">{JSON.stringify(v)}</code>:<Value value={v} depth={depth+1} directory={directory}/>}</li>)}</ol>:<span>无</span>;
  if(typeof value==='object')return <dl className="space-y-2">{Object.entries(value).map(([key,child])=><div key={key} className="rounded border border-[var(--border-default)] p-2"><dt className="font-medium text-[var(--text-secondary)]">{label(key,directory)}</dt><dd className="mt-1 min-w-0"><Value value={key==='entry_kind'&&child==='directory'?'文件夹':key==='entry_kind'&&child==='file'?'文件':child} depth={depth+1} directory={directory}/></dd></div>)}</dl>;
  return <span>{String(value)}</span>;
}
export function OperationFacts({details}:{details:unknown}){
  const fields=details&&typeof details==='object'?details as Record<string,unknown>:{};
  const preview=fields.preview&&typeof fields.preview==='object'?fields.preview as Record<string,unknown>:fields;
  const directory=fields.entry_kind==='directory';
  const overwriting=!directory&&(preview.target_exists===true||typeof preview.existing_sha256==='string');
  return <div className="space-y-2 text-xs">{overwriting&&<p>覆盖后也会在目标目录保留旧原件供本机恢复。若发生冲突，请核对目标文件与隐藏的 .devbridge-meta-〈传输编号〉.original，不要盲目重试覆盖。</p>}<Value value={details} directory={directory}/><Disclosure keepMounted={false} label="高级：完整原始请求"><pre className="text-xs whitespace-pre-wrap break-all max-h-52 overflow-auto">{JSON.stringify(details,null,2)}</pre></Disclosure></div>;
}
