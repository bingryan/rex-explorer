use chrono::{DateTime, Utc};
use rex_explorer_core::Project;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::error::{Error, Result};

pub struct ProjectRepo<'a> {
    conn: &'a Connection,
}

impl<'a> ProjectRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, p: &Project) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO projects (id, name, description, root_path, created_at, updated_at, last_opened_at, favorite, available, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                p.id.to_string(),
                p.name,
                p.description,
                p.root_path.to_string_lossy(),
                p.created_at.to_rfc3339(),
                p.updated_at.to_rfc3339(),
                p.last_opened_at.map(|t| t.to_rfc3339()),
                p.favorite as i64,
                p.available as i64,
                p.metadata.to_string(),
            ],
        )?;
        if p.favorite {
            tx.execute(
                "INSERT OR REPLACE INTO favorites (project_id, created_at) VALUES (?1, ?2)",
                params![p.id.to_string(), p.updated_at.to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get(&self, id: Uuid) -> Result<Option<Project>> {
        self.conn
            .query_row(
                "SELECT id, name, description, root_path, created_at, updated_at, last_opened_at, EXISTS(SELECT 1 FROM favorites f WHERE f.project_id = projects.id), available, metadata FROM projects WHERE id = ?1",
                params![id.to_string()],
                Self::row_to_project,
            )
            .optional()
            .map_err(Error::from)
    }

    pub fn get_by_path(&self, path: &std::path::Path) -> Result<Option<Project>> {
        self.conn
            .query_row(
                "SELECT id, name, description, root_path, created_at, updated_at, last_opened_at, EXISTS(SELECT 1 FROM favorites f WHERE f.project_id = projects.id), available, metadata FROM projects WHERE root_path = ?1",
                params![path.to_string_lossy()],
                Self::row_to_project,
            )
            .optional()
            .map_err(Error::from)
    }

    pub fn list(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, description, root_path, created_at, updated_at, last_opened_at, EXISTS(SELECT 1 FROM favorites f WHERE f.project_id = projects.id), available, metadata FROM projects ORDER BY name",
        )?;
        let rows = stmt
            .query_map([], Self::row_to_project)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update(&self, p: &Project) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE projects SET name = ?2, description = ?3, root_path = ?4, updated_at = ?5, last_opened_at = ?6, favorite = ?7, available = ?8, metadata = ?9 WHERE id = ?1",
            params![
                p.id.to_string(),
                p.name,
                p.description,
                p.root_path.to_string_lossy(),
                p.updated_at.to_rfc3339(),
                p.last_opened_at.map(|t| t.to_rfc3339()),
                p.favorite as i64,
                p.available as i64,
                p.metadata.to_string(),
            ],
        )?;
        if n == 0 {
            return Err(Error::NotFound(p.id.to_string()));
        }
        if p.favorite {
            tx.execute(
                "INSERT OR REPLACE INTO favorites (project_id, created_at) VALUES (?1, ?2)",
                params![p.id.to_string(), p.updated_at.to_rfc3339()],
            )?;
        } else {
            tx.execute(
                "DELETE FROM favorites WHERE project_id = ?1",
                params![p.id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove(&self, id: Uuid) -> Result<()> {
        let n = self.conn.execute(
            "DELETE FROM projects WHERE id = ?1",
            params![id.to_string()],
        )?;
        if n == 0 {
            return Err(Error::NotFound(id.to_string()));
        }
        Ok(())
    }

    fn row_to_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
        let id: String = row.get(0)?;
        let name: String = row.get(1)?;
        let description: Option<String> = row.get(2)?;
        let root_path: String = row.get(3)?;
        let created_at: String = row.get(4)?;
        let updated_at: String = row.get(5)?;
        let last_opened_at: Option<String> = row.get(6)?;
        let favorite: i64 = row.get(7)?;
        let available: i64 = row.get(8)?;
        let metadata: String = row.get(9)?;
        let parse_ts = |s: &str| -> rusqlite::Result<DateTime<Utc>> {
            chrono::DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })
        };
        Ok(Project {
            id: Uuid::parse_str(&id).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
            name,
            description,
            root_path: std::path::PathBuf::from(root_path),
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
            last_opened_at: last_opened_at.as_deref().map(parse_ts).transpose()?,
            favorite: favorite != 0,
            available: available != 0,
            metadata: serde_json::from_str(&metadata).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        })
    }
}
