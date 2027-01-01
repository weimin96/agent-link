// An assistance code is never sufficient to select a device.
import type { AssistanceTool } from './types';
export interface DeviceInviteConnection {
  deviceId: string;
  inviteCode: string;
  requestFullTerminal: boolean;
  requestedTools: AssistanceTool[];
}
/** All desktop connection entry points request the same tools; the target still grants each capability. */
export function desktopAssistanceRequest(): Pick<DeviceInviteConnection,'requestFullTerminal'|'requestedTools'> {
  return {requestFullTerminal:true,requestedTools:['browser','network_forward','computer']};
}
export function validDeviceId(value: string): boolean {
  return /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value.trim())||/^[1-9][0-9]{8}$/.test(normalizeDeviceId(value));
}
export function normalizeDeviceId(value:string):string {
  const text=value.trim();
  return /^[1-9][0-9]{2} [0-9]{3} [0-9]{3}$/.test(text)?text.replaceAll(' ',''):text;
}
export function displayDeviceId(id:string):string {
  return /^[1-9][0-9]{8}$/.test(id)?`${id.slice(0,3)} ${id.slice(3,6)} ${id.slice(6)}`:id;
}
export function formatDeviceInvite(id: string, code: string): string {
  return `设备 ID：${displayDeviceId(id)}\n协助码：${code}`;
}
export function parseDeviceInvite(text: string): {deviceId: string; inviteCode: string} | null {
  if(text.length > 200) return null;
  const match = /^设备 ID[：:]\s*([^\r\n]+)\r?\n协助码[：:]\s*([^\s]+)$/.exec(text.trim());
  const deviceId=match?.[1], inviteCode=match?.[2];
  return deviceId && inviteCode && validDeviceId(deviceId) ? {deviceId:normalizeDeviceId(deviceId), inviteCode} : null;
}
