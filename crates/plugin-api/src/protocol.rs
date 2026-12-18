use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const JSONRPC_VERSION: &str = "2.0";
pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
pub const INIT_TIMEOUT_SECS: u64 = 30;
pub const MAX_PROTOCOL_STRIKES: u32 = 3;

pub mod error_codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const CAPABILITY_DENIED: i64 = -32000;
    pub const MANIFEST_INVALID: i64 = -32001;
    pub const TIMEOUT: i64 = -32002;
    pub const PLUGIN_UNAVAILABLE: i64 = -32003;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(Value::from(id)),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(Value::from(id)),
            result: None,
            error: Some(JsonRpcError::new(code, message)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        result: Result<Value, JsonRpcError>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Request {
        id: Value,
        method: String,
        params: Option<Value>,
    },
}

impl Incoming {
    /// Parse ONE stdout line. Rejects: non-JSON, missing/wrong jsonrpc, no method and no id,
    /// response with both result and error or neither. `id` on responses must be an integer >= 0.
    /// Notification/request with `id: null` is treated as a notification when `method` is present.
    pub fn parse_line(line: &str) -> Result<Incoming, ProtocolError> {
        let value: Value =
            serde_json::from_str(line).map_err(|e| ProtocolError::MalformedJson(e.to_string()))?;
        let obj = value
            .as_object()
            .ok_or_else(|| ProtocolError::Invalid("message must be a JSON object".into()))?;

        match obj.get("jsonrpc") {
            Some(Value::String(v)) if v == JSONRPC_VERSION => {}
            Some(other) => {
                return Err(ProtocolError::Invalid(format!(
                    "unsupported jsonrpc version: {other}"
                )));
            }
            None => return Err(ProtocolError::Invalid("missing jsonrpc field".into())),
        }

        if let Some(method_val) = obj.get("method") {
            let method = method_val
                .as_str()
                .ok_or_else(|| ProtocolError::Invalid("method must be a string".into()))?
                .to_string();
            if obj.contains_key("result") || obj.contains_key("error") {
                return Err(ProtocolError::Invalid(
                    "message cannot contain both method and result/error".into(),
                ));
            }
            let params = obj.get("params").cloned();
            let id = match obj.get("id") {
                None | Some(Value::Null) => None,
                Some(id) => Some(id.clone()),
            };
            return Ok(match id {
                Some(id) => Incoming::Request { id, method, params },
                None => Incoming::Notification { method, params },
            });
        }

        // Response: requires integer id >= 0, and exactly one of result/error.
        let id_val = match obj.get("id") {
            Some(v) if !v.is_null() => v,
            _ => {
                return Err(ProtocolError::Invalid(
                    "message has no method and no id".into(),
                ));
            }
        };
        let id = match id_val.as_u64() {
            Some(id) => id,
            None => {
                return Err(ProtocolError::Invalid(
                    "response id must be an integer >= 0".into(),
                ));
            }
        };

        let result_present = obj.contains_key("result");
        let error_present = obj.contains_key("error");
        if result_present == error_present {
            return Err(ProtocolError::Invalid(
                "response must contain exactly one of result or error".into(),
            ));
        }

        if let Some(err_val) = obj.get("error") {
            let err: JsonRpcError = serde_json::from_value(err_val.clone())
                .map_err(|e| ProtocolError::Invalid(format!("invalid error object: {e}")))?;
            Ok(Incoming::Response {
                id,
                result: Err(err),
            })
        } else {
            Ok(Incoming::Response {
                id,
                result: Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
            })
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ProtocolError {
    #[error("malformed JSON: {0}")]
    MalformedJson(String),
    #[error("invalid JSON-RPC: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitializeParams {
    pub api_version: String,
    pub host: HostInfo,
}

/// Plugin identity reported by `initialize` per docs/plugin-api.md §4:
/// only `id`, `name`, `version` — `api_version` is at the top level, not here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitializePluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitializeResult {
    pub api_version: String,
    pub plugin: InitializePluginInfo,
}

/// Result shape of `plugin.get_info` per docs/plugin-api.md §4.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginInfoResult {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
}
