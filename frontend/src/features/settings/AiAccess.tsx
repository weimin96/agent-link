import {Bot} from 'lucide-react';
import {Card,StatusIndicator} from '@weimin96/wiui';
import {useEffect,useMemo,useState} from 'react';
import {isTauri} from '@tauri-apps/api/core';
import {invoke} from '../../lib/desktopFeedbackInvoke';
import {Button} from '../../components/ui';
import {OperationNotice} from '../../components/OperationNotice';
import {BundledCommandTools,type ToolAccess} from './BundledCommandTools';

type SkillAction='status'|'link'|'unlink';
type SkillStatus='unlinked'|'linked'|'conflict'|'relink_required'|'unavailable'|'link_unsupported'|'directory_unsafe';
export type SkillReceipt={status:SkillStatus;managed:boolean};
export type SkillAccess={available:boolean;manage:(action:SkillAction)=>Promise<SkillReceipt>};
const local:SkillAccess={get available(){return isTauri();},manage:action=>invoke('manage_skill_link',{action})};
const labels:Record<SkillStatus,string>={unlinked:'未安装',linked:'已链接',conflict:'已存在其他内容，未修改',relink_required:'安装位置已改变，请删除后安装',unavailable:'内置 Skill 不可用',link_unsupported:'系统不允许创建目录链接',directory_unsafe:'Skill 目录权限不安全'};
export function AiAccess({skillAccess=local,toolAccess}:{skillAccess?:SkillAccess;toolAccess?:ToolAccess}={}){
  const [receipt,setReceipt]=useState<SkillReceipt|null>(null);
  const [pending,setPending]=useState<SkillAction|null>(null);
  const [notice,setNotice]=useState('');
  const [error,setError]=useState<unknown>(null);
  const owner=useMemo(()=>({access:skillAccess,locked:false,epoch:0}),[skillAccess]);
  useEffect(()=>{
    const revision=++owner.epoch;setReceipt(null);setError(null);setNotice('');setPending(null);owner.locked=false;
    if(skillAccess.available){
      setPending('status');
      void skillAccess.manage('status').then(result=>{if(owner.epoch===revision)setReceipt(result);}).catch(e=>{if(owner.epoch===revision)setError(e);}).finally(()=>{if(owner.epoch===revision)setPending(null);});
    }
    return()=>{owner.epoch++;};
  },[skillAccess,owner]);
  async function change(action:'link'|'unlink'){
    if(owner.locked||pending||!skillAccess.available)return;
    owner.locked=true;const revision=++owner.epoch;
    setPending(action);setError(null);setNotice('');
    try{
      const result=await skillAccess.manage(action);
      if(owner.epoch!==revision)return;
      setReceipt(result);
      if(action==='link'&&result.status==='linked'&&result.managed)setNotice('Skill 已链接');
      if(action==='unlink'&&result.status==='unlinked')setNotice('Skill 链接已删除');
      // A known old managed link may need an explicit owner remove and link
      // again if atomic relocation is unsupported (e.g. Windows).
      if(result.status==='relink_required'&&!result.managed){
        const fresh=await skillAccess.manage('status');
        if(owner.epoch===revision)setReceipt(fresh);
      }
    }catch(e){if(owner.epoch===revision)setError(e);}
    finally{if(owner.epoch===revision){owner.locked=false;setPending(null);}}
  }
  const status=receipt?.status;
  const canLink=skillAccess.available&&!pending&&(!receipt||status==='unlinked'||status==='link_unsupported'||(status==='linked'&&!receipt.managed));
  const canUnlink=skillAccess.available&&!pending&&!!receipt?.managed&&(status==='linked'||status==='relink_required');
  return <div className="ai-access-workbench"><div className="ai-access-grid"><BundledCommandTools access={toolAccess} heading="AI 接入与 MCP 配置" leadingCard={<Card.Root variant="plain" padding="md" aria-label="Skill" className="form-stack ai-skill-card">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="ai-card-heading"><Bot size={18} aria-hidden="true"/>Skill</h2>
        <StatusIndicator announce loading={pending==='status'} tone={receipt?.status==='linked'?'success':'neutral'} label={!skillAccess.available?'仅桌面客户端':pending==='status'?'正在检查…':status?labels[status]:'状态待核实'}/>
      </div>
      <code className="ai-path-field">~/.agent/skills/agentlink/SKILL.md</code>
      <div className="flex flex-wrap gap-2">
        <Button variant="primary" loading={pending==='link'} disabled={!canLink} onClick={()=>void change('link')}>安装 Skill</Button>
        <Button variant="danger" loading={pending==='unlink'} disabled={!canUnlink} onClick={()=>void change('unlink')}>删除</Button>
      </div>
      <OperationNotice source="ai-skill-operation" error={error} context="settings"/>
      <OperationNotice source="ai-skill-receipt" message={notice} tone="success"/>
    </Card.Root>}/>
  </div></div>;
}
