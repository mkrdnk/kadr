use rusqlite::Connection;

/// Remove the download and collection tables when reconstructing an older schema.
pub fn drop_download_schema(connection: &Connection) {
    connection
        .execute_batch(
            "DROP TABLE hidden_collection_copies;
         DROP TABLE added_torrents;
         DROP TABLE download_cleanup;
         DROP TABLE managed_downloads;
         DROP TABLE download_media;",
        )
        .unwrap();
}
