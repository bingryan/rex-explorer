pub mod capability;
pub mod command;
pub mod contribution;
pub mod event;
pub mod manifest;
pub mod protocol;
pub mod ui;
pub mod view;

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
    ManifestContributions, Permissions, PluginInfo, SUPPORTED_API_VERSIONS, ValidationError,
    is_valid_env_passthrough_name, parse_manifest, validate_manifest_file,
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
pub use view::{
    ActionChoice, ActionConfirm, ActionInput, DEFAULT_VIEW_REFRESH_SECS, InstalledView,
    MAX_ACTION_CHOICES, MAX_VIEW_ACTIONS, MAX_VIEW_BADGES_PER_ROW, MAX_VIEW_ID_CHARS,
    MAX_VIEW_ROWS, MAX_VIEW_STRING_CHARS, MAX_VIEW_TITLE_CHARS, MIN_VIEW_REFRESH_SECS,
    PanePlacement, RESERVED_ACTION_KEYS, View, ViewAction, ViewActionArgs, ViewBadge, ViewContext,
    ViewDeclaration, ViewEffect, ViewGroup, ViewRemote, ViewRow, ViewTone, is_reserved_action_key,
    is_valid_view_id,
};
