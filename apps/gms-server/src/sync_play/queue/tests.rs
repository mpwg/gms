// SPDX-License-Identifier: AGPL-3.0-or-later

//! PlayQueue updates observed on unmodified Jellyfin 12.4.0 with synthetic
//! movie IDs (#93). GMS bounds and invalid requests are tested separately.

use super::*;

const A: Uuid = Uuid::from_u128(1);
const B: Uuid = Uuid::from_u128(2);
const WHEN: &str = "2026-01-02T03:04:05.000000Z";

fn entry(queue: &Queue, index: usize) -> Uuid {
    let data = queue.data("NewPlaylist", 0, false, WHEN);
    let id = data["Playlist"][index]["PlaylistItemId"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    Uuid::parse_str(id).unwrap()
}

#[test]
fn new_playlist_distinguishes_occurrences_of_the_same_movie() {
    let mut queue = Queue::default();
    let action = Action::SetNewQueue {
        items: vec![A, A],
        index: 1,
        ticks: 42,
    };
    assert_eq!(
        queue.apply(&action),
        Ok(Effect::Selected("NewPlaylist", 42))
    );
    let first = entry(&queue, 0);
    let second = entry(&queue, 1);
    assert_ne!(first, second);
    assert_ne!(second, A);
    assert_eq!(queue.current(), Some(second));
    assert_eq!(queue.items(), [A, A]);
    assert_eq!(
        queue.data("NewPlaylist", 42, false, WHEN),
        json!({
            "Reason":"NewPlaylist", "PlayingItemIndex":1, "StartPositionTicks":42,
            "IsPlaying":false, "LastUpdate":WHEN, "ShuffleMode":"Sorted", "RepeatMode":"RepeatNone",
            "Playlist":[
                {"ItemId":"00000000000000000000000000000001", "PlaylistItemId":first.as_simple()},
                {"ItemId":"00000000000000000000000000000001", "PlaylistItemId":second.as_simple()}
            ]
        })
    );
}

fn playlist(items: &[Uuid], index: usize) -> Queue {
    let mut queue = Queue::default();
    queue
        .apply(&Action::SetNewQueue {
            items: items.to_vec(),
            index,
            ticks: 0,
        })
        .unwrap();
    queue
}

#[test]
fn queue_in_idle_has_no_selection() {
    let mut queue = Queue::default();
    assert_eq!(
        queue.apply(&Action::Queue {
            items: vec![A, B],
            next: false
        }),
        Ok(Effect::Changed("Queue"))
    );
    assert_eq!(queue.items(), [A, B]);
    assert_eq!(queue.current(), None);
    assert_eq!(queue.current_item(), None);
    assert_eq!(queue.data("Queue", 0, false, WHEN)["PlayingItemIndex"], -1);
}

#[test]
fn queue_edits_keep_the_playing_occurrence_and_address_other_entries_by_id() {
    let mut queue = playlist(&[A, B], 0);
    let first = entry(&queue, 0);
    let second = entry(&queue, 1);
    assert_eq!(
        queue.apply(&Action::Queue {
            items: vec![A],
            next: false
        }),
        Ok(Effect::Changed("Queue"))
    );
    assert_eq!(queue.items(), [A, B, A]);
    assert_eq!(
        queue.apply(&Action::Queue {
            items: vec![B],
            next: true
        }),
        Ok(Effect::Changed("QueueNext"))
    );
    assert_eq!(queue.items(), [A, B, B, A]);
    let inserted = entry(&queue, 1);
    assert_ne!(inserted, second);
    assert_eq!(entry(&queue, 2), second);
    assert_eq!(
        queue.apply(&Action::MovePlaylistItem {
            id: second,
            index: 3
        }),
        Ok(Effect::Changed("MoveItem"))
    );
    assert_eq!(queue.items(), [A, B, A, B]);
    assert_eq!(entry(&queue, 3), second);
    assert_eq!(
        queue.apply(&Action::RemoveFromPlaylist {
            ids: vec![second],
            clear: false,
            clear_playing: false
        }),
        Ok(Effect::Changed("RemoveItems"))
    );
    assert_eq!(queue.items(), [A, B, A]);
    assert_eq!(queue.current(), Some(first));
    assert_eq!(entry(&queue, 1), inserted);
    assert_eq!(
        queue.apply(&Action::MovePlaylistItem {
            id: first,
            index: 2
        }),
        Ok(Effect::Changed("MoveItem"))
    );
    let data = queue.data("MoveItem", 127, true, WHEN);
    assert_eq!(data["PlayingItemIndex"], 2);
    assert_eq!(data["IsPlaying"], true);
    assert_eq!(queue.current(), Some(first));
}

#[test]
fn selection_uses_playlist_ids_and_ignores_outdated_navigation() {
    let mut queue = playlist(&[A, B], 0);
    let first = entry(&queue, 0);
    let second = entry(&queue, 1);
    assert_eq!(
        queue.apply(&Action::SetPlaylistItem(first)),
        Ok(Effect::Selected("SetCurrentItem", 0))
    );
    assert_eq!(
        queue.apply(&Action::NextItem(first)),
        Ok(Effect::Selected("NextItem", 0))
    );
    for action in [
        Action::NextItem(first),
        Action::PreviousItem(first),
        Action::NextItem(B),
    ] {
        assert_eq!(queue.apply(&action), Ok(Effect::Ignored), "{action:?}");
        assert_eq!(queue.current(), Some(second));
        assert_eq!(queue.current_item(), Some(B));
    }
    assert_eq!(queue.apply(&Action::NextItem(second)), Ok(Effect::Stopped));
    assert_eq!(queue.current(), None);
}

#[test]
fn repeat_all_wraps_in_both_directions_and_repeat_one_restarts_current() {
    let mut queue = playlist(&[A, B, A], 0);
    let first = entry(&queue, 0);
    let last = entry(&queue, 2);
    assert_eq!(
        queue.apply(&Action::SetRepeatMode(Repeat::RepeatAll)),
        Ok(Effect::Changed("RepeatMode"))
    );
    assert_eq!(
        queue.data("RepeatMode", 0, false, WHEN)["RepeatMode"],
        "RepeatAll"
    );
    assert_eq!(
        queue.apply(&Action::PreviousItem(first)),
        Ok(Effect::Selected("PreviousItem", 0))
    );
    assert_eq!(queue.current(), Some(last));
    assert_eq!(
        queue.apply(&Action::NextItem(last)),
        Ok(Effect::Selected("NextItem", 0))
    );
    assert_eq!(queue.current(), Some(first));
    queue
        .apply(&Action::SetRepeatMode(Repeat::RepeatOne))
        .unwrap();
    assert_eq!(
        queue.apply(&Action::NextItem(first)),
        Ok(Effect::Selected("NextItem", 0))
    );
    assert_eq!(queue.current(), Some(first));
}

#[test]
fn sorting_restores_the_original_entries_after_shuffle() {
    let mut queue = playlist(&[A, B, A], 1);
    let current = queue.current();
    let before = queue.data("ShuffleMode", 0, false, WHEN);
    assert_eq!(
        queue.apply(&Action::SetShuffleMode(Shuffle::Shuffle)),
        Ok(Effect::Changed("ShuffleMode"))
    );
    assert_eq!(
        queue.data("ShuffleMode", 0, false, WHEN)["ShuffleMode"],
        "Shuffle"
    );
    assert_eq!(queue.current(), current);
    assert_eq!(
        queue.apply(&Action::SetShuffleMode(Shuffle::Sorted)),
        Ok(Effect::Changed("ShuffleMode"))
    );
    assert_eq!(queue.data("ShuffleMode", 0, false, WHEN), before);
}

#[test]
fn clearing_can_preserve_playback_or_remove_everything() {
    let mut queue = playlist(&[A, B, A], 1);
    let playing = queue.current();
    let clear = |clear_playing| Action::RemoveFromPlaylist {
        ids: vec![],
        clear: true,
        clear_playing,
    };
    assert_eq!(
        queue.apply(&clear(false)),
        Ok(Effect::Changed("RemoveItems"))
    );
    assert_eq!(queue.items(), [B]);
    assert_eq!(queue.current(), playing);
    assert_eq!(
        queue.data("RemoveItems", 0, false, WHEN)["PlayingItemIndex"],
        0
    );
    assert_eq!(queue.apply(&clear(true)), Ok(Effect::Stopped));
    assert!(queue.items().is_empty());
    assert_eq!(queue.current(), None);
    assert_eq!(
        queue.data("RemoveItems", 0, false, WHEN)["PlayingItemIndex"],
        -1
    );
}

#[test]
fn removing_current_skips_other_removed_occurrences() {
    let mut queue = playlist(&[A, B, B, A], 1);
    let ids = (0..3).map(|i| entry(&queue, i)).collect();
    let last = entry(&queue, 3);
    assert_eq!(
        queue.apply(&Action::RemoveFromPlaylist {
            ids,
            clear: false,
            clear_playing: false
        }),
        Ok(Effect::Selected("RemoveItems", 0))
    );
    assert_eq!(queue.current(), Some(last));
    assert_eq!(queue.items(), [A]);
}

#[test]
fn invalid_edits_do_not_change_any_entries_or_selection() {
    let mut queue = playlist(&[A, B], 1);
    let before = queue.data("Queue", 0, false, WHEN);
    let first = entry(&queue, 0);
    for action in [
        Action::SetNewQueue {
            items: vec![A],
            index: 1,
            ticks: 0,
        },
        Action::SetNewQueue {
            items: vec![A; 257],
            index: 0,
            ticks: 0,
        },
        Action::Queue {
            items: vec![B; 255],
            next: true,
        },
        Action::MovePlaylistItem {
            id: first,
            index: 2,
        },
        Action::MovePlaylistItem { id: A, index: 0 },
        Action::SetPlaylistItem(B),
        Action::RemoveFromPlaylist {
            ids: vec![first, B],
            clear: false,
            clear_playing: false,
        },
    ] {
        assert_eq!(
            queue.apply(&action),
            Err(StatusCode::BAD_REQUEST),
            "{action:?}"
        );
        assert_eq!(queue.data("Queue", 0, false, WHEN), before, "{action:?}");
    }
    assert_eq!(
        queue.apply(&Action::Queue {
            items: vec![A; 254],
            next: false
        }),
        Ok(Effect::Changed("Queue"))
    );
    assert_eq!(queue.items().len(), 256);
}

#[test]
fn edits_during_shuffle_survive_restoring_sorted_order() {
    let mut queue = playlist(&[A, B, A], 1);
    let first = entry(&queue, 0);
    let last = entry(&queue, 2);
    let playing = queue.current();
    queue
        .apply(&Action::SetShuffleMode(Shuffle::Shuffle))
        .unwrap();
    queue
        .apply(&Action::Queue {
            items: vec![B],
            next: true,
        })
        .unwrap();
    queue
        .apply(&Action::RemoveFromPlaylist {
            ids: vec![first],
            clear: false,
            clear_playing: false,
        })
        .unwrap();
    queue
        .apply(&Action::SetShuffleMode(Shuffle::Sorted))
        .unwrap();
    assert_eq!(queue.items(), [B, B, A]);
    assert_eq!(queue.current(), playing);
    assert_eq!(entry(&queue, 2), last);
}
