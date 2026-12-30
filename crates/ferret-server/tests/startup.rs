use crate::common;

use std::process::Command;

use sqlx::{AssertSqlSafe, PgPool, migrate::MigrateError, postgres::PgPoolOptions};

#[sqlx::test(migrations = false)]
async fn a_started_server_is_healthy_and_has_its_extensions(pool: PgPool) {
    let server = common::start_server(pool.clone()).await;

    server.api.health().await.unwrap();
    let extensions: Vec<String> = sqlx::query_scalar(
        "select extname::text from pg_extension where extname in ('pg_search', 'vector') order by 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(extensions, ["pg_search", "vector"]);
}

#[sqlx::test(migrations = false)]
async fn startup_fails_after_an_applied_migration_was_edited(pool: PgPool) {
    ferret_server::migrate(&pool).await.unwrap();
    sqlx::query("update _sqlx_migrations set checksum = '\\x00'")
        .execute(&pool)
        .await
        .unwrap();

    let result = ferret_server::migrate(&pool).await;

    assert!(matches!(result, Err(MigrateError::VersionMismatch(_))));
}

#[sqlx::test(migrations = false)]
async fn startup_fails_after_a_migration_broke_off(pool: PgPool) {
    ferret_server::migrate(&pool).await.unwrap();
    sqlx::query("update _sqlx_migrations set success = false")
        .execute(&pool)
        .await
        .unwrap();

    let result = ferret_server::migrate(&pool).await;

    assert!(matches!(result, Err(MigrateError::Dirty(_))));
}

/// Lets the test's database offer a `pg_search` release after the installed one, like a database
/// with newer binaries. pg_search ships no install script of an older release to start from.
async fn offer_next_pg_search(pool: &PgPool) {
    let (database, installed): (String, String) = sqlx::query_as(
        "select current_database()::text, extversion from pg_extension where extname = 'pg_search'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let directory = format!("/tmp/{database}");
    let control = format!("{directory}/extension/pg_search.control");
    let script = format!("{directory}/extension/pg_search--{installed}--next.sql");
    for statement in [
        format!("copy (select 1) to program 'mkdir -p {directory}/extension'"),
        format!("copy (select $$default_version = 'next'$$) to '{control}'"),
        format!("copy (select 'create table updated();') to '{script}'"),
        format!("alter database \"{database}\" set extension_control_path = '{directory}:$system'"),
    ] {
        sqlx::query(AssertSqlSafe(statement))
            .execute(pool)
            .await
            .unwrap();
    }
}

/// A pool whose new connections see the database's changed settings, with `options` on top.
async fn reconnect(pool: &PgPool, options: &[(&str, &str)]) -> PgPool {
    let connection = (*pool.connect_options())
        .clone()
        .options(options.iter().copied());
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(connection)
        .await
        .unwrap()
}

async fn pg_search_version(pool: &PgPool) -> String {
    sqlx::query_scalar("select extversion from pg_extension where extname = 'pg_search'")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn replicas_starting_on_newer_pg_search_binaries_update_the_extension(pool: PgPool) {
    ferret_server::migrate(&pool).await.unwrap();
    offer_next_pg_search(&pool).await;
    let replicas = reconnect(&pool, &[]).await;

    let (first, second) = tokio::join!(
        ferret_server::migrate(&replicas),
        ferret_server::migrate(&replicas),
    );

    first.unwrap();
    second.unwrap();
    assert_eq!(pg_search_version(&pool).await, "next");
}

#[sqlx::test(migrations = false)]
async fn a_server_that_may_not_update_the_extension_starts_with_the_installed_one(pool: PgPool) {
    ferret_server::migrate(&pool).await.unwrap();
    let installed = pg_search_version(&pool).await;
    offer_next_pg_search(&pool).await;
    // Stands in for a database user that isn't the extension's owner: every cluster has this role.
    sqlx::raw_sql(
        "grant all on schema public to pg_monitor;
         grant all on all tables in schema public to pg_monitor;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let unprivileged = reconnect(&pool, &[("role", "pg_monitor")]).await;

    ferret_server::migrate(&unprivileged).await.unwrap();

    assert_eq!(pg_search_version(&pool).await, installed);
}

#[sqlx::test(migrations = false)]
async fn startup_fails_when_the_binaries_cant_update_the_extension(pool: PgPool) {
    ferret_server::migrate(&pool).await.unwrap();
    // Like an extension from newer binaries than the database has now.
    sqlx::query("update pg_extension set extversion = 'newer' where extname = 'pg_search'")
        .execute(&pool)
        .await
        .unwrap();

    let error = ferret_server::migrate(&pool).await.unwrap_err();

    assert!(error.to_string().contains("no update path"), "{error}");
}

#[test]
fn the_server_refuses_to_start_without_a_valid_session_secret() {
    for secret in [None, Some("shorter than 32 bytes")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ferret"));
        command
            .env_clear()
            .env("FERRET_DATABASE_URL", "postgres://never-connected");
        if let Some(secret) = secret {
            command.env("FERRET_SESSION_SECRET", secret);
        }

        let output = command.output().unwrap();

        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("FERRET_SESSION_SECRET"));
    }
}
