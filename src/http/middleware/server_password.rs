use laravel::hash::{self, Password};
use laravel::rate_limit::{self, Limit};
use laravel::session::Session;
use laravel::validation::InvalidInput;

use crate::models::{LocalSession, SESSION_EPOCH_KEY, User};

const MIN_DESKTOP_PASSWORD_BYTES: usize = 6;
const MAX_PASSWORD_BYTES: usize = 72;
const CONFIRMATION_LIMIT: u32 = 5;

/// Password validation for the current runtime: the 15-character server
/// policy in server mode, and the existing 6–72 byte desktop policy
/// elsewhere.
pub fn valid_password(value: &str) -> bool {
    if crate::config::services::server_mode() {
        crate::standalone::server::valid_password(value)
    } else {
        (MIN_DESKTOP_PASSWORD_BYTES..=MAX_PASSWORD_BYTES).contains(&value.len())
    }
}

/// Reconfirm the authenticated server owner's current password. The
/// per-owner quota is consumed before bcrypt runs, so concurrent wrong
/// guesses cannot all reach the expensive hash check. Wrong passwords get
/// ordinary validation feedback; an exhausted quota is the framework 429.
pub async fn confirm_owner_password(user: &User, password: &Password) -> laravel::Result<()> {
    let key = format!("local-confirm:{}", user.id);
    let limit = Limit::per_minute(CONFIRMATION_LIMIT);
    rate_limit::attempt(&key, limit).await??;

    if password.as_str().len() > MAX_PASSWORD_BYTES || !hash::check(password.as_str(), &user.password).await {
        let mut errors = InvalidInput::new();
        errors.add("current_password", "The password is incorrect.");
        return Err(errors.into());
    }

    rate_limit::clear(&key).await?;
    Ok(())
}

/// Stamp the authenticated owner session with the current workspace epoch
/// and a fresh opaque realtime audience. The session middleware persists the
/// payload when the response finishes.
pub fn stamp_owner_session(session: &Session, epoch: i64) -> String {
    session.put(SESSION_EPOCH_KEY, epoch);
    LocalSession::bind_audience(session)
}
