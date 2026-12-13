//! The one-way dependency rule, enforced (§3).
//!
//! > **Hard rule, CI-enforced:** the renderer and UI crates must not depend on any
//! > adapter crate. If `sem-ui` can `use sem_html::*`, the architecture has already
//! > failed.
//!
//! This test reads the actual dependency graph from `cargo metadata`, so it cannot be
//! satisfied by good intentions or by a comment. Adding `sem-html` to `sem-ui`'s
//! dependencies fails the build.

use std::collections::{HashMap, HashSet};
use std::process::Command;

/// The adapters: crates that know a source format.
const ADAPTERS: &[&str] = &["sem-html", "sem-pdf", "sem-doc"];

/// Crates that must never see an adapter.
const FORMAT_BLIND: &[&str] = &[
    "sem-ui",
    "sem-text",
    "sem-core",
    "sem-classify",
    "sem-store",
];

/// The workspace root package exists only to host these tests, so by construction it
/// depends on everything. Excluding it keeps the rules about the real crates meaningful.
const TEST_HARNESS: &str = "tbro-tests";

/// Direct dependencies of each workspace crate.
fn workspace_graph() -> HashMap<String, HashSet<String>> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .expect("cargo metadata should run");
    assert!(output.status.success(), "cargo metadata failed");

    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata should emit JSON");
    let packages = json["packages"].as_array().expect("packages array");

    let names: HashSet<String> = packages
        .iter()
        .filter_map(|p| p["name"].as_str().map(str::to_string))
        .collect();

    let mut graph = HashMap::new();
    for p in packages {
        let name = p["name"].as_str().unwrap_or_default().to_string();
        let deps: HashSet<String> = p["dependencies"]
            .as_array()
            .map(|d| {
                d.iter()
                    .filter_map(|x| x["name"].as_str())
                    // Only workspace crates matter here.
                    .filter(|n| names.contains(*n))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        graph.insert(name, deps);
    }
    graph
}

/// Everything a crate depends on, directly or not.
fn transitive(graph: &HashMap<String, HashSet<String>>, start: &str) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut stack = vec![start.to_string()];
    while let Some(cur) = stack.pop() {
        let Some(deps) = graph.get(&cur) else {
            continue;
        };
        for d in deps {
            if seen.insert(d.clone()) {
                stack.push(d.clone());
            }
        }
    }
    seen
}

#[test]
fn the_ui_never_depends_on_an_adapter() {
    // The rule is about what a crate can *name*, not about what is reachable through the
    // graph. §3's own dependency order is `sem-core ← adapters ← sem-classify ← sem-engine
    // ← sem-ui`, so the UI reaches the adapters transitively *through the engine* by
    // design. What must never happen is `sem-ui` naming an adapter — that is the line the
    // brief draws: "If `sem-ui` can `use sem_html::*`, the architecture has already
    // failed."
    let graph = workspace_graph();
    for crate_name in FORMAT_BLIND {
        let direct = graph.get(*crate_name).cloned().unwrap_or_default();
        for adapter in ADAPTERS {
            assert!(
                !direct.contains(*adapter),
                "{crate_name} lists {adapter} as a dependency. The renderer must know only \
                 the semantic tree (§3); if it can name an adapter, the one internal model \
                 is no longer the only interface."
            );
        }
    }
}

#[test]
fn no_format_blind_crate_mentions_an_adapter_in_its_source() {
    // The dependency check above can be satisfied while a `path` dependency or a
    // re-export sneaks a type through. This reads the source.
    for crate_name in FORMAT_BLIND {
        let dir = std::path::Path::new("crates").join(crate_name).join("src");
        if !dir.exists() {
            continue;
        }
        for file in rust_files(&dir) {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            for adapter in ADAPTERS {
                let module = adapter.replace('-', "_");
                let used = text
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .any(|l| {
                        l.contains(&format!("{module}::")) || l.contains(&format!("use {module}"))
                    });
                assert!(
                    !used,
                    "{} names {module}. The renderer must not know what produced the tree.",
                    file.display()
                );
            }
        }
    }
}

/// Every `.rs` file under a directory.
fn rust_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            out.extend(rust_files(&path));
        } else if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("rs"))
        {
            out.push(path);
        }
    }
    out
}

#[test]
fn dependency_direction_is_one_way() {
    // §3: sem-core ← adapters ← sem-classify ← sem-engine ← sem-ui.
    let graph = workspace_graph();

    // Nothing may depend on the engine except the UI and the binary.
    for (name, deps) in &graph {
        if name == TEST_HARNESS {
            continue;
        }
        if deps.contains("sem-engine") {
            assert!(
                // `xtask` drives the whole pipeline for the classification report and the
                // memory benchmark, which is the same position the binary is in.
                matches!(name.as_str(), "sem-ui" | "tbro" | "xtask"),
                "{name} depends on sem-engine; only the UI, the binary, and xtask may."
            );
        }
    }

    // The core depends on nothing in the workspace.
    let core = transitive(&graph, "sem-core");
    assert!(
        core.is_empty(),
        "sem-core must depend on no workspace crate, found {core:?}"
    );

    // sem-text depends only on the core.
    let text: HashSet<String> = transitive(&graph, "sem-text");
    assert_eq!(
        text,
        HashSet::from(["sem-core".to_string()]),
        "sem-text must depend only on sem-core"
    );
}

#[test]
fn adapters_do_not_depend_on_each_other() {
    // Each adapter converts one source format. An adapter reaching into another is the
    // first step toward a second, divergent pipeline.
    let graph = workspace_graph();
    for adapter in ADAPTERS {
        let deps = transitive(&graph, adapter);
        for other in ADAPTERS {
            if adapter == other {
                continue;
            }
            assert!(
                !deps.contains(*other),
                "{adapter} depends on {other}; adapters must be independent."
            );
        }
    }
}

#[test]
fn the_classifier_does_not_depend_on_an_adapter() {
    // §9 requires classification from structural evidence in the *semantic tree*. If it
    // could see the DOM, hostname-free classification would be an honour system.
    let graph = workspace_graph();
    let deps = transitive(&graph, "sem-classify");
    for adapter in ADAPTERS {
        assert!(
            !deps.contains(*adapter),
            "sem-classify depends on {adapter}; it must classify the tree, not the source."
        );
    }
}

#[test]
fn the_network_layer_does_not_depend_on_persistence() {
    // The cookie jar exports records; the engine hands them to the store. Wiring them
    // directly would make the jar untestable without a database.
    let graph = workspace_graph();
    let deps = transitive(&graph, "sem-net");
    assert!(
        !deps.contains("sem-store"),
        "sem-net depends on sem-store; the network layer must not reach into persistence."
    );
}

#[test]
fn every_workspace_crate_is_accounted_for() {
    // A new crate should be classified deliberately, not slip past these rules unnoticed.
    let graph = workspace_graph();
    let known: HashSet<&str> = [
        "sem-core",
        "sem-text",
        "sem-net",
        "sem-html",
        "sem-pdf",
        "sem-doc",
        "sem-classify",
        "sem-store",
        "sem-config",
        "sem-engine",
        "sem-ui",
        "sem-plugin",
        "tbro",
        "xtask",
        TEST_HARNESS,
    ]
    .into_iter()
    .collect();

    for name in graph.keys() {
        assert!(
            known.contains(name.as_str()),
            "{name} is a new workspace crate. Add it to tests/architecture.rs and decide \
             where it sits in the dependency order."
        );
    }
}
