//! Keeps the installed `pg_search` extension at the version of the database's binaries.

use sqlx::PgPool;

/// What Postgres answers a role that may not update the extension.
const INSUFFICIENT_PRIVILEGE: &str = "42501";

/// Updates the extension's SQL objects after the database got newer `pg_search` binaries, which
/// Postgres doesn't do on its own. Not a migration: the binaries change with the database's
/// image, independently of the server's version. A new database has nothing to update.
///
/// Replicas starting together are safe, Postgres lets the later ones wait and find it done.
pub async fn update_extension(pool: &PgPool) -> Result<(), sqlx::Error> {
    let Some(outdated) = sqlx::query!(
        r#"select installed_version as "installed!", default_version as "available!"
           from pg_available_extensions
           where name = 'pg_search' and installed_version <> default_version"#
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    match sqlx::query!("alter extension pg_search update")
        .execute(pool)
        .await
    {
        Ok(_) => {
            tracing::info!(
                from = outdated.installed,
                to = outdated.available,
                "updated the pg_search extension"
            );
            Ok(())
        }
        // The database may belong to an administrator who installs the extensions.
        Err(sqlx::Error::Database(error))
            if error.code().as_deref() == Some(INSUFFICIENT_PRIVILEGE) =>
        {
            tracing::warn!(
                installed = outdated.installed,
                available = outdated.available,
                %error,
                "the pg_search extension is outdated and ferret's database user may not update it: \
                 an administrator has to run `alter extension pg_search update` in ferret's database"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}
