use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use figmend_svg::{CleanupOptions, CleanupStep};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

use crate::error::{McpError, Result};
use crate::protocol::{
    CallToolParams, CallToolResult, CancelledNotificationParams, ERR_INTERNAL_ERROR,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE_ERROR,
    ERR_RESOURCE_NOT_FOUND, Implementation, InitializeParams, InitializeResult, JSONRPC_VERSION,
    JsonRpcMessage, JsonRpcResponse, ListResourceTemplatesResult, ListResourcesResult,
    ListToolsResult, ReadResourceParams, ReadResourceResult, RequestId, ResourceContents,
    ResourceDescriptor, ResourceTemplateDescriptor, ResourcesCapability, ServerCapabilities,
    ToolAnnotations, ToolDefinition, ToolsCapability, negotiate_mcp_protocol_version,
    tool_input_schema_for,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs a CPU-heavy synchronous closure (`VectorCraft`, `hayro`, `resvg`, SSIM diffs, `rayon` batches)
/// off the `tokio` async reactor inside `std::panic::catch_unwind`, bridged via a `oneshot` channel
/// and cancellable via `cancel_rx` (`notifications/cancelled`).
pub async fn spawn_cpu_isolated<T, F>(mut cancel_rx: watch::Receiver<bool>, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    if *cancel_rx.borrow() {
        return Err(McpError::Cancelled);
    }

    let (tx, rx) = oneshot::channel::<Result<T>>();
    tokio::task::spawn_blocking(move || {
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
            Ok(res) => res,
            Err(payload) => {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic payload".to_string()
                };
                Err(McpError::WorkerPanic(msg))
            }
        };
        let _ = tx.send(outcome);
    });

    tokio::select! {
        biased;
        _ = async {
            while cancel_rx.changed().await.is_ok() {
                if *cancel_rx.borrow() {
                    break;
                }
            }
        }, if !*cancel_rx.borrow() => {
            Err(McpError::Cancelled)
        }
        res = rx => {
            res.map_err(|_| McpError::WorkerPanic("CPU worker dropped oneshot sender".into()))?
        }
    }
}

/// Pluggable backend handler trait implemented by `DefaultMcpRegistry` now and `figmend-core` in Wave 3.
pub trait McpHandler: Send + Sync + 'static {
    fn server_info(&self) -> Implementation {
        Implementation {
            name: "figmend".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn instructions(&self) -> Option<String> {
        Some(
            "FigMend checks .ai/.pdf scientific figures against journal profiles (figmend://profiles), plans and applies compliance fixes, and cleans AI-generated SVGs while preserving live <text>."
                .to_string(),
        )
    }

    fn list_tools(&self) -> Vec<ToolDefinition>;

    fn list_tools_async<'a>(&'a self) -> BoxFuture<'a, Vec<ToolDefinition>> {
        let tools = self.list_tools();
        Box::pin(async move { tools })
    }

    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        arguments: Map<String, Value>,
        cancel_rx: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    fn list_resources(&self) -> Vec<ResourceDescriptor>;

    fn list_resource_templates(&self) -> Vec<ResourceTemplateDescriptor>;

    fn read_resource<'a>(&'a self, uri: &'a str) -> BoxFuture<'a, Result<Vec<ResourceContents>>>;
}

/// Strongly typed input schema for the built-in `cleanup_svg` MCP tool (`schemars`-derived).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CleanupSvgToolInput {
    /// Path to an SVG file on disk (provide either `path` or inline `svg_data`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Inline UTF-8 SVG XML string (provide either `svg_data` or `path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svg_data: Option<String>,
    /// Ordered cleanup steps (`normalize`, `repair_text`, `restructure`, `dedupe_styles`, `simplify_paths`).
    /// Defaults to all 5 passes when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<CleanupStep>>,
    /// When `true`, only detects AI-SVG pathologies without modifying the SVG.
    #[serde(default)]
    pub inspect_only: bool,
    /// Convert unary ASCII hyphen-minus `'-'` before negative numbers to Unicode minus `'−'` (`U+2212`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convert_ascii_minus: Option<bool>,
    /// Also strip top-level full-viewBox opaque white `<rect>` wrappers during `normalize`.
    #[serde(default)]
    pub strip_white_background_rect: bool,
    /// Optional output path to also export the cleaned SVG as a vector PDF with embedded TrueType `<text>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_out: Option<String>,
}

type ToolExecutor = dyn Fn(Map<String, Value>, watch::Receiver<bool>) -> BoxFuture<'static, Result<CallToolResult>>
    + Send
    + Sync;

type ResourceReaderFn = dyn Fn(&str) -> Result<Vec<ResourceContents>> + Send + Sync;

/// Ready-to-run registry of MCP Tools, static `figmend://` Resources, and Resource URI Templates.
pub struct DefaultMcpRegistry {
    tools: Vec<(ToolDefinition, Arc<ToolExecutor>)>,
    resources: Vec<ResourceDescriptor>,
    resource_templates: Vec<ResourceTemplateDescriptor>,
    static_resource_contents: HashMap<String, ResourceContents>,
    dynamic_resource_reader: Option<Arc<ResourceReaderFn>>,
}

impl Default for DefaultMcpRegistry {
    fn default() -> Self {
        Self::with_builtin_svg_tools()
    }
}

impl DefaultMcpRegistry {
    pub fn new_empty() -> Self {
        Self {
            tools: Vec::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            static_resource_contents: HashMap::new(),
            dynamic_resource_reader: None,
        }
    }

    /// Creates a registry pre-populated with the `figmend://profiles` resource descriptors
    /// and the live-text-preserving `cleanup_svg` tool backed by `figmend-svg`.
    pub fn with_builtin_svg_tools() -> Self {
        let mut reg = Self::new_empty();

        reg.register_static_resource(
            ResourceDescriptor {
                uri: "figmend://profiles".to_string(),
                name: "Journal Compliance Profiles".to_string(),
                description: Some(
                    "Catalog of built-in and custom scientific journal profiles and variants"
                        .to_string(),
                ),
                mime_type: Some("application/json".to_string()),
            },
            ResourceContents::text_utf8(
                "figmend://profiles",
                "application/json",
                json!({
                    "profiles": [
                        "nature", "science", "cell_press", "pnas",
                        "elsevier", "jci", "cancer_research", "custom"
                    ]
                })
                .to_string(),
            ),
        );

        reg.register_resource_template(ResourceTemplateDescriptor {
            uri_template: "figmend://profiles/{id}".to_string(),
            name: "Resolved Journal Profile Specification".to_string(),
            description: Some(
                "Resolved YAML/JSON rules, column widths, font limits, and variants for profile {id}"
                    .to_string(),
            ),
            mime_type: Some("application/json".to_string()),
        });

        reg.register_tool(
            ToolDefinition {
                name: "cleanup_svg".to_string(),
                description: "Detects AI-SVG pathologies and runs the live-text-preserving 5-stage cleanup pipeline with resvg SSIM verification."
                    .to_string(),
                input_schema: tool_input_schema_for::<CleanupSvgToolInput>(),
                annotations: Some(ToolAnnotations {
                    title: Some("Clean AI-Generated SVG".to_string()),
                    read_only_hint: Some(false),
                    destructive_hint: Some(false),
                    idempotent_hint: Some(true),
                    open_world_hint: Some(false),
                }),
            },
            |args, cancel_rx| {
                Box::pin(async move {
                    let parsed: CleanupSvgToolInput =
                        match serde_json::from_value(Value::Object(args)) {
                            Ok(v) => v,
                            Err(e) => {
                                return Ok(CallToolResult::domain_error(format!(
                                    "invalid cleanup_svg arguments: {e}"
                                )));
                            }
                        };

                    spawn_cpu_isolated(cancel_rx, move || {
                        let mut opts = CleanupOptions {
                            inspect_only: parsed.inspect_only,
                            strip_white_background_rect: parsed.strip_white_background_rect,
                            ..CleanupOptions::default()
                        };
                        if let Some(steps) = parsed.steps {
                            opts.steps = steps;
                        }
                        if let Some(conv) = parsed.convert_ascii_minus {
                            opts.convert_ascii_minus = conv;
                        }

                        let outcome_res = match (parsed.path.as_deref(), parsed.svg_data.as_deref())
                        {
                            (Some(p), _) => figmend_svg::cleanup_svg_file(p, &opts),
                            (None, Some(inline)) => figmend_svg::cleanup_svg(inline, &opts),
                            (None, None) => {
                                return Ok(CallToolResult::domain_error(
                                    "cleanup_svg requires either 'path' or 'svg_data'",
                                ));
                            }
                        };

                        match outcome_res {
                            Ok(outcome) => {
                                if let Some(ref pdf_dest) = parsed.pdf_out
                                    && !parsed.inspect_only
                                {
                                    let pdf_path = PathBuf::from(pdf_dest);
                                    match figmend_core::render_svg_xml_to_pdf_bytes(
                                        &outcome.cleaned_svg,
                                    )
                                    .and_then(|bytes| {
                                        figmend_core::write_bytes_atomic(&pdf_path, &bytes)
                                    }) {
                                        Ok(()) => {
                                            let mut val = serde_json::to_value(&outcome)?;
                                            if let Value::Object(ref mut m) = val {
                                                m.insert(
                                                    "pdf_output_path".to_string(),
                                                    json!(pdf_path),
                                                );
                                            }
                                            return Ok(CallToolResult::json_structured(&val)?);
                                        }
                                        Err(err) => {
                                            return Ok(CallToolResult::domain_error(format!(
                                                "SVG vector PDF export failed: {err}"
                                            )));
                                        }
                                    }
                                }
                                Ok(CallToolResult::json_structured(&outcome)?)
                            }
                            Err(domain_err) => Ok(CallToolResult::domain_error(format!(
                                "SVG cleanup failed: {domain_err}"
                            ))),
                        }
                    })
                    .await
                })
            },
        );

        reg
    }

    pub fn register_tool<F>(&mut self, definition: ToolDefinition, executor: F)
    where
        F: Fn(
                Map<String, Value>,
                watch::Receiver<bool>,
            ) -> BoxFuture<'static, Result<CallToolResult>>
            + Send
            + Sync
            + 'static,
    {
        self.tools.retain(|(d, _)| d.name != definition.name);
        self.tools.push((definition, Arc::new(executor)));
    }

    pub fn register_static_resource(
        &mut self,
        descriptor: ResourceDescriptor,
        contents: ResourceContents,
    ) {
        self.resources.retain(|r| r.uri != descriptor.uri);
        self.static_resource_contents
            .insert(descriptor.uri.clone(), contents);
        self.resources.push(descriptor);
    }

    pub fn register_resource_template(&mut self, template: ResourceTemplateDescriptor) {
        self.resource_templates
            .retain(|t| t.uri_template != template.uri_template);
        self.resource_templates.push(template);
    }

    pub fn set_dynamic_resource_reader<F>(&mut self, reader: F)
    where
        F: Fn(&str) -> Result<Vec<ResourceContents>> + Send + Sync + 'static,
    {
        self.dynamic_resource_reader = Some(Arc::new(reader));
    }
}

impl McpHandler for DefaultMcpRegistry {
    fn list_tools(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|(d, _)| d.clone()).collect()
    }

    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        arguments: Map<String, Value>,
        cancel_rx: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        let found = self
            .tools
            .iter()
            .find(|(d, _)| d.name == name)
            .map(|(_, exec)| Arc::clone(exec));
        let tool_name = name.to_string();
        Box::pin(async move {
            match found {
                Some(exec) => exec(arguments, cancel_rx).await,
                None => Err(McpError::UnknownTool(tool_name)),
            }
        })
    }

    fn list_resources(&self) -> Vec<ResourceDescriptor> {
        self.resources.clone()
    }

    fn list_resource_templates(&self) -> Vec<ResourceTemplateDescriptor> {
        self.resource_templates.clone()
    }

    fn read_resource<'a>(&'a self, uri: &'a str) -> BoxFuture<'a, Result<Vec<ResourceContents>>> {
        let static_hit = self.static_resource_contents.get(uri).cloned();
        let dyn_reader = self.dynamic_resource_reader.clone();
        let owned_uri = uri.to_string();
        Box::pin(async move {
            if let Some(hit) = static_hit {
                return Ok(vec![hit]);
            }
            if let Some(reader) = dyn_reader {
                return reader(&owned_uri);
            }
            Err(McpError::ResourceNotFound(owned_uri))
        })
    }
}

/// Asynchronous MCP `2024-11-05` / `2025-03-26` / `2025-06-18` JSON-RPC 2.0 server over `stdio` or generic pipes.
///
/// Enforces strict `stdio` hygiene: ONLY newline-delimited JSON-RPC frames are written to the
/// output stream, and CPU-intensive calls run off the reactor with `notifications/cancelled` support.
pub struct FigmendMcpServer<H: McpHandler = DefaultMcpRegistry> {
    handler: Arc<H>,
    in_flight: Arc<StdMutex<HashMap<RequestId, watch::Sender<bool>>>>,
}

impl<H: McpHandler> Clone for FigmendMcpServer<H> {
    fn clone(&self) -> Self {
        Self {
            handler: Arc::clone(&self.handler),
            in_flight: Arc::clone(&self.in_flight),
        }
    }
}

impl FigmendMcpServer<DefaultMcpRegistry> {
    pub fn with_builtin_defaults() -> Self {
        Self::new(DefaultMcpRegistry::with_builtin_svg_tools())
    }
}

impl<H: McpHandler> FigmendMcpServer<H> {
    pub fn new(handler: H) -> Self {
        Self {
            handler: Arc::new(handler),
            in_flight: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Runs the MCP server over process `stdin` and `stdout` (`figmend mcp`).
    pub async fn serve_stdio(&self) -> Result<()> {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        self.serve_io(stdin, stdout).await
    }

    /// Runs the MCP server over arbitrary `AsyncRead` / `AsyncWrite` streams
    /// (supporting both newline-delimited MCP JSON-RPC and `Content-Length` framed inputs).
    pub async fn serve_io<R, W>(&self, reader: R, writer: W) -> Result<()>
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let mut buf_reader = BufReader::new(reader);
        let shared_writer = Arc::new(AsyncMutex::new(writer));
        let mut join_handles = Vec::new();

        while let Some(raw_payload) = read_next_rpc_frame(&mut buf_reader).await? {
            let trimmed = raw_payload.trim();
            if trimmed.is_empty() {
                continue;
            }

            let parsed_val: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let err_resp = JsonRpcResponse::err(
                        None,
                        ERR_PARSE_ERROR,
                        format!("invalid JSON-RPC payload: {e}"),
                        None,
                    );
                    write_json_line(&shared_writer, &err_resp).await?;
                    continue;
                }
            };

            // Handle `notifications/cancelled` synchronously on arrival so it can interrupt
            // a currently executing background task immediately!
            if let Value::Object(_) = &parsed_val
                && let Ok(msg) = serde_json::from_value::<JsonRpcMessage>(parsed_val.clone())
                && msg.id.is_none()
            {
                self.handle_notification(&msg);
                continue;
            }

            let srv = self.clone();
            let writer_clone = Arc::clone(&shared_writer);
            let jh = tokio::spawn(async move {
                match parsed_val {
                    Value::Array(items) => {
                        if items.is_empty() {
                            let err = JsonRpcResponse::err(
                                None,
                                ERR_INVALID_REQUEST,
                                "empty JSON-RPC batch",
                                None,
                            );
                            let _ = write_json_line(&writer_clone, &err).await;
                            return;
                        }
                        let mut responses = Vec::new();
                        for item in items {
                            if let Some(resp) = srv.dispatch_single_value(item).await {
                                responses.push(resp);
                            }
                        }
                        if !responses.is_empty() {
                            let _ = write_json_line(&writer_clone, &responses).await;
                        }
                    }
                    single => {
                        if let Some(resp) = srv.dispatch_single_value(single).await {
                            let _ = write_json_line(&writer_clone, &resp).await;
                        }
                    }
                }
            });
            join_handles.push(jh);
        }

        for jh in join_handles {
            let _ = jh.await;
        }
        Ok(())
    }

    fn handle_notification(&self, msg: &JsonRpcMessage) {
        if msg.method == "notifications/cancelled"
            && let Some(ref params) = msg.params
            && let Ok(cancel) =
                serde_json::from_value::<CancelledNotificationParams>(params.clone())
            && let Ok(mut guard) = self.in_flight.lock()
            && let Some(tx) = guard.remove(&cancel.request_id)
        {
            let _ = tx.send(true);
        }
    }

    async fn dispatch_single_value(&self, val: Value) -> Option<JsonRpcResponse> {
        let msg: JsonRpcMessage = match serde_json::from_value(val) {
            Ok(m) => m,
            Err(e) => {
                return Some(JsonRpcResponse::err(
                    None,
                    ERR_INVALID_REQUEST,
                    format!("malformed JSON-RPC 2.0 request: {e}"),
                    None,
                ));
            }
        };

        if msg.jsonrpc != JSONRPC_VERSION {
            return Some(JsonRpcResponse::err(
                msg.id,
                ERR_INVALID_REQUEST,
                format!(
                    "unsupported jsonrpc version '{}'; expected '2.0'",
                    msg.jsonrpc
                ),
                None,
            ));
        }

        let Some(req_id) = msg.id.clone() else {
            self.handle_notification(&msg);
            return None;
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        if let Ok(mut guard) = self.in_flight.lock() {
            guard.insert(req_id.clone(), cancel_tx);
        }

        let response = self
            .execute_request(req_id.clone(), &msg.method, msg.params, cancel_rx)
            .await;

        let was_cancelled = if let Ok(mut guard) = self.in_flight.lock() {
            guard.remove(&req_id).is_none()
        } else {
            false
        };

        // Per MCP specification: if a request was cancelled via `notifications/cancelled`,
        // the server MUST NOT send a response for that cancelled request ID.
        if was_cancelled { None } else { Some(response) }
    }

    async fn execute_request(
        &self,
        req_id: RequestId,
        method: &str,
        params: Option<Value>,
        cancel_rx: watch::Receiver<bool>,
    ) -> JsonRpcResponse {
        match method {
            "initialize" => {
                let parsed: InitializeParams = match params {
                    Some(v) => match serde_json::from_value(v) {
                        Ok(p) => p,
                        Err(e) => {
                            return JsonRpcResponse::err(
                                Some(req_id),
                                ERR_INVALID_PARAMS,
                                format!("invalid initialize params: {e}"),
                                None,
                            );
                        }
                    },
                    None => {
                        return JsonRpcResponse::err(
                            Some(req_id),
                            ERR_INVALID_PARAMS,
                            "missing initialize params",
                            None,
                        );
                    }
                };

                let negotiated_version = negotiate_mcp_protocol_version(&parsed.protocol_version);

                let init_result = InitializeResult {
                    protocol_version: negotiated_version.to_string(),
                    capabilities: ServerCapabilities {
                        tools: Some(ToolsCapability {
                            list_changed: Some(false),
                        }),
                        resources: Some(ResourcesCapability {
                            subscribe: Some(false),
                            list_changed: Some(false),
                        }),
                    },
                    server_info: self.handler.server_info(),
                    instructions: self.handler.instructions(),
                };

                match serde_json::to_value(init_result) {
                    Ok(v) => JsonRpcResponse::ok(req_id, v),
                    Err(e) => {
                        JsonRpcResponse::err(Some(req_id), ERR_INTERNAL_ERROR, e.to_string(), None)
                    }
                }
            }

            "ping" => JsonRpcResponse::ok(req_id, json!({})),

            "tools/list" => {
                let res = ListToolsResult {
                    tools: self.handler.list_tools_async().await,
                    next_cursor: None,
                };
                match serde_json::to_value(res) {
                    Ok(v) => JsonRpcResponse::ok(req_id, v),
                    Err(e) => {
                        JsonRpcResponse::err(Some(req_id), ERR_INTERNAL_ERROR, e.to_string(), None)
                    }
                }
            }

            "tools/call" => {
                let call_params: CallToolParams = match params {
                    Some(v) => match serde_json::from_value(v) {
                        Ok(p) => p,
                        Err(e) => {
                            return JsonRpcResponse::err(
                                Some(req_id),
                                ERR_INVALID_PARAMS,
                                format!("invalid tools/call params: {e}"),
                                None,
                            );
                        }
                    },
                    None => {
                        return JsonRpcResponse::err(
                            Some(req_id),
                            ERR_INVALID_PARAMS,
                            "missing tools/call params",
                            None,
                        );
                    }
                };

                let args = call_params.arguments.unwrap_or_default();
                match self
                    .handler
                    .call_tool(&call_params.name, args, cancel_rx)
                    .await
                {
                    Ok(tool_result) => match serde_json::to_value(tool_result) {
                        Ok(v) => JsonRpcResponse::ok(req_id, v),
                        Err(e) => JsonRpcResponse::err(
                            Some(req_id),
                            ERR_INTERNAL_ERROR,
                            e.to_string(),
                            None,
                        ),
                    },
                    Err(McpError::UnknownTool(name)) => JsonRpcResponse::err(
                        Some(req_id),
                        ERR_INVALID_PARAMS,
                        format!("unknown tool '{name}'"),
                        None,
                    ),
                    Err(McpError::Cancelled) => JsonRpcResponse::err(
                        Some(req_id),
                        crate::protocol::ERR_REQUEST_CANCELLED,
                        "request cancelled",
                        None,
                    ),
                    Err(other) => JsonRpcResponse::err(
                        Some(req_id),
                        ERR_INTERNAL_ERROR,
                        other.to_string(),
                        None,
                    ),
                }
            }

            "resources/list" => {
                let res = ListResourcesResult {
                    resources: self.handler.list_resources(),
                    next_cursor: None,
                };
                match serde_json::to_value(res) {
                    Ok(v) => JsonRpcResponse::ok(req_id, v),
                    Err(e) => {
                        JsonRpcResponse::err(Some(req_id), ERR_INTERNAL_ERROR, e.to_string(), None)
                    }
                }
            }

            "resources/templates/list" => {
                let res = ListResourceTemplatesResult {
                    resource_templates: self.handler.list_resource_templates(),
                    next_cursor: None,
                };
                match serde_json::to_value(res) {
                    Ok(v) => JsonRpcResponse::ok(req_id, v),
                    Err(e) => {
                        JsonRpcResponse::err(Some(req_id), ERR_INTERNAL_ERROR, e.to_string(), None)
                    }
                }
            }

            "resources/read" => {
                let read_params: ReadResourceParams = match params {
                    Some(v) => match serde_json::from_value(v) {
                        Ok(p) => p,
                        Err(e) => {
                            return JsonRpcResponse::err(
                                Some(req_id),
                                ERR_INVALID_PARAMS,
                                format!("invalid resources/read params: {e}"),
                                None,
                            );
                        }
                    },
                    None => {
                        return JsonRpcResponse::err(
                            Some(req_id),
                            ERR_INVALID_PARAMS,
                            "missing resources/read params",
                            None,
                        );
                    }
                };

                match self.handler.read_resource(&read_params.uri).await {
                    Ok(contents) => match serde_json::to_value(ReadResourceResult { contents }) {
                        Ok(v) => JsonRpcResponse::ok(req_id, v),
                        Err(e) => JsonRpcResponse::err(
                            Some(req_id),
                            ERR_INTERNAL_ERROR,
                            e.to_string(),
                            None,
                        ),
                    },
                    Err(McpError::ResourceNotFound(uri)) => JsonRpcResponse::err(
                        Some(req_id),
                        ERR_RESOURCE_NOT_FOUND,
                        format!("resource not found: {uri}"),
                        Some(json!({ "uri": uri })),
                    ),
                    Err(other) => JsonRpcResponse::err(
                        Some(req_id),
                        ERR_INTERNAL_ERROR,
                        other.to_string(),
                        None,
                    ),
                }
            }

            unknown => JsonRpcResponse::err(
                Some(req_id),
                ERR_METHOD_NOT_FOUND,
                format!("method not found: '{unknown}'"),
                None,
            ),
        }
    }
}

/// Largest JSON-RPC frame accepted (inline SVG and base64 payloads fit comfortably).
const MAX_RPC_FRAME_BYTES: usize = 64 * 1024 * 1024;

async fn read_next_rpc_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<String>> {
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Support optional LSP-style `Content-Length: <bytes>` header framing as well as
        // canonical MCP newline-delimited JSON-RPC lines.
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
            && let Ok(content_len) = rest.trim().parse::<usize>()
        {
            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr).await?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            if content_len > MAX_RPC_FRAME_BYTES {
                return Err(McpError::Protocol(format!(
                    "Content-Length {content_len} exceeds the {MAX_RPC_FRAME_BYTES}-byte frame limit"
                )));
            }
            let mut body = vec![0_u8; content_len];
            reader.read_exact(&mut body).await?;
            let text = String::from_utf8(body)
                .map_err(|e| McpError::Protocol(format!("invalid UTF-8 frame: {e}")))?;
            return Ok(Some(text));
        }

        return Ok(Some(line));
    }
}

async fn write_json_line<W, T>(writer: &Arc<AsyncMutex<W>>, payload: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut bytes = serde_json::to_vec(payload)?;
    bytes.push(b'\n');
    let mut guard = writer.lock().await;
    guard.write_all(&bytes).await?;
    guard.flush().await?;
    Ok(())
}
