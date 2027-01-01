//! Target-side action, task execution, authenticated history/logs and cancel.
use super::*;
use crate::host_rpc::HostRpcContext;

pub(super) struct TaskRuntime<'a> {
    pub approved_history: &'a mut BTreeSet<devbridge_domain::TaskId>,
    pub task_workers: &'a mut HashMap<devbridge_domain::TaskId, tokio::task::JoinHandle<()>>,
    pub active_task_cancels: &'a mut HashMap<devbridge_domain::TaskId, watch::Sender<bool>>,
}

mod query;
mod submit;
pub(super) async fn dispatch(
    msg: InnerMessage,
    context: HostRpcContext<'_>,
    runtime: TaskRuntime<'_>,
) -> Result<(), DomainError> {
    if matches!(&msg.body, MessageBody::TaskSubmit(_)) {
        submit::dispatch(msg, context, runtime).await
    } else {
        query::dispatch(msg, context, runtime).await
    }
}
