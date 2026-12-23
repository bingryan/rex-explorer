use rex_explorer_core::config::GlobalConfig;

#[test]
fn keybindings_table_parses_and_defaults_empty() {
    let cfg: GlobalConfig = toml::from_str(
        r#"
        [general]
        theme = "default"
        [keybindings]
        quit = "x"
        help = "h"
        "#,
    )
    .unwrap();
    assert_eq!(cfg.keybindings.get("quit").map(String::as_str), Some("x"));
    assert_eq!(cfg.keybindings.get("help").map(String::as_str), Some("h"));
    let default: GlobalConfig = toml::from_str("").unwrap();
    assert!(default.keybindings.is_empty());
    assert_eq!(default.general.theme, "auto");
}
