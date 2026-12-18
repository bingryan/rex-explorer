use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub root_path: PathBuf,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_opened_at: Option<DateTime<Utc>>,
    pub favorite: bool,
    pub available: bool,
    pub metadata: serde_json::Value,
}

impl Project {
    pub fn new(path: PathBuf, name: Option<String>) -> Result<Self> {
        if !path.exists() {
            return Err(Error::PathNotFound(path));
        }
        if !path.is_dir() {
            return Err(Error::NotADirectory(path));
        }
        let now = Utc::now();
        Ok(Self {
            id: Uuid::new_v4(),
            name: name.unwrap_or_else(|| {
                path.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string())
            }),
            description: None,
            root_path: path,
            created_at: now,
            updated_at: now,
            last_opened_at: None,
            favorite: false,
            available: true,
            metadata: serde_json::Value::Null,
        })
    }

    pub fn rename(&mut self, name: &str) {
        self.name = name.to_string();
        self.updated_at = Utc::now();
    }

    pub fn mark_opened(&mut self) {
        self.last_opened_at = Some(Utc::now());
        self.updated_at = Utc::now();
    }
}
