//! Thread-local state that holds only while a closure runs.
use std::cell::RefCell;
use std::thread::LocalKey;

/// Runs `work` with `slot` holding `value`, then puts back what it held
/// before, also when `work` panics. Producers run synchronously on one
/// thread, so per-run state needs no locking and tests stay isolated.
pub(crate) fn with_value<S: 'static, T>(
    slot: &'static LocalKey<RefCell<Option<S>>>,
    value: S,
    work: impl FnOnce() -> T,
) -> T {
    struct Restore<S: 'static> {
        slot: &'static LocalKey<RefCell<Option<S>>>,
        previous: Option<S>,
    }
    impl<S: 'static> Drop for Restore<S> {
        fn drop(&mut self) {
            let previous = self.previous.take();
            self.slot.with(|held| held.replace(previous));
        }
    }
    let previous = slot.with(|held| held.replace(Some(value)));
    let _restore = Restore { slot, previous };
    work()
}
