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
    const child=spawn(path.join(linuxPayload(),executable),args,{stdio:'inherit',shell:false});
    for(const signal of ['SIGINT','SIGTERM'])process.once(signal,()=>child.kill(signal));
    child.on('error',e=>{console.error(e.message);process.exitCode=1;});
    child.on('exit',(code,signal)=>{process.exitCode=code??(signal==='SIGINT'?130:143);});
    return;
  }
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
  if((manifest.kind==='launcher'||manifest.kind==='mac-installer'||manifest.kind==='windows')&&process.platform!=='linux'&&action==='cli'){
    console.log('AgentLink desktop: run agentlink-install (or agentlink install) to open the native installer.');return;
  }
  run(action,first==='install'?args.slice(1):args);
}
module.exports={payloadPath,run,main};
if(require.main===module){try{main(process.argv.slice(2),path.basename(process.argv[1]));}catch(e){console.error('AgentLink: '+e.message);process.exitCode=1;}}
