use std::time::Duration;

use laravel::config::session::Session;
use laravel::config::{self, Env};

pub(crate) const DEFAULT_SESSION_LIFETIME_MINUTES: u64 = 1440;

#[config::section]
fn session(env: &Env) -> Session {
    let mut session = Session::from_env(env);
    if env.get::<String>("SESSION_LIFETIME").is_none() {
        session.lifetime = Duration::from_secs(DEFAULT_SESSION_LIFETIME_MINUTES * 60).into();
    }
    session
}

#[cfg(any(feature = "standalone", test))]
pub(crate) fn parse_session_lifetime_minutes(value: Option<&str>) -> Result<u64, String> {
    let raw = value.map(str::trim).filter(|value| !value.is_empty());
    let Some(raw) = raw else {
        return Ok(DEFAULT_SESSION_LIFETIME_MINUTES);
    };
    let minutes: u64 = raw
        .parse()
        .map_err(|_| "SESSION_LIFETIME must be a whole number of minutes".to_owned())?;
    minutes
        .checked_mul(60)
        .ok_or_else(|| "SESSION_LIFETIME is too many minutes".to_owned())?;
    Ok(minutes)
}

#[cfg(feature = "standalone")]
pub(crate) fn session_lifetime_minutes_from_process() -> Result<u64, String> {
    let raw = std::env::var("SESSION_LIFETIME").ok();
    parse_session_lifetime_minutes(raw.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::config::Env;
    use laravel::time::ToSpan;

    #[test]
    fn defaults_to_24_hours_and_honors_env() {
        let env = Env::default();
        assert_eq!(session(&env).lifetime, 1440.minutes());

        let env = Env::from_iter([("SESSION_LIFETIME", "45")]);
        assert_eq!(session(&env).lifetime, 45.minutes());
    }

    #[test]
    fn invalid_value_still_fails_env_validation() {
        let env = Env::from_iter([("SESSION_LIFETIME", "2h")]);
        let _ = session(&env);
        assert!(env.validate().is_err());
    }

    #[test]
    fn process_parser_uses_default_and_rejects_invalid_values() {
        assert_eq!(parse_session_lifetime_minutes(None), Ok(1440));
        assert_eq!(parse_session_lifetime_minutes(Some("")), Ok(1440));
        assert_eq!(parse_session_lifetime_minutes(Some("45")), Ok(45));
        assert!(parse_session_lifetime_minutes(Some("2h")).is_err());
        assert!(parse_session_lifetime_minutes(Some(&u64::MAX.to_string())).is_err());
    }
}
