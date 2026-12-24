//! Being visible to strangers nearby (LocalSend, Quick Share): only when the user asks for it,
//! and only for a while.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Visibility(Mutex<Option<Instant>>);

impl Visibility {
    /// Zero hides at once.
    pub fn show_for(&self, time: Duration) {
        *self.0.lock().unwrap() = Some(Instant::now() + time);
    }

    /// The time left, `None` when hidden.
    pub fn left(&self) -> Option<Duration> {
        let until = (*self.0.lock().unwrap())?;
        let left = until.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    pub fn is_on(&self) -> bool {
        self.left().is_some()
    }
}
