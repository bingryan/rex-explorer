use std::fmt;
use std::sync::Arc;

use rex_explorer_plugin_api::capability::{
    Capability, is_known_method, methods, required_capability,
};
use rex_explorer_plugin_api::manifest::Manifest;
use rex_explorer_plugin_api::protocol::{JsonRpcError, error_codes};

#[derive(Debug, Clone, PartialEq)]
pub enum CapabilityCheckError {
    CapabilityDenied {
        plugin_id: String,
        method: String,
        required: Capability,
    },
    UnknownMethod(String),
}

impl CapabilityCheckError {
    pub fn rpc_error(&self) -> JsonRpcError {
        match self {
            CapabilityCheckError::CapabilityDenied {
                plugin_id,
                method,
                required,
            } => JsonRpcError::new(
                error_codes::CAPABILITY_DENIED,
                format!(
                    "plugin {plugin_id} lacks capability {} required by {method}",
                    required.as_str()
                ),
            ),
            CapabilityCheckError::UnknownMethod(method) => JsonRpcError::new(
                error_codes::METHOD_NOT_FOUND,
                format!("unknown method: {method}"),
            ),
        }
    }
}

impl fmt::Display for CapabilityCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CapabilityCheckError::CapabilityDenied {
                plugin_id,
                method,
                required,
            } => write!(
                f,
                "capability denied: plugin {plugin_id} lacks {} required by {method}",
                required.as_str()
            ),
            CapabilityCheckError::UnknownMethod(method) => write!(f, "unknown method: {method}"),
        }
    }
}

impl std::error::Error for CapabilityCheckError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegedOperation {
    StartPlugin,
    ExecuteProjectAction { command_id: String },
}

pub trait ConfirmationHook: Send + Sync {
    fn confirm(&self, plugin_id: &str, op: &PrivilegedOperation) -> bool;
}

pub struct AutoApprove;

impl ConfirmationHook for AutoApprove {
    fn confirm(&self, _plugin_id: &str, _op: &PrivilegedOperation) -> bool {
        true
    }
}

pub struct DenyAll;

impl ConfirmationHook for DenyAll {
    fn confirm(&self, _plugin_id: &str, _op: &PrivilegedOperation) -> bool {
        false
    }
}

pub struct PermissionPolicy {
    hook: Arc<dyn ConfirmationHook>,
}

impl PermissionPolicy {
    pub fn auto_approve() -> Self {
        Self::with_hook(Arc::new(AutoApprove))
    }

    pub fn deny_all() -> Self {
        Self::with_hook(Arc::new(DenyAll))
    }

    pub fn with_hook(hook: Arc<dyn ConfirmationHook>) -> Self {
        Self { hook }
    }

    /// Validates method is known and manifest grants its required capability (free methods always allowed).
    pub fn check_call(
        &self,
        manifest: &Manifest,
        method: &str,
    ) -> Result<(), CapabilityCheckError> {
        if !is_known_method(method) {
            return Err(CapabilityCheckError::UnknownMethod(method.to_string()));
        }
        if let Some(required) = required_capability(method)
            && !manifest.capabilities.has(required)
        {
            return Err(CapabilityCheckError::CapabilityDenied {
                plugin_id: manifest.plugin.id.clone(),
                method: method.to_string(),
                required,
            });
        }
        Ok(())
    }

    /// Capability check for command.execute plus confirmation hook (ExecuteProjectAction with command_id from params, or "").
    pub fn check_command_execute(
        &self,
        manifest: &Manifest,
        params: &serde_json::Value,
    ) -> Result<(), CapabilityCheckError> {
        self.check_call(manifest, methods::COMMAND_EXECUTE)?;
        let command_id = params
            .get("command_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        if !self.hook.confirm(
            &manifest.plugin.id,
            &PrivilegedOperation::ExecuteProjectAction { command_id },
        ) {
            return Err(CapabilityCheckError::CapabilityDenied {
                plugin_id: manifest.plugin.id.clone(),
                method: methods::COMMAND_EXECUTE.to_string(),
                required: Capability::ProjectActions,
            });
        }
        Ok(())
    }

    pub fn check_start(&self, plugin_id: &str) -> bool {
        self.hook
            .confirm(plugin_id, &PrivilegedOperation::StartPlugin)
    }
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self::auto_approve()
    }
}

impl fmt::Debug for PermissionPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PermissionPolicy").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_plugin_api::manifest::{Capabilities, Entrypoint, PluginInfo};
    use std::sync::Mutex;

    fn manifest(id: &str, capabilities: Capabilities) -> Manifest {
        Manifest {
            plugin: PluginInfo {
                id: id.to_string(),
                name: "Test".to_string(),
                version: "0.1.0".to_string(),
                api_version: "1".to_string(),
                description: None,
                author: None,
                contributions: Default::default(),
                views: Vec::new(),
            },
            entrypoint: Entrypoint {
                command: "test-plugin".to_string(),
                args: vec![],
            },
            capabilities,
            permissions: Default::default(),
            env_passthrough: Vec::new(),
        }
    }

    #[test]
    fn free_methods_allowed_without_capabilities() {
        let policy = PermissionPolicy::auto_approve();
        let m = manifest("p", Capabilities::default());
        assert!(policy.check_call(&m, methods::INITIALIZE).is_ok());
        assert!(policy.check_call(&m, methods::SHUTDOWN).is_ok());
        assert!(policy.check_call(&m, methods::PLUGIN_GET_INFO).is_ok());
        assert!(
            policy
                .check_call(&m, methods::PLUGIN_GET_CAPABILITIES)
                .is_ok()
        );
    }

    #[test]
    fn capability_denied_maps_to_32000() {
        let policy = PermissionPolicy::auto_approve();
        let m = manifest("p", Capabilities::default());
        let err = policy.check_call(&m, methods::PROJECT_GET).unwrap_err();
        assert_eq!(
            err,
            CapabilityCheckError::CapabilityDenied {
                plugin_id: "p".to_string(),
                method: "project.get".to_string(),
                required: Capability::ProjectMetadata,
            }
        );
        assert_eq!(err.rpc_error().code, error_codes::CAPABILITY_DENIED);
        assert_eq!(err.rpc_error().code, -32000);
    }

    #[test]
    fn unknown_method_maps_to_32601() {
        let policy = PermissionPolicy::auto_approve();
        let m = manifest("p", Capabilities::default());
        let err = policy.check_call(&m, "no.such.method").unwrap_err();
        assert_eq!(
            err,
            CapabilityCheckError::UnknownMethod("no.such.method".to_string())
        );
        assert_eq!(err.rpc_error().code, error_codes::METHOD_NOT_FOUND);
    }

    #[test]
    fn manifest_capabilities_are_authority() {
        let policy = PermissionPolicy::auto_approve();
        let m = manifest(
            "p",
            Capabilities {
                project_metadata: true,
                ..Default::default()
            },
        );
        assert!(policy.check_call(&m, methods::PROJECT_GET).is_ok());
        assert!(policy.check_call(&m, methods::PROJECT_LIST).is_ok());
        assert!(policy.check_call(&m, methods::COMMAND_EXECUTE).is_err());
    }

    #[test]
    fn deny_all_blocks_start_and_command_execute() {
        let policy = PermissionPolicy::deny_all();
        assert!(!policy.check_start("p"));
        let m = manifest(
            "p",
            Capabilities {
                project_actions: true,
                ..Default::default()
            },
        );
        let err = policy
            .check_command_execute(&m, &serde_json::json!({"command_id": "c"}))
            .unwrap_err();
        assert!(matches!(err, CapabilityCheckError::CapabilityDenied { .. }));
        assert_eq!(err.rpc_error().code, -32000);
    }

    #[test]
    fn capability_checked_before_confirmation_hook() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        struct Recording(Arc<Mutex<Vec<String>>>);
        impl ConfirmationHook for Recording {
            fn confirm(&self, plugin_id: &str, op: &PrivilegedOperation) -> bool {
                self.0.lock().unwrap().push(format!("{plugin_id}:{op:?}"));
                true
            }
        }
        let policy = PermissionPolicy::with_hook(Arc::new(Recording(calls.clone())));
        let m = manifest("p", Capabilities::default());
        let err = policy
            .check_command_execute(&m, &serde_json::json!({"command_id": "c"}))
            .unwrap_err();
        assert!(matches!(err, CapabilityCheckError::CapabilityDenied { .. }));
        assert!(calls.lock().unwrap().is_empty());

        let m = manifest(
            "p",
            Capabilities {
                project_actions: true,
                ..Default::default()
            },
        );
        assert!(
            policy
                .check_command_execute(&m, &serde_json::json!({"command_id": "c"}))
                .is_ok()
        );
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            ["p:ExecuteProjectAction { command_id: \"c\" }"]
        );
    }

    #[test]
    fn auto_approve_allows_start_and_execute() {
        let policy = PermissionPolicy::auto_approve();
        assert!(policy.check_start("p"));
        let m = manifest(
            "p",
            Capabilities {
                project_actions: true,
                ..Default::default()
            },
        );
        // command_id missing -> defaults to ""
        assert!(
            policy
                .check_command_execute(&m, &serde_json::json!({}))
                .is_ok()
        );
    }
}
