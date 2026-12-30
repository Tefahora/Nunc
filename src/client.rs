//! The one who follows the work: SEMPER over ACP, a terminal, or the agent that delegated.

use anyhow::{Result, bail};
use futures_util::future::BoxFuture;
use serde_json::Value;

/// It is told, and asked, in the words of ACP.
pub trait Client: Send + Sync {
    fn update(&self, session: &str, update: Value);

    /// Gives the answer to `session/request_permission`.
    fn permission(&self, question: Value) -> BoxFuture<'_, Result<Value>>;

    /// Gives the answer to `elicitation/create`. Only for one that said it shows forms.
    fn form(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async { bail!("nobody can answer a question here") })
    }
}
