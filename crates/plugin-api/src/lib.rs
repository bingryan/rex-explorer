pub mod capability;
pub mod command;
pub mod contribution;
pub mod event;
pub mod manifest;
pub mod protocol;
pub mod ui;

pub use capability::{is_known_method, methods, required_capability, Capability};
pub use command::PluginCommand;
pub use contribution::{
    validate_contributions, ActionContribution, Contribution, ContributionError,
    ContributionLifecycle, ContributionType, FactContribution, Placement, Refresh, RefreshStrategy,
    SectionContribution, SectionLine, SectionStatus, Visibility, MAX_ACTIONS_PER_PLUGIN,
    MAX_CONTRIBUTION_STRING_BYTES, MAX_FACT_PARTS, MAX_SECTION_LINES,
};
pub use event::is_known_event;
pub use manifest::{
    parse_manifest, validate_manifest_file, Capabilities, Entrypoint, Manifest,
    ManifestContributions, Permissions, PluginInfo, ValidationError, HOST_API_VERSION, HOST_NAME,
    HOST_VERSION,
};
pub use ui::{
    BadgeTone, Component, KeyValueItem, RenderOutput, RenderState, RenderValidationError,
    StatusKind, TextStyle, MAX_COMPONENT_COUNT, MAX_COMPONENT_DEPTH, MAX_COMPONENT_STRING_BYTES,
};
pub use protocol::{
    error_codes, HostInfo, InitializeParams, InitializePluginInfo, InitializeResult, Incoming,
    JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, PluginInfoResult, ProtocolError,
    JSONRPC_VERSION,
    MAX_MESSAGE_BYTES, MAX_PROTOCOL_STRIKES,
};
