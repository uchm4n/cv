use laravel::db::seeder;

mod admin;
mod cv;

pub use admin::admin;
pub use cv::cv;

/// Seed the application's database.
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    let profiles = cv::load().await?;
    admin().await?;
    cv::insert_missing(profiles).await
}
