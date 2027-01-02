#!/usr/bin/env node
'use strict';
// No install lifecycle hooks, network requests or implicit process launch.
// Each payload is the exact signed/hashed GitHub release artifact.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const {spawnSync, spawn} = require('node:child_process');
const manifest = require('./artifact.json');
function sha(file){
  const digest=crypto.createHash('sha256'), fd=fs.openSync(file,'r'), buffer=Buffer.allocUnsafe(65536);
  try{for(let n;(n=fs.readSync(fd,buffer,0,buffer.length,null))>0;)digest.update(buffer.subarray(0,n));}
  finally{fs.closeSync(fd);}
  return digest.digest('hex');
}
function regular(file) {
  const s=fs.lstatSync(file);
  if(!s.isFile()||s.isSymbolicLink()) throw Error('Expected regular AgentLink file');
  return s;
}
function payloadPath() {
  if (manifest.kind === 'launcher') throw Error('Select a platform package');
  const file=path.join(__dirname,'payload',manifest.filename);
  if(regular(file).size!==manifest.bytes||sha(file)!==manifest.sha256) throw Error('AgentLink artifact integrity check failed');
  return file;
}
function secureDirectory(dir) {
  fs.mkdirSync(dir,{recursive:true,mode:0o700});
  const s=fs.lstatSync(dir);
  if(!s.isDirectory()||s.isSymbolicLink()||s.uid!==process.getuid()||(s.mode&0o022)) throw Error('AgentLink cache must be owner-controlled');
}
function linuxPayload() {
  const artifact=payloadPath();
  const parent=path.join(os.homedir(),'.local','share','agentlink-npm');
  secureDirectory(parent);
  const dest=path.join(parent,manifest.version+'-'+manifest.sha256.slice(0,16));
  function check(root) {
    secureDirectory(root);
    for(const [name,hash] of Object.entries(manifest.files)){
      const file=path.join(root,name);
      regular(file);if(sha(file)!==hash) throw Error('AgentLink extracted file integrity check failed: '+name);
    }
  }
  if(!fs.existsSync(dest)){
    const temp=fs.mkdtempSync(path.join(parent,'.stage-'));
    try{
      // The archive was verified against the immutable official digest first.
      const extracted=spawnSync('tar',['-xzf',artifact,'--no-same-owner','--no-same-permissions','-C',temp],{stdio:['ignore','ignore','inherit']});
      if(extracted.status!==0) throw Error('AgentLink archive extraction failed');
      const root=path.join(temp,manifest.stem);check(root);
      try{fs.renameSync(root,dest);}catch(e){if(!fs.existsSync(dest))throw e;}
    }finally{fs.rmSync(temp,{recursive:true,force:true});}
  }
  check(dest);return dest;
}
// Do not look up "agentlink" via the shell: npm may own that very command.
// On Windows, use the per-user native installer receipt for non-default paths.
function installedDirs(platform=process.platform) {
  if(platform==='darwin')return [path.join(os.homedir(),'Applications'),'/Applications'].map(p=>path.join(p,'AgentLink.app','Contents','MacOS'));
  if(platform!=='win32')return [];
  const dirs=[];
  if(process.env.SystemRoot){
    const powershell=path.join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe');
    const query="[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);[Microsoft.Win32.Registry]::GetValue('HKEY_CURRENT_USER\\Software\\AgentLink\\CliEntry','InstallLocation',$null)";
    const r=spawnSync(powershell,['-NoLogo','-NoProfile','-NonInteractive','-Command',query],{encoding:'utf8',timeout:2500,windowsHide:true,stdio:['ignore','pipe','ignore']});
    if(r.status===0&&r.stdout?.trim())dirs.push(r.stdout.trimEnd());
  }
  if(process.env.LOCALAPPDATA)dirs.push(path.join(process.env.LOCALAPPDATA,'AgentLink'));
  return dirs.filter(p=>/^[A-Z]:[\\/]/i.test(p));
}
function findInstalled(action,platform,dirs) {
  const extension=platform==='win32'?'.exe':'';
  // All three must be real native executables in the installation, never a
  // JavaScript/shell shim. Native code signing/OS trust remain the OS's job.
  const allowed=platform==='win32'?['4d5a']:['feedface','cefaedfe','feedfacf','cffaedfe','cafebabe','bebafeca','cafebabf','bfbafeca'];
  for(const dir of dirs){
    try{
      if(!path.isAbsolute(dir))continue;
      for(const name of ['agentlink-desktop','agentlink','agentlink-mcp']){
        const f=path.join(dir,name+extension);
        regular(f);fs.accessSync(f,fs.constants.X_OK);
        const fd=fs.openSync(f,'r'), b=Buffer.alloc(platform==='win32'?2:4);
        try{if(fs.readSync(fd,b,0,b.length,0)!==b.length||!allowed.includes(b.toString('hex')))throw Error('not native');}
        finally{fs.closeSync(fd);}
      }
      return path.join(dir,(action==='mcp'?'agentlink-mcp':'agentlink')+extension);
    }catch{ /* Not a complete native desktop installation. */ }
  }
  throw Error('Native AgentLink tools not found. Install the desktop app with agentlink install; on macOS move AgentLink.app into Applications, then retry.');
}
function forward(exe,args) {
  const child=spawn(exe,args,{stdio:'inherit',shell:false});
  const signals=['SIGINT','SIGTERM'].map(signal=>{
    const relay=()=>child.kill(signal);process.once(signal,relay);return [signal,relay];
  });
  const clear=()=>signals.forEach(([signal,relay])=>process.removeListener(signal,relay));
  child.once('error',e=>{clear();console.error('AgentLink: '+e.message);process.exitCode=1;});
  child.once('exit',(code,signal)=>{clear();process.exitCode=code??(128+(os.constants.signals[signal]||1));});
}
function run(action,args) {
  if(manifest.kind==='launcher'){
    const slug=({'darwin:arm64':'macos-arm64','win32:x64':'windows-x64','linux:x64':'linux-x64','linux:arm64':'linux-arm64'})[process.platform+':'+process.arch];
    if(!slug)throw Error('This AgentLink platform is not supported');
    const name='@weimin96/agentlink-'+slug;
    const platform=require(name);
    return platform.run(action,args);
  }
  if(manifest.os!==process.platform||manifest.cpu!==process.arch)throw Error('Wrong AgentLink platform package');
  if(action==='path'){console.log(payloadPath());return;}
  if(action==='verify'){payloadPath();console.log('SHA-256 verified');return;}
  if(manifest.kind==='linux'){
    const executable=action==='mcp'?'agentlink-mcp':'agentlink';
    if(action==='install'){console.log('AgentLink CLI and MCP are available through npm.');linuxPayload();return;}
    return forward(path.join(linuxPayload(),executable),args);
  }
  if(manifest.kind!=='mac-app'&&(action==='cli'||action==='mcp'))
    return forward(findInstalled(action,process.platform,installedDirs()),args);
  if(action!=='install'||manifest.kind==='mac-app')throw Error('Use agentlink-install to open the native desktop installer; --path and --verify inspect this artifact.');
  // Standard, explicitly launched OS installer. No trust overrides, elevation,
  // remote connections, background services or automatic lifecycle execution.
  const file=payloadPath();
  const result=process.platform==='darwin'?spawnSync('/usr/bin/open',[file],{stdio:'inherit'}):spawnSync(file,[],{stdio:'inherit',shell:false});
  if(result.error)throw result.error;
  process.exitCode=result.status??1;
}
function main(args,command) {
  const first=args[0];
  const action=command==='agentlink-mcp'?'mcp':command==='agentlink-install'?'install':first==='--path'?'path':first==='--verify'?'verify':first==='install'?'install':'cli';
  run(action,action==='install'&&first==='install'?args.slice(1):args);
}
module.exports={payloadPath,run,main,findInstalled};
if(require.main===module){try{main(process.argv.slice(2),path.basename(process.argv[1]));}catch(e){console.error('AgentLink: '+e.message);process.exitCode=1;}}
