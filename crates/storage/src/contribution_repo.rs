use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredContribution {
    pub plugin_id: String,
    pub contribution_id: String,
    pub kind: String,
    pub title: String,
    pub placement_page: Option<String>,
    pub placement_region: Option<String>,
    pub priority: i64,
    pub definition: String,
    pub lifecycle: String,
    pub updated_at: String,
}

pub struct ContributionRepo<'a> {
    conn: &'a Connection,
}

impl<'a> ContributionRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Replaces all contributions owned by `plugin_id` atomically.
    pub fn replace_for_plugin(&self, plugin_id: &str, items: &[StoredContribution]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM plugin_contributions WHERE plugin_id = ?1",
            params![plugin_id],
        )?;
        for item in items {
            tx.execute(
                "INSERT INTO plugin_contributions
                    (plugin_id, contribution_id, kind, title, placement_page, placement_region,
                     priority, definition, lifecycle, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    item.plugin_id,
                    item.contribution_id,
                    item.kind,
                    item.title,
                    item.placement_page,
                    item.placement_region,
                    item.priority,
                    item.definition,
                    item.lifecycle,
                    item.updated_at,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<StoredContribution>> {
        let mut stmt = self.conn.prepare(
            "SELECT plugin_id, contribution_id, kind, title, placement_page, placement_region,
                    priority, definition, lifecycle, updated_at
             FROM plugin_contributions
             ORDER BY priority, contribution_id",
        )?;
        let rows = stmt
            .query_map([], Self::row_to_contribution)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_for_plugin(&self, plugin_id: &str) -> Result<Vec<StoredContribution>> {
        let mut stmt = self.conn.prepare(
            "SELECT plugin_id, contribution_id, kind, title, placement_page, placement_region,
                    priority, definition, lifecycle, updated_at
             FROM plugin_contributions
             WHERE plugin_id = ?1
             ORDER BY priority, contribution_id",
        )?;
        let rows = stmt
            .query_map(params![plugin_id], Self::row_to_contribution)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get(
        &self,
        plugin_id: &str,
        contribution_id: &str,
    ) -> Result<Option<StoredContribution>> {
        self.conn
            .query_row(
                "SELECT plugin_id, contribution_id, kind, title, placement_page, placement_region,
                        priority, definition, lifecycle, updated_at
                 FROM plugin_contributions
                 WHERE plugin_id = ?1 AND contribution_id = ?2",
                params![plugin_id, contribution_id],
                Self::row_to_contribution,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Returns true if a row was updated, false if it does not exist.
    pub fn set_lifecycle(
        &self,
        plugin_id: &str,
        contribution_id: &str,
        lifecycle: &str,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE plugin_contributions SET lifecycle = ?3
             WHERE plugin_id = ?1 AND contribution_id = ?2",
            params![plugin_id, contribution_id, lifecycle],
        )?;
        Ok(n > 0)
    }

    /// Deletes all contributions owned by `plugin_id`; returns the number of rows deleted.
    pub fn remove_owner(&self, plugin_id: &str) -> Result<usize> {
        let n = self.conn.execute(
            "DELETE FROM plugin_contributions WHERE plugin_id = ?1",
            params![plugin_id],
        )?;
        Ok(n)
    }

    fn row_to_contribution(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredContribution> {
        Ok(StoredContribution {
            plugin_id: row.get(0)?,
            contribution_id: row.get(1)?,
            kind: row.get(2)?,
            title: row.get(3)?,
            placement_page: row.get(4)?,
            placement_region: row.get(5)?,
            priority: row.get(6)?,
            definition: row.get(7)?,
            lifecycle: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }
}
