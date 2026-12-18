use chrono::{DateTime, Utc};
use rex_explorer_core::Repository;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::error::{Error, Result};

pub struct RepositoryRepo<'a> {
    conn: &'a Connection,
}

impl<'a> RepositoryRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Upsert by root path, link to the project, and return the stored row.
    /// Metadata arguments that are `None` never clear existing values.
    pub fn add_to_project(&self, project_id: Uuid, repository: &Repository) -> Result<Repository> {
        let tx = self.conn.unchecked_transaction()?;
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM repositories WHERE root_path = ?1",
                params![repository.root_path.to_string_lossy()],
                |row| row.get(0),
            )
            .optional()?;
        let repo_id = existing_id.unwrap_or_else(|| repository.id.to_string());
        tx.execute(
            "INSERT INTO repositories (id, root_path, remote_url, default_branch, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(root_path) DO UPDATE SET
                remote_url = COALESCE(excluded.remote_url, repositories.remote_url),
                default_branch = COALESCE(excluded.default_branch, repositories.default_branch),
                updated_at = excluded.updated_at",
            params![
                repo_id,
                repository.root_path.to_string_lossy(),
                repository.remote_url,
                repository.default_branch,
                repository.created_at.to_rfc3339(),
                repository.updated_at.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO project_repositories (project_id, repository_id)
             VALUES (?1, ?2)",
            params![project_id.to_string(), repo_id],
        )?;
        let stored = tx.query_row(
            "SELECT id, root_path, remote_url, default_branch, created_at, updated_at
             FROM repositories WHERE id = ?1",
            params![repo_id],
            Self::row_to_repository,
        )?;
        tx.commit()?;
        Ok(stored)
    }

    pub fn list_for_project(&self, project_id: Uuid) -> Result<Vec<Repository>> {
        let mut stmt = self.conn.prepare(
            "SELECT r.id, r.root_path, r.remote_url, r.default_branch, r.created_at, r.updated_at
             FROM repositories r
             JOIN project_repositories pr ON pr.repository_id = r.id
             WHERE pr.project_id = ?1
             ORDER BY r.root_path",
        )?;
        let rows = stmt
            .query_map(params![project_id.to_string()], Self::row_to_repository)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn remove_from_project(&self, project_id: Uuid, repository_id: Uuid) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "DELETE FROM project_repositories WHERE project_id = ?1 AND repository_id = ?2",
            params![project_id.to_string(), repository_id.to_string()],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!(
                "repository {repository_id} on project {project_id}"
            )));
        }
        // A repository no longer linked to any project has no owner; drop it.
        tx.execute(
            "DELETE FROM repositories WHERE id = ?1
             AND NOT EXISTS (SELECT 1 FROM project_repositories pr WHERE pr.repository_id = ?1)",
            params![repository_id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn row_to_repository(row: &rusqlite::Row<'_>) -> rusqlite::Result<Repository> {
        let id: String = row.get(0)?;
        let parse_ts = |s: &str| -> rusqlite::Result<DateTime<Utc>> {
            DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })
        };
        let created_at: String = row.get(4)?;
        let updated_at: String = row.get(5)?;
        Ok(Repository {
            id: Uuid::parse_str(&id).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
            root_path: std::path::PathBuf::from(row.get::<_, String>(1)?),
            remote_url: row.get(2)?,
            default_branch: row.get(3)?,
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
        })
    }
}
