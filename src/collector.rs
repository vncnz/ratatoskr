use std::sync::{mpsc::Sender, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::update::ResourceUpdate;
use crate::SystemStats;

pub fn spawn_polling<T, F, C>(
    stats: Arc<Mutex<SystemStats>>,
    updates: Sender<ResourceUpdate>,
    interval: Duration,
    mut collect: F,
    mut should_send: C,
) where
    T: Send + Clone + 'static,
    F: FnMut() -> Option<T> + Send + 'static,
    C: FnMut(Option<&T>, &T) -> bool + Send + 'static,
    ResourceUpdate: From<T>,
{
    thread::spawn(move || {
        let mut previous: Option<T> = None;
        loop {
            if let Some(value) = collect() {
                if should_send(previous.as_ref(), &value) {
                    publish(&stats, &updates, ResourceUpdate::from(value.clone()));
                }
                previous = Some(value);
            }
            thread::sleep(interval);
        }
    });
}

pub fn spawn_standby_aware_polling<T, F, C>(
    stats: Arc<Mutex<SystemStats>>,
    updates: Sender<ResourceUpdate>,
    interval: Duration,
    mut collect: F,
    mut should_send: C,
) where
    T: Send + Clone + 'static,
    F: FnMut() -> Option<T> + Send + 'static,
    C: FnMut(Option<&T>, &T) -> bool + Send + 'static,
    ResourceUpdate: From<T>,
{
    thread::spawn(move || {
        let sleep_slice = interval.min(Duration::from_secs(1));
        let mut last_run = Instant::now() - interval;
        let mut previous: Option<T> = None;

        loop {
            if Instant::now().duration_since(last_run) >= interval {
                last_run = Instant::now();
                if let Some(value) = collect() {
                    if should_send(previous.as_ref(), &value) {
                        publish(&stats, &updates, ResourceUpdate::from(value.clone()));
                    }
                    previous = Some(value);
                }
            }
            thread::sleep(sleep_slice);
        }
    });
}

fn publish(stats: &Arc<Mutex<SystemStats>>, updates: &Sender<ResourceUpdate>, update: ResourceUpdate) {
    if updates.send(update.clone()).is_ok() {
        if let Ok(mut state) = stats.lock() {
            update.apply(&mut state);
        }
    }
}
