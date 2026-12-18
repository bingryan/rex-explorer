use chrono::{DateTime, Utc};
use rex_explorer_core::Session;
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::error::{Error, Result};

pub struct SessionRepo<'a> {
    conn: &'a Connection,
}

impl<'a> SessionRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, session: &Session) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (id, project_id, name, kind, external_id, active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session.id.to_string(),
                session.project_id.to_string(),
                session.name,
                session.kind,
                session.external_id,
                session.active as i64,
                session.created_at.to_rfc3339(),
                session.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn replace_active_for_project(&self, project_id: Uuid, session: &Session) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE sessions SET active = 0, updated_at = ?2 WHERE project_id = ?1 AND active = 1",
            params![project_id.to_string(), Utc::now().to_rfc3339()],
        )?;
        tx.execute(
            "INSERT INTO sessions (id, project_id, name, kind, external_id, active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session.id.to_string(),
                session.project_id.to_string(),
                session.name,
                session.kind,
                session.external_id,
                session.active as i64,
                session.created_at.to_rfc3339(),
                session.updated_at.to_rfc3339(),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_for_project(&self, project_id: Uuid) -> Result<Vec<Session>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, name, kind, external_id, active, created_at, updated_at
             FROM sessions WHERE project_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![project_id.to_string()], Self::row_to_session)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Deactivate the project's active session row(s), if any. Idempotent:
    /// zero affected rows is not an error. See `Registry::resolve_active`
    /// for the staleness contract behind this bookkeeping.
    pub fn mark_inactive_for_project(&self, project_id: Uuid) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET active = 0, updated_at = ?2 WHERE project_id = ?1 AND active = 1",
            params![project_id.to_string(), Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Return the project's single active session row, if one exists.
    /// The replace-active write path guarantees at most one active row per
    /// project; the ORDER BY/LIMIT is defensive only.
    ///
    /// The row is a *snapshot* of a Rex-side fact (spec §6.1) — it carries
    /// no liveness claim. Callers must cross-check live state themselves.
    pub fn resolve_active_for_project(&self, project_id: Uuid) -> Result<Option<Session>> {
        self.conn
            .query_row(
                "SELECT id, project_id, name, kind, external_id, active, created_at, updated_at
                 FROM sessions WHERE project_id = ?1 AND active = 1
                 ORDER BY updated_at DESC LIMIT 1",
                params![project_id.to_string()],
                Self::row_to_session,
            )
            .optional()
            .map_err(Error::from)
    }

    fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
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
        let parse_uuid = |s: String| -> rusqlite::Result<Uuid> {
            Uuid::parse_str(&s).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        };
        let id: String = row.get(0)?;
        let project_id: String = row.get(1)?;
        let active: i64 = row.get(5)?;
        let created_at: String = row.get(6)?;
        let updated_at: String = row.get(7)?;
        Ok(Session {
            id: parse_uuid(id)?,
            project_id: parse_uuid(project_id)?,
            name: row.get(2)?,
            kind: row.get(3)?,
            external_id: row.get(4)?,
            active: active != 0,
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
        })
    }
}
