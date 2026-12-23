use laravel::hash::Password;

/// Enable password protection, or change the password when protection
/// is already on. `current_password` is required by the handler only
/// in the latter case (a disabled owner holds a random credential that
/// nobody knows), so it stays optional at the shape level.
#[laravel::input]
#[validate(authenticated)]
pub struct SetPassword {
    pub current_password: Option<Password>,
    #[validate(required, confirmed)]
    pub password: Password,
}

/// Standalone password-only sign-in: the single local owner is
/// identified by the workspace row, never by a submitted email.
#[laravel::input]
#[validate(anyone)]
pub struct LocalLogin {
    #[validate(
        required.message("These credentials do not match our records."),
        invalid = "These credentials do not match our records."
    )]
    pub password: Password,
}

/// Turn password protection off. The handler requires the current
/// password whenever protection is currently enabled.
#[laravel::input]
#[validate(authenticated)]
pub struct DisablePassword {
    pub current_password: Option<Password>,
}
