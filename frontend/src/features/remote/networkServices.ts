import type {NetworkMode,NetworkRule} from '../../lib/types';

export function validPort(port:unknown):port is number {
  return typeof port==='number'&&Number.isInteger(port)&&port>=1&&port<=65535;
}

// Only parse IPv6 with URL: WHATWG URL silently rewrites ambiguous IPv4 such as 127.1.
function canonicalHost(input:string):string|null {
  if(!input||input.length>254||/[^A-Za-z0-9.:-]/.test(input))return null;
  if(input.includes(':')){
    if(!/^[a-f\d:.]+$/i.test(input))return null;
    let host:string;
    try{host=new URL('http://['+input+']/').hostname.slice(1,-1);}catch{return null;}
    if(host==='::1')return host;
    const [first,second]=host.split(':');
    const a=Number.parseInt(first||'0',16), b=Number.parseInt(second||'0',16);
    if(a===0||(a&0xff00)===0xff00||(a&0xffc0)===0xfe80||(a&0xffc0)===0xfec0||
      a===0x2002||a===0x2001&&b===0||a===0x64&&b===0xff9b||
      host==='fd00:ec2::254'||host==='fd20:ce::254')return null;
    return host;
  }
  const host=input.toLowerCase().replace(/\.$/,'');
  const labels=host.split('.');
  if(!host||host.length>253||!labels.every(l=>l.length<=63&&/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/.test(l)))return null;
  if(!labels.every(l=>/^(?:\d+|0x[\da-f]+)$/.test(l)))return host;
  if(host!==input||labels.length!==4||!labels.every(l=>/^(?:0|[1-9]\d{0,2})$/.test(l)&&Number(l)<=255))return null;
  const a=Number(labels[0]),b=Number(labels[1]);
  return a===0||a>=224||a===169&&b===254||host==='100.100.100.200'||host==='168.63.129.16'?null:host;
}
export function represent(rule:NetworkRule){return (rule.host.includes(':')?'['+rule.host+']':rule.host)+':'+rule.port;}
export function servicesFromRules(rules:NetworkRule[],mode:NetworkMode):NetworkRule[]|null{
  if(!rules.length||rules.length>(mode==='tcp'?1:8))return null;
  const unique=new Set<string>();
  const result:NetworkRule[]=[];
  for(const r of rules){
    if(!r||typeof r.host!=='string'||!validPort(r.port))return null;
    const host=canonicalHost(r.host);
    const key=host+':'+r.port;
    if(!host||unique.has(key))return null;
    unique.add(key);result.push({host,port:r.port});
  }
  return result;
}
export function readServices(text:string,mode:NetworkMode):NetworkRule[]|null {
  if(text.length>4096)return null;
  const rules:NetworkRule[]=[];
  for(const entry of text.trim().split(/\r?\n/)){
    const m=entry.trim().match(/^(?:\[([^\]]+)\]|([^:\s]+)):(\d+)$/);
    if(!m||(m[1]&&!m[1].includes(':')))return null;
    rules.push({host:m[1]??m[2]??'',port:Number(m[3])});
  }
  return servicesFromRules(rules,mode);
}
