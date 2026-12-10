use super::*;
use std::future::pending;

fn fence() -> NodeOwnerFence {
    NodeOwnerFence {
        node_id: "test-node".into(),
        instance_name: "test-replica".into(),
        generation_id: "test-generation".into(),
        connection_id: "test-connection".into(),
    }
}

#[tokio::test(start_paused = true)]
async fn machine_desktop_profile_wait_expires_with_the_pending_fence() {
    let fence = fence();
    let at = Instant::now();
    let result = wait_for_profile(at + STARTUP_BUDGET, &fence, || async {
        Ok(DesktopAdmission::Starting(fence.clone()))
    })
    .await
    .unwrap();
    assert_eq!(at.elapsed(), STARTUP_BUDGET);
    assert!(matches!(result, DesktopAdmission::Starting(found) if found == fence));
}

#[tokio::test(start_paused = true)]
async fn machine_desktop_profile_wait_bounds_a_stalled_read() {
    let at = Instant::now();
    let result = wait_for_profile(at + STARTUP_BUDGET, &fence(), pending).await;
    assert_eq!(at.elapsed(), STARTUP_BUDGET);
    assert!(matches!(result, Err(AppError::NodeProxyTimeout)));
}

#[tokio::test(start_paused = true)]
async fn machine_desktop_profile_wait_propagates_a_read_error() {
    let at = Instant::now();
    let result = wait_for_profile(at + STARTUP_BUDGET, &fence(), || async {
        Err(AppError::Internal("read failed".into()))
    })
    .await;
    assert_eq!(at.elapsed(), POLL_INTERVAL);
    assert!(matches!(result, Err(AppError::Internal(_))));
}
