use std::collections::BTreeSet;

use laravel::db;
use laravel::http::Request;
use laravel::session::Session;
use laravel::time::Timestamp;

use crate::models::local_workspace::{LocalWorkspace, parse_session_payload};

pub const LOCAL_AUDIENCE_KEY: &str = "local_realtime_audience";

pub struct LocalSession;

impl LocalSession {
    /// Mint a 128-bit lowercase-hex realtime audience for one owner login.
    pub fn mint() -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("the operating system couldn't provide random bytes");
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The current request's opaque realtime audience, when its session has one.
    pub fn current(request: &Request) -> Option<String> {
        let session = request.session().ok()?;
        session
            .get::<String>(LOCAL_AUDIENCE_KEY)
            .filter(|value| valid_audience(value))
    }

    /// Distinct unexpired owner-session audiences stamped at the workspace's
    /// current epoch. Missing schema or owner state is an error the publisher
    /// treats as zero recipients.
    pub async fn active_audiences(user_id: u64) -> laravel::Result<Vec<String>> {
        Self::active_audiences_with_hook(user_id, || async { Ok(()) }).await
    }

    /// Read session rows before the workspace epoch: an epoch rotation that
    /// commits between the reads is observed by the later workspace read and
    /// rejects every pre-change payload, including the current session row
    /// whose old payload is not overwritten until the response finishes. A
    /// rotation that commits after both reads leaves this publication on the
    /// pre-revocation snapshot, which is already in flight.
    pub(crate) async fn active_audiences_with_hook<F, Fut>(
        user_id: u64,
        between_reads: F,
    ) -> laravel::Result<Vec<String>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = laravel::Result<()>>,
    {
        let lifetime_ns = i128::try_from(laravel::config().session.lifetime.as_nanos()).unwrap_or(i128::MAX);
        let cutoff = laravel::now().timestamp().as_nanosecond().saturating_sub(lifetime_ns);

        #[derive(db::FromRow)]
        struct SessionRow {
            payload: String,
            last_activity: Timestamp,
        }

        let rows: Vec<SessionRow> = db::query!("SELECT payload, last_activity FROM sessions WHERE user_id = {user_id}")
            .select_as::<SessionRow>()
            .await?;
        between_reads().await?;

        let workspace = LocalWorkspace::owner().await?;
        if workspace.user_id != user_id {
            return Ok(Vec::new());
        }

        let mut audiences = BTreeSet::new();
        for row in rows {
            if row.last_activity.as_nanosecond() < cutoff {
                continue;
            }
            let Some(payload) = parse_session_payload(&row.payload) else {
                continue;
            };
            if payload.epoch != workspace.session_epoch {
                continue;
            }
            if let Some(audience) = payload.audience {
                audiences.insert(audience);
            }
        }
        Ok(audiences.into_iter().collect())
    }

    /// Store a fresh audience on this request's session. The session
    /// middleware persists the payload when the response finishes.
    pub fn bind_audience(session: &Session) -> String {
        let audience = Self::mint();
        session.put(LOCAL_AUDIENCE_KEY, audience.clone());
        audience
    }
}

pub(crate) fn valid_audience(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
