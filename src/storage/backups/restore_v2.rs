//! Table import of a v2 archive, shared by restore and its rehearsal.

use std::{fs::File, io::BufReader};

use rusqlite::{params_from_iter, Transaction};
use serde_json::Value;

use crate::{
    backup_v2::{V2ExtractedSnapshot, V2Limits},
    error::{ApiError, ApiResult},
};

use super::{
    auxiliary_storage, backup_columns_are_compatible, file_text_index_has_current_subject_columns,
    json_to_sql_value, private_workspace_continuity, quote_identifier, read_backup_v2_line,
    rebuild_file_search_fts_in_tx, restore_delegated_agent, restore_desktop_agent,
    restore_human_item_sharing, restore_jobs, restore_validation, security_continuity,
    table_columns, BackupV2TableHeader, Storage, BACKUP_TABLES,
};

/// The tables this archive must carry, in order, and whether it predates human
/// item sharing.
pub(super) fn table_shape(snapshot: &V2ExtractedSnapshot) -> ApiResult<(Vec<&'static str>, bool)> {
    let archived_table_names = snapshot
        .manifest
        .tables
        .iter()
        .map(|table| table.name.as_str())
        .collect::<Vec<_>>();
    restore_desktop_agent::reject_backup_table_names(archived_table_names.iter().copied())?;
    let sharing_tables_omitted =
        crate::backup_schema_compatibility::omits_historical_human_item_sharing_tables(
            &archived_table_names,
            BACKUP_TABLES,
        );
    if (!sharing_tables_omitted && snapshot.manifest.tables.len() != BACKUP_TABLES.len())
        || snapshot.table_paths.len() != snapshot.manifest.tables.len()
    {
        return Err(ApiError::Validation(
            "backup v2 extracted snapshot shape is incomplete".to_string(),
        ));
    }
    let expected_tables = BACKUP_TABLES
        .iter()
        .copied()
        .filter(|table| {
            !sharing_tables_omitted
                || !crate::backup_schema_compatibility::HISTORICALLY_OMITTED_HUMAN_ITEM_SHARING_TABLES
                    .contains(table)
        })
        .collect::<Vec<_>>();
    Ok((expected_tables, sharing_tables_omitted))
}

/// Set live security state aside and empty every backed-up table. Returns the
/// access generation the import has to advance.
pub(super) fn clear_tables_in_tx(tx: &Transaction<'_>) -> ApiResult<i64> {
    let live_access_generation = restore_human_item_sharing::current_access_generation(tx)?;
    security_continuity::capture(tx)?;
    for table in BACKUP_TABLES.iter().rev() {
        tx.execute(&format!("DELETE FROM {}", quote_identifier(table)), [])?;
    }
    restore_delegated_agent::purge_sso_parent_bindings_in_tx(tx)?;
    restore_desktop_agent::purge_local_state_in_tx(tx)?;
    Ok(live_access_generation)
}

/// Load the archive's rows and check the result. The caller owns the commit.
pub(super) fn import_tables_in_tx(
    tx: &Transaction<'_>,
    snapshot: &V2ExtractedSnapshot,
    limits: V2Limits,
    live_access_generation: i64,
) -> ApiResult<()> {
    let (expected_tables, sharing_tables_omitted) = table_shape(snapshot)?;
    let mut total_rows = 0u64;
    let mut archived_access_generation = None;
    for (index, ((expected_name, descriptor), path)) in expected_tables
        .iter()
        .zip(snapshot.manifest.tables.iter())
        .zip(snapshot.table_paths.iter())
        .enumerate()
    {
        let expected_columns = table_columns(tx, expected_name)?;
        if descriptor.order != index as u64
            || descriptor.name != *expected_name
            || !backup_columns_are_compatible(expected_name, &descriptor.columns, &expected_columns)
        {
            return Err(ApiError::Validation(format!(
                "backup v2 table {} no longer matches the running schema",
                descriptor.name
            )));
        }
        let mut reader = BufReader::with_capacity(16 * 1024, File::open(path)?);
        let header = read_backup_v2_line(&mut reader, limits.max_line_bytes)?
            .ok_or_else(|| ApiError::Validation("backup v2 table is empty".to_string()))?;
        let header: BackupV2TableHeader = serde_json::from_slice(&header).map_err(|error| {
            ApiError::Validation(format!(
                "backup v2 table {} has an invalid header: {error}",
                descriptor.name
            ))
        })?;
        if header.columns != descriptor.columns {
            return Err(ApiError::Validation(format!(
                "backup v2 table {} header columns do not match manifest",
                descriptor.name
            )));
        }

        let columns = descriptor
            .columns
            .iter()
            .map(|column| quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = std::iter::repeat_n("?", descriptor.columns.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO {} ({columns}) VALUES ({placeholders})",
            quote_identifier(&descriptor.name)
        );
        // Never import extracted text without a current revision/hash subject.
        let mut statement = (descriptor.name != "background_jobs"
            && (descriptor.name != "file_text_index"
                || file_text_index_has_current_subject_columns(&descriptor.columns)))
        .then(|| tx.prepare(&sql))
        .transpose()?;
        let mut table_rows = 0u64;
        while let Some(line) = read_backup_v2_line(&mut reader, limits.max_line_bytes)? {
            if line.is_empty() {
                return Err(ApiError::Validation(format!(
                    "backup v2 table {} contains an empty row",
                    descriptor.name
                )));
            }
            let row: Vec<Value> = serde_json::from_slice(&line).map_err(|error| {
                ApiError::Validation(format!(
                    "backup v2 table {} contains invalid JSONL: {error}",
                    descriptor.name
                ))
            })?;
            if row.len() != descriptor.columns.len() {
                return Err(ApiError::Validation(format!(
                    "backup v2 table {} row has wrong column count",
                    descriptor.name
                )));
            }
            let values = row
                .iter()
                .map(json_to_sql_value)
                .collect::<ApiResult<Vec<_>>>()?;
            if descriptor.name == "human_item_access_generation" {
                restore_human_item_sharing::record_v2_access_generation(
                    &descriptor.columns,
                    &row,
                    &mut archived_access_generation,
                )?;
            }
            if let Some(statement) = statement.as_mut() {
                statement.execute(params_from_iter(values))?;
            } else if descriptor.name == "background_jobs" {
                restore_jobs::admit_row(tx, &descriptor.columns, &row)?;
            }
            table_rows = table_rows.checked_add(1).ok_or_else(|| {
                ApiError::PayloadTooLarge("backup v2 row count overflow".to_string())
            })?;
            total_rows = total_rows.checked_add(1).ok_or_else(|| {
                ApiError::PayloadTooLarge("backup v2 total row count overflow".to_string())
            })?;
            if table_rows > descriptor.row_count || total_rows > limits.max_rows {
                return Err(ApiError::PayloadTooLarge(
                    "backup v2 restore exceeded its row limit".to_string(),
                ));
            }
        }
        if table_rows != descriptor.row_count {
            return Err(ApiError::Validation(format!(
                "backup v2 table {} restored {table_rows} rows; manifest declares {}",
                descriptor.name, descriptor.row_count
            )));
        }
    }
    security_continuity::restore(tx)?;
    private_workspace_continuity::reconcile(tx)?;
    restore_human_item_sharing::finalize_access_generation(
        tx,
        live_access_generation,
        archived_access_generation,
        sharing_tables_omitted,
    )?;
    let reconcile_legacy_cover_bytes = snapshot
        .manifest
        .tables
        .iter()
        .find(|table| table.name == "files")
        .is_some_and(|table| !table.columns.iter().any(|column| column == "cover_bytes"));
    restore_validation::validate_in_tx(tx, &snapshot.manifest.blobs, reconcile_legacy_cover_bytes)?;
    Storage::backfill_upload_session_quota_reservations_in_tx(tx)?;
    restore_validation::validate_upload_session_reservations_in_tx(tx)?;
    rebuild_file_search_fts_in_tx(tx)?;
    auxiliary_storage::rebuild_workspace_auxiliary_storage_usage_in_tx(tx)?;
    Ok(())
}
