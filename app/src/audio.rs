use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

pub type Stop = Arc<AtomicBool>;
pub const MAX_GAIN_DB: f32 = 6.;

pub struct Feedback {
    level: AtomicU32,
    limited: AtomicBool,
    pub overloaded: AtomicBool,
    gain: AtomicU32,
    epoch: Instant,
    activity: [AtomicU64; 6],
    error: Mutex<Option<String>>,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            level: AtomicU32::new(0),
            limited: AtomicBool::new(false),
            overloaded: AtomicBool::new(false),
            gain: AtomicU32::new(1f32.to_bits()),
            epoch: Instant::now(),
            activity: Default::default(),
            error: Mutex::default(),
        }
    }
}

impl Feedback {
    pub fn set_gain(&self, db: f32) {
        let linear = if db.is_finite() {
            10f32.powf(db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB) / 20.)
        } else {
            1.
        };
        self.gain.store(linear.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    pub fn mark_limited(&self) {
        self.limited.store(true, Ordering::Relaxed);
    }

    pub fn take_limited(&self) -> bool {
        self.limited.swap(false, Ordering::Relaxed)
    }

    pub fn record_level(&self, peak: f32) {
        // Positive finite floats have the same order as their bit patterns.
        // Keep the loudest block from any output until the next UI poll.
        if peak.is_finite() && peak > 0. {
            self.level
                .fetch_max(peak.min(1.).to_bits(), Ordering::Relaxed);
        }
    }

    // Store an expiry time so a delayed UI poll cannot revive stale activity.
    pub fn mark_active(&self, index: usize) {
        self.activity[index].store(
            self.epoch.elapsed().as_millis() as u64 + 250,
            Ordering::Relaxed,
        );
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn clear_activity(&self, index: usize) {
        self.activity[index].store(0, Ordering::Relaxed);
    }

    pub fn active(&self, index: usize) -> bool {
        let until = self.activity[index].load(Ordering::Relaxed);
        (self.epoch.elapsed().as_millis() as u64) < until
    }

    pub fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }
    pub fn report_error(&self, message: String) {
        if let Ok(mut slot) = self.error.lock() {
            slot.get_or_insert(message);
        }
    }
    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok()?.take()
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub label: String,
    pub input: bool,
    pub virtual_node: bool,
    pub monitor: bool,
}

pub enum MonitorTarget {
    Off,
    SystemDefault,
    Device(String),
}

pub enum Kind {
    Mic,
    Sink(MonitorTarget),
}

pub struct VirtualDevice {
    pub slot: usize,
    pub name: String,
    pub kind: Kind,
}

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0f32, |p, x| p.max(x.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::tr;
    use std::time::Duration;
    #[test]
    fn feedback_is_consumed_once() {
        let feedback = Feedback::default();
        feedback.report_error(tr("mic_fallback").into());
        feedback.record_level(0.25);
        feedback.record_level(0.1);
        feedback.record_level(-0.);
        feedback.record_level(-0.5);
        feedback.record_level(f32::NAN);
        feedback.record_level(f32::INFINITY);
        feedback.mark_limited();
        assert_eq!(feedback.take_error().as_deref(), Some(tr("mic_fallback")));
        assert_eq!(feedback.take_error(), None);
        assert_eq!(feedback.take_level(), 0.25);
        assert_eq!(feedback.take_level(), 0.);
        assert!(feedback.take_limited());
        assert!(!feedback.take_limited());
        feedback.record_level(1.1);
        assert_eq!(feedback.take_level(), 1.);
    }
    #[test]
    fn activity_expires_without_ui_polling() {
        let mut feedback = Feedback::default();
        assert!(!feedback.active(2));
        feedback.mark_active(2);
        assert!(feedback.active(2));
        assert!(!feedback.active(1));
        feedback.epoch -= Duration::from_millis(251);
        assert!(!feedback.active(2));
        feedback.mark_active(2);
        feedback.clear_activity(2);
        assert!(!feedback.active(2));
    }
    #[test]
    fn live_gain_is_bounded_and_converts_db_to_linear_amplitude() {
        let feedback = Feedback::default();
        assert_eq!(feedback.gain(), 1.);
        for db in [6., 12.] {
            feedback.set_gain(db);
            assert!((feedback.gain() - 1.9952623).abs() < 1e-6);
            feedback.set_gain(-db);
            assert!((feedback.gain() - 0.5011872).abs() < 1e-6);
        }
        for db in [0., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            feedback.set_gain(db);
            assert_eq!(feedback.gain(), 1.);
        }
    }
}
