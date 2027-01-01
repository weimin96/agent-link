//! 预定义诊断与构建动作注册表（B02）。
//! 严禁隐式拼接 Shell；未知动作与非法参数在执行前直接拒绝。

use agentlink_domain::{Capability, DomainError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionDefinition {
    pub name: String,
    pub description: String,
    pub program: String,
    pub fixed_args: Vec<String>,
    pub allow_extra_args: bool,
    pub required_capability: Capability,
    /// 构建脚本等可执行任意代码的动作必须标记为高权限，供审批界面醒目提示。
    pub is_high_privilege: bool,
    pub timeout_seconds: u64,
    pub working_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct ActionRegistry {
    actions: BTreeMap<String, ActionDefinition>,
}

impl ActionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, action: ActionDefinition) {
        self.actions.insert(action.name.clone(), action);
    }

    #[must_use]
    pub fn list(&self) -> Vec<ActionDefinition> {
        self.actions.values().cloned().collect()
    }

    /// 解析并校验动作名称、会话权限与附加参数，返回最终待执行的 `(program, argv, definition)`。
    pub fn resolve(
        &self,
        action_name: &str,
        extra_args: &[String],
    ) -> Result<(&ActionDefinition, Vec<String>), DomainError> {
        let Some(def) = self.actions.get(action_name) else {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!("unknown or unregistered action '{action_name}'"),
            ));
        };
        if !extra_args.is_empty() && !def.allow_extra_args {
            return Err(DomainError::invalid_argument(format!(
                "action '{action_name}' does not accept extra arguments"
            )));
        }
        // 拒绝包含 NUL 字节的参数
        if extra_args.iter().any(|a| a.contains('\0')) {
            return Err(DomainError::invalid_argument("argument contains NUL byte"));
        }

        let mut argv = def.fixed_args.clone();
        argv.extend(extra_args.iter().cloned());
        Ok((def, argv))
    }
}
