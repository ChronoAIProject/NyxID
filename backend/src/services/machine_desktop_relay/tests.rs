use super::*;

fn frame(id: Uuid, sequence: u64, kind: Kind, payload: &[u8]) -> Vec<u8> {
    Frame {
        kind,
        end: false,
        id,
        sequence,
        bytes: payload,
    }
    .encode()
    .unwrap()
}

#[tokio::test]
async fn image_coalescing_preserves_original_packets_and_activity_fifo() {
    let id = Uuid::new_v4();
    let hub = DesktopRelayHub::new(id);
    let mut viewer = hub.subscribe();
    hub.publish(&frame(id, 1, Kind::Desktop, b"base-zero fixture"));
    hub.publish(&frame(id, 2, Kind::DesktopActivity, b"first"));
    let latest = frame(id, 4, Kind::Desktop, b"dependent rectangle fixture");
    hub.publish(&latest);
    hub.publish(&frame(id, 3, Kind::Desktop, b"older image"));
    hub.publish(&frame(id, 5, Kind::DesktopActivity, b"second"));
    for sequence in [2, 5] {
        let data = viewer.recv().await.unwrap();
        assert_eq!(Frame::decode(&data).unwrap().sequence, sequence);
    }
    assert!(*viewer.recv().await.unwrap() == latest);
    assert!(viewer.try_recv().is_err());
}

#[tokio::test]
async fn activity_burst_gives_pending_image_a_turn() {
    let id = Uuid::new_v4();
    let hub = DesktopRelayHub::new(id);
    let mut viewer = hub.subscribe();
    hub.publish(&frame(id, 1, Kind::Desktop, b"image"));
    for sequence in 2..=10 {
        hub.publish(&frame(id, sequence, Kind::DesktopActivity, b"notice"));
    }
    for sequence in (2..=9).chain([1, 10]) {
        let data = viewer.recv().await.unwrap();
        assert_eq!(Frame::decode(&data).unwrap().sequence, sequence);
    }
}

#[tokio::test]
async fn validated_queue_has_a_finite_byte_bound() {
    let id = Uuid::new_v4();
    let hub = DesktopRelayHub::new(id);
    let mut viewer = hub.subscribe();
    let image = vec![0; nyxid_machine::MAX_FRAME_BYTES];
    for sequence in 1..=3 {
        hub.publish(&frame(id, sequence, Kind::Desktop, &image));
    }
    let activity = vec![0; nyxid_machine::STREAM_CHUNK_BYTES];
    for sequence in 4..=35 {
        hub.publish(&frame(id, sequence, Kind::DesktopActivity, &activity));
    }
    assert_eq!(viewer.activity.len(), ACTIVITY_CAPACITY);
    assert_eq!(
        viewer.image.borrow().as_ref().unwrap().1.len()
            + viewer.activity.len() * (activity.len() + binary::HEADER_BYTES),
        7 * 1024 * 1024 + 990
    );
    hub.publish(&frame(id, 36, Kind::DesktopActivity, &activity));
    assert_eq!(viewer.activity.len(), ACTIVITY_CAPACITY);
    assert_eq!(viewer.recv().await.unwrap_err(), DesktopRelayEnd::Overflow);
}

#[tokio::test]
async fn invalid_desktop_identity_and_terminal_header_end_the_stream() {
    let id = Uuid::new_v4();
    for data in [
        frame(Uuid::new_v4(), 1, Kind::Desktop, b"wrong desktop"),
        Frame {
            kind: Kind::Desktop,
            end: true,
            id,
            sequence: 1,
            bytes: b"unexpected end",
        }
        .encode()
        .unwrap(),
    ] {
        let hub = DesktopRelayHub::new(id);
        let mut viewer = hub.subscribe();
        hub.publish(&data);
        assert_eq!(
            viewer.recv().await.unwrap_err(),
            DesktopRelayEnd::InvalidFrame
        );
    }
}

#[tokio::test(start_paused = true)]
async fn blocked_write_times_out_and_leaves_no_safe_close_path() {
    let mut writer = DesktopWriter::default();
    let started = tokio::time::Instant::now();
    let end = writer.send(std::future::pending::<Result<(), ()>>()).await;
    assert_eq!(end, Err(DesktopRelayEnd::WriteTimeout));
    assert_eq!(started.elapsed(), WRITE_BUDGET);
    assert!(!writer.can_close());
}

#[tokio::test]
async fn cancelled_write_is_not_flushed_by_a_close() {
    let mut writer = DesktopWriter::default();
    let mut write = Box::pin(writer.send(std::future::pending::<Result<(), ()>>()));
    assert!(futures::poll!(write.as_mut()).is_pending());
    drop(write);
    assert!(!writer.can_close());
}
