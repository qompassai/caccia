//! The tool catalog: caccia's three read-only tools.
//!
//! Every tool fronts the local SearXNG instance and returns its
//! answer as data with provenance. Descriptions are kept tight:
//! the fleet's tools/list token budget is a real constraint
//! (a sibling server blew it once by verbosity).

use std::collections::BTreeMap;
use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

struct Spec {
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &'static [&'static str],
}

fn specs() -> Vec<Spec> {
    vec![
        Spec {
            name: "caccia_search",
            description: "Search the web through the local SearXNG instance. Returns result titles, URLs, snippets and the engine that produced each, plus the engines that did not answer and why. Results are unverified data with provenance, not facts. Default engine is bing (the engine measured answering from this host); name others in `engines` to ask them explicitly.",
            properties: json!({
                "query": {"type": "string", "description": "The search query."},
                "engines": {"type": "array", "items": {"type": "string"}, "description": "Engine names to ask (default: [\"bing\"])."},
                "categories": {"type": "string", "description": "SearXNG categories passthrough, comma-separated (e.g. \"general\", \"science\")."},
                "language": {"type": "string", "description": "Language code passthrough (e.g. \"en\")."},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 50, "description": "Cap on returned results (default 10)."},
                "page": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Result page (default 1)."}
            }),
            required: &["query"],
        },
        Spec {
            name: "caccia_engines",
            description: "List the engines the local SearXNG instance has registered, with enabled state and categories, as the instance itself reports them.",
            properties: json!({}),
            required: &[],
        },
        Spec {
            name: "caccia_health",
            description: "Check the local SearXNG instance: whether it answers, how long the call took, and whether the call had to wake the on-demand service.",
            properties: json!({}),
            required: &[],
        },
    ]
}

fn input_map(spec: &Spec) -> Arc<Map<String, Value>> {
    let mut map = Map::new();
    map.insert("type".to_string(), json!("object"));
    map.insert("properties".to_string(), spec.properties.clone());
    if !spec.required.is_empty() {
        map.insert("required".to_string(), json!(spec.required));
    }
    map.insert("additionalProperties".to_string(), json!(false));
    Arc::new(map)
}

pub fn tool_definitions() -> Vec<Tool> {
    specs()
        .iter()
        .map(|spec| {
            Tool::new(spec.name, spec.description, input_map(spec)).with_annotations(
                ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false)
                    .idempotent(true)
                    .open_world(true),
            )
        })
        .collect()
}

pub fn tool_names() -> Vec<&'static str> {
    specs().iter().map(|s| s.name).collect()
}

/// Kept for the catalog's own tests: name -> spec lookup without
/// building rmcp values.
fn spec_map() -> BTreeMap<&'static str, Spec> {
    specs().into_iter().map(|s| (s.name, s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_the_three_tools() {
        let names = tool_names();
        assert_eq!(
            names,
            vec!["caccia_search", "caccia_engines", "caccia_health"]
        );
        assert_eq!(tool_definitions().len(), 3);
    }

    #[test]
    fn every_input_schema_is_an_object_with_properties() {
        for (name, spec) in spec_map() {
            let map = input_map(&spec);
            assert_eq!(map["type"], json!("object"), "{name}");
            assert!(map.contains_key("properties"), "{name}");
        }
    }

    #[test]
    fn search_requires_query() {
        let map = spec_map();
        let search = map.get("caccia_search").expect("search spec");
        assert_eq!(search.required, &["query"]);
    }
}
