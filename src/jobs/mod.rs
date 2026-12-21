//! Background jobs.

pub mod backup;
pub mod cleanup;
pub mod heartbeat;
pub mod maintenance;
pub mod media_variants;
pub mod notify;
pub mod scheduler;
pub mod storage;
pub mod update_check;
pub mod views;

/// Run one turn of a background job and catch a panic in it: the turn is
/// logged as failed and `None` comes back, so the job's loop goes on at
/// its next turn instead of ending for good while `/healthz` still says
/// ok. (Work on a blocking thread panics into its `JoinError` instead.)
pub async fn guarded<T>(job: &'static str, turn: impl Future<Output = T> + Send) -> Option<T> {
    let caught = crate::services::backup::catch_panic(turn).await;
    if caught.is_none() {
        tracing::error!(job, "background job panicked; it goes on at its next turn");
    }
    caught
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn guarded_turns_a_panic_into_none() {
        assert_eq!(guarded("test", async { 7 }).await, Some(7));
        let panicked = guarded("test", async {
            if std::hint::black_box(true) {
                panic!("boom");
            }
            7
        })
        .await;
        assert_eq!(panicked, None);
        // The task survives and runs the next turn.
        assert_eq!(guarded("test", async { 8 }).await, Some(8));
    }
}
