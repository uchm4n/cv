use laravel::console::{Console, command};

use crate::actions::scan_sources::dispatch_enabled_sources;

/// Gather new postings from every enabled scan source.
#[command("sources:fetch")]
pub async fn fetch_sources(#[arg(long)] scheduled: bool, console: &mut Console) -> laravel::Result<u8> {
    let dispatched = dispatch_enabled_sources(scheduled).await?;
    console.line(format!("Dispatched {dispatched} source fetch job(s)."));

    Ok(0)
}
