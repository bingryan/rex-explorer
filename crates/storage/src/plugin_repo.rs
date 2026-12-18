use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    pub enabled: bool,
    pub installed_at: String,
    pub updated_at: String,
}

pub struct PluginRepo<'a> {
    conn: &'a Connection,
}

impl<'a> PluginRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert a new plugin or update name/version/api_version/updated_at on conflict.
    /// Preserves `enabled` and `installed_at` for existing rows.
    pub fn upsert(&self, record: &PluginRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO plugins (id, name, version, api_version, enabled, installed_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                version = excluded.version,
                api_version = excluded.api_version,
                updated_at = excluded.updated_at",
            params![
                record.id,
                record.name,
                record.version,
                record.api_version,
                record.enabled as i64,
                record.installed_at,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<PluginRecord>> {
        self.conn
            .query_row(
                "SELECT id, name, version, api_version, enabled, installed_at, updated_at FROM plugins WHERE id = ?1",
                params![id],
                Self::row_to_record,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list(&self) -> Result<Vec<PluginRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, version, api_version, enabled, installed_at, updated_at FROM plugins ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], Self::row_to_record)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Returns true if a row was updated, false if the plugin id does not exist.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE plugins SET enabled = ?2 WHERE id = ?1",
            params![id, enabled as i64],
        )?;
        Ok(n > 0)
    }

    /// Deletes the plugin row; `plugin_settings` rows cascade when foreign keys are ON.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM plugins WHERE id = ?1", params![id])?;
        Ok(())
    }

    fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<PluginRecord> {
        let enabled: i64 = row.get(4)?;
        Ok(PluginRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            version: row.get(2)?,
            api_version: row.get(3)?,
            enabled: enabled != 0,
            installed_at: row.get(5)?,
            updated_at: row.get(6)?,
        })
    }
}

pub struct PluginSettingsRepo<'a> {
    conn: &'a Connection,
}

impl<'a> PluginSettingsRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn get(&self, plugin_id: &str, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM plugin_settings WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO plugin_settings (plugin_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(plugin_id, key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![plugin_id, key, value, chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn delete(&self, plugin_id: &str, key: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM plugin_settings WHERE plugin_id = ?1 AND key = ?2",
            params![plugin_id, key],
        )?;
        Ok(())
    }

    pub fn list(&self, plugin_id: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM plugin_settings WHERE plugin_id = ?1 ORDER BY key")?;
        let rows = stmt
            .query_map(params![plugin_id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
