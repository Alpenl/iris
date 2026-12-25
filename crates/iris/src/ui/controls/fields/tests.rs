use iris_app::can_step_queue;
use iris_core::{
    catalog::{PlayQueue, QueueItem},
    library::Kind,
    media_uri::MediaUri,
};

use super::{StepButtonMode, step_button_mode};

#[test]
fn single_item_queue_can_be_entered_from_another_media_or_idle() {
    let current = MediaUri::Local("a.mp4".into());
    let next = MediaUri::Local("b.mp4".into());
    let mut queue = PlayQueue::new();
    for delta in [-1, 1] {
        assert!(!can_step_queue(&queue, Some(&current), delta));
        assert!(!can_step_queue(&queue, None, delta));
    }
    queue.push(QueueItem::new(next.clone(), "B", Kind::Video));
    for delta in [-1, 1] {
        assert!(can_step_queue(&queue, Some(&current), delta));
        assert_eq!(&queue.step(&current, delta, true).unwrap().uri, &next);
        assert!(can_step_queue(&queue, None, delta));
        assert!(!can_step_queue(&queue, Some(&next), delta));
    }
}

#[test]
fn removing_current_item_keeps_navigation_to_the_remaining_item_enabled() {
    let current = MediaUri::Local("a.mp4".into());
    let next = MediaUri::Local("b.mp4".into());
    let mut queue = PlayQueue::new();
    queue.extend([
        QueueItem::new(current.clone(), "A", Kind::Video),
        QueueItem::new(next.clone(), "B", Kind::Video),
    ]);
    assert!(can_step_queue(&queue, Some(&current), 1));
    assert!(queue.remove(&current));
    for delta in [-1, 1] {
        assert!(can_step_queue(&queue, Some(&current), delta));
        assert_eq!(&queue.step(&current, delta, true).unwrap().uri, &next);
    }
}

#[test]
fn step_button_mode_uses_queue_navigation_for_unfiltered_active_queue_photos() {
    // Mixed video+photo manual playlist viewing a photo without photo filters (#347 c8):
    // dock prev/next step the full queue instead of disabling on a lone photo.
    assert_eq!(
        step_button_mode(Some(Kind::Photo), true, false),
        StepButtonMode::Media
    );

    // Directory photo browsing (queue inactive) stays photo-only.
    assert_eq!(
        step_button_mode(Some(Kind::Photo), false, false),
        StepButtonMode::Photo
    );
    assert_eq!(
        step_button_mode(Some(Kind::Photo), false, true),
        StepButtonMode::Photo
    );

    // Active photo culling filters keep photo-only stepping even inside a manual queue.
    assert_eq!(
        step_button_mode(Some(Kind::Photo), true, true),
        StepButtonMode::Photo
    );

    // Video, audio, and idle always use media/queue stepping.
    for kind in [Some(Kind::Video), Some(Kind::Audio), None] {
        for queue_active in [false, true] {
            for photo_filter_active in [false, true] {
                assert_eq!(
                    step_button_mode(kind, queue_active, photo_filter_active),
                    StepButtonMode::Media
                );
            }
        }
    }
}

#[test]
fn lone_photo_in_mixed_manual_queue_can_step_both_directions_to_adjacent_videos() {
    let mut queue = PlayQueue::new();
    let v1 = MediaUri::Local("v1.mp4".into());
    let v2 = MediaUri::Local("v2.mp4".into());
    let v3 = MediaUri::Local("v3.mp4".into());
    let v4 = MediaUri::Local("v4.mp4".into());
    let img = MediaUri::Local("p5.png".into());
    let v6 = MediaUri::Local("v6.mp4".into());
    queue.extend([
        QueueItem::new(v1, "V1", Kind::Video),
        QueueItem::new(v2, "V2", Kind::Video),
        QueueItem::new(v3, "V3", Kind::Video),
        QueueItem::new(v4.clone(), "V4", Kind::Video),
        QueueItem::new(img.clone(), "P5", Kind::Photo),
        QueueItem::new(v6.clone(), "V6", Kind::Video),
    ]);

    assert_eq!(
        step_button_mode(Some(Kind::Photo), true, false),
        StepButtonMode::Media
    );
    assert!(can_step_queue(&queue, Some(&img), -1));
    assert!(can_step_queue(&queue, Some(&img), 1));
    assert_eq!(&queue.step(&img, -1, true).unwrap().uri, &v4);
    assert_eq!(&queue.step(&img, 1, true).unwrap().uri, &v6);

    // Single-photo manual queue stays disabled because there is only one item in the queue.
    let mut single_photo = PlayQueue::new();
    single_photo.push(QueueItem::new(img.clone(), "P5", Kind::Photo));
    assert!(!can_step_queue(&single_photo, Some(&img), -1));
    assert!(!can_step_queue(&single_photo, Some(&img), 1));
}
