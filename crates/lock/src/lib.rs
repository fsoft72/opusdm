//! OpusDM screen locker library: PAM through `dlopen`, the wrong-password
//! back-off and the locker <-> hub messages.

pub mod backoff;
pub mod pam;
pub mod proto;

pub use backoff::Backoff;
pub use pam::{Pam, PAM_SERVICE};

/// Log tag of the locker.
pub const LOG_TAG: &str = "opusdm-lock";

/// The answer of one password check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthResult {
    /// The password is right and the account may log in.
    Ok,
    /// The password is wrong.
    Wrong,
    /// The check itself failed (PAM missing, misconfigured, account locked...).
    Error(String),
}

/// Something that checks a user's password. `Send` so the check can run in a
/// worker thread and never freezes the UI.
pub trait Authenticator: Send {
    /// Check `password` for `user`. Blocking.
    fn check(&mut self, user: &str, password: &str) -> AuthResult;
}
