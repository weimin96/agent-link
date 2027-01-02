import {localFolderBrowser} from '../../lib/localBrowser';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {SharedCliApi,SharedWorkspaceOperation,DirectoryPage,SharedTransferReceipt,TransferItem,DirectoryTransferSelection} from '../../lib/types';

// A single business adapter for either exact native route, never a fallback
// from one session/source to another. UI-only selection is outside the route.
export function workspaceBridge(call:<T>(operation:SharedWorkspaceOperation)=>Promise<T>,pickLocalPath?:RemoteWorkspaceBridge['pickLocalPath'],sessionId?:string,directoryTransfer?:(selection:DirectoryTransferSelection)=>Promise<unknown>):RemoteWorkspaceBridge {
  return {
    pickLocalPath,
    localBrowser:localFolderBrowser(),
    ...(sessionId===undefined?{}:{remoteTransferList:async(refreshRecovery=true)=>mapSharedTransfers(await call<SharedTransferReceipt[]>({operation:refreshRecovery?'transfers':'transfer_observations'}),sessionId)}),
    remoteTransferControl:(action,transfer_id)=>call({operation:'transfer_control',body:{action,transfer_id}}),
    remoteNetworkStart:request=>call({operation:'network',body:{action:'start',request,show_credentials:request.mode==='socks5'}}),
    remoteNetworkList:()=>call({operation:'network',body:{action:'list'}}),
    remoteNetworkStop:id=>call({operation:'network',body:{action:'stop',id}}),
    remoteInfo:()=>call({operation:'info'}),
    remoteBrowserCheckTools:request_id=>call({operation:'browser_check_tools',body:{request_id}}),
    remoteBrowserRead:(request_id,request)=>call({operation:'browser_read',body:{request_id,request}}),
    remoteBrowserOperate:(request_id,operation)=>call({operation:'browser_operate',body:{request_id,operation}}),
    remoteComputerOperate:(request_id,operation)=>call({operation:'computer_operate',body:{request_id,operation}}),
    remoteExportEngineeringSupport:(content_sha256,out)=>call({operation:'export_engineering_support',body:{content_sha256,out}}),
    remotePrecheckWorkflow:(plan,budget)=>call({operation:'precheck_workflow',body:{plan,...(budget?{budget}:{})}}),
    remoteEnvironmentBaseline:operation=>call({operation:'environment_baseline',body:operation}),
    remoteWorkflowTemplate:operation=>call({operation:'workflow_template',body:operation}),
    remoteCompareEnvironment:(request,local_project)=>call({operation:'compare_environment',body:{request,local_project}}),
    remoteAllocateWorkflowJournal:plan_id=>call({operation:'allocate_workflow_journal',body:{plan_id}}),
    remoteListWorkflowJournals:()=>call({operation:'list_workflow_journals'}),
    remoteStopWorkflowAfterCurrent:(journal,plan_id)=>call({operation:'stop_workflow_after_current',body:{journal,plan_id}}),
    remoteCancelWorkflowCurrentTask:(journal,plan_id,task_id)=>call({operation:'cancel_workflow_current_task',body:{journal,plan_id,task_id}}),
    remoteRunWorkflow:(plan,journal,budget)=>budget?call({operation:'run_budgeted_workflow',body:{plan,journal,budget}}):call({operation:'run_workflow',body:{plan,journal}}),
    remoteInspectWorkflow:journal=>call({operation:'inspect_workflow',body:{journal}}),
    remoteWorkflowHandoff:(journal,request_id,remaining_plan)=>call({operation:'workflow_handoff',body:{journal,request_id:request_id??null,remaining_plan:remaining_plan??null}}),
    remoteActions:()=>call({operation:'actions'}),
    remoteRunTask:async(action_name,request_id)=>(await call<{task_id:string}>({operation:'run',body:{action_name,request_id}})).task_id,
    remoteRequestTaskHistory:async task_id=>(await call<{task_id:string}>({operation:'history',body:{task_id}})).task_id,
    remoteRequestTaskHistoryByRequest:async request_id=>(await call<{task_id:string}>({operation:'history_by_request',body:{request_id}})).task_id,
    remoteListFiles:(path,cursor)=>call<DirectoryPage>({operation:'list_files',body:cursor?{path,cursor}:{path}}),
    remotePushAuto:(local,remote)=>call({operation:'push_auto',body:{local,remote}}),
    remotePullAuto:(remote,local)=>call({operation:'pull_auto',body:{remote,local}}),
    // Native UI-only folder handle validation precedes the direct/shared
    // controller route. Never send folder paths via the generic remote RPC.
    ...(directoryTransfer?{
      remotePushDirectoryAuto:(folderId:string,localRelative:string,remote:string)=>directoryTransfer({direction:'push',folderId,localRelative,remote}),
      remotePullDirectoryAuto:(remote:string,folderId:string,localRelative:string)=>directoryTransfer({direction:'pull',folderId,localRelative,remote}),
    }:{}),
    remoteTerminal:body=>call({operation:'terminal',body}),
  };
}
export function sharedWorkspaceBridge(api:SharedCliApi,sessionId:string,pickLocalPath?:RemoteWorkspaceBridge['pickLocalPath']):RemoteWorkspaceBridge {
  const call=<T,>(operation:SharedWorkspaceOperation):Promise<T>=>{
    if(!api.workspace)return Promise.reject(new Error('共享核心操作不可用，请升级'));
    return api.workspace<T>(sessionId,operation);
  };
  return workspaceBridge(call,pickLocalPath,sessionId,api.directoryTransfer?selection=>api.directoryTransfer!(sessionId,selection):undefined);
}
export function mapSharedTransfers(rows:SharedTransferReceipt[],sessionId:string):TransferItem[]{
  return rows.filter(r=>r.session_id===sessionId).map(mapTransferReceipt);
}
export function mapTransferReceipt(r:SharedTransferReceipt):TransferItem{
  return {transferRequestId:r.transfer_request_id,...(r.entry_kind==='directory'||r.entry_kind==='file'?{entryKind:r.entry_kind}:{}),...(r.owner_controlled===undefined?{}:{ownerControlled:r.owner_controlled}),...(r.can_continue===undefined?{}:{canContinue:r.can_continue}),...(r.can_retry===undefined?{}:{canRetry:r.can_retry}),id:r.id,sessionId:r.session_id,direction:r.direction,targetPath:r.target_path,status:r.state,transferredBytes:r.transferred_bytes,...(r.measured_bytes_per_second===undefined?{}:{measuredBytesPerSecond:r.measured_bytes_per_second}),...(r.sent_bytes===undefined?{}:{sentBytes:r.sent_bytes}),dataPath:r.data_path,totalBytes:r.total_bytes,error:r.error};
}
