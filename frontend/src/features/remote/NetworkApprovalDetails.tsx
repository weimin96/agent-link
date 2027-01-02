import {represent,servicesFromRules} from './networkServices';
import type {NetworkMode,NetworkRule} from '../../lib/types';

export function knownMode(value:unknown):value is NetworkMode{return value==='tcp'||value==='socks5'||value==='browser_socks5';}
const modeNames:Record<NetworkMode,string>={socks5:'远端网络',tcp:'TCP',browser_socks5:'浏览器代理'};
export function modeLabel(mode:NetworkMode){return modeNames[mode];}
interface Approval {peer:string;session:string;mode:NetworkMode;targets:NetworkRule[]}
export function readNetworkApproval(details:unknown):Approval|null{
  if(!details||typeof details!=='object')return null;
  const d=details as Partial<Approval>;
  if(![d.peer,d.session].every(id=>typeof id==='string'&&id.length>0&&id.length<=128&&!/[^a-zA-Z0-9-]/.test(id as string))
    ||!knownMode(d.mode)||!Array.isArray(d.targets)||!d.targets.length||d.targets.length>(d.mode==='tcp'?1:8)
    ||!servicesFromRules(d.targets,d.mode))return null;
  return d as Approval;
}
export function NetworkApprovalDetails({approval}:{approval:Approval|null}){
  if(!approval)return <p role="alert">服务或设备无法核实，请重新申请。</p>;
  return <section aria-label="实际申请范围" className="space-y-2 text-sm"><p>申请设备：<code>{approval.peer}</code></p>
    <p>方式：{modeLabel(approval.mode)}{approval.mode==='socks5'?' · SOCKS5 凭据认证':approval.mode==='browser_socks5'?' · SOCKS5 本机免密':''} · {approval.targets.length} 项规则 · 仅本次协助</p>
    {approval.mode==='browser_socks5'&&<p className="font-medium">主控端免密，其任何本机进程均可访问获准服务。</p>}
    {approval.targets.some(r=>r.host.includes('/'))&&<p className="font-medium">包含内网网段规则：允许访问列明网段内的数字 IP 和对应 TCP 端口，不授权其他地址或端口；不会主动扫描。</p>}
    {approval.mode==='tcp'&&<p>主控端程序可连接转发端口，服务登录验证仍有效。</p>}
    <ul>{approval.targets.map((r,i)=><li key={i}><code>{represent(r)}</code></li>)}</ul></section>;
}
