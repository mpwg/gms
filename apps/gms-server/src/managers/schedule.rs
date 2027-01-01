// SPDX-License-Identifier: AGPL-3.0-or-later

//! One settings reader per registry and one serialized refresh loop per job.

use gms_store::server_settings;
use sqlx::PgPool;
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::{self, Instant},
};

type Settings = watch::Receiver<Option<Duration>>;

/// Wait for the first read before allowing an automatic startup refresh.
pub(super) fn subscribe(pool: PgPool) -> Settings {
    let (updates, settings) = watch::channel(None);
    tokio::spawn(observe(updates, async move || {
        server_settings::refresh_minutes(&pool).await
    }));
    settings
}

async fn observe(
    updates: watch::Sender<Option<Duration>>,
    mut read: impl AsyncFnMut() -> sqlx::Result<Option<u16>>,
) {
    let mut interval = Some(Duration::from_secs(15 * 60));
    loop {
        let value = tokio::select! {
            biased;
            () = updates.closed() => return,
            value = read() => value,
        };
        interval = match value {
            Ok(None) => None,
            Ok(Some(minutes @ 1..=1440)) => Some(Duration::from_secs(u64::from(minutes) * 60)),
            _ => interval,
        };
        if *updates.borrow() != interval {
            updates.send_replace(interval);
        }
        // Pace retries from the end of the read. A slow or unavailable
        // database must never create a backlog of overdue polls.
        tokio::select! {
            () = updates.closed() => return,
            () = time::sleep(Duration::from_secs(15)) => (),
        }
    }
}

pub(super) async fn run(
    mut settings: Settings,
    mut queue: mpsc::Receiver<()>,
    mut refresh: impl AsyncFnMut(),
) {
    let mut completed: Option<Instant> = None;
    loop {
        let interval = *settings.borrow_and_update();
        let due = async {
            if let (Some(last), Some(delay)) = (completed, interval) {
                time::sleep_until(last + delay).await;
            }
        };
        // Consume a queued notification before an equally due timer. Changes
        // reschedule from completion, even if they arrive during a refresh.
        tokio::select! {
            biased;
            _ = queue.recv() => (),
            changed = settings.changed() => {
                if changed.is_err() { return; }
                continue;
            },
            () = due, if interval.is_some() => (),
        }
        // A closed queue may still yield an old notification. Finish only
        // the in-flight work when the registry is dropped.
        if queue.is_closed() {
            return;
        }
        refresh().await;
        completed = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::{cell::Cell, pin::pin};

    fn minutes(n: u64) -> Duration {
        Duration::from_secs(60 * n)
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_skips_startup_and_timers_but_keeps_manual_work_and_live_activation() {
        let (settings, plan) = watch::channel(None);
        let (notify, queue) = mpsc::channel(1);
        let calls = Cell::new(0);
        let mut job = pin!(run(plan, queue, async || calls.set(calls.get() + 1)));
        let mut count = || {
            assert!(job.as_mut().now_or_never().is_none());
            calls.get()
        };
        assert_eq!(count(), 0);
        time::advance(minutes(20)).await;
        assert_eq!(count(), 0);
        notify.try_send(()).unwrap();
        assert_eq!(count(), 1);
        settings.send(Some(minutes(1))).unwrap();
        assert_eq!(count(), 1);
        time::advance(minutes(1)).await;
        assert_eq!(count(), 2);
        settings.send(None).unwrap();
        time::advance(minutes(1440)).await;
        assert_eq!(count(), 2);
        settings.send(Some(minutes(1440))).unwrap();
        assert_eq!(count(), 3);
        notify.try_send(()).unwrap();
        drop(notify);
        assert!(job.as_mut().now_or_never().is_some());
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn changes_recalculate_from_completion_and_coalesce_a_notification_at_the_deadline() {
        let (settings, plan) = watch::channel(Some(minutes(2)));
        let (notify, queue) = mpsc::channel(1);
        let calls = Cell::new(0);
        let mut job = pin!(run(plan, queue, async || {
            calls.set(calls.get() + 1);
            time::sleep(minutes(3)).await;
        }));
        let mut count = || {
            assert!(job.as_mut().now_or_never().is_none());
            calls.get()
        };
        assert_eq!(count(), 1);
        time::advance(minutes(3)).await;
        assert_eq!(count(), 1);
        time::advance(minutes(1)).await;
        settings.send(Some(minutes(8))).unwrap();
        assert_eq!(count(), 1);
        time::advance(minutes(2)).await;
        assert_eq!(count(), 1);
        settings.send(Some(minutes(2))).unwrap();
        assert_eq!(count(), 2);
        time::advance(minutes(3)).await;
        assert_eq!(count(), 2);
        time::advance(minutes(2)).await;
        notify.try_send(()).unwrap();
        assert_eq!(count(), 3);
        time::advance(minutes(3)).await;
        assert_eq!(count(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_while_turning_off_the_timer_gets_one_serial_follow_up() {
        let (settings, plan) = watch::channel(None);
        let (notify, queue) = mpsc::channel(1);
        let calls = Cell::new(0);
        let mut job = pin!(run(plan, queue, async || {
            calls.set(calls.get() + 1);
            time::sleep(minutes(5)).await;
        }));
        // A request arrives before the first database read finishes.
        notify.try_send(()).unwrap();
        assert!(job.as_mut().now_or_never().is_none());
        settings.send(Some(minutes(1))).unwrap();
        time::advance(minutes(5)).await;
        assert!(job.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 1);

        time::advance(minutes(1)).await;
        assert!(job.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 2);
        settings.send(None).unwrap();
        notify.try_send(()).unwrap();
        assert!(matches!(
            notify.try_send(()),
            Err(mpsc::error::TrySendError::Full(()))
        ));
        assert!(job.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 2);
        time::advance(minutes(5)).await;
        assert!(job.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 3);
        time::advance(minutes(5)).await;
        assert!(job.as_mut().now_or_never().is_none());
        time::advance(minutes(60)).await;
        assert!(job.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_paced_reader_keeps_the_last_valid_setting_even_when_disabled() {
        let (updates, receiver) = watch::channel(None);
        let other = receiver.clone();
        let reads = Cell::new(0);
        let mut observer = pin!(observe(updates, async || {
            reads.set(reads.get() + 1);
            match reads.get() {
                2 => Ok(Some(1440)),
                3 => Ok(Some(0)),
                4 => Ok(Some(1441)),
                6 => Ok(None),
                8 => Ok(Some(1)),
                _ => Err(sqlx::Error::PoolClosed),
            }
        }));
        for (i, expected) in [
            Some(15),
            Some(1440),
            Some(1440),
            Some(1440),
            Some(1440),
            None,
            None,
            Some(1),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(observer.as_mut().now_or_never().is_none());
            assert_eq!(reads.get(), i + 1);
            assert_eq!(*receiver.borrow(), expected.map(minutes));
            assert_eq!(*other.borrow(), expected.map(minutes));
            time::advance(Duration::from_secs(15)).await;
        }
        drop((receiver, other));
        assert!(observer.as_mut().now_or_never().is_some());
        assert_eq!(reads.get(), 8);
    }
}
