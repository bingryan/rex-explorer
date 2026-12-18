pub mod contributions;
pub mod discovery;
pub mod error;
pub mod lifecycle;
pub mod manager;
pub mod permissions;
pub mod process;
pub mod rpc;

pub use contributions::{ContributionRegistry, RegisterError};
pub use discovery::{discover_plugins, DiscoveredEntry};
pub use error::{Result, RuntimeError};
pub use lifecycle::{Lifecycle, LifecycleError, PluginState};
pub use manager::{
    ContributionContext, DiscoveryFailure, ManagedPlugin, PluginManager, PluginTimeouts,
    DEFAULT_CONTRIBUTION_TIMEOUT, MAX_FACTS_PER_PLUGIN, MAX_SECTIONS_PER_PLUGIN,
};
pub use permissions::{
    AutoApprove, CapabilityCheckError, ConfirmationHook, DenyAll, PermissionPolicy,
    PrivilegedOperation,
};
pub use process::{ProcessHost, SpawnConfig};
pub use rpc::{CloseReason, RpcConnection, RpcOptions};
