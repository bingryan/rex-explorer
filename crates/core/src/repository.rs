use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Repository {
    pub id: Uuid,
    pub root_path: PathBuf,
    pub remote_url: Option<String>,
    pub default_branch: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Repository {
    pub fn new(
        root_path: PathBuf,
        remote_url: Option<String>,
        default_branch: Option<String>,
    ) -> Result<Self> {
        if !root_path.exists() {
            return Err(Error::PathNotFound(root_path));
        }
        if !root_path.is_dir() {
            return Err(Error::NotADirectory(root_path));
        }
        let now = Utc::now();
        Ok(Self {
            id: Uuid::new_v4(),
            root_path,
            remote_url,
            default_branch,
            created_at: now,
            updated_at: now,
        })
    }
}
