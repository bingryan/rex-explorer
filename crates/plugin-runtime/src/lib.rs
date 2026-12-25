pub mod contributions;
pub mod discovery;
pub mod error;
pub mod lifecycle;
pub mod manager;
pub mod permissions;
pub mod process;
pub mod rpc;

pub use contributions::{ContributionRegistry, RegisterError};
pub use discovery::{DiscoveredEntry, discover_plugins};
pub use error::{Result, RuntimeError};
pub use lifecycle::{Lifecycle, LifecycleError, PluginState};
pub use manager::{
    ContributionContext, DEFAULT_CONTRIBUTION_TIMEOUT, DiscoveryFailure, MAX_FACTS_PER_PLUGIN,
    MAX_SECTIONS_PER_PLUGIN, ManagedPlugin, PluginManager, PluginTimeouts, VIEW_ACTION_TIMEOUT,
    VIEW_FETCH_TIMEOUT, migrate_legacy_plugin_data, plugin_data_dir, prepare_plugin_data_dir,
};
pub use permissions::{
    AutoApprove, CapabilityCheckError, ConfirmationHook, DenyAll, PermissionPolicy,
    PrivilegedOperation,
};
pub use process::{ProcessHost, SpawnConfig};
pub use rpc::{CloseReason, RpcConnection, RpcOptions};
