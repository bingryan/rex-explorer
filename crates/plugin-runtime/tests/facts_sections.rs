//! Runtime fact/section collection (plan Task 2.1 step 2, Review Focus 3).
//!
//! A plugin that stalls past its per-plugin budget must contribute nothing and
//! must not disturb the other plugins' facts — the collection itself returns
//! normally. Ordering is priority-then-id, identical on every run.

use std::path::Path;
use std::time::{Duration, Instant};

use rex_explorer_plugin_api::manifest::{
    Capabilities, Entrypoint, Manifest, Permissions, PluginInfo,
};
use rex_explorer_plugin_api::{ManifestContributions, SectionStatus};
use rex_explorer_plugin_runtime::{
    ContributionContext, PluginManager, PluginState, PluginTimeouts,
};
use serde_json::{Value, json};

const MOCK: &str = env!("CARGO_BIN_EXE_mock-plugin");

fn timeouts() -> PluginTimeouts {
    PluginTimeouts {
        initialize: Duration::from_millis(1000),
        shutdown: Duration::from_millis(400),
        default_request: Duration::from_millis(1000),
        contribution: Duration::from_millis(300),
    }
}

/// Mock plugin manifest. `env` values are injected through `env KEY=VALUE ...`
/// so tests never mutate the host process environment.
fn manifest(id: &str, env: &[(&str, String)], facts: &[&str], sections: &[&str]) -> Manifest {
    let mut args: Vec<String> = env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    args.push(format!("MOCK_PLUGIN_ID={id}"));
    args.push(MOCK.to_string());
    Manifest {
        plugin: PluginInfo {
            id: id.to_string(),
            name: format!("Test {id}"),
            version: "0.1.0".to_string(),
            api_version: "1".to_string(),
            description: None,
            author: None,
            contributions: ManifestContributions {
                facts: facts.iter().map(|id| id.to_string()).collect(),
                sections: sections.iter().map(|id| id.to_string()).collect(),
                ..Default::default()
            },
            views: Vec::new(),
        },
        entrypoint: Entrypoint {
            command: "env".to_string(),
            args,
        },
        capabilities: Capabilities {
            ui_contributions: true,
            ..Default::default()
        },
        permissions: Permissions::default(),
        env_passthrough: Vec::new(),
    }
}

fn toml_literal(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    )
}

fn write_plugin(dir: &Path, manifest: &Manifest) {
    let plugin_dir = dir.join(&manifest.plugin.id);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let list = |items: &[String]| {
        items
            .iter()
            .map(|item| toml_literal(item))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let contributions = &manifest.plugin.contributions;
    let toml = format!(
        r#"[plugin]
id = "{}"
name = "{}"
version = "{}"
api_version = "{}"

[entrypoint]
command = "{}"
args = [{}]

[capabilities]
ui_contributions = true

[plugin.contributions]
facts = [{}]
sections = [{}]
"#,
        manifest.plugin.id,
        manifest.plugin.name,
        manifest.plugin.version,
        manifest.plugin.api_version,
        manifest.entrypoint.command,
        manifest
            .entrypoint
            .args
            .iter()
            .map(|a| toml_literal(a))
            .collect::<Vec<_>>()
            .join(", "),
        list(&contributions.facts),
        list(&contributions.sections),
    );
    std::fs::write(plugin_dir.join("plugin.toml"), toml).unwrap();
}

fn manager_with(plugins: &[Manifest]) -> (tempfile::TempDir, PluginManager) {
    let tmp = tempfile::tempdir().unwrap();
    for manifest in plugins {
        write_plugin(tmp.path(), manifest);
    }
    let mut manager = PluginManager::new().with_timeouts(timeouts());
    assert_eq!(manager.discover(tmp.path()), plugins.len());
    (tmp, manager)
}

fn context() -> ContributionContext {
    ContributionContext {
        project_id: Some("p-1".to_string()),
        name: Some("sandx".to_string()),
        root_path: Some("/tmp/sandx".to_string()),
    }
}

fn facts(value: &Value) -> (&'static str, String) {
    ("MOCK_PLUGIN_FACTS_JSON", value.to_string())
}

fn sections(value: &Value) -> (&'static str, String) {
    ("MOCK_PLUGIN_SECTIONS_JSON", value.to_string())
}

// ---------------------------------------------------------------- facts

#[tokio::test]
async fn facts_from_multiple_plugins_merge_in_priority_order() {
    let alpha_env = facts(&json!([
        { "id": "alpha.slow", "subtitle_parts": ["a2"], "priority": 20 },
        { "id": "alpha.fast", "subtitle_parts": ["a1"], "priority": 5 }
    ]));
    let beta_env = facts(&json!([
        { "id": "beta.mid", "detail_parts": ["b1"], "priority": 10 },
        // Same priority as alpha.slow: id breaks the tie deterministically.
        { "id": "alpha.tie", "subtitle_parts": ["a3"], "priority": 20 }
    ]));
    let (_tmp, mut manager) = manager_with(&[
        manifest(
            "alpha",
            &[("MOCK_PLUGIN_MODE", "ok".into()), alpha_env],
            &["alpha.slow"],
            &[],
        ),
        manifest(
            "beta",
            &[("MOCK_PLUGIN_MODE", "ok".into()), beta_env],
            &["beta.mid"],
            &[],
        ),
    ]);
    manager.start("alpha").await.unwrap();
    manager.start("beta").await.unwrap();

    let collected = manager.collect_facts(&context()).await;
    let ids: Vec<&str> = collected.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["alpha.fast", "beta.mid", "alpha.slow", "alpha.tie"]);
    assert_eq!(collected[0].subtitle_parts, ["a1"]);
    assert_eq!(collected[1].detail_parts, ["b1"]);

    // Repeat: identical order (deterministic merge).
    let again: Vec<String> = manager
        .collect_facts(&context())
        .await
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(again, ids);
}

#[tokio::test]
async fn slow_plugin_times_out_with_empty_facts_and_other_facts_intact() {
    let good_env = facts(&json!([
        { "id": "good.branch", "subtitle_parts": ["main"], "priority": 10 }
    ]));
    let (_tmp, mut manager) = manager_with(&[
        manifest(
            "slow",
            &[
                ("MOCK_PLUGIN_MODE", "ok".into()),
                ("MOCK_PLUGIN_HANG_METHOD", "get_facts".into()),
            ],
            &["slow.fact"],
            &[],
        ),
        manifest(
            "good",
            &[("MOCK_PLUGIN_MODE", "ok".into()), good_env],
            &["good.branch"],
            &[],
        ),
    ]);
    manager.start("slow").await.unwrap();
    manager.start("good").await.unwrap();

    let started = Instant::now();
    let collected = manager.collect_facts(&context()).await;
    let elapsed = started.elapsed();

    // Collection itself succeeds; only the stalled plugin's facts are missing.
    assert_eq!(collected.len(), 1, "got {collected:?}");
    assert_eq!(collected[0].id, "good.branch");
    assert!(
        elapsed >= Duration::from_millis(250),
        "timeout not applied: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "collection blocked too long: {elapsed:?}"
    );

    // A slow fact must never take the plugin down (V3 §12).
    assert_eq!(manager.state("slow").unwrap(), &PluginState::Active);
    assert_eq!(manager.state("good").unwrap(), &PluginState::Active);
}

#[tokio::test]
async fn invalid_and_malformed_facts_are_dropped_without_failing_others() {
    let env = facts(&json!([
        { "id": "ok.one", "subtitle_parts": ["x"], "priority": 1 },
        { "id": "-bad id", "subtitle_parts": ["y"], "priority": 2 },
        { "id": 42 },
        "not an object"
    ]));
    let (_tmp, mut manager) = manager_with(&[manifest(
        "picky",
        &[("MOCK_PLUGIN_MODE", "ok".into()), env],
        &["ok.one"],
        &[],
    )]);
    manager.start("picky").await.unwrap();

    let collected = manager.collect_facts(&context()).await;
    let ids: Vec<&str> = collected.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["ok.one"]);
    assert_eq!(manager.state("picky").unwrap(), &PluginState::Active);
}

#[tokio::test]
async fn plugin_without_declared_facts_is_never_called() {
    // The mock exits if it ever receives get_facts; it must stay Active, which
    // proves the runtime only collects from manifests that declare facts.
    let (_tmp, mut manager) = manager_with(&[manifest(
        "quiet",
        &[
            ("MOCK_PLUGIN_MODE", "ok".into()),
            ("MOCK_PLUGIN_EXIT_ON_METHOD", "get_facts".into()),
        ],
        &[],
        &[],
    )]);
    manager.start("quiet").await.unwrap();

    assert!(manager.collect_facts(&context()).await.is_empty());
    assert_eq!(manager.state("quiet").unwrap(), &PluginState::Active);

    std::thread::sleep(Duration::from_millis(50));
    manager.check_health().await;
    assert_eq!(manager.state("quiet").unwrap(), &PluginState::Active);
}

#[tokio::test]
async fn per_plugin_timeout_override_is_honoured() {
    let (_tmp, mut manager) = manager_with(&[manifest(
        "slow",
        &[
            ("MOCK_PLUGIN_MODE", "ok".into()),
            ("MOCK_PLUGIN_HANG_METHOD", "get_facts".into()),
        ],
        &["slow.fact"],
        &[],
    )]);
    manager = manager.with_contribution_timeout("slow", Duration::from_millis(100));
    manager.start("slow").await.unwrap();

    let started = Instant::now();
    assert!(manager.collect_facts(&context()).await.is_empty());
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(80), "{elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(2500),
        "override ignored: {elapsed:?}"
    );
}

// ---------------------------------------------------------------- sections

#[tokio::test]
async fn sections_merge_order_and_status_variants() {
    let git_env = sections(&json!([
        {
            "id": "git.repositories",
            "title": "Git",
            "priority": 20,
            "lines": [
                { "label": "control-api", "value": "2 modified", "status": "warning" },
                { "label": "node-agent", "value": "clean", "status": "ok" }
            ]
        }
    ]));
    let docker_env = sections(&json!([
        {
            "id": "docker.containers",
            "title": "Docker",
            "priority": 10,
            "lines": [{ "label": "running", "value": "3" }]
        }
    ]));
    let (_tmp, mut manager) = manager_with(&[
        manifest(
            "git",
            &[("MOCK_PLUGIN_MODE", "ok".into()), git_env],
            &[],
            &["git.repositories"],
        ),
        manifest(
            "docker",
            &[("MOCK_PLUGIN_MODE", "ok".into()), docker_env],
            &[],
            &["docker.containers"],
        ),
    ]);
    manager.start("git").await.unwrap();
    manager.start("docker").await.unwrap();

    let collected = manager.collect_sections(&context()).await;
    let titles: Vec<&str> = collected.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Docker", "Git"], "priority ascending");

    let git = collected
        .iter()
        .find(|s| s.id == "git.repositories")
        .unwrap();
    assert_eq!(git.lines[0].status, Some(SectionStatus::Warning));
    assert_eq!(git.lines[1].status, Some(SectionStatus::Ok));
    assert_eq!(collected[0].lines[0].status, None);
}

#[tokio::test]
async fn slow_plugin_times_out_with_empty_sections_and_other_sections_intact() {
    let good_env = sections(&json!([
        { "id": "good.section", "title": "Good", "priority": 1, "lines": [] }
    ]));
    let (_tmp, mut manager) = manager_with(&[
        manifest(
            "slow",
            &[
                ("MOCK_PLUGIN_MODE", "ok".into()),
                ("MOCK_PLUGIN_HANG_METHOD", "get_sections".into()),
            ],
            &[],
            &["slow.section"],
        ),
        manifest(
            "good",
            &[("MOCK_PLUGIN_MODE", "ok".into()), good_env],
            &[],
            &["good.section"],
        ),
    ]);
    manager.start("slow").await.unwrap();
    manager.start("good").await.unwrap();

    let collected = manager.collect_sections(&context()).await;
    let ids: Vec<&str> = collected.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["good.section"]);
    assert_eq!(manager.state("slow").unwrap(), &PluginState::Active);
}

#[tokio::test]
async fn stopped_and_unstarted_plugins_contribute_nothing() {
    let env = facts(&json!([{ "id": "p.fact", "priority": 1 }]));
    let (_tmp, mut manager) = manager_with(&[manifest(
        "p",
        &[("MOCK_PLUGIN_MODE", "ok".into()), env],
        &["p.fact"],
        &[],
    )]);
    // Never started: discovered/validated, so the collection skips it cleanly.
    assert!(manager.collect_facts(&context()).await.is_empty());

    manager.start("p").await.unwrap();
    assert_eq!(manager.collect_facts(&context()).await.len(), 1);
    manager.stop("p").await.unwrap();
    assert!(manager.collect_facts(&context()).await.is_empty());
}
