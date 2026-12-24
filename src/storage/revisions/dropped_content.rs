use rusqlite::params;

use crate::{error::ApiResult, storage::Storage};

const BATCH: i64 = 256;

impl Storage {
    /// Content hashes of versions that saves dropped at the version limit, with
    /// their queue ids. Other files or versions may still use the content.
    pub(crate) fn dropped_version_content(&self) -> ApiResult<Vec<(i64, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut statement = conn
            .prepare("SELECT id, content_hash FROM dropped_version_content ORDER BY id LIMIT ?1")?;
        let rows = statement.query_map([BATCH], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn forget_dropped_version_content(&self, through_id: i64) -> ApiResult<()> {
        self.conn.lock().unwrap().execute(
            "DELETE FROM dropped_version_content WHERE id <= ?1",
            params![through_id],
        )?;
        Ok(())
    }
}
