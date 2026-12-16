use super::*;
use crate::models::node::NodeConnectionOwner;
use nyxid_machine::{PROTOCOL_VERSION, authority, context};
use std::future::pending;

fn fence() -> NodeOwnerFence {
    NodeOwnerFence {
        node_id: "test-node".into(),
        instance_name: "test-replica".into(),
        generation_id: "test-generation".into(),
        connection_id: "test-connection".into(),
    }
}

fn resolved_node(profile: MachineProfile) -> Node {
    let now = Utc::now();
    let fence = fence();
    Node {
        id: fence.node_id,
        user_id: "test-owner".into(),
        name: "test-machine".into(),
        status: NodeStatus::Online,
        auth_token_hash: String::new(),
        signing_secret_hash: String::new(),
        signing_secret_encrypted: None,
        signing_secret_context_version: None,
        last_heartbeat_at: None,
        connected_at: Some(now),
        metadata: None,
        metrics: Default::default(),
        machine: Some(profile),
        machine_confirm: Default::default(),
        allow_single_user_saved_logins: false,
        connection_owner: Some(NodeConnectionOwner {
            instance_name: fence.instance_name,
            generation_id: fence.generation_id,
            connection_id: fence.connection_id,
            internal_base_url: "http://test-replica.invalid".into(),
            claimed_at: now,
            renewed_at: now,
            expires_at: now + chrono::Duration::minutes(1),
            capabilities_resolved: true,
            retirement_hash_v1: None,
            handover_pending: false,
            http_cancellation: false,
            http_signature_v2: false,
            proxy_upload_v1: false,
            credential_ack_correlation: false,
            credential_target_update_v1: false,
            remote_credential_crypto_v1: false,
            machine_execution_approval_v1: false,
            proxy_max_body_size: None,
        }),
        is_active: true,
        created_at: now,
        updated_at: now,
    }
}

fn browser_profile() -> MachineProfile {
    MachineProfile {
        version: PROTOCOL_VERSION,
        files: true,
        browser: Some(true),
        ..Default::default()
    }
}

#[test]
fn machine_desktop_admits_browser_only_secure_display() {
    let node = resolved_node(browser_profile());
    let secure = DesktopSelection {
        display: Display::Secure,
        separated: false,
    };
    let DesktopAdmission::Ready(ready) = classify(Some(&node), secure, None) else {
        panic!("a resolved Files + Browser node must admit the secure desktop");
    };
    assert!(matches!(
        ready.revalidate(Some(&node)),
        DesktopAdmission::Ready(_)
    ));
}

#[test]
fn machine_desktop_runtime_change_invalidates_the_admitted_connection() {
    let mut node = resolved_node(MachineProfile {
        runtime_id: "original-runtime".into(),
        ..browser_profile()
    });
    let secure = DesktopSelection {
        display: Display::Secure,
        separated: false,
    };
    let DesktopAdmission::Ready(ready) = classify(Some(&node), secure, None) else {
        panic!("browser node must admit the secure desktop");
    };
    assert_eq!(ready.runtime_id, "original-runtime");
    node.machine.as_mut().unwrap().runtime_id = "next-runtime".into();
    assert!(matches!(
        ready.revalidate(Some(&node)),
        DesktopAdmission::Replaced
    ));
}

#[test]
fn machine_desktop_dev_requires_browser_tools() {
    let dev = DesktopSelection {
        display: Display::Dev,
        separated: false,
    };
    for profile in [
        browser_profile(),
        MachineProfile {
            version: PROTOCOL_VERSION,
            computer: true,
            ..Default::default()
        },
    ] {
        let mut node = resolved_node(profile);
        assert!(matches!(
            classify(Some(&node), dev, None),
            DesktopAdmission::Refused
        ));
        node.machine.as_mut().unwrap().browser_tools = true;
        assert!(matches!(
            classify(Some(&node), dev, None),
            DesktopAdmission::Ready(_)
        ));
    }
}

#[test]
fn machine_desktop_computer_requires_supported_protocol() {
    let mut node = resolved_node(MachineProfile {
        version: PROTOCOL_VERSION,
        computer: true,
        ..Default::default()
    });
    let secure = DesktopSelection {
        display: Display::Secure,
        separated: false,
    };
    assert!(matches!(
        classify(Some(&node), secure, None),
        DesktopAdmission::Ready(_)
    ));
    node.machine.as_mut().unwrap().version = PROTOCOL_VERSION + 1;
    assert!(matches!(
        classify(Some(&node), secure, None),
        DesktopAdmission::Refused
    ));
}

#[test]
fn machine_desktop_separated_requires_context_support() {
    let mut node = resolved_node(MachineProfile {
        version: PROTOCOL_VERSION,
        computer: true,
        ..Default::default()
    });
    let separated = DesktopSelection {
        display: Display::Secure,
        separated: true,
    };
    assert!(matches!(
        classify(Some(&node), separated, None),
        DesktopAdmission::Refused
    ));

    let profile = node.machine.as_mut().unwrap();
    profile.authority_versions = vec![authority::VERSION];
    profile.separated = Some(context::Support {
        available: true,
        ..Default::default()
    });
    assert!(matches!(
        classify(Some(&node), separated, None),
        DesktopAdmission::Ready(_)
    ));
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
