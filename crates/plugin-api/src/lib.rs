pub mod capability;
pub mod command;
pub mod contribution;
pub mod event;
pub mod manifest;
pub mod protocol;
pub mod ui;

pub use capability::{Capability, is_known_method, methods, required_capability};
pub use command::PluginCommand;
pub use contribution::{
    ActionContribution, Contribution, ContributionError, ContributionLifecycle, ContributionType,
    FactContribution, MAX_ACTIONS_PER_PLUGIN, MAX_CONTRIBUTION_STRING_BYTES, MAX_FACT_PARTS,
    MAX_SECTION_LINES, Placement, Refresh, RefreshStrategy, SectionContribution, SectionLine,
    SectionStatus, Visibility, validate_contributions,
};
pub use event::is_known_event;
pub use manifest::{
    Capabilities, Entrypoint, HOST_API_VERSION, HOST_NAME, HOST_VERSION, Manifest,
    ManifestContributions, Permissions, PluginInfo, ValidationError, parse_manifest,
    validate_manifest_file,
};
pub use protocol::{
    HostInfo, Incoming, InitializeParams, InitializePluginInfo, InitializeResult, JSONRPC_VERSION,
    JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, MAX_MESSAGE_BYTES,
    MAX_PROTOCOL_STRIKES, PluginInfoResult, ProtocolError, error_codes,
};
pub use ui::{
    BadgeTone, Component, KeyValueItem, MAX_COMPONENT_COUNT, MAX_COMPONENT_DEPTH,
    MAX_COMPONENT_STRING_BYTES, RenderOutput, RenderState, RenderValidationError, StatusKind,
    TextStyle,
};
