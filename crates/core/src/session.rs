use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A session association row: bookkeeping that links a project to a session
/// opened by an external tool (the Rex terminal).
///
/// Spec §6.1 — staleness is allowed and expected: this row is a *snapshot*
/// of a Rex-side fact recorded when the session was opened. The Rex session
/// may have been closed, or its label reused by another session, since the
/// row was written. A stale row means "treat the project as closed", never
/// "the session must still exist". The live cross-check happens at query
/// time in Lua (`session.list`), not in Rust.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Session {
    /// Kind for sessions owned by the Rex terminal integration.
    /// V3 only ever records this kind (spec §6.1).
    pub const KIND_REX: &'static str = "rex";

    pub fn new(
        project_id: Uuid,
        name: impl Into<String>,
        kind: impl Into<String>,
        external_id: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            project_id,
            name: name.into(),
            kind: kind.into(),
            external_id,
            active: true,
            created_at: now,
            updated_at: now,
        }
    }
}
