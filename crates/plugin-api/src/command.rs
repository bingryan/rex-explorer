use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginCommand {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
}

impl PluginCommand {
    /// Validates `id` (non-empty, `[A-Za-z0-9._-]`) and `title` (non-empty).
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty()
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(format!("invalid command id: {}", self.id));
        }
        if self.title.trim().is_empty() {
            return Err(format!("empty title for command {}", self.id));
        }
        Ok(())
    }
}
