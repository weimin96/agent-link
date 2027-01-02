import {describe,expect,it,vi} from 'vitest';
import {invoke as tauriInvoke} from '@tauri-apps/api/core';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {describeDesktopError,DesktopOperationError} from './desktopFeedback';
import {invoke} from './desktopFeedbackInvoke';

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}));
const fixture='SYNTHETIC_TOKEN=/private/example-key';
const rustDomain=readFileSync(resolve(process.cwd(),'../crates/domain/src/lib.rs'),'utf8');
const errorCodes=rustDomain.match(/pub enum ErrorCode\s*\{([^}]+)\}/)?.[1]?.match(/[A-Za-z]+/g)??[];
describe('desktop feedback contract',()=>{
  it('covers every stable Rust domain code in both legacy and structured form',()=>{
    expect(errorCodes.length).toBeGreaterThan(0);
    for(const source of errorCodes){
      const code=source.replace(/([a-z])([A-Z])/g,'$1_$2').toUpperCase();
      const legacy=describeDesktopError(new Error(source+': '+fixture));
      const wire=describeDesktopError({code,message:fixture});
      expect(legacy).toEqual(wire);
      expect(legacy.code).toBe(code);
      expect(legacy.title).toMatch(/[\u3400-\u9fff]/);
      expect(legacy.description).toBeTruthy();
      expect(JSON.stringify(wire)).not.toContain(fixture);
    }
  });
  it.each([
    ['approve_incoming_session',{},'授权结果未确认'],
    ['controller_workspace',{operation:{operation:'push'}},'文件操作未确认'],
    ['controller_workspace',{operation:{operation:'terminal'}},'终端操作未确认'],
    ['controller_workspace',{operation:{operation:'info'}},'工作台操作未确认'],
    ['plugin_change',{},'插件操作未完成'],
    ['install_update',{},'更新操作未完成'],
    ['configure_resources',{},'设置操作未完成'],
    ['shared_tasks',{},'任务操作未确认'],
  ])('keeps an unknown %s reason contextual and never includes arguments',async(command,args,title)=>{
    vi.mocked(tauriInvoke).mockRejectedValueOnce('外部错误 '+fixture);
    const error=await invoke(command,{...args,token:fixture}).catch(e=>e);
    expect(error).toBeInstanceOf(DesktopOperationError);
    expect(String(error)).toContain(title);
    expect(String(error)).not.toContain(fixture);
    expect(JSON.stringify(error)).not.toContain(fixture);
  });
  it('recognizes the desktop update fence separately from another collaboration',()=>{
    const notice=describeDesktopError('RequestConflict: desktop update in progress');
    expect(notice.title).toBe('桌面端正在更新');
    expect(notice.description).not.toContain('结束当前协助');
  });
});
it('does not mislabel an identity error as an actionable connection conflict',()=>{
  const feedback=describeDesktopError({code:'IDENTITY_CHANGED',message:'RequestConflict: stop the current connection first'});
  expect(feedback.code).toBe('IDENTITY_CHANGED');
  expect(feedback.title).toBe('设备身份发生变化');
});
it.each([
  ['UnsupportedVersion: RELAY_ASSISTANCE_UPGRADE_REQUIRED','中继版本需要升级'],
  ['CapabilityUnavailable: 尚未设置长期码，可直接启用或自定义','尚未设置长期码'],
  ['IdentityChanged: 对端设备 ID 与指定目标不一致，连接已停止。','对方设备与指定目标不符'],
  ['ProtocolViolation: 中继返回的设备 ID 不匹配，已停止连接。','中继返回了其他设备'],
  ['InvalidArgument: new file grant requires explicit file write capability','未授予文件写入权限'],
  ['RequestConflict: file changed after owner approval','目标文件在审批后发生了变化'],
  ['StateUnknown: terminal actor response unconfirmed; do not replay input','未收到终端输入回执'],
  ['Error: 会话或目录授权已变更','会话或目录授权已变更'],
  ['Error: 传输结果待核实，请检查文件，不要盲目重试','文件传输结果待核实'],
  ['Error: 文件夹传输结果待核实，请检查目标目录，不要盲目重试','文件夹传输结果待核实'],
  ['Error: RequestConflict: local destination already exists','本机已有同名文件'],
  ['RequestConflict: directory destination already exists','目标已有同名文件或文件夹'],
  ['已有同名目标，请选择其他目录','目标已有同名文件或文件夹'],
  ['CapabilityUnavailable: directory transfer not negotiated','当前连接暂不支持文件夹传输'],
  ['CapabilityUnavailable: peer does not support verified directory transfers','当前连接暂不支持文件夹传输'],
  ['StateUnknown: directory publication receipt incomplete','文件夹提交结果待核实'],
  ['无法确认目录传输结果','文件夹提交结果待核实'],
  ['PermissionDenied: directory contains inaccessible, hidden, linked or unsafe entries','文件夹中有不可传输的内容'],
  ['RequestConflict: source directory changed during preparation','源文件夹在准备传输时发生变化'],
  ['MessageTooLarge: directory exceeds transfer limits','文件夹超过传输限制'],
  ['InvalidArgument: invalid directory archive','文件夹内容校验失败'],
])('explains the action for %s',(error,expected)=>{
  expect(describeDesktopError(error).title).toBe(expected);
});

it('distinguishes unconfirmed first pairing from genuine permission errors and expiry',()=>{
  expect(describeDesktopError('PermissionDenied: controller rejected target device fingerprint verification','connection')).toMatchObject({title:'连接未确认',tone:'ended',reason:'PAIRING_NOT_CONFIRMED'});
  expect(describeDesktopError('Timeout: controller pairing verification expired','connection')).toMatchObject({title:'连接核验已过期',tone:'ended'});
  expect(describeDesktopError('PermissionDenied: denied','connection')).toMatchObject({title:'此操作未获授权',tone:'error'});
});

it.each([
  ['CapabilityUnavailable: assistance_plugin_unavailable','插件暂不可用','error'],
  ['CapabilityUnavailable: assistance_receive_unavailable','对方暂未开放协助','status'],
  ['PermissionDenied: owner_rejected','对方已拒绝连接','ended'],
  ['PermissionDenied: target owner denied session request','对方已拒绝连接','ended'],
  ['Timeout: approval_timeout','对方未及时确认连接','ended'],
  ['Unauthenticated: 协助码认证失败，请确认协助码仍有效。','协助码错误或已失效','error'],
  ['PermissionDenied: denied','此操作未获授权','error'],
  ['InviteInvalid: unknown public device address','协助信息不匹配或已失效','error'],
])('distinguishes connection failure %s',(error,title,tone)=>{
  expect(describeDesktopError(error,'connection')).toMatchObject({title,tone});
});
