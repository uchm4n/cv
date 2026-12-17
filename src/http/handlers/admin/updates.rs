use laravel::prelude::*;

use crate::config::services::RuntimePaths;
use crate::http::handlers::admin::settings::{self, UpdateView};
use crate::models::User;

pub async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<UpdateView>> {
    let _workspace = settings::owner_workspace(&user).await?;
    let config = settings::config_dir()?;
    let settings = settings::load_settings(&config)?;
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    Ok(Json(settings::update_view(&settings, &config, &runtime)))
}
