use crate::common;

use crate::writers::notes_connection;
use common::{document, eventually, start_server};
use ferret_api::{Client, PutResponse};
use reqwest::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

async fn put(api: &Client, source: &str, external_id: &str) {
    api.put_document(&document(source, external_id, "Some text."))
        .await
        .unwrap();
}

/// The `source/external_id` of every stored document, sorted.
async fn stored(pool: &PgPool) -> Vec<String> {
    let mut stored: Vec<String> =
        sqlx::query_scalar("select source || '/' || external_id from documents")
            .fetch_all(pool)
            .await
            .unwrap();
    stored.sort();
    stored
}

fn status(error: reqwest::Error) -> StatusCode {
    error.status().unwrap()
}

#[sqlx::test(migrations = false)]
async fn a_commit_sweeps_what_was_neither_put_nor_seen_below_the_source(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    for (source, id) in [
        ("paperless", "kept-by-put"),
        ("paperless", "kept-by-change"),
        ("paperless", "kept-by-other-writer"),
        ("paperless", "kept-by-seen"),
        ("paperless", "gone"),
        ("paperless/inbox", "gone-below"),
        ("paperless-old", "outside"),
        ("notes", "outside"),
    ] {
        put(&api, source, id).await;
    }

    let sync = api.start_sync("paperless").await.unwrap().sync_id;
    // A no-op PUT counts as seen, just like `seen`.
    put(&api, "paperless", "kept-by-put").await;
    api.put_document(&document("paperless", "kept-by-change", "Another text."))
        .await
        .unwrap();
    let other_key = server.create_api_key(&["INGEST_WRITE"], None).await;
    put(
        &server.api_with_key(&other_key),
        "paperless",
        "kept-by-other-writer",
    )
    .await;
    let seen = api
        .sync_seen(sync, "paperless", &["kept-by-seen", "never-existed"])
        .await
        .unwrap();
    let committed = api.commit_sync(sync).await.unwrap();

    assert_eq!(seen.seen, 1, "unknown external ids don't count");
    assert_eq!(committed.deleted, 2);
    assert_eq!(
        stored(&pool).await,
        [
            "notes/outside",
            "paperless-old/outside",
            "paperless/kept-by-change",
            "paperless/kept-by-other-writer",
            "paperless/kept-by-put",
            "paperless/kept-by-seen",
        ]
    );
}

#[sqlx::test(migrations = false)]
async fn a_sync_that_is_never_committed_deletes_nothing(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    put(&api, "paperless", "a").await;
    put(&api, "paperless", "b").await;

    let sync = api.start_sync("paperless").await.unwrap().sync_id;
    api.sync_seen(sync, "paperless", &["a"]).await.unwrap();
    assert_eq!(stored(&pool).await, ["paperless/a", "paperless/b"]);
    // A crashed run starts over with a new sync, which sees everything again.
    let next = api.start_sync("paperless").await.unwrap().sync_id;
    api.sync_seen(next, "paperless", &["a", "b"]).await.unwrap();
    api.commit_sync(next).await.unwrap();

    assert_eq!(stored(&pool).await, ["paperless/a", "paperless/b"]);
}

#[sqlx::test(migrations = false)]
async fn seen_names_the_source_because_external_ids_repeat_across_sources(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    put(&api, "carapace/facts", "1").await;
    put(&api, "carapace/sessions", "1").await;

    let sync = api.start_sync("carapace").await.unwrap().sync_id;
    api.sync_seen(sync, "carapace/facts", &["1"]).await.unwrap();
    let outside = api.sync_seen(sync, "notes", &["1"]).await.unwrap_err();
    api.commit_sync(sync).await.unwrap();

    assert_eq!(status(outside), StatusCode::BAD_REQUEST);
    assert_eq!(stored(&pool).await, ["carapace/facts/1"]);
}

#[sqlx::test(migrations = false)]
async fn a_committed_sync_takes_no_more_reports(pool: PgPool) {
    let server = start_server(pool).await;
    let api = server.admin_api().await;
    let sync = api.start_sync("paperless").await.unwrap().sync_id;
    api.commit_sync(sync).await.unwrap();

    let seen = api.sync_seen(sync, "paperless", &["a"]).await.unwrap_err();
    let commit = api.commit_sync(sync).await.unwrap_err();
    let unknown = api.commit_sync(Uuid::nil()).await.unwrap_err();

    assert_eq!(status(seen), StatusCode::CONFLICT);
    assert_eq!(status(commit), StatusCode::CONFLICT);
    assert_eq!(status(unknown), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn syncs_need_ingest_write_within_the_keys_sources(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let admin = server.admin_api().await;
    put(&admin, "notes/work", "kept").await;
    let reader = server.api_with_key(&server.create_api_key(&["INGEST_READ"], None).await);
    let notes_key = server
        .create_api_key(&["INGEST_WRITE"], Some(&["notes"]))
        .await;
    let notes = server.api_with_key(&notes_key);

    assert_eq!(
        status(reader.start_sync("notes").await.unwrap_err()),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(notes.start_sync("paperless").await.unwrap_err()),
        StatusCode::FORBIDDEN
    );
    // A sync of another key stays out of reach of a key whose sources don't cover it.
    let foreign = admin.start_sync("paperless").await.unwrap().sync_id;
    assert_eq!(
        status(notes.commit_sync(foreign).await.unwrap_err()),
        StatusCode::FORBIDDEN
    );
    let sync = notes.start_sync("notes/work").await.unwrap().sync_id;
    notes
        .sync_seen(sync, "notes/work", &["kept"])
        .await
        .unwrap();
    assert_eq!(notes.commit_sync(sync).await.unwrap().deleted, 0);
    assert_eq!(stored(&pool).await, ["notes/work/kept"]);
}

#[sqlx::test(migrations = false)]
async fn a_sweep_leaves_other_users_documents_alone(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    // No user management yet, so the second user and their document come straight from SQL.
    sqlx::query(
        "with bob as (
             insert into users (id, username, password_hash, created_at, password_changed_at)
             values (uuidv7(), 'bob', 'unused', now(), now())
             returning id
         ), document as (
             insert into documents (id, user_id, source, external_id, content_type, authors,
                                    created_at, modified_at, meta, text, content_hash)
             select uuidv7(), id, 'paperless', 'bobs', 'plain', '{}', now(), now(), '{}', 'Bob.',
                    '\\x00'
             from bob
             returning id
         )
         insert into document_sightings (document_id, seen_at)
         select id, now() - interval '1 day' from document",
    )
    .execute(&pool)
    .await
    .unwrap();

    let sync = api.start_sync("paperless").await.unwrap().sync_id;
    let committed = api.commit_sync(sync).await.unwrap();

    assert_eq!(committed.deleted, 0);
    assert_eq!(stored(&pool).await, ["paperless/bobs"]);
}

#[sqlx::test(migrations = false)]
async fn thread_sync_sweeps_only_its_exact_source_and_thread(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    for (source, id, thread) in [
        ("chats", "kept", Some("alice")),
        ("chats", "gone", Some("alice")),
        ("chats", "bob", Some("bob")),
        ("chats", "unthreaded", None),
        ("chats/child", "same-thread", Some("alice")),
    ] {
        let mut doc = document(source, id, "Thread sync fixture");
        doc.thread = thread.map(str::to_owned);
        api.put_document(&doc).await.unwrap();
    }
    let sync = api
        .start_thread_sync("chats", "alice")
        .await
        .unwrap()
        .sync_id;
    assert_eq!(
        api.sync_seen(sync, "chats", &["kept", "bob", "unthreaded"])
            .await
            .unwrap()
            .seen,
        1
    );
    assert_eq!(
        api.sync_seen(sync, "chats/child", &["same-thread"])
            .await
            .unwrap_err()
            .status(),
        Some(StatusCode::BAD_REQUEST)
    );
    assert_eq!(api.commit_sync(sync).await.unwrap().deleted, 1);
    assert_eq!(
        stored(&pool).await,
        [
            "chats/bob",
            "chats/child/same-thread",
            "chats/kept",
            "chats/unthreaded"
        ]
    );
}

/// The physical versions of all document rows. `xmax` changes even when a row is only locked.
async fn row_versions(pool: &PgPool) -> Vec<(String, String, String)> {
    sqlx::query_as("select ctid::text, xmin::text, xmax::text from documents order by id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn a_sync_without_changes_leaves_the_document_rows_untouched(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    // A plugin run writes without an API key.
    for (api, source) in [
        (server.admin_api().await, "paperless"),
        (notes_connection(&server, "notes").await, "notes"),
    ] {
        put(&api, source, "a").await;
        put(&api, source, "b").await;
        let before = row_versions(&pool).await;

        let by_puts = api.start_sync(source).await.unwrap().sync_id;
        put(&api, source, "a").await;
        put(&api, source, "b").await;
        assert_eq!(api.commit_sync(by_puts).await.unwrap().deleted, 0);
        assert_eq!(row_versions(&pool).await, before, "puts to {source}");

        let by_seen = api.start_sync(source).await.unwrap().sync_id;
        let seen = api.sync_seen(by_seen, source, &["a", "b"]).await.unwrap();
        assert_eq!(seen.seen, 2);
        assert_eq!(api.commit_sync(by_seen).await.unwrap().deleted, 0);
        assert_eq!(row_versions(&pool).await, before, "seen in {source}");
    }
}

/// Waits until a request of the server is blocked by a lock the test holds.
async fn a_blocked_request(pool: &PgPool) {
    eventually("a request waiting for a lock", async || {
        sqlx::query_scalar::<_, bool>(
            "select exists (select 1 from pg_stat_activity
                            where datname = current_database() and wait_event_type = 'Lock')",
        )
        .fetch_one(pool)
        .await
        .unwrap()
        .then_some(())
    })
    .await;
}

#[sqlx::test(migrations = false)]
async fn a_sweep_spares_a_document_a_concurrent_put_reports(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    put(&api, "paperless", "a").await;

    // What the transaction of a put holds before it refreshes the sighting: nothing if the
    // document is unchanged, the document's row if it changed.
    for changed in [false, true] {
        let sync = api.start_sync("paperless").await.unwrap().sync_id;
        let mut put = pool.begin().await.unwrap();
        let sight = "update document_sightings set seen_at = now()";
        if changed {
            sqlx::query("select 1 from documents for update")
                .execute(&mut *put)
                .await
                .unwrap();
        } else {
            sqlx::query(sight).execute(&mut *put).await.unwrap();
        }
        let (committed, ()) = tokio::join!(api.commit_sync(sync), async {
            a_blocked_request(&pool).await;
            if changed {
                sqlx::query(sight).execute(&mut *put).await.unwrap();
            }
            put.commit().await.unwrap();
        });
        assert_eq!(committed.unwrap().deleted, 0, "changed: {changed}");
    }
    assert_eq!(stored(&pool).await, ["paperless/a"]);
}

#[sqlx::test(migrations = false)]
async fn a_put_waiting_for_the_sweep_of_its_document_creates_it_again(pool: PgPool) {
    let server = start_server(pool.clone()).await;
    let api = server.admin_api().await;
    let note = document("paperless", "a", "Some text.");
    let swept = api.put_document(&note).await.unwrap().id().unwrap();

    let mut sweep = pool.begin().await.unwrap();
    sqlx::query("delete from documents")
        .execute(&mut *sweep)
        .await
        .unwrap();
    let (response, ()) = tokio::join!(api.put_document(&note), async {
        a_blocked_request(&pool).await;
        sweep.commit().await.unwrap();
    });

    let response = response.unwrap();
    let id = response.id().unwrap();
    assert_eq!(response, PutResponse::Created { id });
    assert_ne!(id, swept);
    assert_eq!(stored(&pool).await, ["paperless/a"]);
}
