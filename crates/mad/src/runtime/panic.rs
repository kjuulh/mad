use std::{any::Any, future::Future, panic::AssertUnwindSafe};

use futures::FutureExt;

/// Runs a user hook's future so that its panic comes back as the panic
/// message instead of unwinding through `run()`.
pub(crate) async fn caught<T>(hook: impl Future<Output = T>) -> Result<T, String> {
    AssertUnwindSafe(hook)
        .catch_unwind()
        .await
        .map_err(|panic| message(panic.as_ref()).to_string())
}

pub(crate) fn message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}
