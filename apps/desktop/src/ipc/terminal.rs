//! Desktop terminal command mapping; all authority stays in the core.
use super::*;

impl DesktopAppCore {
    pub async fn remote_terminal(
        &self,
        caller: &str,
        operation: DesktopTerminalOperation,
    ) -> Result<serde_json::Value, DomainError> {
        self.remote_terminal_for(caller, None, operation).await
    }
    pub(super) async fn remote_terminal_for(
        &self,
        caller: &str,
        expected: Option<SessionId>,
        operation: DesktopTerminalOperation,
    ) -> Result<serde_json::Value, DomainError> {
        let controller = self.controller_for(caller, expected)?;
        let value = match operation {
            DesktopTerminalOperation::Open(r) => {
                let audit = self.audit.clone();
                let id = r.terminal_id;
                tokio::task::spawn_blocking(move || {
                    audit.record(AuditEvent {
                        event_id: Uuid::new_v4(),
                        actor: "local-controller".into(),
                        action: "terminal.request".into(),
                        decision: "prepared_not_confirmed".into(),
                        result: id.to_string(),
                        at: Utc::now(),
                    })
                })
                .await
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "local terminal request receipt unavailable",
                    )
                })??;
                serde_json::json!(
                    controller
                        .terminal_open(r.terminal_id, r.cols, r.rows)
                        .await?
                )
            }
            DesktopTerminalOperation::Input(r) => serde_json::json!(
                controller
                    .terminal_input(r.terminal_id, &r.bytes()?)
                    .await?
            ),
            DesktopTerminalOperation::EndInput(r) => {
                serde_json::json!(controller.terminal_input_end(r.terminal_id).await?)
            }
            DesktopTerminalOperation::Read(r) => serde_json::json!(
                controller
                    .terminal_read(r.terminal_id, r.cursor, r.limit)
                    .await?
            ),
            DesktopTerminalOperation::Resize(r) => serde_json::json!(
                controller
                    .terminal_resize(r.terminal_id, r.cols, r.rows)
                    .await?
            ),
            DesktopTerminalOperation::Close(r) => {
                serde_json::json!(controller.terminal_close(r.terminal_id).await?)
            }
        };
        Ok(value)
    }
}
