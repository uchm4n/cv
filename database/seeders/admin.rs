use laravel::db::seeder;
use laravel::model::create;

use crate::models::{User, UserRole};

#[seeder(without_events)]
pub async fn admin() -> laravel::Result<()> {
    let name = std::env::var("ADMIN_NAME").unwrap_or_default().trim().to_owned();
    let name = if name.is_empty() { "Admin".into() } else { name };
    let email = std::env::var("ADMIN_EMAIL").unwrap_or_default().trim().to_lowercase();
    let password = std::env::var("ADMIN_PASSWORD").unwrap_or_default().trim().to_owned();

    if email.is_empty() {
        return Err(missing("ADMIN_EMAIL"));
    }

    if password.is_empty() {
        return Err(missing("ADMIN_PASSWORD"));
    }

    User::first_or_create(
        User::email.eq(&email),
        create!(User {
            name: name.as_str(),
            email: email.as_str(),
            password: password.as_str(),
            role: UserRole::Admin,
            email_verified_at: laravel::now(),
        }),
    )
    .await?;

    Ok(())
}

fn missing(variable: &str) -> laravel::Error {
    laravel::Error::new(
        500,
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{variable} must be set to seed the admin user"),
        ),
    )
}
