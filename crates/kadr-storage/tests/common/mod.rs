use rusqlite::Connection;

/// Remove the v16 tables when reconstructing an older schema from a live store.
pub fn drop_download_schema(connection: &Connection) {
    connection
        .execute_batch(
            "DROP TABLE download_cleanup;
         DROP TABLE managed_downloads;
         DROP TABLE download_media;",
        )
        .unwrap();
}
