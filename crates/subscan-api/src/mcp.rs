use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};

use crate::ratelimit::RateDecision;
use crate::state::AppState;

/// MCP server exposing the subscan index to agent clients. One tool:
/// `search`. Shares the caller's free daily quota, identified by IP
/// (proxy-aware headers when present).
pub struct SubscanMcp {
    pub state: Arc<AppState>,
}

fn search_tool_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "apex": {
                "type": "string",
                "description": "Registrable domain (eTLD+1) to search, e.g. example.com"
            },
            "limit": {
                "type": "integer",
                "description": "Optional maximum number of names to return"
            }
        },
        "required": ["apex"]
    })
}

fn mcp_error(code: ErrorCode, message: impl Into<String>) -> McpError {
    McpError {
        code,
        message: message.into().into(),
        data: None,
    }
}

fn client_ip(context: &RequestContext<RoleServer>) -> String {
    if let Some(parts) = context.extensions.get::<http::request::Parts>() {
        if let Some(cf) = parts
            .headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
        {
            let cf = cf.trim();
            if !cf.is_empty() {
                return cf.to_string();
            }
        }
        if let Some(xff) = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            if let Some(first) = xff.split(',').next() {
                let first = first.trim();
                if !first.is_empty() {
                    return first.to_string();
                }
            }
        }
    }
    "unknown".to_string()
}

impl ServerHandler for SubscanMcp {
    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = rmcp::model::Implementation::new("subscan", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Subdomain intelligence via Certificate Transparency. \
             Call the search tool with an apex domain (eTLD+1)."
                .into(),
        );
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let schema: Arc<rmcp::model::JsonObject> =
            Arc::new(serde_json::from_value(search_tool_schema()).expect("static schema"));
        Ok(ListToolsResult {
            meta: None,
            next_cursor: None,
            tools: vec![Tool::new(
                "search",
                "Search the subdomain index for an apex domain; returns every known subdomain on file",
                schema,
            )],
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if request.name != "search" {
            return Err(mcp_error(
                ErrorCode::INVALID_PARAMS,
                format!("unknown tool: {}", request.name),
            ));
        }

        let ip = client_ip(&context);
        match self.state.limiter.check(&ip) {
            RateDecision::Reject { reset_in_secs } => {
                metrics::counter!("subscan_rate_limited_total").increment(1);
                return Err(mcp_error(
                    ErrorCode::INVALID_REQUEST,
                    format!("daily rate limit exceeded; retry in {reset_in_secs} seconds"),
                ));
            }
            RateDecision::Allow { .. } => {}
        }
        metrics::counter!("subscan_requests_total").increment(1);

        let args = request.arguments.unwrap_or_default();
        let Some(apex_raw) = args.get("apex").and_then(|v| v.as_str()) else {
            return Err(mcp_error(
                ErrorCode::INVALID_PARAMS,
                "missing required argument: apex",
            ));
        };

        let candidate = match subscan_normalize::canonicalize(apex_raw) {
            Ok(c) => c,
            Err(e) => {
                return Err(mcp_error(
                    ErrorCode::INVALID_PARAMS,
                    format!("invalid apex: {e}"),
                ));
            }
        };

        let is_apex = subscan_normalize::split(&candidate)
            .map(|s| s.subdomain.is_none())
            .unwrap_or(false);
        if !is_apex {
            return Err(mcp_error(
                ErrorCode::INVALID_PARAMS,
                "apex must be an eTLD+1 (registrable domain), not a subdomain",
            ));
        }

        let limit = args.get("limit").and_then(|v| v.as_u64());

        match self.state.index.lookup(candidate.as_str()) {
            Ok(Some(mut names)) => {
                let total = names.len();
                if let Some(limit) = limit {
                    names.truncate(limit as usize);
                }
                let mut text = format!("total: {total}\n");
                for name in &names {
                    text.push_str(name);
                    text.push('\n');
                }
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Ok(None) => Ok(CallToolResult::success(vec![ContentBlock::text(
                "total: 0\n",
            )])),
            Err(e) => Err(mcp_error(
                ErrorCode::INTERNAL_ERROR,
                format!("lookup failed: {e}"),
            )),
        }
    }
}
