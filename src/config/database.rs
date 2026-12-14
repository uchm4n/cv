use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    #[cfg(feature = "standalone")]
    {
        // Standalone boots only through the supervisor's explicit SQLite
        // overrides (DB_CONNECTION=sqlite, DATABASE_URL=sqlite:...). With
        // no DATABASE_URL the named connection stays empty and fails closed
        // on first use — there is no PostgreSQL fallback.
        database.default = "sqlite".to_owned();
        database.connections.clear();
        let url = env.get::<String>("DATABASE_URL").unwrap_or_default();
        database.add_connection("sqlite", ConnectionConfig::new(url));
    }
    #[cfg(not(feature = "standalone"))]
    database
        .add_connection(
            "postgres",
            ConnectionConfig::new("postgres://postgres@127.0.0.1/laravel"),
        )
        .apply_env(env);

    database
}
