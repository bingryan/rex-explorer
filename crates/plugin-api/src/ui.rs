use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderState {
    #[default]
    Ready,
    Loading,
    Error,
    Empty,
    Disabled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStyle {
    #[default]
    Normal,
    Dim,
    Accent,
    Error,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeTone {
    #[default]
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusKind {
    Ok,
    Warning,
    Error,
    Loading,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KeyValueItem {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Component {
    Text {
        text: String,
        #[serde(default)]
        style: TextStyle,
    },
    Label {
        text: String,
    },
    Badge {
        text: String,
        #[serde(default)]
        tone: BadgeTone,
    },
    Divider,
    List {
        #[serde(default)]
        items: Vec<String>,
        #[serde(default)]
        empty_text: Option<String>,
    },
    Table {
        #[serde(default)]
        columns: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<String>>,
    },
    KeyValue {
        #[serde(default)]
        items: Vec<KeyValueItem>,
    },
    Progress {
        value: f64,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        text: Option<String>,
    },
    Status {
        state: StatusKind,
        text: String,
    },
    Button {
        id: String,
        label: String,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        action: Option<String>,
    },
    Group {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        children: Vec<Component>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RenderOutput {
    #[serde(default)]
    pub state: RenderState,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub components: Vec<Component>,
}

impl Default for RenderOutput {
    fn default() -> Self {
        Self {
            state: RenderState::Ready,
            message: None,
            components: Vec::new(),
        }
    }
}

pub const MAX_COMPONENT_DEPTH: usize = 8;
pub const MAX_COMPONENT_COUNT: usize = 200;
pub const MAX_COMPONENT_STRING_BYTES: usize = 4096;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum RenderValidationError {
    #[error("component nesting depth {depth} exceeds maximum {MAX_COMPONENT_DEPTH}")]
    DepthExceeded { depth: usize },
    #[error("component count {count} exceeds maximum {MAX_COMPONENT_COUNT}")]
    TooManyComponents { count: usize },
    #[error("string field exceeds {MAX_COMPONENT_STRING_BYTES} bytes")]
    StringTooLong,
    #[error("non-finite progress value")]
    NonFiniteProgress,
    #[error("button id must not be empty")]
    EmptyButtonId,
    #[error("button label must not be empty")]
    EmptyButtonLabel,
}

impl RenderOutput {
    pub fn validate(&self) -> Result<(), RenderValidationError> {
        let count = self.components.iter().map(count_nodes).sum::<usize>();
        if count > MAX_COMPONENT_COUNT {
            return Err(RenderValidationError::TooManyComponents { count });
        }

        let depth = self
            .components
            .iter()
            .map(|c| max_depth(c, 1))
            .max()
            .unwrap_or(0);
        if depth > MAX_COMPONENT_DEPTH {
            return Err(RenderValidationError::DepthExceeded { depth });
        }

        if let Some(message) = &self.message {
            check_string(message)?;
        }
        for component in &self.components {
            validate_component(component)?;
        }
        Ok(())
    }

    pub fn from_json(value: serde_json::Value) -> Result<Self, String> {
        let output: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        output.validate().map_err(|e| e.to_string())?;
        Ok(output)
    }
}

fn count_nodes(component: &Component) -> usize {
    match component {
        Component::Group { children, .. } => 1 + children.iter().map(count_nodes).sum::<usize>(),
        Component::List { items, .. } => 1 + items.len(),
        Component::Table { columns, rows } => 1 + rows.len().max(columns.len()),
        Component::KeyValue { items } => 1 + items.len(),
        _ => 1,
    }
}

fn max_depth(component: &Component, depth: usize) -> usize {
    match component {
        Component::Group { children, .. } => children
            .iter()
            .map(|c| max_depth(c, depth + 1))
            .max()
            .unwrap_or(depth),
        _ => depth,
    }
}

fn check_string(s: &str) -> Result<(), RenderValidationError> {
    if s.len() > MAX_COMPONENT_STRING_BYTES {
        return Err(RenderValidationError::StringTooLong);
    }
    Ok(())
}

fn check_opt_string(s: &Option<String>) -> Result<(), RenderValidationError> {
    if let Some(s) = s {
        check_string(s)?;
    }
    Ok(())
}

fn validate_component(component: &Component) -> Result<(), RenderValidationError> {
    match component {
        Component::Text { text, .. } => check_string(text),
        Component::Label { text } => check_string(text),
        Component::Badge { text, .. } => check_string(text),
        Component::Divider => Ok(()),
        Component::List { items, empty_text } => {
            for item in items {
                check_string(item)?;
            }
            check_opt_string(empty_text)
        }
        Component::Table { columns, rows } => {
            for column in columns {
                check_string(column)?;
            }
            for row in rows {
                for cell in row {
                    check_string(cell)?;
                }
            }
            Ok(())
        }
        Component::KeyValue { items } => {
            for item in items {
                check_string(&item.label)?;
                check_string(&item.value)?;
            }
            Ok(())
        }
        Component::Progress { value, label, text } => {
            if !value.is_finite() {
                return Err(RenderValidationError::NonFiniteProgress);
            }
            check_opt_string(label)?;
            check_opt_string(text)
        }
        Component::Status { text, .. } => check_string(text),
        Component::Button {
            id, label, action, ..
        } => {
            check_string(id)?;
            check_string(label)?;
            check_opt_string(action)?;
            if id.trim().is_empty() {
                return Err(RenderValidationError::EmptyButtonId);
            }
            if label.trim().is_empty() {
                return Err(RenderValidationError::EmptyButtonLabel);
            }
            Ok(())
        }
        Component::Group { title, children } => {
            check_opt_string(title)?;
            for child in children {
                validate_component(child)?;
            }
            Ok(())
        }
    }
}
