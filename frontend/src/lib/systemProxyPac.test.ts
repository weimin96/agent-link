import {expect,it} from 'vitest';
import {runInNewContext} from 'node:vm';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
const pacTemplate=readFileSync(resolve(process.cwd(),'../crates/application/src/network_tunnel/http-proxy.pac.js'),'utf8');

it('routes only exact permitted HTTP(S) authority/port pairs with no proxy fallback',()=>{
  const proxy='PROXY 127.0.0.1:43210';
  const template=pacTemplate
    .replace('__APPROVED_SERVICES__',JSON.stringify([['api.example.invalid',8080],['secure.example.invalid',443],['::1',8443],['http.example.invalid',80]]))
    .replace('__LOCAL_PROXY__',JSON.stringify(proxy));
  const runtime:{FindProxyForURL?:(url:string,host:string)=>string}={};
  runInNewContext(template,runtime);
  const route=runtime.FindProxyForURL!;
  for(const [url,host] of [
    ['http://api.example.invalid:8080/path','api.example.invalid'],
    ['http://API.example.invalid.:8080/path','API.example.invalid.'],
    ['https://secure.example.invalid/path','secure.example.invalid'],
    ['https://secure.example.invalid:443','secure.example.invalid'],
    ['http://[::1]:8443/path','::1'],
    ['https://[::1]:8443/path','[::1]'],
    ['http://http.example.invalid/','http.example.invalid'],
  ])expect(route(url!,host!),url).toBe(proxy);
  for(const [url,host] of [
    ['http://api.example.invalid:8081/a','api.example.invalid'],
    ['http://api.example.invalid/a','api.example.invalid'],
    ['https://secure.example.invalid:8443/a','secure.example.invalid'],
    ['http://secure.example.invalid/a','secure.example.invalid'],
    ['https://secure.example.invalid@other.invalid/a','other.invalid'],
    ['https://secure.example.invalid.evil.invalid/a','secure.example.invalid.evil.invalid'],
    ['https://secure.example.invalid/','not-the-same-host.invalid'],
    ['ftp://secure.example.invalid:443/a','secure.example.invalid'],
    ['file://secure.example.invalid:443/a','secure.example.invalid'],
    ['https://secure.example.invalid:+443/a','secure.example.invalid'],
    ['http://api.example.invalid:65536/a','api.example.invalid'],
    ['http://api.example.invalid:/a','api.example.invalid'],
    ['http://api.example.invalid:8080.evil/a','api.example.invalid'],
    ['http://[::1]:8444/a','::1'],
    ['http://[::1%25lo0]:8443/a','::1'],
    ['http://*/a','*'],
    ['https://169.254.169.254/','169.254.169.254'],
  ])expect(route(url!,host!),url).toBe('DIRECT');
  expect(proxy).not.toContain('DIRECT');
});
