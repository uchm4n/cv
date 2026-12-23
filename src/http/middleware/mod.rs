mod handle_inertia_requests;
#[cfg(feature = "standalone")]
mod local_origin;
#[cfg(feature = "standalone")]
mod server_access;
#[cfg(feature = "standalone")]
pub mod server_password;

use laravel::http::{Next, middleware};
use laravel::prelude::*;

pub use handle_inertia_requests::HandleInertiaRequests;
#[cfg(feature = "standalone")]
pub use local_origin::{local_admission, local_origin as ensure_local_origin, local_owner};
#[cfg(feature = "standalone")]
pub use server_access::{ServerIngress, harden_error_response, server_admission, server_response};
#[cfg(feature = "standalone")]
pub use server_password::{confirm_owner_password, valid_password};

#[middleware]
pub async fn example_middleware(request: Request, next: Next) -> Response {
    next.run(request).await
}
