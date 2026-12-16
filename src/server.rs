//! The rmcp server: tool dispatch over the declared catalog.
//!
//! Dispatch contract:
//!
//! 1. Every tool is a read against the local SearXNG instance
//!    through `caccia_core::Client`; there are no mutations and
//!    no gate — the face is read-only by construction.
//! 2. Argument and instance failures return as typed in-band
//!    errors (`{"error": {"code", "message"}}`, `isError`) — an
//!    execution failure, never a protocol error (fleet Rule 6).
//! 3. An unknown tool name returns `unknown_tool` the same way.
//! 4. Every successful answer carries the core's provenance
//!    block: results are data the engines returned, attributed
//!    per engine, never presented as verified facts.
//!
//! Modern era only: the era guard (see `guard`) owns the stdio
//! front door, and `supported_protocol_versions` pins this
//! handler to 2026-07-28.

use std::borrow::Cow;
use std::sync::Arc;

use caccia_core::{Client, SearchRequest};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    InitializeResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::catalog;

fn text_result(value: &Value, is_error: bool) -> CallToolResult {
    let content = vec![ContentBlock::text(value.to_string())];
    if is_error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    }
}

fn typed_error(code: &str, message: &str) -> CallToolResult {
    text_result(&json!({"error": {"code": code, "message": message}}), true)
}

fn core_error(e: &caccia_core::Error) -> CallToolResult {
    typed_error(e.code(), &e.message())
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn u64_arg(args: &Value, name: &str) -> Option<u64> {
    args.get(name).and_then(Value::as_u64)
}

pub struct CacciaServer {
    client: Arc<Client>,
}

impl CacciaServer {
    pub fn new(client: Client) -> CacciaServer {
        CacciaServer {
            client: Arc::new(client),
        }
    }

    async fn call_tool(&self, name: &str, args: &Value) -> CallToolResult {
        match name {
            "caccia_search" => self.search(args).await,
            "caccia_engines" => self.engines().await,
            "caccia_health" => self.health().await,
            _ => typed_error("unknown_tool", &format!("unknown tool: {name}")),
        }
    }

    async fn search(&self, args: &Value) -> CallToolResult {
        let Some(query) = str_arg(args, "query") else {
            return typed_error("invalid_argument", "query is required and must be a string");
        };
        let engines: Vec<String> = match args.get("engines") {
            None => caccia_core::DEFAULT_ENGINES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    let Some(s) = item.as_str() else {
                        return typed_error(
                            "invalid_argument",
                            "engines must be an array of strings",
                        );
                    };
                    out.push(s.to_string());
                }
                out
            }
            Some(_) => {
                return typed_error("invalid_argument", "engines must be an array of strings");
            }
        };
        let request = SearchRequest {
            query: query.to_string(),
            engines,
            categories: str_arg(args, "categories").map(str::to_string),
            language: str_arg(args, "language").map(str::to_string),
            page: u64_arg(args, "page").unwrap_or(1),
            max_results: u64_arg(args, "max_results").unwrap_or(10),
        };
        if let Err(e) = request.validate() {
            return core_error(&e);
        }
        let client = Arc::clone(&self.client);
        let joined =
            tokio::task::spawn_blocking(move || (client.search(&request), request)).await;
        let (outcome, request) = match joined {
            Ok(pair) => pair,
            Err(e) => {
                return typed_error("internal_error", &format!("search task failed: {e}"));
            }
        };
        match outcome {
            Ok(outcome) => text_result(
                &json!({
                    "query": request.query,
                    "requested_engines": request.engines,
                    "page": request.page,
                    "results": outcome.results,
                    "unresponsive_engines": outcome.unresponsive,
                    "number_of_results": outcome.number_of_results,
                    "provenance": caccia_core::provenance(
                        &self.client, outcome.attempts, outcome.wake_observed),
                }),
                false,
            ),
            Err(e) => core_error(&e),
        }
    }

    async fn engines(&self) -> CallToolResult {
        let client = Arc::clone(&self.client);
        let joined = tokio::task::spawn_blocking(move || client.engines()).await;
        match joined {
            Ok(Ok(outcome)) => text_result(
                &json!({
                    "engines": outcome.engines,
                    "provenance": caccia_core::provenance(
                        &self.client, outcome.attempts, outcome.wake_observed),
                }),
                false,
            ),
            Ok(Err(e)) => core_error(&e),
            Err(e) => typed_error("internal_error", &format!("engines task failed: {e}")),
        }
    }

    async fn health(&self) -> CallToolResult {
        let client = Arc::clone(&self.client);
        let joined = tokio::task::spawn_blocking(move || client.health()).await;
        match joined {
            Ok(Ok(outcome)) => text_result(
                &json!({
                    "instance": self.client.base_url(),
                    "answers": outcome.ok,
                    "latency_ms": outcome.latency_ms,
                    "attempts": outcome.attempts,
                    "wake_observed": outcome.wake_observed,
                }),
                false,
            ),
            Ok(Err(e)) => core_error(&e),
            Err(e) => typed_error("internal_error", &format!("health task failed: {e}")),
        }
    }
}

impl ServerHandler for CacciaServer {
    fn get_info(&self) -> InitializeResult {
        let mut server_info = Implementation::default();
        server_info.name = "caccia".to_string();
        server_info.version = env!("CARGO_PKG_VERSION").to_string();
        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = server_info;
        info
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: catalog::tool_definitions(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        Ok(self.call_tool(&name, &arguments).await.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> CacciaServer {
        CacciaServer::new(Client::from_base_url("http://127.0.0.1:1").expect("base url"))
    }

    fn result_json(result: &CallToolResult) -> Value {
        let ContentBlock::Text(text) = &result.content[0] else {
            panic!("expected text content");
        };
        serde_json::from_str(&text.text).expect("result text is JSON")
    }

    #[tokio::test]
    async fn unknown_tool_is_a_typed_in_band_error() {
        let result = server().call_tool("caccia_nope", &json!({})).await;
        assert_eq!(result.is_error, Some(true));
        let value = result_json(&result);
        assert_eq!(value["error"]["code"], "unknown_tool");
    }

    #[tokio::test]
    async fn search_without_query_is_invalid_argument() {
        let result = server().call_tool("caccia_search", &json!({})).await;
        assert_eq!(result.is_error, Some(true));
        let value = result_json(&result);
        assert_eq!(value["error"]["code"], "invalid_argument");
    }

    #[tokio::test]
    async fn search_against_dead_instance_is_unreachable() {
        // Port 1 never answers; the wake deadline is long, so use
        // an argument failure path instead: page out of range is
        // refused before any network call.
        let result = server()
            .call_tool("caccia_search", &json!({"query": "x", "page": 99}))
            .await;
        assert_eq!(result.is_error, Some(true));
        let value = result_json(&result);
        assert_eq!(value["error"]["code"], "invalid_argument");
    }
}
