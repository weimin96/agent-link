import type {FavoriteApi} from './favorites';
export type NavTab = 'assist' | 'favorites' | 'audit' | 'plugins' | 'settings' | 'ai';

export type NetworkPolicy = 'auto' | 'lan-direct' | 'p2p-direct' | 'enterprise' | 'relay-only' | 'offline';

export type RelayStatus = 'connected' | 'reconnecting' | 'offline' | 'disconnected' | 'policy_blocked' | 'unverified';

export type Capability =
  | 'diagnostics'
  | 'file_read'
  | 'file_write'
  | 'predefined_action'
  | 'full_terminal'
  | 'browser'
  | 'computer'
  | 'network_forward';

export type AssistanceTool = 'browser'|'computer'|'network_forward';
export type SessionState = 'active' | 'paused' | 'revoked' | 'pending' | 'expired' | 'unavailable';
export type SessionDecision='requestable'|'target_check'|'approval_required'|'paused'|'not_granted'|'unavailable';
export interface SessionReadiness {
  state:Exclude<SessionState,'paused'>;
  target_admission:'open'|'paused'|'unknown';
  operations:Record<string,SessionDecision>;
}

export type TaskState =
  | 'awaiting_approval'
  | 'running'
  | 'cancelling'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'unknown';

export interface ActiveInvite {
  deviceId: string;
  code: string;
  localFingerprint: string;
  expiresAt: string;
  copied: boolean;
}

export interface PendingApprovalRequest {
  sessionId: string;
  peerAlias: string;
  peerDeviceId: string;
  peerPublicAddress?: number;
  peerFingerprint: string;
  localFingerprint: string;
  verificationCode?: string;
  directory: string;
  requestedCapabilities: Capability[];
  pluginBlocks?: Partial<Record<Capability, string>>;
  ttlSeconds: number;
  knownPeer?: boolean;
  supportsConnectedLifetime?: boolean;
  dataDestination: string;
}

// One complete owner decision, never positional optional arguments. The
// native bridge requires both policies, including an explicit false.
export interface SessionApprovalDecision {
  capabilities: Capability[];
  commandPreauthorized: boolean;
  untilDisconnect: boolean;
  /** Legacy opt-in: only new file creation. */
  newFilesPreauthorized?: true;
  /** Target-local confirmation of selected ordinary capabilities for this session. */
  sessionOperationsPreauthorized?: true;
}

export interface PendingFingerprint {
  id: string;
  peerDeviceId: string;
  peerFingerprint: string;
  localFingerprint: string;
  alreadyPinned: boolean;
  verificationCode?: string;
  verificationExpiresAt?: string;
  rememberSupported?: boolean;
  peerAlias?: string;
  peerName?: string;
  peerPublicAddress?: number;
}

export interface PendingPairing {
  routeId: string;
  peerDeviceId: string;
  peerName?: string;
  peerPublicAddress?: number;
  peerFingerprint: string;
  localFingerprint: string;
  verificationCode: string;
  expiresAt: string;
}

export interface RpcQueueSnapshot {waiting:number;active:number;acquired:number;cancelled_waiters:number;max_waiting:number;last_wait_us:number;max_wait_us:number;control_waiting?:number;bulk_active?:number;}

export interface ActiveSession {
  readiness?:SessionReadiness;
  knownPeer?: boolean;
  sessionId: string;
  peerDeviceId: string;
  peerPublicAddress?: number;
  peerOs?:string;
  peerArch?:string;
  peerAlias: string;
  state: SessionState;
  capabilities: Capability[];
  connectedAt?: string;
  expiresAt: string;
  role?: "host" | "controller";
  newOperationsPaused?: boolean;
  commandPreauthorized?: boolean;
  untilDisconnect?: boolean;
  rpcQueue?:RpcQueueSnapshot|null;
}


export interface TaskExecutionEvidence {
  request_id:string;action_name:string;approval_confirmed:boolean|null;process_started_at:string|null;
  state_matches_persisted:boolean;terminal_recorded_at:string|null;successful_exit:boolean|null;
  saved_output_bytes:number|null;output_truncated:boolean|null;
}
export interface TaskItem {
  historyReadOnly?: boolean;
  sessionId: string;
  deviceId?: string;
  requestId?: string | null;
  originalSessionId?: string | null;
  id: string;
  name: string;
  deviceAlias: string;
  durationLabel: string;
  state: TaskState;
  exitCode: number | null;
  evidence?:TaskExecutionEvidence|null;
  truncated: boolean;
  remoteTruncated?: boolean;
  cacheTruncated?: boolean;
  logCacheError?:string;
  logStartOffset?: number;
  nextOffset?: number;
  totalOutputBytes?: number | null;
  logs: string[];
}

export interface TaskRefreshResult {has_more:boolean;latest_unavailable:boolean;}
export interface LogSearchRequest {query:string;offset:number;end?:number;}
export interface LogSearchPage {offset:number;next_offset:number;end:number;matches:number[];truncated:boolean;}
export interface TaskLogPage {offset:number;next_offset:number;data:string;truncated:boolean;total_output_bytes?:number|null;}

export const taskKey = (task: Pick<TaskItem,'sessionId'|'id'>) => task.sessionId + ':' + task.id;

export type TransferState = 'preparing' | 'awaiting_approval' | 'streaming' | 'verifying' | 'completed' | 'failed' | 'unknown' | 'suspended' | 'paused' | 'cancelled';
export type TransferAction = 'pause'|'continue'|'cancel'|'retry'|'delete';
export interface DirectoryTransferSelection {direction:'push'|'pull';folderId:string;localRelative:string;remote:string;}
export interface TransferItem {
  entryKind?: 'directory'|'file';
  transferRequestId?: string | null;
  ownerControlled?: boolean;
  canContinue?: boolean;
  canRetry?: boolean;
  id: string;
  sessionId: string;
  direction: 'push' | 'pull';
  targetPath: string;
  transferredBytes: number;
  measuredBytesPerSecond?:number;
  sentBytes?:number;
  dataPath?:"relay"|"lan_direct"|"p2p_direct"|"turn_relay"|"public_tcp_direct"|"routed_private_tcp_direct"|"mixed";
  totalBytes: number | null;
  status: TransferState;
  error: string | null;
}
export type IncomingAction = 'diagnostics'|'file_list'|'file_send'|'file_receive'|'task_start'|'task_cancel'|'terminal_open'|'terminal_input'|'terminal_close'|'network_forward'|'browser_read'|'browser_operate'|'computer_observe'|'computer_operate'|'project_read'|'change_prepare'|'change_apply'|'change_restore'|'change_discard'|'change_validate';
export type IncomingOutcome = 'confirmed'|'accepted'|'dispatched'|'cancelled'|'rejected'|'failed'|'unconfirmed';
/** Target-originated operation receipt; controller-side history is a separate contract. */
export interface IncomingOperation {
  event_id:string;host_connection_id:string;session_id:string;request_id:string;peer_device_id:string;peer_name:string;
  action:IncomingAction;outcome:IncomingOutcome;at:string;
  detail?:{object_name?:string;bytes?:number;page_entries?:number}|null;
}
export interface AuditEntry {
  eventId: string;
  scope?:{session_id:string;request_id:string|null}|null;
  actor: string;
  action: string;
  decision: string;
  result: string;
  at: string;
}




export interface LocalResources {
  project_root: string | null;
  allow_file_write: boolean;
  allow_full_terminal?:boolean;
  actions_file: string | null;
  task_db: string | null;
}
export interface OperationApproval { id: string; kind: string; details: unknown; }
export interface RemoteAction { name: string; description: string; required_capability: Capability; allow_extra_args: boolean; }
export interface DirectoryPage { entries:RemoteFile[]; next_cursor: string|null; has_more:boolean; partial:boolean }
export interface RemoteFile { relative_path: string; is_dir: boolean; size_bytes: number; }
/** Authenticated owner-local terminal observation; not a transport guess. */
export type SessionEndReason='remote_revoked'|'connection_lost'|'expired';
export interface SessionEnd {session_id:string;reason:SessionEndReason}
export function parseSessionEnd(value:unknown):SessionEnd|null{
  if(!value||typeof value!=='object')return null;
  const v=value as Partial<SessionEnd>;
  return typeof v.session_id==='string'&&v.session_id.length>0&&v.session_id.length<=128&&
    (v.reason==='remote_revoked'||v.reason==='connection_lost'||v.reason==='expired')
    ?{session_id:v.session_id,reason:v.reason}:null;
}
export interface AppStateSnapshot {
  runtimeConnected: boolean;
  deviceId: string | null;
  /** Reported by the local desktop core only. Older cores may omit it. */
  localDeviceName?: string | null;
  localFingerprint: string | null;
  networkPolicy: NetworkPolicy;
  relayUrl: string;
  stunEndpoint?: string | null;
  turnEndpoint?: string | null;
  relayStatus: RelayStatus;
  activeSession: ActiveSession | null;
  controllerEnd?:SessionEnd|null;
  preferredSharedSession?:string|null;
  sharedConnectPending?:boolean;
  pendingApproval: PendingApprovalRequest | null;
  pendingFingerprint: PendingFingerprint | null;
  pendingPairing?: PendingPairing | null;
  tasks: TaskItem[];
  transfers: TransferItem[];
  auditEvents: AuditEntry[];
  enterpriseLocked: boolean;
  enterpriseLockReason: string;
  resources?: LocalResources;
  pendingOperation?: OperationApproval | null;
  busy?: boolean;
  hostInviteEditable?: boolean;
  hostShortAvailable?:boolean|null;
  /** Exact registered receiving route, never presence of a stored code. */
  hostLongAvailable?:boolean|null;
  hostInviteExpiresAt?:string|null;
  connectionError?: string | null;
}

export const CAPABILITY_LABELS: Record<Capability, string> = {
  diagnostics: '只读诊断',
  file_read: '文件只读',
  file_write: '文件写入',
  predefined_action: '预定义运维构建（高权限）',
  full_terminal: '完整用户终端（高风险）',
  network_forward: '网络转发（按组审批）',
  browser: '浏览器协助',
  computer: '电脑操作（高风险，精确窗口）',
};

export const TRANSFER_STATUS_LABELS: Record<TransferState, string> = {
  preparing: '准备文件',
  awaiting_approval: '等待目标端批准',
  streaming: '传输中',
  verifying: '完整性校验',
  completed: '已核验并提交',
  suspended: '已保留断点（未提交）',
  paused: '已暂停',
  cancelled: '已取消',
  failed: '失败（未确认提交）',
  unknown: '结果未知，需核实',
};

export interface ChangeReference { change_id:string;review_sha256:string }
export interface ChangeValidationEvidence {action_name:string;task_id:string;definition_sha256:string;result_sha256:string;verified_at:string;matches_current_definition:boolean|null}
export interface ChangeStatus extends ChangeReference {
  state:'preparing'|'prepared'|'validating'|'applying'|'applied'|'restoring'|'restored'|'discarding'|'discarded'|'unknown';
  plan_sha256:string;base_commit:string;file_count:number;
  validation_actions:string[];completed_validations:string[];
  validation_evidence?:ChangeValidationEvidence[]|null;
  baseline_scope_id?:string|null;
  application_recorded_at?:string|null;
  original_matches_review?:boolean|null;
  recovery_preflight?:'ready'|'blocked'|'unknown'|'not_applicable'|null;
}
export interface ChangeContext {
  base_commit:string;files:{path:string;utf8:string|null;sha256:string|null;mode:string|null}[];
}
export type TerminalState='running'|'exited'|'closed'|'cleanup_unknown';
export type TerminalRequest=
  |{operation:'open'|'resize';body:{terminal_id:string;cols:number;rows:number}}
  |{operation:'input';body:{terminal_id:string;data_b64:string}}
  |{operation:'read';body:{terminal_id:string;cursor:number;limit:number}}
  |{operation:'close';body:{terminal_id:string}};
export type TerminalResponse=
  |{terminal_id:string;cols:number;rows:number;state?:TerminalState;idle_lease_seconds?:number;line_ending?:'lf'|'cr'}
  |{terminal_id:string;accepted_bytes:number}
  |{terminal_id:string;start_offset:number;next_offset:number;produced_offset:number;gap:boolean;data_b64:string;state:TerminalState;exit_code:number|null}
  |{terminal_id:string;state:TerminalState;exit_code:number|null};

export interface SharedCliSession {
  readiness?:SessionReadiness;
  session_id:string;
  target_device_id:string;
  target_fingerprint:string;
  target_alias?:string|null;
  target_public_address?:number|null;
  target_os?:string|null;
  target_arch?:string|null;
  transport_mode:string;
  direct_file_kind?:'lan'|'public_tcp'|'routed_private_tcp'|'p2p'|'turn_relay'|null;
  direct_file_lane_available?:boolean|null;
  direct_file_negotiation?:{stages:Array<'lan'|'public_tcp'|'routed_private_tcp'|'p2p'>;initial_path:'lan'|'public_tcp'|'routed_private_tcp'|'p2p'|null;budget_exhausted:boolean;elapsed_ms:number}|null;
  granted_capabilities:Capability[];
  connected_at?:string|null;
  expires_at?:string|null;
  until_disconnect?:boolean;
  rpc_queue?:RpcQueueSnapshot|null;
}
export interface SharedCliTask {
  session_id:string;
  task_id:string;
  request_id?:string|null;
  original_session_id?:string|null;
  action_name:string;
  history_read_only:boolean;
  state:TaskState|string;
  exit_code:number|null;
  last_observed_ms:number;
}
export interface SharedCliTasks {tasks:SharedCliTask[];omitted:number;}
export interface SharedCliObservation {
  status:{task_id:string;state:string;exit_code:number|null;evidence?:TaskExecutionEvidence|null};
  logs:TaskLogPage;
  latest_confirmed:boolean;
}
export interface EnvironmentRequest {probe_tools:boolean;include_project:boolean;loopback_ports?:number[];}
export interface EnvironmentContent {
 collected_at:string;platform:string;architecture:string;pointer_bits:number;app_version:string;
 tool_versions:Record<string,{status:string;value?:string}>;
 project_markers:Record<string,boolean>|null;
 project_facts?:Record<string,{status:string;sha256?:string}>|null;
 loopback_ports?:Record<string,{ipv4:string;ipv6:string}>|null;
}
export interface EnvironmentBundle {schema_version:number;content:EnvironmentContent;content_sha256:string;}
export interface EnvironmentComparison {session_id?:string;target_device_id?:string;local:EnvironmentBundle;target:EnvironmentBundle;differences:{item:string;left:unknown;right:unknown}[];}
export interface EnvironmentBaselineSummary {
 id:string;target_device_id:string;target_fingerprint:string;session_id:string;request:EnvironmentRequest;
 collected_at:string;saved_at:string;project_scope_id:string|null;project_session_only:boolean;
}
export interface EnvironmentBaselineRecord {version:number;summary:EnvironmentBaselineSummary;target_key_sha256:string;target:EnvironmentBundle;}
export interface EnvironmentBaselineComparison {before:EnvironmentBaselineSummary;after:EnvironmentBaselineSummary;observed_differences:{item:string;left:unknown;right:unknown}[];hypotheses:{fact_id:string;possible_explanation:string}[];}
export interface EnvironmentValidationOptions {session_id:string;registered_fixed_actions:string[];high_privilege_actions:string[];requires_target_approval:boolean;}
export interface EnvironmentValidationSelection {before:string;after:string;task_id:string;request_id:string;action_name:string;}
export interface EnvironmentObservedValidation {observations:EnvironmentBaselineComparison;session_id:string;validation_task:SharedCliObservation['status'];conclusion:'checked_action_succeeded_cause_not_established'|'checked_action_failed_cause_not_established';}
export type RepairCriterion =
 |{kind:'artifact_present';artifact:'dist'|'build'|'target'}
 |{kind:'configuration_present';configuration:'env'|'env_example'}
 |{kind:'loopback_reachable';port:number;family:'ipv4'|'ipv6'};
export interface RepairSelection {validation:EnvironmentValidationSelection;change:ChangeReference;change_validation_task_id:string;criterion:RepairCriterion;}
export interface RepairReport {
 session_id:string;version:number;
 criterion:{criterion:RepairCriterion;fact_id:string;before:unknown;after:unknown;transition:'confirmed_transition'|'already_satisfied'|'not_satisfied'|'indeterminate'};
 current_change:ChangeStatus;
 current_change_observation:'applied_and_reviewed_files_match'|'applied_but_reviewed_files_differ'|'applied_match_unknown'|'not_currently_applied'|'state_unknown';
 staged_validation:ChangeValidationEvidence;staged_validation_task:SharedCliObservation['status'];independent_check:EnvironmentObservedValidation;
 application_timeline:'recorded_before_independent_check'|'unknown'|'outside_selected_interval_or_order';cause_established:false;
}
export type HealthRuntimeTool='node'|'java'|'git'|'cargo'|'go'|'python3';
export type HealthLockfile='npm'|'pnpm'|'yarn'|'cargo'|'go'|'python'|'uv';
export interface HealthSelection {current:string;reference:string|null;profile:{runtime_tools:HealthRuntimeTool[];lockfiles:HealthLockfile[];required:RepairCriterion[]};checks:EnvironmentValidationSelection[];}
export interface HealthReport {
 version:number;current:EnvironmentBaselineSummary;reference:EnvironmentBaselineSummary|null;
 rows:{item:string;basis:'version_probe'|'lock_digest'|'marker_presence'|'tcp_loopback'|'no_application_protocol_probe';assessment:'observed'|'matches_reference'|'differs_from_reference'|'satisfied'|'not_satisfied'|'unknown';reference:unknown;current:unknown}[];
 actual_checks:EnvironmentObservedValidation[];observed_differences:EnvironmentBaselineComparison['observed_differences'];hypotheses:EnvironmentBaselineComparison['hypotheses'];available_checks:EnvironmentValidationOptions|null;cause_established:false;
}
export interface CandidateSelection {baseline_id:string;candidates:ChangeReference[];}
export interface CandidateReport {
 version:number;session_id:string;baseline:EnvironmentBaselineSummary;same_action_names:boolean;
 observations:{current_change:ChangeStatus;checks:{action_name:string;state:'verified_current_definition'|'verified_historical_definition'|'definition_changed'|'not_verified';stage_proof:ChangeValidationEvidence|null;task:SharedCliObservation['status']|null}[];current_definition_verified:number;historical_definition_verified:number;planned_checks:number}[];
 dependency_changes_known:false;configuration_changes_known:false;cause_established:false;
}
export interface SupportSelection {current:string;health:HealthSelection|null;candidates:CandidateSelection|null;repair:RepairSelection|null;include_redacted_log_excerpts:boolean;confirm_scope:boolean;}
export interface SupportPreview {
 package:{schema_version:1;content_sha256:string;content:{created_at:string;snapshots:unknown[];health:unknown|null;candidates:unknown|null;repair:unknown|null;redacted_log_excerpts_requested:boolean;redacted_log_excerpts:{role:'health_check'|'repair_staged_check'|'repair_independent_check';ordinal:number;saved_output_bytes:number;output_truncated:boolean;excerpt:string;excerpt_is_partial:boolean}[];unresolved:unknown[];cause_established:false}};
 expires_at:string;
}
export interface SupportExportReceipt {saved:true;content_sha256:string;path:string;}
export type CaseSymptom='build_failure'|'startup_failure'|'service_unavailable'|'environment_mismatch'|'other';
export type CaseEvidenceSelection={kind:'task';task_id:string;request_id:string}|{kind:'change';reference:ChangeReference}|{kind:'repair';selection:RepairSelection};
export interface CaseSelection {baseline_id:string;symptom:CaseSymptom;reference_baseline_id?:string;workflow_plan_id?:string;evidence?:CaseEvidenceSelection;}
export type CaseVerification='not_checked'|'criterion_transition_observed'|'already_satisfied_before'|'criterion_not_satisfied'|'independent_check_failed'|'reviewed_files_changed'|'incomplete';
export type CaseRecovery='not_checked'|'ready_at_inspection'|'blocked'|'unknown'|'not_applicable';
export interface AssistanceCase {
 version:number;case_id:string;target_device_id:string;session_id:string;symptom:CaseSymptom;reference_baseline_id:string|null;after_baseline_id:string|null;
 observed_differences:EnvironmentBaselineComparison['observed_differences'];hypotheses:EnvironmentBaselineComparison['hypotheses'];
 workflow_history:{plan_id:string;consistency:string;steps:Array<[string,WorkflowEvidenceState]|{request_id:string;historical_evidence:WorkflowEvidenceState;observation_deadline_seconds:number;next_review:string}>;boundary?:string|null}|null;
 change:{reference:ChangeReference;state:ChangeStatus['state'];applied_at:string|null;matches_review:boolean|null}|null;
 staged_task_id:string|null;staged_definition_matches_now:boolean|null;
 task:{task_id:string;request_id:string;state:string;approved:boolean|null;started_at:string|null;completed_at:string|null;terminal_recorded_at:string|null;successful_exit:boolean|null}|null;
 criterion_fact:string|null;verification:CaseVerification;recovery:CaseRecovery;cause_established:false;
 guidance?:{next:string;tool:string|null};
}
export interface DeviceBaselineSelection {session_id:string;baseline_id:string;}
export interface MultiDeviceSelection {reference:DeviceBaselineSelection;candidates:DeviceBaselineSelection[];}
export interface DeviceBaselineEvidence extends DeviceBaselineSelection {device_id:string;observed_at:string;}
export interface MultiDeviceReport {reference:DeviceBaselineEvidence;candidates:{candidate:DeviceBaselineEvidence;
 differences:EnvironmentBaselineComparison['observed_differences'];inconclusive_facts:string[];
 hypotheses:EnvironmentBaselineComparison['hypotheses']}[];cause_established:false;}
export type EnvironmentBaselineOperation =
 |{kind:'capture';session_id:string;request:EnvironmentRequest}
 |{kind:'list'}
 |{kind:'read';id:string}
 |{kind:'compare';before:string;after:string}
 |{kind:'options';session_id:string}
 |{kind:'verify';session_id:string;selection:EnvironmentValidationSelection}
 |{kind:'repair_report';session_id:string;selection:RepairSelection}
 |{kind:'assistance_case';session_id:string;selection:CaseSelection}
 |{kind:'compare_devices';selection:MultiDeviceSelection}
 |{kind:'engineering_health';session_id:string;selection:HealthSelection}
 |{kind:'compare_candidates';session_id:string;selection:CandidateSelection}
 |{kind:'support_package';session_id:string;selection:SupportSelection};
export interface WorkflowTemplateDraft {title:string;steps:{label:string;action_choices:string[];wait:{min_seconds:number;max_seconds:number;default_seconds:number}}[];}
export interface WorkflowTemplateRevision {schema_version:number;template_id:string;revision:number;sha256:string;draft:WorkflowTemplateDraft;}
export interface WorkflowTemplateSelection {action_name:string|null;wait_seconds:number|null;}
export type WorkflowTemplateOperation =
 |{kind:'create';draft:WorkflowTemplateDraft}
 |{kind:'revise';template_id:string;expected_revision:number;expected_sha256:string;draft:WorkflowTemplateDraft}
 |{kind:'list'}
 |{kind:'read';template_id:string;revision:number}
 |{kind:'instantiate';template_id:string;revision:number;expected_sha256:string;selections:WorkflowTemplateSelection[]};
export interface WorkflowStep {request_id:string;action_name:string;wait_seconds:number;}
export interface WorkflowPlan {plan_id:string;title:string;steps:WorkflowStep[];}
export type WorkflowEvidenceState='dispatch_intent'|'accepted'|'succeeded'|'failed'|'rejected'|'confirmed_undispatched'|'unknown';
export interface WorkflowEvidenceBoundary {
 verification_state?:'verified'|'incomplete'|'invalid';
 handoff_boundary?:'stopped_after_current'|'budget_exhausted'|null;
 can_prepare_remaining?:boolean;
 journal_path_matches?:boolean|null;
}
export interface WorkflowHandoffStep {step:WorkflowStep;historical_phase:string;known_task_id:string|null;dispatched:boolean;evidence_state?:WorkflowEvidenceState;}
export interface WorkflowHandoff extends WorkflowEvidenceBoundary {original_session_id:string;current_session_id:string;target_device_id:string;target_fingerprint:string;plan_id:string;plan_title:string;steps:WorkflowHandoffStep[];}
export interface HandoffTaskResult {original_session_id:string;current_session_id:string;request_id:string;status:SharedCliObservation['status'];}
export interface WorkflowBudget {max_actions?:number|null;max_elapsed_seconds?:number|null;}
export interface WorkflowPrecheck {
 state:'review_required'|'blocked'|'unknown';session_id:string;target_device_id:string;target_fingerprint:string;session_expires_at:string|null;
 plan_id:string;plan_sha256:string;checked_at_ms:number;granted_capabilities:string[];required_capabilities:string[];missing_capabilities:string[];registry_lookup_error:string|null;
 steps:{request_id:string;action_name:string;registry_state:'registered'|'missing'|'unknown';required_capability:string|null;capability_granted:boolean|null;high_privilege:boolean|null;requires_owner_approval:true;wait_seconds:number}[];
 budget:{max_actions:number|null;max_elapsed_seconds:number|null;steps:number;action_limit_fits:boolean;declared_wait_seconds:number;elapsed_fit:'unknown'|'unbounded'};
 blockers:{code:'unregistered_action'|'missing_capability'|'action_budget_too_small';request_id:string|null;capability:string|null}[];
 project_dirty:null;recovery_state:'unknown';estimated_transfer_bytes:null;approval_granted:false;dispatched:false;can_run_without_approval:false;unknowns:string[];
}
export interface WorkflowStopResponse {state: 'stop_requested'|'already_terminal';plan_id:string;session_id:string;}
export interface WorkflowJournalList {entries:{journal:string;plan_id:string;title:string|null;modified_ms:number|null}[];truncated:boolean;}
export interface WorkflowJournalEvent {review?:{steps?:{request_id:string;action_name:string;runtime_timeout_seconds:number}[]};state:string;request_id?:string;task_id?:string;action?:string;receipt?:{task_id:string;state:string;exit_code:number|null;evidence?:TaskExecutionEvidence};error_code?:string;notice?:string;}
export interface WorkflowJournal extends WorkflowEvidenceBoundary {
  state:string; recorded_state:string|null; verification_state:'verified'|'incomplete'|'invalid';
  plan_id:string|null; session_id:string|null; target_device_id:string|null; target_fingerprint:string|null;
  confirmed_steps:number; expected_steps:number|null; last_confirmed_at:string|null;
  steps?:WorkflowHandoffStep[]; events:WorkflowJournalEvent[]; notice:string;
}
export interface BrowserFormReceipt {request_id:string;controls_observed:boolean;fill_confirmed:boolean;click_result_observed:boolean;resources_closed:boolean}
export type BrowserReadAction = {kind:'inspect'}|{kind:'follow';target:string}|{kind:'search';target:string;field:string;text:string};
export type BrowserReadRequest = {action:{kind:'current'};url?:never}|{url:string;action?:BrowserReadAction};
export type BrowserPageControl = {kind:'link';target:string;label:string}|{kind:'search';target:string;field:string;label:string};
export interface BrowserExcerpt {request_id:string;untrusted_document_text:string;source_url?:string;controls?:BrowserPageControl[]}
/** Independent target-owned managed browser; no profile attachment or script injection. */
export type BrowserOperation = {kind:'inspect'}|{kind:'click';control_id:string}|{kind:'fill';control_id:string;text:string}|{kind:'navigate';url:string}|{kind:'close'};
export interface BrowserControl {control_id:string;role:'button'|'link'|'textbox';label:string}
/** performed means the exact action was dispatched or its value/address verified; a click does not prove a business effect. */
export interface BrowserOperationReceipt {request_id:string;source_url?:string;untrusted_document_text?:string;controls:BrowserControl[];performed:boolean;resources_closed:boolean}
export type ComputerKey = 'Tab'|'ShiftTab'|'Enter'|'Escape'|'ArrowUp'|'ArrowDown'|'ArrowLeft'|'ArrowRight'|'Home'|'End'|'PageUp'|'PageDown'|'Backspace'|'Delete';
export type ComputerScrollDirection = 'up'|'down'|'left'|'right';
export type ComputerOperation = {kind:'inspect'}|{kind:'press';control_id:string}|{kind:'fill';control_id:string;text:string}
  |{kind:'snapshot'}|{kind:'click';frame_id:string;x:number;y:number;click_count:1|2}
  |{kind:'scroll';frame_id:string;x:number;y:number;direction:ComputerScrollDirection;lines:number}
  |{kind:'type_text';frame_id:string;text:string}|{kind:'key';frame_id:string;key:ComputerKey};
export interface ComputerControl {control_id:string;role:'button'|'text_field'|'observation';name:string}
export interface ComputerFrame {frame_id:string;width:number;height:number;mime_type:'image/png'|'image/jpeg';data_base64:string}
/** A visual input may prove dispatch without proving the application effect. */
export interface ComputerReceipt {request_id:string;controls:ComputerControl[];performed:boolean;dispatched?:boolean;frame?:ComputerFrame}
export interface NetworkRule {host:string;port:number}
export type NetworkMode = 'tcp'|'socks5'|'browser_socks5';
export interface NetworkRequest {mode:NetworkMode;targets:NetworkRule[];local_port:number}
export interface NetworkStatus extends NetworkRequest {id:string;path:string;state:string;stop_reason?:string|null;active_connections:number;bytes_sent:number;bytes_received:number}
export interface NetworkStartReceipt extends NetworkStatus {socks_username?:string|null;socks_password?:string|null}
export type SharedWorkspaceOperation =
  |{operation:'network';body:{action:'start';request:NetworkRequest;show_credentials:boolean}|{action:'list'}|{action:'stop';id:string}}
  |{operation:'info'|'transfers'|'transfer_observations'|'actions'}
  |{operation:'browser_check_tools';body:{request_id:string}}
  |{operation:'browser_read';body:{request_id:string;request:BrowserReadRequest}}
  |{operation:'browser_operate';body:{request_id:string;operation:BrowserOperation}}
  |{operation:'computer_operate';body:{request_id:string;operation:ComputerOperation}}
  |{operation:'environment_baseline';body:EnvironmentBaselineOperation}
  |{operation:'export_engineering_support';body:{content_sha256:string;out:string}}
  |{operation:'precheck_workflow';body:{plan:WorkflowPlan;budget?:WorkflowBudget}}
  |{operation:'workflow_template';body:WorkflowTemplateOperation}
  |{operation:'compare_environment';body:{request:EnvironmentRequest;local_project:string|null}}
  |{operation:'list_workflow_journals'}
  |{operation:'allocate_workflow_journal';body:{plan_id:string}}
  |{operation:'stop_workflow_after_current';body:{journal:string;plan_id:string}}
  |{operation:'cancel_workflow_current_task';body:{journal:string;plan_id:string;task_id:string}}
  |{operation:'run_budgeted_workflow';body:{plan:WorkflowPlan;journal:string;budget:WorkflowBudget}}
  |{operation:'run_workflow';body:{plan:WorkflowPlan;journal:string}}
  |{operation:'inspect_workflow';body:{journal:string}}
  |{operation:'workflow_handoff';body:{journal:string;request_id:string|null;remaining_plan:string|null}}
  |{operation:'run';body:{request_id:string;action_name:string}}
  |{operation:'history';body:{task_id:string}}
  |{operation:'history_by_request';body:{request_id:string}}
  |{operation:'list_files';body:{path:string;cursor?:string;limit?:number}}
  |{operation:'push_auto'|'pull_auto';body:{local:string;remote:string}}
  |{operation:'transfer_control';body:{action:TransferAction;transfer_id:string}}
  |{operation:'terminal';body:TerminalRequest};
export interface SharedTransferReceipt {
  entry_kind?:'directory'|'file';
  transfer_request_id?:string|null; owner_controlled?:boolean; can_continue?:boolean; can_retry?:boolean; id:string; session_id:string; direction:'push'|'pull';
  target_path:string; state:TransferState; transferred_bytes:number; measured_bytes_per_second?:number; sent_bytes?:number; data_path?:"relay"|"lan_direct"|"p2p_direct"|"turn_relay"|"public_tcp_direct"|"routed_private_tcp_direct"|"mixed"; total_bytes:number|null; error:string|null;
}
export interface SharedDevice {
  device_id:string; fingerprint:string; label:string|null; remote_alias:string|null; os:string|null; arch:string|null;
  last_seen_ms:number; last_connected_at_ms?:number|null; bound:boolean; favorite?:boolean; active_sessions:string[];
}
export interface SharedDeviceDirectory {devices:SharedDevice[];manager_running:boolean;trusted_controllers?:SharedDevice[];favorites_unavailable?:boolean;}
export type SharedHistoryPayload=
  |{kind:'session';state:string;transport:string}
  |{kind:'task';task_id:string;request_id:string|null;original_session_id?:string|null;action_name:string;state:string;exit_code:number|null;history_read_only:boolean;evidence?:TaskExecutionEvidence|null}
  |{kind:'change';status:ChangeStatus}
  |{kind:'transfer';id:string;transfer_id:string|null;direction:string;relative_path:string;state:string;transferred_bytes:number;total_bytes:number|null;error:string|null};
export interface SharedHistoryRecord {seq:number;at_ms:number;session_id:string;device_id:string;payload:SharedHistoryPayload;}
export interface PendingActionReceipt {
  session_id:string; device_id:string; request_id:string; action_name:string;
  created_at_ms:number; retry_without_args:boolean; confirmed_task_id:string|null; rejected_code?:string|null;
}
export interface SharedHistoryView {events:SharedHistoryRecord[];receipts:SharedHistoryRecord[];pending_actions?:PendingActionReceipt[];}
export type SharedChangeKind='sessions'|'devices'|'tasks'|'transfers'|'history'|'local_pulls';
export interface SharedChangeScope {kind:SharedChangeKind;session_id:string|null;}
export interface SharedEventCursor {epoch:string;revision:number;}
export interface SharedChangeBatch {cursor:SharedEventCursor;reset:boolean;scopes:SharedChangeScope[];}
export interface SharedDaemonSnapshot {seq:number;endpointPresent:boolean;watching:boolean;cursor:SharedEventCursor|null;}
export interface SharedDaemonChange extends SharedDaemonSnapshot {batch?:SharedChangeBatch|null;}
export interface SharedCliApi extends Partial<FavoriteApi> {
  watchChanges?(cursor:SharedEventCursor|null,waitMs:number):Promise<SharedChangeBatch>;
  daemonSnapshot?():Promise<SharedDaemonSnapshot>;
  subscribeDaemonChanges?(handler:(change:SharedDaemonChange)=>void):Promise<()=>void>;
  wakeDaemonDiscovery?():Promise<void>;
  history?(deviceId?:string|null,sessionId?:string|null):Promise<SharedHistoryView>;
  devices?():Promise<SharedDeviceDirectory>;
  rememberController?(sessionId:string):Promise<void>;
  forgetController?(deviceId:string):Promise<void>;
  resolveDeviceAddress?(deviceId:string):Promise<string>;
  hostCode?(action:'status'|'listen'|'reveal'|'rotate'|'forget'|'stop'|'set',code?:string):Promise<{device_id:string;listening:boolean;enabled?:boolean;occupied?:boolean;has_code?:boolean;code?:string}>;
  contactCode?(deviceId:string,action:'save'|'connect'|'forget',code?:string,requestFullTerminal?:boolean,requestedTools?:AssistanceTool[]):Promise<void>;
  bindDevice?(sessionId:string,label:string|null):Promise<void>;
  unbindDevice?(deviceId:string):Promise<void>;
  workspace?<T>(sessionId:string,operation:SharedWorkspaceOperation):Promise<T>;
  directoryTransfer?(sessionId:string,selection:DirectoryTransferSelection):Promise<unknown>;
  sessions():Promise<{sessions:SharedCliSession[];ended?:SessionEnd[]}>;
  tasks(sessionId:string):Promise<SharedCliTasks>;
  actions(sessionId:string):Promise<Array<RemoteAction&{is_high_privilege:boolean}>>;
  run(sessionId:string,requestId:string,actionName:string):Promise<{task_id:string;state:string}>;
  observe(sessionId:string,taskId:string):Promise<SharedCliObservation>;
  searchLogs?(sessionId:string,taskId:string,request:LogSearchRequest):Promise<LogSearchPage>;
  observePage?(sessionId:string,taskId:string,offset:number,limit:number):Promise<SharedCliObservation>;
  cancel(sessionId:string,taskId:string):Promise<{task_id:string;state:string;exit_code:number|null}>;
  stop(sessionId:string):Promise<{local_stopped:boolean;remote_acknowledged:boolean}>;
}
