use std::{borrow::Cow, fmt, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use futures::{Stream, StreamExt, stream::BoxStream};
use reqwest::{
    Client, RequestBuilder, Response, StatusCode, Url,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue},
};
use rmcp::{
    ClientHandler, ServiceExt,
    model::{
        CallToolRequestParam, CallToolResult, ClientInfo, ClientJsonRpcMessage, ClientNotification,
        ClientRequest, Implementation, ProtocolVersion, object,
    },
    transport::streamable_http_client::{
        SseError, StreamableHttpClient, StreamableHttpClientTransport,
        StreamableHttpClientTransportConfig, StreamableHttpError, StreamableHttpPostResponse,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sse_stream::{Sse, SseStream};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::clip_utf8;

const PARALLEL_ENDPOINT: &str = "https://mcp.parallel.ai/mcp";
const YOU_ENDPOINT: &str = "https://api.you.com/mcp/free";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const PARALLEL_REQUEST_ID: u64 = 1;
const YOU_TOOL: &str = "you-search";
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESULTS: usize = 5;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const QUERY_CHAR_LIMIT: usize = 400;
const QUERY_WORD_LIMIT: usize = 50;
const KEYRING_SERVICE: &str = "kai";
const KEYRING_ACCOUNT: &str = "brave-search";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Parallel,
    You,
    Brave,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Parallel, Self::You, Self::Brave];

    pub fn id(self) -> &'static str {
        match self {
            Self::Parallel => "parallel",
            Self::You => "you",
            Self::Brave => "brave",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Parallel => "Parallel",
            Self::You => "You.com",
            Self::Brave => "Brave Search",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Holds a credential for use with the fixed Brave endpoint. Neither serialization nor Debug exposes it.
#[derive(Clone)]
pub struct BraveKey(Arc<Zeroizing<String>>);

impl fmt::Debug for BraveKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BraveKey([redacted])")
    }
}

impl BraveKey {
    pub fn new(value: String) -> Result<Self> {
        let value = Zeroizing::new(value);
        ensure!(
            !value.is_empty()
                && value.len() <= 1024
                && value.bytes().all(|byte| byte.is_ascii_graphic()),
            "Enter a Brave Search API key without spaces or line breaks"
        );
        Ok(Self(Arc::new(value)))
    }

    pub fn masked(&self) -> &'static str {
        "••••••••"
    }

    /// All keyring methods are synchronous; call them on a blocking worker, not the UI thread.
    pub fn load() -> Result<Option<Self>> {
        match keyring_entry()?.get_password() {
            Ok(value) => Self::new(value).map(Some),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(keyring_unavailable()),
        }
    }

    /// For a session-only key, keep this value in app memory and do not call `store`.
    pub fn store(&self) -> Result<()> {
        keyring_entry()?
            .set_password(self.0.as_str())
            .map_err(|_| keyring_unavailable())
    }

    pub fn remove() -> Result<()> {
        match keyring_entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(keyring_unavailable()),
        }
    }

    fn header(&self) -> HeaderValue {
        let mut value =
            HeaderValue::from_str(self.0.as_str()).expect("key validated as visible ASCII");
        value.set_sensitive(true);
        value
    }
}

fn keyring_entry() -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).map_err(|_| keyring_unavailable())
}

fn keyring_unavailable() -> anyhow::Error {
    anyhow::anyhow!("The OS credential store is unavailable. Unlock it or use a session-only key.")
}

#[derive(Clone)]
pub struct SearchClient {
    http: Client,
}

impl SearchClient {
    /// Constructing the client does not connect to a provider.
    pub fn new() -> Result<Self> {
        Ok(Self {
            http: Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(TIMEOUT)
                .user_agent(concat!("Kohami/", env!("CARGO_PKG_VERSION")))
                .build()?,
        })
    }

    /// Call only after authorizing the query for this provider. Drop the future to cancel it.
    /// Hits are transient and untrusted; render the title/snippet as text and only link to `url`.
    pub async fn search(
        &self,
        provider: Provider,
        query: &str,
        key: Option<&BraveKey>,
    ) -> Result<Vec<SearchHit>> {
        validate_query(query)?;
        let hits = tokio::time::timeout(TIMEOUT, async {
            match provider {
                Provider::Parallel => self.parallel(query).await,
                Provider::You => self.you(query).await,
                Provider::Brave => {
                    self.brave(
                        query,
                        key.ok_or_else(|| {
                            anyhow::anyhow!("Add a Brave Search API key in Settings")
                        })?,
                    )
                    .await
                }
            }
        })
        .await
        .map_err(|_| ProviderFailure::Timeout)??;
        ensure!(
            !hits.is_empty(),
            "{} returned no sources. Edit the query or continue without search.",
            provider.label()
        );
        Ok(hits)
    }

    async fn parallel(&self, query: &str) -> Result<Vec<SearchHit>> {
        // The public endpoint accepts a stateless tool call without credentials or initialization.
        let response = send(
            self.http
                .post(PARALLEL_ENDPOINT)
                .header(ACCEPT, "application/json, text/event-stream")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": PARALLEL_REQUEST_ID,
                    "method": "tools/call",
                    "params": {
                        "name": "web_search",
                        "arguments": { "objective": query, "search_queries": [query] }
                    }
                })),
            Provider::Parallel,
        )
        .await?;
        let reply = match media_type(&response) {
            Some("application/json") => {
                parallel_reply(read_json(response).await?)?.ok_or(ProviderFailure::BadResponse)?
            }
            Some("text/event-stream") => parallel_sse_reply(response_sse(response)).await?,
            _ => return Err(ProviderFailure::BadResponse.into()),
        };
        Ok(mcp_hits(&reply, &["/results"])?)
    }

    async fn you(&self, query: &str) -> Result<Vec<SearchHit>> {
        let cancellation = CancellationToken::new();
        let _cancel_on_drop = cancellation.clone().drop_guard();
        let http = YouHttp {
            http: self.http.clone(),
            cancellation,
        };
        let transport = StreamableHttpClientTransport::with_client(
            http,
            StreamableHttpClientTransportConfig::with_uri(YOU_ENDPOINT),
        );
        let client = YouClient.serve(transport).await.map_err(you_error)?;
        let reply = client
            .call_tool(CallToolRequestParam {
                name: Cow::Borrowed(YOU_TOOL),
                arguments: Some(object(
                    json!({ "query": query, "count": MAX_RESULTS, "extraction": "none" }),
                )),
            })
            .await
            .map_err(you_error)?;
        Ok(mcp_hits(&reply, &["/results/web", "/results/news"])?)
    }

    async fn brave(&self, query: &str, key: &BraveKey) -> Result<Vec<SearchHit>> {
        let response = send(
            self.http
                .get(BRAVE_ENDPOINT)
                .query(&[("q", query), ("count", "5"), ("text_decorations", "false")])
                .header(ACCEPT, "application/json")
                .header("x-subscription-token", key.header()),
            Provider::Brave,
        )
        .await?;
        let data: Value = read_json(response).await?;
        let mut hits = Vec::new();
        collect_hits(&data, &["/web/results"], &mut hits);
        Ok(hits)
    }
}

pub fn validate_query(query: &str) -> Result<()> {
    ensure!(!query.trim().is_empty(), "Enter a search query");
    ensure!(
        !query.chars().any(char::is_control),
        "Use a single line for the search query"
    );
    ensure!(
        query.chars().take(QUERY_CHAR_LIMIT + 1).count() <= QUERY_CHAR_LIMIT
            && query.split_whitespace().take(QUERY_WORD_LIMIT + 1).count() <= QUERY_WORD_LIMIT,
        "Keep the search query within 400 characters and 50 words"
    );
    Ok(())
}

struct YouClient;
impl ClientHandler for YouClient {
    fn get_info(&self) -> ClientInfo {
        ClientInfo {
            protocol_version: ProtocolVersion::V_2025_06_18,
            capabilities: Default::default(),
            client_info: Implementation {
                name: "kohami".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                title: None,
                icons: None,
                website_url: None,
            },
        }
    }
}

/// RMCP owns JSON-RPC/session handling. This backend applies the app's byte budget and cancellation
/// to its HTTP operations, including POSTs polled inside RMCP's detached transport worker.
#[derive(Clone)]
struct YouHttp {
    http: Client,
    cancellation: CancellationToken,
}

type McpError = StreamableHttpError<ProviderFailure>;

impl StreamableHttpClient for YouHttp {
    type Error = ProviderFailure;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth: Option<String>,
    ) -> std::result::Result<StreamableHttpPostResponse, McpError> {
        if uri.as_ref() != YOU_ENDPOINT || auth.is_some() || !allowed_mcp_message(&message) {
            return Err(McpError::Client(ProviderFailure::BadResponse));
        }
        let mut request = self
            .http
            .post(YOU_ENDPOINT)
            .header(ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .header("x-allowed-tools", YOU_TOOL)
            .json(&message);
        if let Some(id) = &session_id {
            request = request.header("mcp-session-id", id.as_ref());
        }
        self.cancellation
            .run_until_cancelled(async {
                let response = send(request, Provider::You)
                    .await
                    .map_err(McpError::Client)?;
                if matches!(
                    response.status(),
                    StatusCode::ACCEPTED | StatusCode::NO_CONTENT
                ) {
                    return Ok(StreamableHttpPostResponse::Accepted);
                }
                let session = response
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                match media_type(&response) {
                    Some("application/json") => {
                        let message = read_json(response).await.map_err(McpError::Client)?;
                        Ok(StreamableHttpPostResponse::Json(message, session))
                    }
                    Some("text/event-stream") => {
                        let stream = response_sse(response)
                            .take_until(self.cancellation.clone().cancelled_owned())
                            .boxed();
                        Ok(StreamableHttpPostResponse::Sse(stream, session))
                    }
                    _ => Err(McpError::Client(ProviderFailure::BadResponse)),
                }
            })
            .await
            .unwrap_or(Err(McpError::Client(ProviderFailure::Cancelled)))
    }

    async fn delete_session(
        &self,
        _: Arc<str>,
        _: Arc<str>,
        _: Option<String>,
    ) -> std::result::Result<(), McpError> {
        // This transport makes no further requests on cancellation or when closing a one-shot search.
        Err(McpError::ServerDoesNotSupportDeleteSession)
    }

    async fn get_stream(
        &self,
        _: Arc<str>,
        _: Arc<str>,
        _: Option<String>,
        _: Option<String>,
    ) -> std::result::Result<BoxStream<'static, std::result::Result<Sse, SseError>>, McpError> {
        // Only consume a response stream opened by an approved POST. No background subscriptions or retries.
        Err(McpError::ServerDoesNotSupportSse)
    }
}

fn allowed_mcp_message(message: &ClientJsonRpcMessage) -> bool {
    match message {
        ClientJsonRpcMessage::Request(request) => match &request.request {
            ClientRequest::InitializeRequest(_) => true,
            ClientRequest::CallToolRequest(request) => request.params.name == YOU_TOOL,
            _ => false,
        },
        ClientJsonRpcMessage::Notification(notification) => matches!(
            &notification.notification,
            ClientNotification::InitializedNotification(_)
        ),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderFailure {
    InvalidKey,
    Quota,
    Offline,
    Timeout,
    Rejected,
    BadResponse,
    TooLarge,
    Cancelled,
}
impl fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidKey => "Brave Search rejected the API key. Check it in Settings.",
            Self::Quota => "Search quota or rate limit reached. Continue without search or try again later.",
            Self::Offline => "Could not reach the search provider. Check your connection or continue without search.",
            Self::Timeout => "Search timed out. Try again or continue without search.",
            Self::Rejected => "The provider rejected this query. Edit it or continue without search.",
            Self::BadResponse => "The search provider returned an unexpected response. Continue without search or try again.",
            Self::TooLarge => "The search response was too large. Try a narrower query or continue without search.",
            Self::Cancelled => "Search was cancelled.",
        })
    }
}
impl std::error::Error for ProviderFailure {}

impl ProviderFailure {
    fn transport(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Offline
        }
    }

    fn check_status(provider: Provider, status: StatusCode) -> std::result::Result<(), Self> {
        if status.is_success() {
            return Ok(());
        }
        Err(match status {
            StatusCode::TOO_MANY_REQUESTS | StatusCode::PAYMENT_REQUIRED => Self::Quota,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if provider == Provider::Brave => {
                Self::InvalidKey
            }
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Self::Rejected,
            _ if status.is_server_error() => Self::Offline,
            _ => Self::BadResponse,
        })
    }
}

async fn send(
    request: RequestBuilder,
    provider: Provider,
) -> std::result::Result<Response, ProviderFailure> {
    let response = request.send().await.map_err(ProviderFailure::transport)?;
    ProviderFailure::check_status(provider, response.status())?;
    Ok(response)
}

fn media_type(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .next()
        .map(str::trim)
}

fn response_sse(response: Response) -> impl Stream<Item = Result<Sse, SseError>> {
    let mut remaining = MAX_RESPONSE_BYTES;
    SseStream::from_bytes_stream(response.bytes_stream().map(move |chunk| {
        let chunk = chunk.map_err(ProviderFailure::transport)?;
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(ProviderFailure::TooLarge)?;
        Ok::<_, ProviderFailure>(chunk)
    }))
}

async fn parallel_sse_reply(
    events: impl Stream<Item = Result<Sse, SseError>>,
) -> Result<CallToolResult, ProviderFailure> {
    let mut events = std::pin::pin!(events);
    while let Some(event) = events.next().await {
        let event = event.map_err(|error| match error {
            SseError::Body(error) => error
                .downcast_ref::<ProviderFailure>()
                .copied()
                .unwrap_or(ProviderFailure::BadResponse),
            _ => ProviderFailure::BadResponse,
        })?;
        if let Some(data) = event.data
            && let Ok(message) = serde_json::from_str(&data)
            && let Some(reply) = parallel_reply(message)?
        {
            return Ok(reply);
        }
    }
    Err(ProviderFailure::BadResponse)
}

fn parallel_reply(mut message: Value) -> Result<Option<CallToolResult>, ProviderFailure> {
    if message["id"].as_u64() != Some(PARALLEL_REQUEST_ID) {
        return Ok(None);
    }
    if let Some(error) = message.get("error") {
        return Err(mcp_rejection(error["message"].as_str().unwrap_or_default()));
    }
    let result = message
        .get_mut("result")
        .ok_or(ProviderFailure::BadResponse)?
        .take();
    serde_json::from_value(result)
        .map(Some)
        .map_err(|_| ProviderFailure::BadResponse)
}

async fn read_json<T: DeserializeOwned>(
    mut response: Response,
) -> std::result::Result<T, ProviderFailure> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(ProviderFailure::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ProviderFailure::transport)? {
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(ProviderFailure::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| ProviderFailure::BadResponse)
}

fn you_error(error: impl std::error::Error + Send + Sync + 'static) -> anyhow::Error {
    let error = anyhow::Error::new(error);
    for source in error.chain() {
        if let Some(McpError::Client(error)) = source.downcast_ref::<McpError>() {
            return (*error).into();
        }
        if let Some(rmcp::service::ServiceError::McpError(error)) =
            source.downcast_ref::<rmcp::service::ServiceError>()
        {
            return mcp_rejection(&error.message).into();
        }
    }
    ProviderFailure::BadResponse.into()
}

fn mcp_rejection(message: &str) -> ProviderFailure {
    if is_quota_error(message) {
        ProviderFailure::Quota
    } else {
        ProviderFailure::Rejected
    }
}

fn is_quota_error(message: &str) -> bool {
    let lower = clip_utf8(message, 2048).to_ascii_lowercase();
    [
        "quota",
        "rate limit",
        "too many requests",
        "daily limit",
        "queries per day",
        "429",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

fn mcp_hits(reply: &CallToolResult, paths: &[&str]) -> Result<Vec<SearchHit>, ProviderFailure> {
    if reply.is_error == Some(true) {
        let limited = reply
            .content
            .iter()
            .filter_map(|content| content.raw.as_text())
            .any(|content| is_quota_error(&content.text));
        return Err(if limited {
            ProviderFailure::Quota
        } else {
            ProviderFailure::Rejected
        });
    }
    let mut hits = Vec::new();
    if let Some(data) = &reply.structured_content {
        collect_hits(data, paths, &mut hits);
    }
    if hits.is_empty() {
        for text in reply
            .content
            .iter()
            .filter_map(|content| content.raw.as_text())
        {
            if let Ok(data) = serde_json::from_str::<Value>(&text.text) {
                collect_hits(&data, paths, &mut hits);
            }
            if hits.len() == MAX_RESULTS {
                break;
            }
        }
    }
    Ok(hits)
}

fn collect_hits(data: &Value, paths: &[&str], hits: &mut Vec<SearchHit>) {
    for row in paths
        .iter()
        .filter_map(|path| data.pointer(path)?.as_array())
        .flatten()
    {
        if hits.len() == MAX_RESULTS {
            break;
        }
        let Some(raw_url) = row.get("url").and_then(Value::as_str) else {
            continue;
        };
        if raw_url.len() > 2048
            || raw_url
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            continue;
        }
        let Ok(url) = Url::parse(raw_url) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            continue;
        }
        if hits.iter().any(|hit| hit.url == url.as_str()) {
            continue;
        }
        let Some(raw_title) = row.get("title").and_then(Value::as_str) else {
            continue;
        };
        let title = plain_text(raw_title, 240);
        if title.is_empty() {
            continue;
        }
        let snippet = [
            row.get("description").and_then(Value::as_str),
            first_text(row, "/snippets"),
            first_text(row, "/excerpts"),
            first_text(row, "/contents/highlights"),
        ]
        .into_iter()
        .flatten()
        .map(|text| plain_text(text, 720))
        .find(|text| !text.is_empty())
        .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url: url.into(),
            snippet,
        });
    }
}

fn first_text<'a>(data: &'a Value, pointer: &str) -> Option<&'a str> {
    data.pointer(pointer)?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|text| !text.trim().is_empty())
}

fn plain_text(input: &str, limit: usize) -> String {
    let raw = clip_utf8(input, limit * 8);
    let mut plain = String::with_capacity(raw.len());
    let mut remaining = raw;
    while let Some((before, rest)) = remaining.split_once('<') {
        plain.push_str(before);
        if let Some((tag, after)) = rest.split_once('>')
            && tag.starts_with(|ch: char| ch.is_ascii_alphabetic() || matches!(ch, '/' | '!'))
            && !tag.contains('<')
        {
            remaining = after;
            continue;
        }
        plain.push('<');
        remaining = rest;
    }
    plain.push_str(remaining);
    let decoded = html_escape::decode_html_entities(&plain);
    let mut output = String::with_capacity(decoded.len().min(limit));
    let mut gap = false;
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            gap = !output.is_empty();
        } else if !ch.is_control()
            && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            if output.len() + usize::from(gap) + ch.len_utf8() > limit {
                break;
            }
            if gap {
                output.push(' ');
            }
            output.push(ch);
            gap = false;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_bounded_attributed_links_without_exposing_other_fields() {
        let data = json!({"web": {"results": [
            {"title": "Bad", "url": "javascript:alert(1)"},
            {"title": "Credentials", "url": "https://user:pass@example.com"},
            {"url": "https://example.com/missing-title"},
            {"title": " <b>News</b> &amp; weather ", "url": "https://example.com/", "description": "A\n<mark>forecast</mark>", "thumbnail": "https://example.com/no-fetch"},
            {"title": "Duplicate", "url": "https://example.com"},
            {"title": "Source 2", "url": "http://example.com/2"},
            {"title": "Source 3", "url": "https://example.com/3"},
            {"title": "Source 4", "url": "https://example.com/4"},
            {"title": "Source 5", "url": "https://example.com/5"},
            {"title": "Source 6", "url": "https://example.com/6"}
        ]}});
        let mut hits = Vec::new();
        collect_hits(&data, &["/web/results"], &mut hits);
        assert_eq!(hits.len(), 5);
        assert_eq!(
            hits[0],
            SearchHit {
                title: "News & weather".into(),
                url: "https://example.com/".into(),
                snippet: "A forecast".into()
            }
        );
        assert_eq!(hits[4].title, "Source 5");
    }

    #[test]
    fn understands_mcp_structured_and_legacy_json_results() -> Result<()> {
        let payload = json!({"results": {"web": [{ "url":"https://example.com/", "title":"Weather", "snippets":["Snow tomorrow"] }]}});
        let structured: CallToolResult = serde_json::from_value(json!({
            "content": [],
            "structuredContent": payload,
            "isError": false,
        }))?;
        let legacy = CallToolResult::success(vec![rmcp::model::Content::text(payload.to_string())]);
        let paths = &["/results/web", "/results/news"];
        let hits = mcp_hits(&legacy, paths)?;
        assert_eq!(mcp_hits(&structured, paths)?, hits);
        assert_eq!(hits[0].snippet, "Snow tomorrow");
        Ok(())
    }

    #[tokio::test]
    async fn parallel_reads_matching_sse_result_without_waiting_for_stream_close() -> Result<()> {
        let payload = json!({"results": [
            {"title": "Unsafe", "url": "file:///local.txt"},
            {"title": "Weather", "url": "https://example.com/", "excerpts": ["", "Snow <b>tomorrow</b>"]}
        ]});
        let response = json!({
            "jsonrpc": "2.0", "id": PARALLEL_REQUEST_ID,
            "result": {"content": [
                {"type": "text", "text": "Search completed"},
                {"type": "text", "text": payload.to_string()}
            ]}
        });
        let bytes = format!(
            ": keepalive\n\nevent: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}\n\nevent: message\ndata: {response}\n\n"
        );
        let stream =
            futures::stream::once(async { Ok::<_, ProviderFailure>(std::io::Cursor::new(bytes)) })
                .chain(futures::stream::pending());
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            parallel_sse_reply(SseStream::from_bytes_stream(stream)),
        )
        .await??;

        assert_eq!(
            mcp_hits(&result, &["/results"])?,
            [SearchHit {
                title: "Weather".into(),
                url: "https://example.com/".into(),
                snippet: "Snow tomorrow".into(),
            }]
        );
        Ok(())
    }

    #[test]
    fn parallel_accepts_structured_results_and_does_not_expose_rpc_error_text() -> Result<()> {
        let reply = parallel_reply(json!({
            "jsonrpc": "2.0", "id": PARALLEL_REQUEST_ID,
            "result": {
                "content": [],
                "structuredContent": {"results": [
                    {"title": "Weather", "url": "https://example.com/", "excerpts": ["Snow tomorrow"]}
                ]}
            }
        }))?
        .expect("matching result");
        assert_eq!(mcp_hits(&reply, &["/results"])?[0].snippet, "Snow tomorrow");

        let error = parallel_reply(json!({
            "jsonrpc": "2.0", "id": PARALLEL_REQUEST_ID,
            "error": {"code": -32000, "message": "Rate limit for sensitive query"}
        }))
        .unwrap_err();
        assert_eq!(error, ProviderFailure::Quota);
        assert!(!error.to_string().contains("sensitive query"));
        Ok(())
    }

    #[test]
    fn mcp_cannot_send_extraction_or_resource_requests() -> Result<()> {
        for (name, allowed) in [
            ("you-search", true),
            ("you-extract", false),
            ("you-research", false),
        ] {
            let message = serde_json::from_value(json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                    "name": name, "arguments": {"query": "weather"}
                }
            }))?;
            assert_eq!(allowed_mcp_message(&message), allowed);
        }
        let resource = serde_json::from_value(json!({
            "jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": {"uri": "file:///local.txt"}
        }))?;
        assert!(!allowed_mcp_message(&resource));
        Ok(())
    }

    #[test]
    fn key_and_status_errors_do_not_leak_secrets() -> Result<()> {
        let fake = "test-key-never-print";
        let key = BraveKey::new(fake.into())?;
        assert!(!format!("{key:?}").contains(fake));
        assert!(!format!("{:?}", key.header()).contains(fake));
        assert!(BraveKey::new("valid\r\nX-Header: injected".into()).is_err());
        assert_eq!(
            ProviderFailure::check_status(Provider::Brave, StatusCode::UNAUTHORIZED),
            Err(ProviderFailure::InvalidKey)
        );
        assert_eq!(
            ProviderFailure::check_status(Provider::You, StatusCode::TOO_MANY_REQUESTS),
            Err(ProviderFailure::Quota)
        );
        assert_eq!(
            ProviderFailure::check_status(Provider::Brave, StatusCode::TEMPORARY_REDIRECT),
            Err(ProviderFailure::BadResponse)
        );
        assert!(validate_query("\n").is_err());
        assert!(validate_query(&"x ".repeat(51)).is_err());
        assert!(validate_query("  café weather  ").is_ok());
        Ok(())
    }
}
