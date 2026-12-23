use laravel::Enum;
use laravel::broadcast;
use laravel::db;
use laravel::hash::Password;
use laravel::model::{model, update};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::models::User;
use crate::services::realtime;

/// Session key carrying the workspace epoch a session was authenticated
/// under. Every authenticated local request compares it to the current
/// `session_epoch`; lock and password transitions bump that epoch, so
/// stale tabs are rejected even when their session cookie still parses.
pub const SESSION_EPOCH_KEY: &str = "local_session_epoch";

/// The session keys shared by the database lock check and realtime
/// audience query, read from one persisted JSON interpretation.
#[cfg(feature = "standalone")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionPayload {
    pub(crate) epoch: i64,
    pub(crate) audience: Option<String>,
}

#[cfg(feature = "standalone")]
pub(crate) fn parse_session_payload(payload: &str) -> Option<SessionPayload> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let object = value.as_object()?;
    let epoch = object.get(SESSION_EPOCH_KEY)?.as_i64()?;
    let audience = object
        .get(super::local_session::LOCAL_AUDIENCE_KEY)
        .and_then(serde_json::Value::as_str)
        .filter(|value| super::local_session::valid_audience(value))
        .map(str::to_owned);
    Some(SessionPayload { epoch, audience })
}

#[model]
pub struct LocalWorkspace {
    pub id: u64,
    pub user_id: u64,
    #[default]
    pub password_enabled: bool,
    #[default]
    pub session_epoch: i64,
    #[default]
    pub onboarding_step: OnboardingStep,
    /// Real applicant contact for Apply prompts, distinct from the
    /// login identity. Null until the owner supplies it in Settings;
    /// never substituted with the internal login address.
    pub contact_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_phone: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The standalone setup checkpoint. This enum is the only wizard state
/// persisted on the workspace row (snake case in the column): never an
/// upload, extracted text, a credential draft, or a token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    #[default]
    Welcome,
    Profile,
    Ai,
    Browser,
    Preferences,
    Complete,
}

impl OnboardingStep {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Welcome => "welcome",
            Self::Profile => "profile",
            Self::Ai => "ai",
            Self::Browser => "browser",
            Self::Preferences => "preferences",
            Self::Complete => "complete",
        }
    }

    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    /// Where a standalone launch, password login, or root visit
    /// lands: a completed workspace, or one that already has an
    /// active CV at any checkpoint, goes straight to the dashboard;
    /// otherwise (incomplete and no active CV) the wizard resumes at
    /// its checkpoint.
    pub const fn landing(self, has_active_cv: bool) -> &'static str {
        if self.is_complete() || has_active_cv {
            "/admin"
        } else {
            "/admin/onboarding"
        }
    }
}

impl LocalWorkspace {
    /// The persisted singleton row, when the workspace has been created.
    pub async fn current() -> laravel::Result<Option<Self>> {
        Self::find(1).await
    }

    /// The persisted singleton row; an error when it does not exist yet.
    pub async fn owner() -> laravel::Result<Self> {
        Self::current()
            .await?
            .ok_or_else(|| laravel::Error::msg("Local workspace is missing"))
    }

    /// Compare-and-set the onboarding checkpoint: the row only moves
    /// when it still sits at `expected`, so a double-click or a stale
    /// back-navigation cannot advance twice. Returns whether the
    /// checkpoint moved. Joining an ambient transaction (the wizard
    /// profile save) makes the compare and the insert atomic together.
    pub async fn advance(owner_id: u64, expected: OnboardingStep, next: OnboardingStep) -> laravel::Result<bool> {
        let expected = expected.as_str();
        let next = next.as_str();
        let now = laravel::now();
        let updated = db::query!(
            "UPDATE local_workspaces SET onboarding_step = {next}, updated_at = {now} WHERE user_id = {owner_id} AND onboarding_step = {expected}"
        )
        .update()
        .await?;
        Ok(updated == 1)
    }

    /// Lock the workspace for every tab: bump the session epoch and
    /// revoke the owner's sessions and outstanding launch tickets in one
    /// transaction, then broadcast a non-sensitive lock instruction on
    /// the owner's private channels so live tabs disconnect and clear.
    /// Used by sign-out and password transitions.
    pub async fn lock_owner() -> laravel::Result<()> {
        let workspace = Self::owner().await?;
        workspace.rotate_epoch(None, None).await?;
        Self::purge_tickets();

        for channel in [
            realtime::scan_runs_channel(workspace.user_id),
            realtime::apply_runs_channel(workspace.user_id),
            realtime::assistant_channel(workspace.user_id),
        ] {
            if let Err(error) = broadcast::private(channel)
                .send_now("LocalLock", json!({ "locked": true }))
                .await
            {
                tracing::warn!(%error, "local lock broadcast failed");
            }
        }

        Ok(())
    }

    /// Password transition bookkeeping: optionally flip
    /// `password_enabled`, atomically bump the epoch, and delete the
    /// owner's session rows (keeping the current session when named).
    /// Returns the new epoch for the caller to stamp into its session.
    pub(crate) async fn rotate_epoch(
        &self,
        password_enabled: Option<bool>,
        except_session: Option<&str>,
    ) -> laravel::Result<i64> {
        let user_id = self.user_id;
        db::transaction(async move |_| {
            Self::rotate_epoch_in_transaction(user_id, password_enabled, except_session).await
        })
        .await
    }

    async fn rotate_epoch_in_transaction(
        user_id: u64,
        password_enabled: Option<bool>,
        except_session: Option<&str>,
    ) -> laravel::Result<i64> {
        let now = laravel::now();
        if let Some(enabled) = password_enabled {
            db::query!(
                "UPDATE local_workspaces SET password_enabled = {enabled}, session_epoch = session_epoch + 1, updated_at = {now} WHERE id = 1"
            )
            .update()
            .await?;
        } else {
            db::query!(
                "UPDATE local_workspaces SET session_epoch = session_epoch + 1, updated_at = {now} WHERE id = 1"
            )
            .update()
            .await?;
        }
        match except_session {
            Some(current) => {
                db::query!("DELETE FROM sessions WHERE user_id = {user_id} AND id != {current}")
                    .delete()
                    .await?;
            }
            None => {
                db::query!("DELETE FROM sessions WHERE user_id = {user_id}")
                    .delete()
                    .await?;
            }
        }
        let epoch: Option<i64> = db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
        Ok(epoch.unwrap_or_default())
    }

    /// Offline server enrollment/reset: replace the singleton admin's
    /// password, clear remember state, enable protection, bump the epoch
    /// and delete every owner session in one transaction. The password is
    /// hashed before the transaction so a slow bcrypt never holds locks.
    pub async fn set_server_password(password: &Password) -> laravel::Result<()> {
        let workspace = Self::owner().await?;
        let user_id = workspace.user_id;
        let hash = laravel::hash::make(password).await?;
        db::transaction(async move |_| {
            let workspaces: Option<i64> = db::query!("SELECT COUNT(*) FROM local_workspaces").scalar().await?;
            if workspaces != Some(1) {
                return Err(laravel::Error::msg("Local workspace is invalid"));
            }
            let mut owner = User::find_or_fail(user_id).await?;
            if !owner.is_admin() {
                return Err(laravel::Error::msg("Local workspace owner is invalid"));
            }
            update!(owner {
                password: hash,
                remember_token: None,
            })
            .await?;
            Self::rotate_epoch_in_transaction(user_id, Some(true), None).await?;
            Ok(())
        })
        .await?;
        Self::purge_tickets();
        Ok(())
    }

    /// Whether a session stamped with `stamp` still belongs to the
    /// current epoch. A missing stamp (test doubles, sessions minted
    /// before stamping existed) is allowed and stamped by the caller.
    pub async fn epoch_allows(stamp: Option<i64>) -> bool {
        match Self::current().await {
            Ok(Some(workspace)) => stamp.is_none_or(|stamp| stamp == workspace.session_epoch),
            _ => true,
        }
    }

    pub(crate) fn purge_tickets() {
        #[cfg(feature = "standalone")]
        if let (Some(config), Some(generation)) = (
            crate::config::services::local_config_dir(),
            crate::config::services::local_generation(),
        ) && let Err(error) = crate::standalone::handoff::revoke_all_at(&config, &generation)
        {
            tracing::warn!(%error, "launch ticket purge failed");
        }
        #[cfg(not(feature = "standalone"))]
        let _ = ();
    }
}
