// Desktop IPC rejects with legacy strings as well as structured domain failures.
// Only product-owned copy and recognized codes cross the presentation boundary.
type Tone = 'status' | 'ended' | 'error';
type Copy = {title:string; description:string; tone:Tone};
const noticesByText=new Map<string,Copy>();
export const desktopMessage=(value:Copy)=>[value.title,value.description].filter(Boolean).join('。');
function notice(title:string,description:string,tone:Tone='error'):Copy {
  const value={title,description,tone};
  noticesByText.set(desktopMessage(value),value);
  return value;
}
const reconnect='请重新生成协助码或使用长期协助码连接，并在被协助端确认授权。';
const codes={
  INTERNAL_ERROR:notice('本机未能完成操作','请刷新当前页面；若反复出现，可在「设置」中生成诊断预览。'),
  INVALID_ARGUMENT:notice('输入内容不符合要求','请核对必填项和格式，再提交。'),
  UNAUTHENTICATED:notice('未能确认设备身份','请核对目标设备并重新发起连接。'),
  SESSION_EXPIRED:notice('协助授权已到期',reconnect,'ended'),
  APPROVAL_REQUIRED:notice('需要对方批准','请等待被协助端确认这项操作，无需重复提交。','status'),
  PERMISSION_DENIED:notice('此操作未获授权','请查看本次协助授予的权限；如需额外权限，请让对方确认。'),
  SESSION_REVOKED:notice('协助已结束',reconnect,'ended'),
  NETWORK_FAILURE:notice('网络连接异常','检查两端网络和中继状态。若操作已经提交，请先查看回执。'),
  TIMEOUT:notice('未及时收到响应','请确认对方在线并查看操作状态，避免重复提交。'),
  REMOTE_EXECUTION_FAILED:notice('目标设备未能完成操作','请在工作台查看对应任务或操作记录。'),
  STATE_UNKNOWN:notice('操作结果待确认','请刷新状态并核对原请求的回执，不要重复提交。','status'),
  REQUEST_CONFLICT:notice('当前状态不允许此操作','请刷新当前页面并检查已有操作，再决定下一步。'),
  CAPABILITY_UNAVAILABLE:notice('此功能暂不可用','请检查对方设备的版本、插件和已授予权限。'),
  UNSUPPORTED_VERSION:notice('设备版本不兼容','请核对两端 AgentLink 与中继版本，升级不兼容的一端后再连接。'),
  MESSAGE_TOO_LARGE:notice('请求内容过大','请缩小本次提交的内容或分批提交。'),
  MESSAGE_EXPIRED:notice('这次请求已失效','请刷新并核对原请求的状态；如仍需要，请重新发起。','ended'),
  PROTOCOL_VIOLATION:notice('收到无法识别的设备响应','请核对两端版本；本次操作不能视为成功。'),
  IDENTITY_CHANGED:notice('设备身份发生变化','请通过可信渠道重新核对设备身份，确认一致后再连接。'),
  INVITE_INVALID:notice('协助信息不匹配或已失效','请核对对方的设备 ID 和协助码。临时码须有效且未使用；若从收藏连接，可到「收藏设备」更新保存的长期码。'),
  RATE_LIMITED:notice('请求过于频繁','请稍等片刻再试。'),
} as const;
export type DesktopErrorCode=keyof typeof codes;
const normalizedCodes=new Map(Object.keys(codes).map(key=>[key.replaceAll('_','').toLowerCase(),key as DesktopErrorCode]));
const active=notice('已有协助或连接请求','请先查看当前协助。如需切换，请手动结束当前协助或取消正在进行的连接，再连接另一台设备。','status');
const updating=notice('桌面端正在更新','请等待更新完成，再发起连接。','status');
const peer=notice('协助连接已失联',reconnect,'ended');
const idle=notice('协助因长时间空闲而结束',reconnect,'ended');
const verifyPackage=notice('安装包校验未通过','请重新从已配置的发布源下载，不要使用未通过校验的安装包。');
const oldUpdate=notice('升级信息已失效','请重新检查更新后再安装。','status');
const updateBusy=notice('暂时不能安装更新','请先完成当前协助或操作，再在「设置」中安装更新。不会自动断开连接。','status');
const updateConfig=notice('升级服务配置不可用','请检查当前安装包的更新渠道或联系发布方。');
const updateNetwork=notice('无法检查更新','请检查网络和更新服务，然后重新检查。');
const updateInstall=notice('新版本启动情况未确认','请打开 AgentLink 并查看已安装版本，再决定是否重新安装。');
const concurrentPlugin=notice('另一项插件操作正在进行','等待当前操作完成后再试。','status');
const privatePlugin=notice('插件文件或目录未通过安全检查','请检查插件中心的安装状态，不要放宽目录权限。');
const updateSize=notice('升级包超过大小限制','请使用发布方提供的受支持安装包。');
const changedFile=notice('目标文件在审批后发生了变化','请重新检查目标文件和传输记录，再决定是否重新提交。');
const deniedWrite=notice('对方未允许这次写入','请先核对目标文件和当前会话的写入权限。');
const unknown={
  connection:notice('协助请求未完成','请检查两端连接状态；如果已经发起连接，请先查看当前协助。'),
  approval:notice('授权结果未确认','请查看被协助端的待处理请求，不要重复批准。'),
  update:notice('更新操作未完成','请检查当前版本和更新渠道，再决定是否重新检查更新。'),
  plugin:notice('插件操作未完成','请刷新插件中心，核对安装和启用状态。'),
  file:notice('文件操作未确认','请核对传输记录和目标文件状态，避免重复写入。'),
  terminal:notice('终端操作未确认','请先查看终端状态和输出，不要重复发送命令。'),
  task:notice('任务操作未确认','请刷新任务列表并查看原请求的回执。'),
  settings:notice('设置操作未完成','请重新读取当前配置，确认变更是否已保存。'),
  workspace:notice('工作台操作未确认','请刷新当前工作区，核对原请求的结果。'),
  general:notice('操作未完成','请刷新当前状态并查看相关记录，确认结果后再试。'),
};
type Context=keyof typeof unknown;
const extraReasons=[
  ['stop the current connection first',active,'CURRENT_CONNECTION','REQUEST_CONFLICT'],
  ['desktop update in progress',updating,'UPDATE_IN_PROGRESS','REQUEST_CONFLICT'],
  ['stop connection before changing resources',notice('协助期间不能更改共享范围','如需更改，请手动结束当前协助后再保存。','status'),'RESOURCE_BUSY','REQUEST_CONFLICT'],
  ['stop active collaboration before managing retained files',notice('协助期间不能清理暂存文件','请等当前协助结束后再管理断点文件。','status'),'TRANSFER_BUSY','REQUEST_CONFLICT'],
  ['too many active transfers',notice('同时传输的文件已达上限','请等一个传输完成再添加文件。','status'),'TRANSFER_LIMIT','REQUEST_CONFLICT'],
  ['review the current diagnostic preview first',notice('需要先预览诊断内容','请重新生成预览，核对后再导出。','status'),'PREVIEW_REQUIRED','REQUEST_CONFLICT'],
  ['中继配置已改变，请重试',notice('中继地址已更改','请核对新的中继地址，再重新连接。'),'RELAY_CHANGED','REQUEST_CONFLICT'],
  ['session revoked',codes.SESSION_REVOKED,'REVOKED','SESSION_REVOKED'],
  ['assistance_plugin_unavailable',notice('插件暂不可用','请核对本机插件状态，并重新选择可用权限。'),'ASSISTANCE_PLUGIN_UNAVAILABLE','CAPABILITY_UNAVAILABLE'],
  ['assistance_receive_unavailable',notice('对方暂未开放协助','请让对方开启对应的临时或长期协助码后重试。','status'),'ASSISTANCE_NOT_OPEN','CAPABILITY_UNAVAILABLE'],
  ['owner_rejected',notice('对方已拒绝连接','如仍需协助，请与对方确认后重新发起。','ended'),'CONNECTION_REJECTED','PERMISSION_DENIED'],
  ['target owner denied session request',notice('对方已拒绝连接','如仍需协助，请与对方确认后重新发起。','ended'),'CONNECTION_REJECTED','PERMISSION_DENIED'],
  ['approval_timeout',notice('对方未及时确认连接','请确认对方在设备旁，然后重新发起。','ended'),'CONNECTION_APPROVAL_TIMEOUT','TIMEOUT'],
  ['协助码认证失败，请确认协助码仍有效。',notice('协助码错误或已失效','请核对对方提供的协助码，再重新连接。'),'ASSISTANCE_CODE_INVALID','UNAUTHENTICATED'],
  ['controller rejected target device fingerprint verification',notice('连接未确认','本机身份核验未通过，尚未开始协助。','ended'),'PAIRING_NOT_CONFIRMED','PERMISSION_DENIED'],
  ['controller pairing verification expired',notice('连接核验已过期','请重新发起连接。','ended'),'PAIRING_TIMEOUT','TIMEOUT'],
  ['file write denied by target owner',deniedWrite,'WRITE_DENIED','PERMISSION_DENIED'],
  ['resumable write denied by target owner',deniedWrite,'WRITE_DENIED','PERMISSION_DENIED'],
  ['file changed after owner approval',changedFile,'DESTINATION_CHANGED','REQUEST_CONFLICT'],
  ['destination changed after resumable write approval',changedFile,'DESTINATION_CHANGED','REQUEST_CONFLICT'],
  ['directory cursor expired or belongs to a different listing; refresh the directory',notice('目录列表已过期','请刷新目录以查看最新文件。'),'DIRECTORY_CURSOR_EXPIRED','REQUEST_CONFLICT'],
  ['staging or destination changed after resume approval',changedFile,'DESTINATION_CHANGED','REQUEST_CONFLICT'],
  ['network policy forbids independent update requests',notice('当前网络策略不允许在线更新','请联系管理员，或使用获准的离线安装包。'),'UPDATE_POLICY','PERMISSION_DENIED'],
  ['target has not enabled a verified local terminal',notice('对方未启用终端','请让对方检查本机终端设置和当前协助的终端权限。'),'TERMINAL_DISABLED','CAPABILITY_UNAVAILABLE'],
  ['terminal ended or its active lease expired',notice('终端已结束','请查看原终端的状态；如仍需要，可重新申请打开终端。','ended'),'TERMINAL_ENDED','REQUEST_CONFLICT'],
  ['terminal actor response unconfirmed; do not replay input',notice('未收到终端输入回执','请先读取终端输出，不要重复发送命令。','status'),'TERMINAL_RECEIPT_UNKNOWN','STATE_UNKNOWN'],
  ['会话或目录授权已变更',notice('会话或目录授权已变更','请先核对当前连接和授权目录，再重新发起传输。'),'TRANSFER_SCOPE_CHANGED'],
  ['传输结果待核实，请检查文件，不要盲目重试',notice('文件传输结果待核实','请检查文件和传输记录，不要盲目重试。'),'FILE_RECEIPT_UNKNOWN'],
  ['文件夹传输结果待核实，请检查目标目录，不要盲目重试',notice('文件夹传输结果待核实','请检查目标目录和传输记录，不要盲目重试。'),'DIRECTORY_RECEIPT_UNKNOWN'],
  ['当前连接暂不支持文件夹传输',notice('当前连接暂不支持文件夹传输','请升级不兼容的客户端后重新连接。'),'DIRECTORY_UNSUPPORTED'],
  ['directory destination already exists',notice('目标已有同名文件或文件夹','请选择其他目标目录，不会覆盖已有内容。'),'DIRECTORY_EXISTS','REQUEST_CONFLICT'],
  ['已有同名目标，请选择其他目录',notice('目标已有同名文件或文件夹','请选择其他目标目录，不会覆盖已有内容。'),'DIRECTORY_EXISTS'],
  ['directory transfer not negotiated',notice('当前连接暂不支持文件夹传输','请升级不兼容的客户端后重新连接。'),'DIRECTORY_UNSUPPORTED','CAPABILITY_UNAVAILABLE'],
  ['peer does not support verified directory transfers',notice('当前连接暂不支持文件夹传输','请升级不兼容的客户端后重新连接。'),'DIRECTORY_UNSUPPORTED','CAPABILITY_UNAVAILABLE'],
  ['directory publication receipt incomplete',notice('文件夹提交结果待核实','请核对传输记录和目标目录，不要重复发送。'),'DIRECTORY_RECEIPT_UNKNOWN','STATE_UNKNOWN'],
  ['无法确认目录传输结果',notice('文件夹提交结果待核实','请核对传输记录和目标目录，不要重复发送。'),'DIRECTORY_RECEIPT_UNKNOWN'],
  ['directory contains inaccessible, hidden, linked or unsafe entries',notice('文件夹中有不可传输的内容','请选择仅包含可访问普通文件和目录的文件夹；系统不会跳过这些内容后声称传输完成。'),'DIRECTORY_UNSAFE','PERMISSION_DENIED'],
  ['source directory changed during preparation',notice('源文件夹在准备传输时发生变化','请核对源目录内容和已有传输记录，再重新选择。'),'DIRECTORY_SOURCE_CHANGED','REQUEST_CONFLICT'],
  ['directory exceeds transfer limits',notice('文件夹超过传输限制','请将大目录分成较小的文件夹或分批选择文件。'),'DIRECTORY_LIMIT','MESSAGE_TOO_LARGE'],
  ['invalid directory archive',notice('文件夹内容校验失败','本次目录未确认提交，请核对传输记录。'),'DIRECTORY_INVALID','INVALID_ARGUMENT'],
  ['local destination already exists',notice('本机已有同名文件','请选择新的保存位置，原文件不会被覆盖。'),'FILE_EXISTS','REQUEST_CONFLICT'],
  ['release artifact checksum mismatch',verifyPackage,'PACKAGE_INTEGRITY','PERMISSION_DENIED'],
  ['update channel does not match the installed release',updateConfig,'UPDATE_CHANNEL','PERMISSION_DENIED'],
  ['artifact origin differs from trusted release endpoint',updateConfig,'UPDATE_SOURCE','PERMISSION_DENIED'],
  ['signed release version differs from announced version',verifyPackage,'UPDATE_VERSION','PERMISSION_DENIED'],
  ['请先通过一次性协助核对并绑定这台设备',notice('这台设备尚未绑定','请先让对方提供临时协助码，连接并确认设备身份。'),'DEVICE_NOT_BOUND','PERMISSION_DENIED'],
  ['RELAY_ASSISTANCE_UPGRADE_REQUIRED',notice('中继版本需要升级','请让管理员升级中继，并确认代理已转发新接口。无需更换协助码。'),'RELAY_UPGRADE_REQUIRED','UNSUPPORTED_VERSION'],
  ['对端设备 ID 与指定目标不一致，连接已停止。',notice('对方设备与指定目标不符','连接已停止。请向对方核对设备 ID，不要继续使用这组连接信息。'),'TARGET_ID_CHANGED','IDENTITY_CHANGED'],
  ['中继返回的设备 ID 不匹配，已停止连接。',notice('中继返回了其他设备','连接已停止。请核对中继地址和目标设备 ID。'),'RELAY_ID_MISMATCH','PROTOCOL_VIOLATION'],
  ['new file grant requires explicit file write capability',notice('未授予文件写入权限','如确需写入，请在被协助端重新核对文件写入权限和新文件授权。'),'WRITE_GRANT_MISMATCH','INVALID_ARGUMENT'],
  ['尚未设置长期码，可直接启用或自定义',notice('尚未设置长期码','请先启用或自定义本机长期协助码。','status'),'HOST_CODE_NOT_SET','CAPABILITY_UNAVAILABLE'],
  ['empty invite code',notice('缺少协助码','请填写对方提供的协助码。'),'MISSING_CODE','INVALID_ARGUMENT'],
  ['插件中心正在执行另一项操作',concurrentPlugin,'PLUGIN_BUSY'],
  ['另一桌面实例正在管理插件',concurrentPlugin,'PLUGIN_BUSY'],
  ['受管驱动仍在运行。请先结束本机窗口操作，再重试。',notice('受管驱动仍在运行','请先结束本机窗口操作，再核实。','status'),'CUA_DRIVER_ACTIVE'],
  ['无法核实驱动进程或资源。请关闭本机 CUA 驱动后重试。',notice('驱动清理未确认','请关闭本机 CUA 驱动后重试。'),'CUA_DRIVER_UNKNOWN'],
  ['旧版驱动目录归属不明。请由本机管理员检查残留目录后重试。',notice('旧版驱动目录归属不明','请由本机管理员检查残留目录后重试。'),'CUA_LEGACY_DIRECTORY'],
  ['升级检查或安装正在进行',notice('已有更新正在处理','请等待当前检查或安装完成。','status'),'UPDATE_BUSY'],
  ['升级信息已失效，请重新检查',oldUpdate,'UPDATE_STALE'],
  ['升级检查超时',updateNetwork,'UPDATE_TIMEOUT'],
  ['无法检查升级，请确认网络或发布服务配置',updateNetwork,'UPDATE_CHECK'],
  ['安装升级失败，未确认新版本已启动',updateInstall,'UPDATE_INSTALL'],
  ['下载安装包失败或签名验证失败',notice('下载或验证安装包失败','请检查网络和更新渠道，重新检查更新；不要使用未经验证的安装包。'),'UPDATE_DOWNLOAD'],
  ['请结束所有协助并退出本机共享核心后再升级；不会强制中断会话',updateBusy,'UPDATE_SESSION_BUSY','REQUEST_CONFLICT'],
  ['本机共享核心正在运行，请退出后再升级',updateBusy,'UPDATE_CORE_BUSY','REQUEST_CONFLICT'],
  ['写入系统剪贴板失败，请手动复制协助码。',notice('无法写入剪贴板','请手动复制协助码。'),'CLIPBOARD'],
  ['当前环境不支持自动复制，请手动复制协助码。',notice('当前环境不支持自动复制','请手动复制协助码。'),'CLIPBOARD'],
  ['复制未确认，请手动复制设备 ID 和协助码。',notice('无法复制连接信息','请手动复制设备 ID 和协助码。'),'CLIPBOARD'],
  ['桌面核心未连接。',notice('未连接桌面核心','请在 AgentLink 桌面应用中打开此功能。'),'CORE_DISCONNECTED'],
] as const;
type Presentation=Copy & {code?:DesktopErrorCode; reason?:string; technical?:string};
type Reason=readonly [string, Copy, string, DesktopErrorCode?];
const reasons=new Map<string,Presentation>();
const catalogText=new Map<string,Presentation>();
for(const [code,copy] of Object.entries(codes))catalogText.set(desktopMessage(copy),{...copy,code:code as DesktopErrorCode});
for(const [key,copy,reason,code] of extraReasons as readonly Reason[]){
  // key is compiled product copy, not server content. Preserve a precise diagnostic
  // on known English reasons; unknown text, paths and remote payloads are never echoed.
  const value={...copy,code,reason,technical:/^[a-z]/.test(key)?key:undefined};
  reasons.set(key,value);
  const existing=catalogText.get(desktopMessage(copy));
  // Identical display text can come from several native causes. Never infer one
  // specific native reason from that text after a screen stored only the string.
  catalogText.set(desktopMessage(copy),existing?{...copy,code:existing.code===code?code:undefined}:value);
}
export function feedbackRole(message:string):'status'|'alert' {
  const value=noticesByText.get(message);
  return value && value.tone!=='error'?'status':'alert';
}
export function describeDesktopError(error:unknown,context:Context='general'):Presentation {
  if(error instanceof DesktopOperationError)return error.notice;
  const record=error&&typeof error==='object'?error as Record<string,unknown>:undefined;
  const raw=(typeof error==='string'?error:typeof record?.message==='string'?record.message:'').trim().slice(0,2000).replace(/^Error:\s*/,'');
  // App state and existing inline notices may carry our already-localized text.
  const match=raw.match(/^(?:Error\s*\[)?([A-Za-z_]+)\]?(?::\s*|$)([\s\S]*)$/);
  const structured=typeof record?.code==='string'?normalizedCodes.get(record.code.replaceAll('_','').toLowerCase()):undefined;
  const legacy=normalizedCodes.get((match?.[1]??'').replaceAll('_','').toLowerCase());
  const code=structured??legacy;
  const detail=legacy?(match?.[2]??''):raw;
  const known=noticesByText.get(raw);
  if(known && !code)return catalogText.get(raw)??known;
  const reason=reasons.get(detail);
  if(reason && (!code || reason.code===code))return {...reason,code:code??reason.code};
  if(code==='SESSION_EXPIRED'&&detail.startsWith('peer presence expired'))return {...peer,code,reason:'PEER_DISCONNECTED'};
  if(code==='SESSION_EXPIRED'&&detail.includes('idle authorization expired'))return {...idle,code,reason:'IDLE_DEADLINE'};
  if((!code||code==='REQUEST_CONFLICT') && /^共享核心尚未安全退出：/.test(detail))return {...updateBusy,code,reason:'UPDATE_CORE_BUSY'};
  if((!code||code==='PERMISSION_DENIED') && /^(升级地址格式无效|升级必须使用可信 HTTPS 地址|升级制品不属于预设发布服务|升级服务配置无效|升级服务未配置|升级签名公钥未配置)$/.test(detail))return {...updateConfig,code,reason:'UPDATE_CONFIG'};
  if((!code||code==='PERMISSION_DENIED'||code==='MESSAGE_TOO_LARGE') && (/^升级包超过( 128 MiB )?安全上限$/.test(detail)||detail==='update exceeds configured size bound'))return {...updateSize,code,reason:'UPDATE_SIZE'};
  if((!code||code==='PERMISSION_DENIED') && /^(插件 SHA-256 校验失败|安装包校验失败|invalid update signature( encoding)?|update signature verification failed|release artifact checksum mismatch)$/.test(detail))return {...verifyPackage,code,reason:'PACKAGE_INTEGRITY'};
  if((!code||code==='PERMISSION_DENIED') && /^插件(目录|状态文件|锁文件|压缩包).*(不安全|不属于当前用户|不是私有目录)/.test(detail))return {...privatePlugin,code,reason:'PLUGIN_STORAGE'};
  return code?{...codes[code],code}:unknown[context];
}

export class DesktopOperationError extends Error {
  readonly code?:DesktopErrorCode;
  constructor(readonly notice:Presentation) {
    super(desktopMessage(notice));
    this.code=notice.code;
    this.name='DesktopOperationError';
  }
  override toString(){return this.message;}
}
