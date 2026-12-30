//! The coordinator's decision modules, one per lifecycle concern.

pub mod cancel;
pub mod dispatch;
pub mod enqueue;
pub mod handoff;
pub mod retry;
pub mod settle;
pub mod work;
