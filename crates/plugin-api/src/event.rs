pub mod events {
    pub const PROJECT_OPENED: &str = "project.opened";
    pub const PROJECT_REGISTERED: &str = "project.registered";
    pub const PROJECT_REMOVED: &str = "project.removed";
}

pub fn is_known_event(name: &str) -> bool {
    matches!(
        name,
        events::PROJECT_OPENED | events::PROJECT_REGISTERED | events::PROJECT_REMOVED
    )
}
