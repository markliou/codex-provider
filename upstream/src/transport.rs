//! The final hop to upstream, with Codex's own HTTP and WebSocket clients:
//! the native header orders, the per-request client, the WebSocket connector
//! and the relay of an open socket.
//!
//! Used by the pool, which sends in process. It was first the loopback hop a
//! Go pool sent through (removed with the Go code); the rules came unchanged.

use bytes::Bytes;
use codex_http_client::EncodedJsonBody;
use codex_http_client::HttpClientBuilder;
use codex_http_client::HttpClientFactory;
use codex_http_client::HttpTransport;
use codex_http_client::OutboundProxyPolicy;
use codex_http_client::Request as CodexRequest;
use codex_http_client::RequestBody;
use codex_http_client::RequestCompression;
use codex_http_client::ReqwestTransport;
use codex_http_client::TransportError;
use codex_websocket_client::WebSocketConnector;
use futures::SinkExt;
use futures::StreamExt;
use http::HeaderMap;
use http::HeaderName;
use http::Method;
use http::StatusCode;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::extensions::ExtensionsConfig;
use tokio_tungstenite::tungstenite::extensions::compression::deflate::DeflateConfig;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// The control headers the Go pool once set on its loopback hop to this code.
/// Nothing sets them now; they stay on the not-forwarded lists so a client
/// that sends one cannot have it reach upstream, where no native Codex sends
/// it.
pub const UPSTREAM_URL: &str = "x-codex-upstream-url";
pub const UPSTREAM_IDENTITY: &str = "x-codex-upstream-identity";
pub const UPSTREAM_COMPRESSION: &str = "x-codex-upstream-compression";
pub const UPSTREAM_HEADER_ORDER: &str = "x-codex-upstream-header-order";

/// Header order of a native Codex 0.163.0 Responses request to the Codex
/// backend, captured on the wire. Provider headers and turn headers come first,
/// then `accept`; the body step adds `content-encoding` and `content-type`;
/// auth adds `authorization` and `chatgpt-account-id`; the client's default
/// headers add `originator` and `user-agent` last. Codex headers not listed
/// here keep their relative order after `thread-id`.
///
/// The subagent, memgen, attestation and responses-lite headers never appear
/// in a CLI capture (a subagent, a memory job, the Desktop app, a lite model
/// send them). Their places come from Codex's own assembly instead: core
/// client.rs build_responses_options extends the compatibility headers
/// (responses_metadata.rs: window id, turn metadata, parent thread, subagent;
/// then memgen), then inserts attestation and responses-lite, and the routing
/// hint is inserted after the options are built. Unlisted, they were written
/// after thread-id, where no native Codex puts them.
///
/// From 0.174 every Responses request carries two exclusion headers (core
/// client.rs): `x-codex-exclude-stream-fields` joins the provider headers
/// after `version` (with_default_stream_exclusions, applied after the
/// provider's own headers resolve), and `x-codex-exclude` is the first of the
/// turn headers (build_responses_headers inserts it before the beta features).
///
/// The installation id header (Codex 0.175, installation_id.rs HEADER) is
/// inserted into the options' extra headers last, after the routing hint, and
/// codex-api endpoint/responses.rs then adds x-client-request-id, session-id
/// and thread-id behind them. No capture can place it: a native Codex sends it
/// only to an OpenAI endpoint, never to wire-capture's server.
pub const LEADING: &[&str] = &[
    "version",
    "x-codex-exclude-stream-fields",
    "x-codex-exclude",
    "x-codex-beta-features",
    "x-codex-turn-state",
    "x-codex-window-id",
    "x-codex-turn-metadata",
    "x-codex-parent-thread-id",
    "x-openai-subagent",
    "x-openai-memgen-request",
    "x-oai-attestation",
    "x-openai-internal-codex-responses-lite",
    "x-codex-routing-hint",
    "x-codex-installation-id",
    "x-client-request-id",
    "session-id",
    "thread-id",
];
pub const BEFORE_BODY: &[&str] = &["accept"];
pub const AFTER_BODY: &[&str] = &[
    "authorization",
    "chatgpt-account-id",
    "x-openai-fedramp",
    "originator",
    "user-agent",
];
/// Hop-by-hop and framing headers belong to each connection, and the body step
/// owns content headers, so none of them are copied from the pool's request.
pub const NOT_FORWARDED: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "content-length",
    "content-type",
    "content-encoding",
    "accept-encoding",
    UPSTREAM_URL,
    UPSTREAM_IDENTITY,
    UPSTREAM_COMPRESSION,
    UPSTREAM_HEADER_ORDER,
];

/// Handshake headers in the order a native Codex inserts them into its
/// request; the WebSocket writer then reorders them on the wire
/// (ordered_websocket_headers). Codex builds the map in core client.rs
/// connect_websocket: build_websocket_headers (beta features, the request
/// and session ids, the compatibility headers, the routing hint,
/// attestation, the beta header, the timing opt-in), then the thread's own
/// Responses headers, then (0.175) the installation id; codex-api
/// endpoint/responses_websocket.rs merge_request_headers puts the provider's
/// headers (version) first and the default headers (originator, user agent)
/// after, where absent; auth adds authorization and chatgpt-account-id last.
///
/// Rotated as the writer rotates it, the order without the newer headers is
/// the handshake of a native Codex 0.163.0 captured on the wire (chatgpt-
/// account-id, authorization, user-agent, originator, openai-beta, version,
/// ...). The parent thread, subagent, memgen, routing hint, attestation and
/// timing headers are in no capture and are placed from the source above, as
/// is the installation id, which a native Codex sends only to an OpenAI
/// endpoint and so never to wire-capture's server. A native handshake carries
/// no turn state.
///
/// The 0.174 exclusion headers sit where the HTTP request has them: the
/// stream-field exclusion with the provider headers after `version`
/// (merge_request_headers starts from the provider's headers), then
/// `x-codex-exclude` first of build_websocket_headers, which starts from
/// build_responses_headers (core client.rs).
pub const WS_ORDER: &[&str] = &[
    "version",
    "x-codex-exclude-stream-fields",
    "x-codex-exclude",
    "x-codex-beta-features",
    "x-client-request-id",
    "session-id",
    "thread-id",
    "x-codex-window-id",
    "x-codex-turn-metadata",
    "x-codex-parent-thread-id",
    "x-openai-subagent",
    "x-openai-memgen-request",
    "x-codex-routing-hint",
    "x-oai-attestation",
    "openai-beta",
    "x-responsesapi-include-timing-metrics",
];
/// Inserted after every other Codex header (WS_ORDER, then those it does not
/// list, in their own order), in this order.
pub const WS_TRAILING: &[&str] = &[
    "x-codex-installation-id",
    "originator",
    "user-agent",
    "authorization",
    "chatgpt-account-id",
];
pub const WS_NOT_FORWARDED: &[&str] = &[
    "host",
    "connection",
    "upgrade",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-extensions",
    "sec-websocket-protocol",
    "x-codex-turn-state",
    "content-length",
    UPSTREAM_URL,
    UPSTREAM_IDENTITY,
    UPSTREAM_COMPRESSION,
];
pub struct Transports {
    // Codex's default factory (transport default proxy, no PSP cookie), from
    // which each WebSocket connection gets its own connector.
    factory: HttpClientFactory,
    // The upstream switch, off (SPEC.md, upstream switch). Every request and
    // socket the pool opens passes through here, so this is the backstop
    // that holds even if a caller forgets to check the switch first. The
    // owner flips it from the Console while the pool runs, so it is read on
    // every send rather than fixed at startup.
    closed: AtomicBool,
}

/// Why a send was refused while the upstream switch is off.
pub const UPSTREAM_CLOSED: &str = "upstream is closed on this pool (the upstream switch is off)";

impl Transports {
    pub fn new() -> std::io::Result<Self> {
        let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);
        // Fail at startup, not on the first socket, if Codex's TLS setup
        // (native roots, custom CA) cannot be built.
        WebSocketConnector::new(&factory).map_err(std::io::Error::other)?;
        // Closed until App::new opens it from the switch's saved state, so
        // nothing can go upstream before the pool knows the owner allows it.
        Ok(Self {
            factory,
            closed: AtomicBool::new(true),
        })
    }

    /// Opens or closes upstream for every send that starts after this call.
    pub fn set_upstream(&self, enabled: bool) {
        self.closed.store(!enabled, Ordering::SeqCst);
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    // A new connector per connection, as Codex builds one in every
    // ResponsesWebsocketClient::connect (codex-api endpoint/
    // responses_websocket.rs). A connector shared across connections keeps
    // OpenSSL's session cache, so a later socket resumed the earlier TLS
    // session and sent a pre_shared_key ClientHello no native Codex sends;
    // wire-capture.sh caught it once the pool opened a second socket.
    pub fn websocket(&self) -> std::io::Result<WebSocketConnector> {
        WebSocketConnector::new(&self.factory).map_err(std::io::Error::other)
    }

    // A new client per request, as Codex builds one for every Responses,
    // compaction, memories and realtime call (core/src/client.rs
    // build_api_transport -> login default_client create_client_for_route).
    // So each request opens its own connection with a full TLS handshake.
    // A client kept per account reused connections and resumed TLS sessions
    // (a pre_shared_key ClientHello), neither of which a native Codex does;
    // wire-capture.sh caught the resumption. No account's request can ride
    // another's connection either way. Cloudflare infrastructure cookies are
    // process-global in Codex itself (codex-http-client keeps only those and
    // the __oailb routing cookie, never account cookies), so they stay shared.
    pub fn client(&self) -> ReqwestTransport {
        // Codex's default client: Cloudflare cookie store, transport default
        // proxy and TLS, custom-CA fallback. Request logging is off because
        // these requests carry account credentials.
        #[allow(deprecated)]
        let client = HttpClientBuilder::new()
            .with_chatgpt_cloudflare_cookie_store()
            .without_request_logging()
            .build_with_transport_default_proxy_and_custom_ca_fallback();
        ReqwestTransport::from_http_client(client)
    }
}

/// Splits the pool's headers by an explicit order: header names before the
/// body step, `|`, then names after it (for example
/// "user-agent,authorization,chatgpt-account-id|"). The pool's own backend
/// calls and passthrough paths have native orders of their own, captured from
/// a native Codex. Headers the order does not name are dropped: the pool names
/// every header such a request carries, so anything else is not part of the
/// native request.
pub fn named_order_headers(incoming: &HeaderMap, order: &str) -> (HeaderMap, HeaderMap) {
    let (first, second) = order.split_once('|').unwrap_or((order, ""));
    let pick = |names: &str| {
        let mut headers = HeaderMap::new();
        for name in names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let lower = name.to_ascii_lowercase();
            if NOT_FORWARDED.contains(&lower.as_str()) {
                continue;
            }
            copy_all(incoming, &lower, &mut headers);
        }
        headers
    };
    (pick(first), pick(second))
}

/// Splits the pool's headers into the three groups Codex builds a request
/// from, each in native order.
pub fn ordered_headers(incoming: &HeaderMap) -> (HeaderMap, HeaderMap) {
    let mut before = HeaderMap::new();
    let mut after = HeaderMap::new();
    let is_listed = |name: &str| {
        LEADING.contains(&name) || BEFORE_BODY.contains(&name) || AFTER_BODY.contains(&name)
    };
    for name in LEADING {
        copy_all(incoming, name, &mut before);
    }
    let mut seen: Vec<HeaderName> = Vec::new();
    for name in incoming.keys() {
        let lower = name.as_str();
        if is_listed(lower) || NOT_FORWARDED.contains(&lower) || seen.contains(name) {
            continue;
        }
        seen.push(name.clone());
        for value in incoming.get_all(name) {
            before.append(name.clone(), value.clone());
        }
    }
    for name in BEFORE_BODY {
        copy_all(incoming, name, &mut before);
    }
    for name in AFTER_BODY {
        copy_all(incoming, name, &mut after);
    }
    (before, after)
}

pub fn copy_all(from: &HeaderMap, name: &str, to: &mut HeaderMap) {
    let Ok(header) = HeaderName::from_bytes(name.as_bytes()) else {
        return;
    };
    for value in from.get_all(&header) {
        to.append(header.clone(), value.clone());
    }
}

/// Upstream's answer headers as relayed to the client. Content-Encoding is
/// copied only because Codex's client (0.171+, reqwest "gzip" and "zstd")
/// removes it from an answer it has decoded: what is left describes the body
/// the pool relays. Do not strip it here: an answer in an encoding the client
/// does not decode keeps both the header and its still-compressed body.
pub fn response_headers(upstream: &HeaderMap) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in upstream {
        match name.as_str() {
            "connection" | "keep-alive" | "transfer-encoding" | "content-length" | "trailer"
            | "upgrade" => {}
            _ => {
                headers.append(name.clone(), value.clone());
            }
        }
    }
    headers
}

/// Codex's Responses WebSocket configuration: default limits plus the
/// permessage-deflate offer.
pub fn websocket_config() -> WebSocketConfig {
    let mut extensions = ExtensionsConfig::default();
    extensions.permessage_deflate = Some(DeflateConfig::default());
    let mut config = WebSocketConfig::default();
    config.extensions = extensions;
    config
}

/// Names of the headers the WebSocket library puts into a client request
/// itself (`into_client_request`) and later removes to write them first.
pub const WS_LIBRARY_HEADERS: usize = 5;

/// Builds the header map to append to the library's client request, in the
/// order a native Codex appends its own (WS_ORDER, the Codex headers it does
/// not list, WS_TRAILING). The library removes its own five headers before
/// writing the rest, and each removal swaps the map's last entry into the
/// freed slot, so the last five appended come out first and in reverse. A
/// native Codex goes through the same writer, so appending in Codex's order
/// gives Codex's wire order for whichever headers are present; a list kept in
/// wire order instead holds only for the set it was captured with, and a
/// header joining the last five (the 0.175 installation id) moved openai-beta
/// to where Codex inserted it. Verified against a native capture.
pub fn ordered_websocket_headers(incoming: &HeaderMap) -> HeaderMap {
    let mut names: Vec<HeaderName> = Vec::new();
    let take = |name: &HeaderName, names: &mut Vec<HeaderName>| {
        if !names.contains(name) {
            names.push(name.clone());
        }
    };
    for name in WS_ORDER {
        if let Ok(header) = HeaderName::from_bytes(name.as_bytes())
            && incoming.contains_key(&header)
        {
            take(&header, &mut names);
        }
    }
    for name in incoming.keys() {
        let lower = name.as_str();
        if WS_ORDER.contains(&lower)
            || WS_TRAILING.contains(&lower)
            || WS_NOT_FORWARDED.contains(&lower)
        {
            continue;
        }
        take(name, &mut names);
    }
    for name in WS_TRAILING {
        if let Ok(header) = HeaderName::from_bytes(name.as_bytes())
            && incoming.contains_key(&header)
        {
            take(&header, &mut names);
        }
    }
    let mut headers = HeaderMap::new();
    for name in names {
        for value in incoming.get_all(&name) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers
}

pub async fn relay<L, U>(local: L, upstream: U)
where
    L: futures::Stream<Item = Result<Message, WsError>>
        + futures::Sink<Message, Error = WsError>
        + Unpin,
    U: futures::Stream<Item = Result<Message, WsError>>
        + futures::Sink<Message, Error = WsError>
        + Unpin,
{
    let (mut local_tx, mut local_rx) = local.split();
    let (mut upstream_tx, mut upstream_rx) = upstream.split();
    let to_upstream = async {
        while let Some(Ok(message)) = local_rx.next().await {
            let closing = message.is_close();
            // Pings and pongs on the pool's leg are answered by that leg.
            if message.is_ping() || message.is_pong() {
                continue;
            }
            if upstream_tx.send(message).await.is_err() || closing {
                break;
            }
        }
        let _ = upstream_tx.close().await;
    };
    let to_local = async {
        while let Some(Ok(message)) = upstream_rx.next().await {
            let closing = message.is_close();
            if message.is_ping() || message.is_pong() {
                continue;
            }
            if local_tx.send(message).await.is_err() || closing {
                break;
            }
        }
        let _ = local_tx.close().await;
    };
    tokio::select! {
        () = to_upstream => {}
        () = to_local => {}
    }
}

/// Upstream's answer: status, its headers (hop-by-hop ones removed) and the
/// body as it arrives. A non-2xx answer is an answer too, with its body.
pub struct UpstreamResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: crate::pool::stream::ByteStream,
}

/// Upstream could not be reached at all, as opposed to answering with an
/// error: the pool treats it as a transport failure and may fail over.
#[derive(Debug)]
pub enum SendFailure {
    Timeout,
    Connection(String),
    /// The request itself could not be assembled.
    Prepare(String),
}

impl std::fmt::Display for SendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("request timed out"),
            Self::Connection(detail) => write!(f, "connection failed: {detail}"),
            Self::Prepare(detail) => write!(f, "request could not be prepared: {detail}"),
        }
    }
}

/// Assembles a request as Codex's request type does: the headers set before
/// the body step in native order (`order` names them for a non-Responses
/// request, see named_order_headers), the body step, and the headers a
/// client adds after it. The bytes are encoded as given: re-serializing a
/// parsed value would reorder keys. A body that is not JSON cannot be
/// compressed by Codex's request type and is sent raw.
pub fn build_request(
    method: Method,
    url: String,
    headers: &HeaderMap,
    body: Bytes,
    compression: RequestCompression,
    order: Option<&str>,
) -> Result<(CodexRequest, HeaderMap), String> {
    let (before, after) = match order {
        Some(order) => named_order_headers(headers, order),
        None => ordered_headers(headers),
    };
    let mut codex_request = CodexRequest::new(method.clone(), url);
    codex_request.headers = before;
    let is_json = method != Method::GET
        && serde_json::from_slice::<&serde_json::value::RawValue>(&body).is_ok();
    if is_json {
        let raw: &serde_json::value::RawValue =
            serde_json::from_slice(&body).map_err(|error| format!("request body: {error}"))?;
        let encoded =
            EncodedJsonBody::encode(raw).map_err(|error| format!("request body: {error}"))?;
        codex_request.body = Some(RequestBody::EncodedJson(encoded));
        codex_request.compression = compression;
    } else if !body.is_empty() {
        codex_request.body = Some(RequestBody::Raw(body));
    }
    Ok((codex_request, after))
}

/// Sends with Codex's client: Codex's request assembly (the body step adds
/// its content headers), the headers a client adds after it, and a fresh
/// client per request (Transports::client).
pub async fn send_request(
    transports: &Transports,
    codex_request: CodexRequest,
    after: &HeaderMap,
) -> Result<UpstreamResponse, SendFailure> {
    if transports.closed() {
        return Err(SendFailure::Prepare(UPSTREAM_CLOSED.to_string()));
    }
    let mut prepared = codex_request
        .into_prepared()
        .map_err(|error| SendFailure::Prepare(format!("prepare request: {error}")))?;
    for (name, value) in after {
        prepared.headers.append(name.clone(), value.clone());
    }
    match transports.client().stream(prepared).await {
        Ok(streamed) => Ok(UpstreamResponse {
            status: streamed.status,
            headers: response_headers(&streamed.headers),
            body: Box::pin(
                streamed
                    .bytes
                    .map(|chunk| chunk.map_err(|error| error.to_string())),
            ),
        }),
        Err(TransportError::Http {
            status,
            headers,
            body,
            ..
        }) => Ok(UpstreamResponse {
            status,
            headers: headers.as_ref().map(response_headers).unwrap_or_default(),
            body: crate::pool::stream::byte_stream_from(body.unwrap_or_default()),
        }),
        Err(TransportError::Timeout) => Err(SendFailure::Timeout),
        Err(error) => Err(SendFailure::Connection(error.to_string())),
    }
}

/// Assembles one of the pool's own calls, as composed by own_call.rs: the
/// headers before the body step, the JSON body (the body step adds its
/// content-type), and the headers a client adds after it.
pub fn build_own_call(
    composed: crate::pool::own_call::Composed,
) -> Result<(CodexRequest, HeaderMap), String> {
    let mut codex_request = CodexRequest::new(composed.method, composed.url);
    codex_request.headers = composed.before_body;
    if let Some(json) = composed.json_body {
        let raw = serde_json::from_slice::<&serde_json::value::RawValue>(&json)
            .map_err(|error| error.to_string())?;
        let encoded = EncodedJsonBody::encode(raw).map_err(|error| error.to_string())?;
        codex_request.body = Some(RequestBody::EncodedJson(encoded));
    }
    Ok((codex_request, composed.after_body))
}

pub type UpstreamSocket = codex_websocket_client::WebSocketConnection;

/// How a WebSocket handshake to upstream ended without a socket.
pub enum WebSocketRefusal {
    /// Upstream answered the handshake with this status, headers and body.
    Http {
        status: StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
    },
    /// Upstream could not be reached.
    Connection(String),
}

/// Opens an upstream Responses WebSocket with Codex's own connector and its
/// permessage-deflate configuration, the handshake headers in native order.
/// Returns the socket and the upstream handshake's response headers.
pub async fn connect_websocket(
    transports: &Transports,
    url: &str,
    headers: &HeaderMap,
    routing_pin: Option<&codex_http_client::ChatGptRoutingAffinity>,
) -> Result<(UpstreamSocket, HeaderMap), WebSocketRefusal> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    if transports.closed() {
        return Err(WebSocketRefusal::Connection(UPSTREAM_CLOSED.to_string()));
    }
    let mut request = url
        .into_client_request()
        .map_err(|error| WebSocketRefusal::Connection(format!("upstream url: {error}")))?;
    request
        .headers_mut()
        .extend(ordered_websocket_headers(headers));
    // A Guardian reviewer's pin (pool/routing_pin.rs), merged the way Codex
    // merges it (core/src/client.rs connect_websocket): the shared jar's
    // cookies with their routing cookies replaced by the pin's. Without a pin
    // the connector adds the jar's cookies itself, after every other header;
    // the merged Cookie takes that same place, and with it present the
    // connector leaves it as is (websocket-client lib.rs connect_with_route).
    if let Some(pin) = routing_pin {
        let uri = request.uri().clone();
        let jar = transports.factory.chatgpt_cookie_header(&uri);
        if let Some(cookies) = pin.merge_cookie_header(&uri, jar.as_ref()) {
            request.headers_mut().insert(http::header::COOKIE, cookies);
        }
    }
    let connector = transports
        .websocket()
        .map_err(|error| WebSocketRefusal::Connection(error.to_string()))?;
    match connector.connect(request, websocket_config()).await {
        Ok((socket, handshake)) => Ok((socket, handshake.headers().clone())),
        Err(WsError::Http(refused)) => {
            let (parts, body) = refused.into_parts();
            Err(WebSocketRefusal::Http {
                status: parts.status,
                headers: parts.headers,
                body: body.unwrap_or_default(),
            })
        }
        Err(error) => Err(WebSocketRefusal::Connection(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(names: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for name in names {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                http::HeaderValue::from_static("v"),
            );
        }
        headers
    }

    /// What the WebSocket writer puts on the wire: its own five headers
    /// first, removed one by one, each removal swapping the last entry into
    /// the freed slot (ordered_websocket_headers).
    fn wire(appended: &HeaderMap) -> Vec<String> {
        let mut names: Vec<String> = [
            "host",
            "connection",
            "upgrade",
            "sec-websocket-version",
            "sec-websocket-key",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        names.extend(appended.keys().map(|name| name.as_str().to_string()));
        for slot in 0..WS_LIBRARY_HEADERS {
            names.swap_remove(slot);
        }
        names
    }

    // The handshake of a native Codex 0.163.0 captured on the wire (with the
    // routing hint Codex inserts after the compatibility headers).
    #[test]
    fn websocket_handshake_keeps_the_captured_order() {
        let headers = map(&[
            "authorization",
            "chatgpt-account-id",
            "user-agent",
            "originator",
            "openai-beta",
            "version",
            "x-codex-beta-features",
            "x-client-request-id",
            "session-id",
            "thread-id",
            "x-codex-window-id",
            "x-codex-turn-metadata",
            "x-codex-routing-hint",
        ]);
        assert_eq!(
            wire(&ordered_websocket_headers(&headers)),
            [
                "chatgpt-account-id",
                "authorization",
                "user-agent",
                "originator",
                "openai-beta",
                "version",
                "x-codex-beta-features",
                "x-client-request-id",
                "session-id",
                "thread-id",
                "x-codex-window-id",
                "x-codex-turn-metadata",
                "x-codex-routing-hint",
            ]
        );
    }

    // Codex 0.175 core client.rs connect_websocket inserts the installation
    // id after build_websocket_headers and before the default and auth
    // headers, so it joins the writer's last five and openai-beta stays where
    // Codex inserted it.
    #[test]
    fn websocket_installation_id_joins_the_rotated_headers() {
        let headers = map(&[
            "x-codex-installation-id",
            "authorization",
            "chatgpt-account-id",
            "user-agent",
            "originator",
            "openai-beta",
            "version",
            "x-codex-beta-features",
            "x-client-request-id",
            "session-id",
            "thread-id",
            "x-codex-window-id",
            "x-codex-turn-metadata",
            "x-codex-routing-hint",
            "x-codex-guardian",
        ]);
        assert_eq!(
            wire(&ordered_websocket_headers(&headers)),
            [
                "chatgpt-account-id",
                "authorization",
                "user-agent",
                "originator",
                "x-codex-installation-id",
                "version",
                "x-codex-beta-features",
                "x-client-request-id",
                "session-id",
                "thread-id",
                "x-codex-window-id",
                "x-codex-turn-metadata",
                "x-codex-routing-hint",
                "openai-beta",
                "x-codex-guardian",
            ]
        );
    }

    // Codex 0.175 ResponsesHttpExecutor inserts the installation id after the
    // routing hint; codex-api responses.rs adds the request, session and
    // thread ids behind it.
    #[test]
    fn http_installation_id_follows_the_routing_hint() {
        let headers = map(&[
            "thread-id",
            "x-codex-installation-id",
            "session-id",
            "x-codex-routing-hint",
            "x-client-request-id",
        ]);
        let (before, _) = ordered_headers(&headers);
        let names: Vec<&str> = before.keys().map(HeaderName::as_str).collect();
        assert_eq!(
            names,
            [
                "x-codex-routing-hint",
                "x-codex-installation-id",
                "x-client-request-id",
                "session-id",
                "thread-id",
            ]
        );
    }
}
