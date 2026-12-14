use laravel::console::command;
use laravel::db;
use laravel::model::create;

use crate::models::{User, UserRole};

#[command("standalone:recover")]
pub async fn standalone_recover() -> laravel::Result<u8> {
    let owner_id: u64 = db::query!("SELECT user_id FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .ok_or_else(|| laravel::Error::msg("Local owner missing"))?;
    crate::support::apply_runs::recover_interrupted(owner_id).await?;
    Ok(0)
}

/// Create the local owner and the `local_workspaces` singleton once, in one
/// transaction. Idempotent: a relaunch leaves the existing owner untouched.
#[command("standalone:init")]
pub async fn standalone_init() -> laravel::Result<u8> {
    db::transaction(async |_| {
        let existing: Option<u64> = db::query!("SELECT user_id FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
        if existing.is_some() {
            return Ok(());
        }

        // Reuse the placeholder owner when one already exists (an upgrade
        // from a database that predates the workspace table); otherwise
        // create it with a random throwaway password whose hash is never
        // usable as a login secret and never printed or sent anywhere.
        let placeholder_email = "owner@local.invalid";
        let owner_id: u64 = match db::query!("SELECT id FROM users WHERE email = {placeholder_email}")
            .scalar()
            .await?
        {
            Some(id) => id,
            None => {
                let mut random = [0u8; 32];
                getrandom::fill(&mut random).map_err(|_| {
                    laravel::Error::new(500, std::io::Error::other("random generation failed"))
                })?;
                let password = random.iter().map(|byte| format!("{byte:02x}")).collect::<String>();

                create!(User {
                    name: "Local Owner",
                    email: placeholder_email,
                    email_verified_at: Some(laravel::now()),
                    role: UserRole::Admin,
                    password: &password,
                })
                .await?
                .id
            }
        };
        let password_enabled = false;
        let now = laravel::now();
        db::query!(
            "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {owner_id}, {password_enabled}, 0, 'welcome', {now}, {now})"
        )
        .insert()
        .await?;

        Ok(())
    })
    .await?;

    Ok(0)
}
