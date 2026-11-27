use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use crate::config;

pub(crate) struct Breaker {
    config: config::Breaker,
    start: Instant,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    buckets: VecDeque<Bucket>,
    open_until: Option<Instant>,
    probing: bool,
    in_flight: usize,
    generation: u64,
}

struct Bucket {
    number: u128,
    total: u64,
    failed: u64,
}

pub(crate) enum Unavailable {
    Open(SystemTime),
    AtCapacity,
}

pub(crate) struct Permit<'a> {
    breaker: &'a Breaker,
    probe: bool,
    generation: u64,
    success: Option<bool>,
}

impl Breaker {
    pub fn new(config: Option<config::Breaker>) -> Option<Self> {
        let config = config.filter(|config| config.enabled)?;
        Some(Self {
            config,
            start: Instant::now(),
            state: Mutex::default(),
        })
    }

    pub fn is_open(&self) -> bool {
        self.state
            .lock()
            .expect("breaker state")
            .open_until
            .is_some_and(|until| until > Instant::now())
    }

    pub fn enter(&self) -> Result<Permit<'_>, Unavailable> {
        let mut state = self.state.lock().expect("breaker state");
        let now = Instant::now();
        if state.in_flight >= self.config.capacity {
            return Err(Unavailable::AtCapacity);
        }
        if let Some(until) = state.open_until {
            if until > now || state.probing {
                return Err(Unavailable::Open(
                    SystemTime::now() + until.saturating_duration_since(now),
                ));
            }
            state.probing = true;
        }
        state.in_flight += 1;
        Ok(Permit {
            breaker: self,
            probe: state.probing,
            generation: state.generation,
            success: None,
        })
    }
}

impl Permit<'_> {
    pub fn complete(mut self, success: bool) {
        self.success = Some(success);
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let breaker = self.breaker;
        let config = &breaker.config;
        let mut state = breaker.state.lock().expect("breaker state");
        state.in_flight -= 1;
        if self.generation != state.generation {
            return;
        }
        if self.probe {
            state.probing = false;
        }
        let Some(success) = self.success else { return };
        if self.probe && success {
            state.open_until = None;
            state.buckets.clear();
            state.generation += 1;
            return;
        }

        let count = config.rolling_count_buckets.max(1) as u128;
        let width = (u128::from(config.rolling_count_timeout) / count).max(1);
        let elapsed = breaker.start.elapsed().as_millis();
        let number = elapsed / width;
        while state
            .buckets
            .front()
            .is_some_and(|bucket| bucket.number + count <= number)
        {
            state.buckets.pop_front();
        }
        if state
            .buckets
            .back()
            .is_none_or(|bucket| bucket.number != number)
        {
            state.buckets.push_back(Bucket {
                number,
                total: 0,
                failed: 0,
            });
        }
        if let Some(bucket) = state.buckets.back_mut() {
            bucket.total += 1;
            bucket.failed += u64::from(!success);
        }
        if success || (config.allow_warm_up && elapsed < u128::from(config.rolling_count_timeout)) {
            return;
        }
        let (total, failed) = state
            .buckets
            .iter()
            .fold((0, 0), |(total, failed), bucket| {
                (total + bucket.total, failed + bucket.failed)
            });
        if self.probe
            || (total >= config.volume_threshold
                && failed as f64 * 100.0 / total as f64 > config.error_threshold_percentage)
        {
            state.open_until = Some(Instant::now() + Duration::from_millis(config.reset_timeout));
            state.generation += 1;
        }
    }
}
