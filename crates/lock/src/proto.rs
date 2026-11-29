//! Locker <-> hub messages. The types live in `opusdm_ipc::lock` (the single
//! source, shared with the hub); this module re-exports them for the locker.
//! On the hub socket the locker sends `ToHub::Locker(msg)` on one connection
//! per message and reads `ToLister::Locker(HubReply::Ack)`.

pub use opusdm_ipc::lock::{pid_file, HubReply, LockerMsg, PID_FILE_NAME};
