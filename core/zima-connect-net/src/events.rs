//! Reading events without losing the subscription.

use tokio::sync::broadcast::{error::RecvError, Receiver};

/// How many events wait for a slow reader before the oldest are dropped.
pub(crate) const QUEUE: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next<T> {
    Event(T),
    /// The reader was too slow and this many events are gone. More will come: load the current
    /// state again and carry on.
    Missed(u64),
}

/// The next event; `None` only when the sender is gone for good.
///
/// `while let Ok(ev) = rx.recv().await` looks right but ends at the first missed event.
pub async fn next_event<T: Clone>(rx: &mut Receiver<T>) -> Option<Next<T>> {
    match rx.recv().await {
        Ok(ev) => Some(Next::Event(ev)),
        Err(RecvError::Lagged(n)) => Some(Next::Missed(n)),
        Err(RecvError::Closed) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast;

    #[tokio::test]
    async fn a_thousand_events_at_once_do_not_end_the_subscription() {
        let (tx, mut rx) = broadcast::channel(64);
        for i in 0..1000 {
            tx.send(i).unwrap();
        }
        assert_eq!(next_event(&mut rx).await, Some(Next::Missed(936)));
        for i in 936..1000 {
            assert_eq!(next_event(&mut rx).await, Some(Next::Event(i)));
        }
        tx.send(1000).unwrap();
        assert_eq!(next_event(&mut rx).await, Some(Next::Event(1000)));
        drop(tx);
        assert_eq!(next_event(&mut rx).await, None);
    }

    /// The real queue takes such a burst without losing anything.
    #[tokio::test]
    async fn a_thousand_events_fit_the_real_queue() {
        let (tx, mut rx) = broadcast::channel(QUEUE);
        for i in 0..1000 {
            tx.send(i).unwrap();
        }
        for i in 0..1000 {
            assert_eq!(next_event(&mut rx).await, Some(Next::Event(i)));
        }
    }
}
