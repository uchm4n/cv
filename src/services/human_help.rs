use crate::services::job_scan::fetch::FetchError;

pub const MANUAL_SIGN_IN_MESSAGE: &str = "authentication required; open the site manually, sign in, then retry";

/// Neutral user-facing guidance for an authentication wall detected by a
/// browser fetch. Server UI adds the remote-browser destination and explains
/// that manual sign-in and submission are the owner's actions.
pub fn manual_sign_in_message() -> String {
    MANUAL_SIGN_IN_MESSAGE.to_string()
}

pub fn is_manual_sign_in_message(message: &str) -> bool {
    message.trim().eq_ignore_ascii_case(MANUAL_SIGN_IN_MESSAGE)
}

/// Formats fetch errors for stored evidence. Only a rendered-too-little page
/// is classified as a sign-in wall; HTTP-only status and request errors keep
/// their original meaning.
pub fn fetch_error_message(error: &FetchError) -> String {
    match error {
        FetchError::RenderedTooLittle(text) => {
            crate::services::job_scan::browser::auth_wall_reason(text).unwrap_or_else(|| error.to_string())
        }
        _ => error.to_string(),
    }
}
