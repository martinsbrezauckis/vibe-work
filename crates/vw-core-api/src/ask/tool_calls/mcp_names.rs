//! Resolve Vibe's provided MCP route to the raw name of its configured tool.
//! Vibe 3.1.5 publishes `mcp_data_api.create_issue` but configures the permission under
//! `data-api_create-issue`; normalization and collision digests make string replacement unsafe.
//! This mapper uses the live MCP source catalogue. In Vibe 3.1.5 `runtime.tools`
//! is the native `ToolManager` catalogue and does not contain provided routes.
//! Called by `read_rules`; uncertainty is returned to the caller for conservative policy.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Resolution {
    /// The route is an enabled tool and has one raw Vibe config key.
    Exact { config_key: String, server: String },
    /// The route or catalogue cannot be paired safely. Apply any server rule conservatively.
    Unmapped { servers: Vec<String> },
    /// A built-in tool or Vibe Work's own MCP tool, handled elsewhere.
    NotProvided,
}

struct Source {
    name: String,
    /// All discovered names affect collision resolution, including disabled tools.
    tools: Vec<(String, bool)>,
}

fn name(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn sources(runtime: &Value) -> Vec<Source> {
    runtime["mcp"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|source| source["kind"] == "server")
        .filter_map(|source| {
            Some(Source {
                name: name(&source["name"])?.to_owned(),
                tools: source["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tool| {
                        Some((
                            name(&tool["name"])?.to_owned(),
                            tool["enabled"].as_bool() == Some(true),
                        ))
                    })
                    .collect(),
            })
        })
        .collect()
}

fn segment(raw: &str) -> String {
    let normalized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '$') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if normalized.is_empty() {
        "_".to_owned()
    } else {
        normalized
    }
}

fn identifier(raw: &str) -> String {
    let normalized = segment(raw);
    if normalized.as_bytes()[0].is_ascii_digit() {
        format!("_{normalized}")
    } else {
        normalized
    }
}

fn is_identifier(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'_' | b'$'))
        && bytes.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Vibe's `_unique_digest_name`: increase the digest prefix until it is unused.
fn digest_name(candidate: &str, hash: &str, used: &BTreeSet<String>) -> String {
    for length in 8..=hash.len() {
        let name = format!("{candidate}_{}", &hash[..length]);
        if !used.contains(&name) {
            return name;
        }
    }
    // SHA-256 collisions at every prefix would be a broken catalogue. The caller then finds no runtime route.
    format!("{candidate}_{hash}")
}

/// Vibe's `_resolve_normalized_names`, over one server's discovered raw tool names.
fn tool_names(source: &Source) -> BTreeMap<String, String> {
    let raw: BTreeSet<String> = source.tools.iter().map(|(name, _)| name.clone()).collect();
    let candidates: BTreeMap<_, _> = raw
        .iter()
        .map(|name| (name.clone(), identifier(name)))
        .collect();
    let mut owners = BTreeMap::<String, usize>::new();
    for candidate in candidates.values() {
        *owners.entry(candidate.clone()).or_default() += 1;
    }
    let (mut names, mut used) = (BTreeMap::new(), BTreeSet::new());
    for raw in &raw {
        let candidate = &candidates[raw];
        let programmatic = if is_identifier(raw) && raw == candidate {
            raw.clone()
        } else if owners[candidate] == 1 && !used.contains(candidate) {
            candidate.clone()
        } else {
            digest_name(candidate, &digest(raw.as_bytes()), &used)
        };
        used.insert(programmatic.clone());
        names.insert(raw.clone(), programmatic);
    }
    names
}

/// A digest-group candidate can grow past eight hex digits if another group claimed the first suffix.
fn group_digest_matches(route_group: &str, candidate: &str, hash: &str) -> bool {
    route_group
        .strip_prefix(candidate)
        .and_then(|tail| tail.strip_prefix('_'))
        .is_some_and(|tail| tail.len() >= 8 && tail.len() <= hash.len() && hash.starts_with(tail))
}

fn group_matches(group: &str, source: &Source, candidate_unique: bool) -> bool {
    let candidate = format!("mcp_{}", segment(&source.name));
    let hash = digest(format!("configured\0{}", source.name).as_bytes());
    (candidate_unique && group == candidate) || group_digest_matches(group, &candidate, &hash)
}

fn possible_server(route: &str, sources: &[Source]) -> Vec<String> {
    let group = route.split_once('.').map_or(route, |(group, _)| group);
    let matches: Vec<String> = sources
        .iter()
        .filter(|source| {
            let candidate = format!("mcp_{}", segment(&source.name));
            let hash = digest(format!("configured\0{}", source.name).as_bytes());
            group == candidate || group_digest_matches(group, &candidate, &hash)
        })
        .map(|source| source.name.clone())
        .collect();
    if matches.is_empty() {
        sources.iter().map(|source| source.name.clone()).collect()
    } else {
        matches
    }
}

fn connector_names(runtime: &Value) -> Vec<String> {
    runtime["mcp"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|source| source["kind"] == "connector")
        .filter_map(|source| name(&source["name"]).map(|name| format!("connector_{name}")))
        .collect()
}

fn all_servers(runtime: &Value) -> Vec<String> {
    sources(runtime)
        .into_iter()
        .map(|source| source.name)
        .chain(connector_names(runtime))
        .collect()
}

/// One route from the chat's latest Vibe `RuntimeSnapshot`. The caller may cache the snapshot's map.
/// `runtime.mcp.sources[].tools` holds raw names; Vibe does not publish its route table here.
pub(super) fn resolve(route: &str, runtime: &Value) -> Resolution {
    if route.starts_with("mcp_vw.") {
        return Resolution::NotProvided;
    }
    if route.starts_with("connector_") {
        // Connector raw IDs are absent from RuntimeSnapshot; its name map cannot be reconstructed here.
        let connectors = connector_names(runtime);
        return Resolution::Unmapped {
            servers: if connectors.is_empty() {
                all_servers(runtime)
            } else {
                connectors
            },
        };
    }
    if !route.starts_with("mcp_") {
        return Resolution::NotProvided;
    }
    let sources = sources(runtime);
    let fallback = || Resolution::Unmapped {
        servers: if sources.is_empty() {
            all_servers(runtime)
        } else {
            possible_server(route, &sources)
        },
    };
    let Some((route_group, route_tool)) = route.split_once('.') else {
        return fallback();
    };
    let mut matches = Vec::new();
    for source in &sources {
        let candidate = format!("mcp_{}", segment(&source.name));
        let unique = sources
            .iter()
            .filter(|other| format!("mcp_{}", segment(&other.name)) == candidate)
            .count()
            == 1;
        let names = tool_names(source);
        if !group_matches(route_group, source, unique) {
            continue;
        }
        for (raw, _) in source.tools.iter().filter(|(_, enabled)| *enabled) {
            let Some(programmatic) = names.get(raw) else {
                continue;
            };
            if route_tool == programmatic {
                matches.push((format!("{}_{raw}", source.name), source.name.clone()));
            }
        }
    }
    match matches.as_slice() {
        [(config_key, server)] => Resolution::Exact {
            config_key: config_key.clone(),
            server: server.clone(),
        },
        _ => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runtime(servers: &[(&str, &[&str])]) -> Value {
        json!({"mcp":{"sources":servers.iter().map(|(server, tools)| json!({
            "name":server,"kind":"server","tools":tools.iter().map(|tool|
                json!({"name":tool,"enabled":true})).collect::<Vec<_>>()
        })).collect::<Vec<_>>()},"tools":[{"name":"read_file"}]})
    }

    #[test]
    fn simple_alias_and_missing_route_are_distinct() {
        let state = runtime(&[("fixture", &["good", "other"])]);
        assert_eq!(
            resolve("mcp_fixture.good", &state),
            Resolution::Exact {
                config_key: "fixture_good".into(),
                server: "fixture".into()
            }
        );
        let missing = runtime(&[("fixture", &["other"])]);
        assert_eq!(
            resolve("mcp_fixture.good", &missing),
            Resolution::Unmapped {
                servers: vec!["fixture".into()]
            }
        );
        assert_eq!(
            resolve("mcp_unidentifiable.action", &state),
            Resolution::Unmapped {
                servers: vec!["fixture".into()]
            }
        );
        assert_eq!(
            resolve("mcp_fixture.no_such_tool", &state),
            Resolution::Unmapped {
                servers: vec!["fixture".into()]
            }
        );
        assert_eq!(
            resolve("file_system.write_file", &state),
            Resolution::NotProvided
        );
    }

    #[test]
    fn ambiguous_or_incomplete_catalogue_is_unmapped() {
        let duplicate = runtime(&[("same", &["tool"]), ("same", &["tool"])]);
        let hash = digest(b"configured\0same");
        assert_eq!(
            resolve(&format!("mcp_same_{}.tool", &hash[..8]), &duplicate),
            Resolution::Unmapped {
                servers: vec!["same".into(), "same".into()]
            }
        );
        let incomplete = json!({"mcp":{"sources":[
            {"name":"one","kind":"server","tools":[]},
            {"name":"two","kind":"server","tools":[]}
        ]},"tools":[{"name":"read_file"}]});
        assert_eq!(
            resolve("mcp_unmatched.tool", &incomplete),
            Resolution::Unmapped {
                servers: vec!["one".into(), "two".into()]
            }
        );
    }

    #[test]
    fn pinned_vibe_naming_parity_for_awkward_server_and_tool_names() {
        let Ok(python) = std::env::var("VIBE_PYTHON") else {
            eprintln!("VIBE_PYTHON absent: pinned naming parity requires the pinned runtime");
            return;
        };
        let pin = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/public/codegen/vibe.pin"
        ))
        .trim();
        let script = r"
import json
import sys
from types import SimpleNamespace as S
import vibe
from mistralai_vibe_local_harness.vibe._mcp_naming import _group_names, _tool_names
assert vibe.__version__ == sys.argv[1], vibe.__version__
cases = {
  'data-api': ['create-issue', 'create_issue', '9starts', 'café', 'cafe', 'a' * 120],
  'data_api': ['create-issue', 'create_issue', '$price', 'a' * 120],
  'unicode雪': ['snow', 'sn_ow', '雪'],
  'claimed': ['one'],
}
groups = _group_names([S(name=s) for s in sorted(cases)], {'mcp_claimed'})
out = {}
for server, raw_tools in cases.items():
  names = _tool_names(tuple(S(remote_name=t) for t in raw_tools))
  for raw, programmatic in names.items():
    out[f'{groups[server]}.{programmatic}'] = f'{server}_{raw}'
print(json.dumps(out, ensure_ascii=True))
";
        let output = std::process::Command::new(python)
            .arg("-c")
            .arg(script)
            .arg(pin)
            .output()
            .expect("run pinned Vibe naming function");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected: BTreeMap<String, String> = serde_json::from_slice(&output.stdout).unwrap();
        let servers: &[(&str, &[&str])] = &[
            (
                "data-api",
                &[
                    "create-issue",
                    "create_issue",
                    "9starts",
                    "café",
                    "cafe",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ],
            ),
            (
                "data_api",
                &[
                    "create-issue",
                    "create_issue",
                    "$price",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ],
            ),
            ("unicode雪", &["snow", "sn_ow", "雪"]),
            ("claimed", &["one"]),
        ];
        let state = runtime(servers);
        for (route, key) in expected {
            let server = servers
                .iter()
                .find_map(|(server, _)| key.starts_with(&format!("{server}_")).then_some(*server))
                .expect("the expected key has a server prefix");
            assert_eq!(
                resolve(&route, &state),
                Resolution::Exact {
                    config_key: key,
                    server: server.to_owned(),
                },
                "route {route}"
            );
        }
    }
}
