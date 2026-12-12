# SPEC.md — Personal Codex Pool HTTP Service

## First Rule: Host-Free, Portable Operation

This rule takes precedence over every other requirement in this specification.

Do not install software, runtimes, package managers, libraries, build tools, test tools, or service dependencies on the host. Any required software must be installed and run inside a Docker image or container, including temporary build, development, and test tooling.

Portability is the first priority for every design and implementation decision. The service must be reproducible from a clean Docker host using only version-controlled source, the Docker build context, Docker runtime options, and the mounted `/data` volume. Do not rely on host-specific paths, host-installed commands, host configuration, or manually provisioned host dependencies.

Before release or deployment testing, verify the implementation with Docker-only commands:

1. Run the pool's tests in Docker (`scripts/test/rust-check.sh`: rustfmt, clippy and `cargo test`).
2. Build the production image from the repository Dockerfile.
3. Run the Codex CLI/provider integration script against a mock upstream and prove Codex can use `config.toml` with `base_url`, `env_key`, and `wire_api = "responses"`; the same script must run `codex app-server` `model/list` and prove the provider catalog passes the bundled Codex decoder without falling back to bundled models.
4. Run the staged security audit and manually inspect staged changes before committing.

## 0. Purpose

Build a Dockerized, single-user Codex account-pool service inspired by Cockpit Tools' Codex API Service / `cockpit-cliproxy` sidecar.

The service must expose one OpenAI-compatible HTTP API endpoint to clients, while internally routing requests across multiple Codex/ChatGPT accounts or organizations using sticky failover.

Primary goals:

1. Run as a single Docker container started with `docker run`, not Docker Compose.
2. Accept API credentials and admin password configuration through Docker runtime options.
3. Store all account credentials, device-auth state, sticky routing state, cooldown state, logs, and runtime data only in a mounted `/data` volume.
4. Provide a simple web admin UI for account lifecycle management.
5. Replicate Cockpit Tools' Codex API compatibility surface as closely as practical:
   - OpenAI-compatible `/v1/models`
   - OpenAI Responses API passthrough: `/v1/responses`
   - Chat Completions passthrough: `/v1/chat/completions`
   - image generation/edit relay compatibility
   - optional Claude/Gemini/Ollama bridge endpoints if implemented
   - account health, usage stats, quota/cooldown display, and model list behavior through admin APIs
6. Default routing must balance new sticky sessions across healthy accounts without round-robining individual requests or moving existing sessions.

This is not a multi-tenant product. Assume one trusted owner/operator.

### 0.1 Intent comments and regression guardrails

Implementation changes must preserve source comments that explain non-obvious behavioral intent. Any change to fragile routing, failover, auth, device-auth refresh ownership, sticky sessions, duplicate-account handling, public/admin exposure, low-key UI wording, or code that was previously regressed must include a nearby comment explaining why the behavior exists and what future changes must not undo.

These comments are part of the product contract. They must explain purpose and regression risk, not merely describe the code. If a change alters one of these contracts, update this specification and the relevant source comment together.

---

## 1. Unified HTTP Surface

The service has two logical surfaces on one HTTP listener. Network reachability
is shared; authentication remains route-specific.

### 1.1 Public API surface

This is used by Codex CLI, IDEs, scripts, or OpenAI-compatible clients.

Combined default bind:

```text
0.0.0.0:8317
```

Public paths:

```text
GET  /v1/models
POST /v1/responses
POST /v1/responses/compact
POST /v1/chat/completions
POST /v1/images/generations
POST /v1/images/edits
POST /v1/messages
POST /v1/messages/count_tokens
GET  /v1beta/models
GET  /v1beta/models/*action
POST /v1beta/models/*action
GET  /api/version
GET  /api/tags
POST /api/show
POST /api/chat
```

Minimum MVP paths:

```text
GET  /v1/models
POST /v1/responses
POST /v1/chat/completions
```

### 1.2 Control UI and Admin API surface

This serves a public control page for account owners and a password-protected management mode for the owner.

UI paths:

```text
GET /
GET /admin
```

Admin API prefix:

```text
/admin/api/*
```

Public mode is visible without admin login and may show pool status, join/leave
controls, a Use to the end / Keep reserve switch per Codex account (9.7),
editable public owner notes, and strict same-identity repair for an
invalid in-pool Codex credential. Management APIs under `/admin/api/*`, except
login and public-dashboard endpoints, require strong password authentication.
Because this surface shares the provider listener, a non-loopback bind exposes
both `/v1` and `/admin`. Require explicit opt-in with
`CODEX_POOL_ALLOW_REMOTE_ADMIN=true`; merging the ports must not weaken the
route-level API-key, session, and CSRF boundaries.

**Update notice** (the owner's choice, 2026-11-11). In management mode only,
never on the public page, the Console tells the owner when the repository's
`main` has commits the running build lacks. The page carries the build's full
commit (`<meta name="codex-pool-commit">`, from `CODEX_POOL_BUILD_COMMIT`) and
the browser itself asks GitHub's public compare API
(`api.github.com/repos/markliou/codex-provider/compare/<commit>...main`); the
pool makes no such call, and the page's `connect-src` allows that one origin
for it. The notice shows how many commits main is ahead, its latest commit's
first line and time, and a link to the comparison; it also says when the build
is not on main at all (`diverged`) or was built with uncommitted changes.
GitHub states the comparison from main's side: `ahead` with `ahead_by` is
main past the build. A build equal to main (`identical`), one main is behind
(`behind`, a build not pushed yet), a 404 for a commit GitHub does not know,
and any failed answer show nothing. An
answer is reused for an hour per build in the browser's storage, and asked
again hourly while the Console stays open.

Unauthenticated and login chrome must use deliberately neutral copy, such as `Service`, `Access`, and `Continue`, instead of obvious Codex, pool, provider, or admin labels. This is passive exposure reduction for casual browsing and keyword probes, not a security boundary; management APIs remain protected server-side.

---

## 2. Docker Runtime Contract

The container must be runnable with plain `docker run`.

Example:

```bash
docker run -d \
  --name codex-pool \
  --restart unless-stopped \
  -p 8317:8317 \
  -v /srv/codex-pool/data:/data \
  -e CODEX_POOL_API_KEY="cpk_replace_with_long_random_key" \
  -e CODEX_POOL_ADMIN_PASSWORD_HASH='pbkdf2_hash_from_hash-password' \
  -e CODEX_POOL_DATA_DIR="/data" \
  -e CODEX_POOL_ADDR="0.0.0.0:8317" \
  -e CODEX_POOL_ALLOW_REMOTE_ADMIN=true \
  registry.gitlab.com/YOUR_NAMESPACE/codex-pool:latest
```

### 2.1 Supported environment variables

| Variable | Required | Default | Description |
|---|---:|---|---|
| `CODEX_POOL_API_KEY` | yes, unless `CODEX_POOL_API_KEYS` set | none | Single bearer key for public `/v1` access. |
| `CODEX_POOL_API_KEYS` | no | none | Comma-separated public API keys. |
| `CODEX_POOL_API_KEYS_FILE` | no | none | Path to file containing one public API key per line. |
| `CODEX_POOL_ADMIN_USERNAME` | no | `admin` | Internal admin session subject and legacy login API username. The UI uses password-only login. |
| `CODEX_POOL_ADMIN_PASSWORD_HASH` | yes | none | PBKDF2-HMAC-SHA256 hash emitted by the container's `hash-password` command. Do not require plaintext password. |
| `CODEX_POOL_DATA_DIR` | no | `/data` | Persistent runtime data root. |
| `CODEX_POOL_ADDR` | no | `0.0.0.0:8317` | Combined provider API and control/admin UI bind address, bound by the pool itself (one process; section 2.3). |
| `CODEX_POOL_PUBLIC_ADDR` | no | none | Compatibility alias for the former provider bind; used only when `CODEX_POOL_ADDR` is unset. |
| `CODEX_POOL_ALLOW_REMOTE_ADMIN` | no | `false` | Required if the combined address is non-loopback, acknowledging that `/admin` is reachable wherever `/v1` is reachable. |
| `CODEX_POOL_TRUSTED_PROXIES` | no | none | Comma-separated addresses or CIDRs of reverse proxies in front of the pool. Only a connection from one of them has its `X-Forwarded-For` (last entry) taken as the client address, which the admin login lockout counts by; from anywhere else the header is ignored. Without it, every client behind a proxy shares the proxy's lockout. An invalid value is a startup error. |
| `CODEX_POOL_PUBLIC_DASHBOARD` | no | `true` | Enable unauthenticated public pool status and join/leave controls on the control page. Set to `false` to hide the public mode. |
| `CODEX_POOL_LOG_LEVEL` | no | `info` | `debug`, `info`, `warn`, `error`. |
| `CODEX_POOL_REDACT_LOGS` | no | `true` | Redact tokens, auth headers, API keys, refresh tokens. |
| `CODEX_POOL_DEFAULT_MODEL` | no | `gpt-6.1-sol(xhigh)` | Default model when request omits model. |
| `CODEX_POOL_CODEX_BASE_URL` | no | `https://chatgpt.com/backend-api` | Codex/ChatGPT backend base URL used for quota reads and the legacy direct gateway. |
| `CODEX_POOL_CODEX_USAGE_URL` | no | `CODEX_POOL_CODEX_BASE_URL + /wham/usage` | Optional quota endpoint override for tests or compatible backends. |
| `CODEX_POOL_CODEX_RESET_CREDITS_URL` | no | `CODEX_POOL_CODEX_BASE_URL + /wham/rate-limit-reset-credits` | Optional reset-credit details endpoint override for tests or compatible backends. |
| `CODEX_POOL_CODEX_GATEWAY_MODE` | no | none | Retired with the CLIProxyAPI sidecar (2.3). Unset or `direct` is accepted; any other value stops startup with an error, so a deployment still asking for the sidecar is told rather than silently served differently. |
| `CODEX_POOL_ROUTING_STRATEGY` | no | `sticky_balanced` | `sticky_balanced` deterministically distributes new sessions across the highest-priority eligible account tier. `sticky_failover` preserves the legacy behavior that sends new sessions to the first preferred account. |
| `CODEX_POOL_SESSION_AFFINITY_TTL_MS` | no | `86400000` | Sticky session idle TTL. Successful requests refresh the binding expiry. |
| `CODEX_POOL_MAX_RETRY_ACCOUNTS` | no | `0` | Max account failover attempts per request. `0` means all configured accounts. |
| `CODEX_POOL_AUTO_SPEND_EXPIRING_RESETS` | no | `false` | Spend each available named earned reset credit during its final 30 minutes across enabled Codex accounts, including slots outside routing. |
| `CODEX_POOL_CODEX_RESET_CREDIT_CONSUME_URL` | no | derived | Override for the upstream reset-credit consume endpoint. Testing only. |
| `CODEX_POOL_SHUTDOWN_GRACE` | no | `120s` | How long a stop signal waits for in-flight provider requests (Go duration). `compose.yaml`'s `stop_grace_period` must stay above it. An invalid value is a startup error. |
| `CODEX_POOL_PREMIUM_SEAT_MULTIPLIER` | no | `5` | Assumed Business Premium weekly allowance, in Standard seats. Not upstream-reported; correct it when a contract differs. |
| `CODEX_POOL_QUOTA_FLOOR_PERCENT` | no | `1` | Share of a quota window held back from routing. A window at or below it counts as consumed. `0` spends a window to the last token. Must be 0-20. |
| `CODEX_POOL_CAPACITY_RETRY_LIMIT` | no | `8` | Capacity retry rounds once no identity can serve. `0` disables waiting and surfaces the refusal immediately. |
| `CODEX_POOL_CAPACITY_RETRY_BACKOFF_MS` | no | `1000` | First capacity retry delay. Each round doubles from here. |
| `CODEX_POOL_CAPACITY_RETRY_MAX_WAIT_MS` | no | `20000` | Cap on a single capacity retry delay. Raised to the first delay if set below it. |
| `CODEX_POOL_PRECOMMIT_MAX_HOLD_MS` | no | `1000` | Longest a streaming client waits for its first byte. After it the pool sends headers and keepalive comments while still holding the response for capacity retries. Keep it short: the wait is what idle timeouts on the remote network path see. |
| `CODEX_POOL_PROMPT_CACHE_KEY_MODE` | no | `auto` | `auto` injects a hashed `prompt_cache_key` when the client omitted one. `off`/`passthrough` leave the request unchanged. |
| `CODEX_POOL_PROMPT_CACHE_KEY_POLICY` | no | `preserve` | Upstream-key policy independent of sticky routing. `preserve` retains a client key and uses the legacy missing-key behavior. `lineage`, `project`, and `user` explicitly replace any client key with a deterministic hashed/bucketed key for that scope. |
| `CODEX_POOL_PROMPT_CACHE_KEY_SCOPE` | no | `auto` | Coarseness of the injected `prompt_cache_key`. `auto` groups by `X-Codex-Pool-Project` header, else API key, else per-conversation. `project`/`user` force that grouping; `conversation` keeps the historical per-conversation key. Coarser keys let sibling conversations reuse the same static-prefix cache. |
| `CODEX_POOL_PROMPT_CACHE_BUCKETS` | no | `4` | Number of buckets (1–256) a coarse cache key is split across, keyed by the stable per-conversation routing key, to stay under OpenAI's ~15 RPM-per-(prefix+key) cache-routing limit. Raise for hot pools; set `1` to maximize sharing. |
| `CODEX_POOL_PROMPT_CACHE_RETENTION` | no | `24h` | Upstream prompt cache retention. Defaults to `24h` (extended retention) to maximize cache hit rate across conversation turns. Set `passthrough` to leave requests untouched, or `in_memory` for the shorter built-in retention. |
| `CODEX_POOL_FIVE_HOUR_FIRST` | no | `true` | Initial default for the admin Console `5h limit first` switch. Once saved in `/data/config.json` as `fiveHourFirst`, the Console setting takes precedence. |
| `CODEX_POOL_UPSTREAM_ENABLED` | no | `false` | Initial state of the upstream switch (section 2.3.5) until the owner flips it in the Console, whose saved choice then wins. Off, the pool sends nothing upstream: no client request, quota poll, token refresh, prime, reset-credit spend or sign-in. |
| `CODEX_POOL_CLIENT_MAX_IN_FLIGHT` | no | `16` | Responses one client key may have running at once (section 2.3.6). A positive integer; there is no unlimited. |
| `CODEX_POOL_CLIENT_MAX_PER_MINUTE` | no | `120` | Requests one client key may start in a minute (section 2.3.6). A positive integer; there is no unlimited. |
| `CODEX_POOL_QUOTA_RESERVE` | no | `true` | Initial default for the admin Console global quota reserve switch (section 9.7); its thresholds are set in the Console (10% of each window by default). Once saved in `/data/config.json`, the Console setting takes precedence. |
| `CODEX_POOL_QUOTA_PRIME` | no | `false` | Initial default for the admin Console `Prime idle accounts` switch (quota window priming). Once saved in `/data/config.json`, the Console setting takes precedence. |
| `CODEX_POOL_PI_CHANNEL` | no | `false` | Whether apps' non-Codex `/v1` requests go on the Pi channel (section 2.3.7) instead of being completed into Codex requests. There is no Console switch. |
| `CODEX_POOL_QUOTA_PRIME_GRACE` | no | random 30–120 min | Test override: a fixed wait (for example `0s`) before an unanchored window is primed. |
| `CODEX_POOL_LINEAGE_AFFINITY` | no | `true` | Initial default for the admin Console `Keep subagents together` switch (section 6.2.1). Once saved in `/data/config.json`, the Console setting takes precedence. |

### 2.2 Startup safety checks

The service must refuse to start when:

1. No public API key is configured.
2. Admin password hash is missing.
3. Public API key equals a known example value.
4. Admin password hash equals a known example value.
5. The combined listener binds to `0.0.0.0` or another non-loopback address while `CODEX_POOL_ALLOW_REMOTE_ADMIN` is not `true`.

### 2.3 Codex gateway

Pool sends each device-auth request to the Codex backend itself, so the upstream request is the one a native Codex CLI sends (see 6.2.2). A bundled CLIProxyAPI sidecar was the gateway until it was measured rewriting what Codex sent: it dropped `Thread-Id`, `Session-Id` and `X-Codex-Window-ID`, replaced them with its own `session_id`, dropped the upstream `X-Codex-Turn-State` response header, and injected an `image_generation` tool and an empty `instructions` field that a native Codex request does not carry. It stayed selectable as a fallback while this direct gateway proved itself, then was removed (issue #32); it remains in the repository history. A sidecar must not be reintroduced: any gateway between the pool and upstream has to forward what Codex sent, which is why the pool sends with Codex's own clients.

The pool is one Rust process (`upstream/`, the binary installed as `codex-pool`), built from Codex's own `codex-http-client` and `codex-websocket-client` crates at the Codex release the pool targets (currently `rust-v0.177.1`), with `Cargo.lock` seeded from that release so reqwest, hyper, h2, native-tls and the vendored OpenSSL resolve to the same versions, compiled for musl with the same Rust toolchain. Every upstream request leaves through those clients; their TLS ClientHello (JA4), HTTP/2 SETTINGS, header order, and zstd request compression (level 3, Responses requests only, not compaction) were measured equal to a native Codex CLI of that release. Like Codex since 0.171, those clients ask for gzip- or zstd-compressed answers and decode them; the client gets the decoded answer, without a `Content-Encoding`. A fresh client is built for every request and a fresh connector for every WebSocket, as Codex does, so every request opens its own connection with a full TLS handshake, never reusing a connection or resuming a TLS session; Cloudflare infrastructure cookies stay process-global, as in Codex itself. A request that cannot reach upstream is handled as a transport failure. Pool also sets the `version` header a native Codex sends to the Codex backend, from the client's `codex*/<version>` User-Agent product token.

Until the Rust port (`RUST_PORT.md`, kept as its record) a Go pool made every decision and this Rust code was only its loopback transport (`/forward`, `/ws`, `/own`, `/classify` on `127.0.0.1:8320`) and front door on the public address. That split is gone: the same process binds `CODEX_POOL_ADDR` (default `:8317`; a non-loopback address needs `CODEX_POOL_ALLOW_REMOTE_ADMIN=true`), routes, and sends, and nothing may grow a second decider beside it again. A client's `X-Codex-Pool-Peer` header, which the front door used to set, is removed from every request before any handler sees it and believed only from a loopback connection, so no client can claim a loopback address for the loopback-only `/internal/inflight` or the admin login lockout.

`GET /v1/responses` with a WebSocket upgrade serves the Responses WebSocket a native Codex uses with the Codex backend (set `supports_websockets = true` on the Codex provider). It matters to upstream load: Codex uploads tools and instructions once in a `generate: false` prewarm and then sends only new input with `previous_response_id`, and that state lives on the upstream connection. Pool relays the socket rather than rebuilding requests:

- One client socket is bound to one account's upstream socket, opened with Codex's own `codex-websocket-client` connector, the OpenAI tungstenite forks Codex patches in, and its permessage-deflate offer. The handshake (header set and order, TLS ClientHello) was measured equal to a native Codex; it carries the client's Codex headers, the account's credential and `ChatGPT-Account-ID`, the routing hint and `version`, and no turn state.
- Messages pass through byte for byte both ways, apart from the installation id (2.3.2), which presents the bound account's. Pool reads them only to record each response (usage, terminal event) like an HTTP request; a `generate: false` prewarm is not recorded.
- Toward upstream a message is framed as a native Codex frames it: from Codex 0.169 a text message over 1 MiB goes out as 1 MiB fragments of one message (codex-api `endpoint/responses_websocket.rs` `send_message`, which the pool calls itself), and a smaller one as one frame. Toward Codex, where the pool stands in for upstream, every message is one frame.
- A message too large for the backend moves to HTTP, as in a native Codex 0.170 (codex-api `endpoint/responses_websocket.rs`: `WebsocketMessageTooLarge`; core `responses_retry.rs`: `requires_http_fallback`). Codex checks each message against the handshake's `X-Codex-Websocket-Max-Message-Bytes` before sending it, and reads upstream's `1009` close before any text of the request as the same refusal. The pool relays that header, does not upload a message over it (one the pool made larger by completing a key login or presenting an installation id), and passes upstream's early `1009` on to Codex as `1009`, so Codex itself resends the turn over HTTP. The size is the request's, not the account's: no account is marked and no other account is tried, since that would only upload the message again. A `1009` after any text is an ordinary closed socket, as it is to Codex.
- Upstream events get the same pre-commit rule as the HTTP stream: lifecycle events are held until the first event carrying content. The Codex backend opens every socket response with `codex.rate_limits` and `codex.response.metadata` before `response.created` and sends `responsesapi.websocket_timing` near the end; all `codex.*` and `responsesapi.*` events are informational, never model output, and count as lifecycle on both transports. A failure before that point is never resent on the socket it failed on. A native Codex drops a socket on any failed response and its retry opens a new socket and resends in full (codex-api `endpoint/responses_websocket.rs`, `stream_request`); a resend on the failed socket went out while upstream was still finishing the failed response, took that response's trailing `response.failed` for its own, resent again, and upstream then closed the socket, so a turn reached upstream four times instead of twice. The pool therefore closes the upstream socket at once and Codex's socket without showing the failure; Codex treats the dropped socket as a retryable stream error, reconnects, and resends in full. An answer that upstream is busy (`server_is_overloaded`, `policy_capacity_unavailable`) goes to the busy gate (9.8.1): the account is not cooled, Codex's socket is kept silent until the gate's next probe is due and then closed, and the response.create Codex resends on its new socket waits at the gate before anything goes upstream. Any other overload (`slow_down`) or a server fault is kept on the same account up to three times in a row per account and model (the account is not cooled, and Codex's socket closes after 6 s each time, so the retries are paced like the HTTP ones); a completed response resets the count. Past that, or when the account's allowance or credential failed before content, the account is cooled and routing moves the whole lineage. A failure after content reached Codex is relayed unchanged.
- The account is chosen at the handshake, from the session and thread it names and its model (the `X-Codex-Routing-Hint` a native Codex sends, else the model in `X-Codex-Turn-Metadata`, else the default), with the same failover as HTTP, and the upstream socket is opened before the client's socket is accepted. Codex then receives the upstream handshake's `X-Codex-Turn-State`, `X-Reasoning-Included`, `OpenAI-Model` and, from Codex 0.170, `X-Codex-Websocket-Max-Message-Bytes` (and `X-Models-Etag` on the native endpoint), as a native Codex does: on a socket Codex reads its turn state from the handshake alone and returns it in every later message's `client_metadata`, and `x-reasoning-included` changes its token accounting and so when it compacts. When the pool accepted first and dialed at the first message, Codex had neither, so its later messages differed from a native Codex's. If no account can take the socket, the handshake itself is answered with the status (`426` means HTTP to Codex; `429` and `5xx` are retried).
- The first request on a socket may settle the account differently from the handshake's guess (a model the guessed account cannot serve, a response chain bound elsewhere). Nothing has gone out on that upstream socket, so it is replaced before the request is sent; closing Codex's socket instead would only make it reconnect into the same guess. If no account can serve it, Pool sends the backend's wrapped `{"type":"error","status":...}` event and closes.
- A turn state goes back only to the account that issued it, as on HTTP (`turn_state_for_attempt`): on a socket Codex carries it in `client_metadata["x-codex-turn-state"]`, so after a session moved accounts the field is removed from the message, every other byte unchanged. The issuer is the account whose handshake (or event headers) carried that turn state; one the pool has not seen is taken as the session's sticky account's.
- When a later request belongs on another account (lineage move, cooled account), or a response that already showed content fails with an account-allowance, transient, or authentication class, Pool closes the client socket instead of switching upstream sockets: incremental requests reference responses that exist only on the old connection. A native Codex reconnects and resends in full, and routing places that request.
- A running response counts as in flight for the drain and the deploy idle wait; an idle socket between turns does not. Shutdown waits for running socket responses within the grace. Pool pings the client leg every 20 s so NATs and proxies on the internet-facing leg do not drop it.

Moving to a new Codex release means changing the Codex tag on every Codex crate in `upstream/Cargo.toml`, reseeding `upstream/Cargo.lock` from that release's `codex-rs/Cargo.lock`, matching its Rust toolchain in the Dockerfile, re-copying the vendored Codex files (below), and re-measuring against that release by the procedure in 2.3.2.

Pool also reads each upstream failure it meets with Codex's own vendored classifier, in process (see the terminal-failure log in 12.3): what Codex's own code maps it to and whether a native Codex would send the same request again. It is read-only advice; every decision stays with the pool's own table.

The pool also compiles a set of Codex's own source files, listed in `scripts/conformance/codex-vendor-files.txt` and kept under `upstream/vendor/codex` byte-for-byte equal to the pinned release: codex-api's Responses stream reader and its failure classification (`sse/`, the WebSocket wrapped-error parsing in `endpoint/responses_websocket.rs`, `api_bridge.rs`) and the crate-private modules they use, with their own tests. Codex keeps these functions crate-private, so the files are compiled rather than called; they are never edited, and `codex-conformance.sh check` fails if any differs from the release (`codex-vendor.sh check`). The pool's own code around them lives outside `upstream/vendor`, with its crate root `upstream/src/lib.rs` placing each file where codex-api's own root does. Codex is Apache-2.0; its `LICENSE` and `NOTICE` are vendored with the files.

Pool is the only process that refreshes an account's credential, in its `auth.json`, under the per-account auth lock. It refreshes before a request when the access token is within five minutes of expiry, and on a `401` it refreshes once and retries the same account, as a native Codex does; only a second `401`, or a refresh that cannot produce a new token, is treated as an account auth failure. A refresh that finds the token already replaced by a concurrent request reuses it instead of spending the rotated refresh token again. Refresh tokens rotate on use, so once a refresh is sent it runs to the end in a task of its own, holding the account's lock, even when the request that started it is gone (a client that disconnects, a caller's timeout); otherwise upstream could issue new tokens that never reach `auth.json` and the next refresh would present the spent one. The exchange is bounded at 45 seconds, as Codex 0.167 bounds its own, and the shutdown drain waits for a refresh still settling. The new tokens are written only over the tokens the refresh spent: a sign-in finished meanwhile keeps its new login, and the rotated tokens of the old one are discarded and logged (Codex 0.167 `persist_tokens`).

A credential upstream refused for good is not asked again. As a native Codex caches a permanent refresh failure for the credentials it happened on and fails later refreshes of them without network (login `auth/manager.rs` `permanent_refresh_failure`), the pool records, in memory and against a digest of the account's current tokens, a refresh Codex classes as permanent (`classify_refresh_token_failure`: a `401`, a `refresh_token_expired`/`refresh_token_reused`/`refresh_token_invalidated` code, or a `400 invalid_grant`) and a usage answer of `401`/`403` with `token_revoked` or `token_invalidated`. Until `auth.json` holds other tokens (a new login), a refused refresh fails without a request, and the background quota poll and Refresh all skip the account; the account's own Refresh button still asks once. An account OpenAI deactivated otherwise drew about 280 refused requests a day.

The Codex backend sends a Responses stream with no `Content-Type` header (a native Codex reads it regardless), so a successful answer to `/responses` without one is treated as `text/event-stream`; otherwise the pre-commit capacity retry, usage recording, and non-streaming assembly would all be skipped. The Codex backend only streams, only accepts `store: false` and list `input`, has no `system` role, and rejects some Responses parameters. A request already in that shape, which is every request a native Codex sends, is forwarded byte for byte. Only a foreign request (an OpenAI-style app, pool quota priming, chat-completions conversion) is changed, and only as far as needed: string `input` becomes one user message, `stream` becomes `true`, `store` becomes `false`, `system` input roles become `developer`, and `max_output_tokens`, `max_completion_tokens`, `temperature`, `top_p`, `truncation`, `user`, `context_management`, `safety_identifier`, `stream_options`, `previous_response_id` and `prompt_cache_retention` are removed. When the client did not ask to stream, Pool reads the stream to its terminal event and answers with one Responses JSON document, rebuilding `output` from `response.output_item.done` items when the completed event carries none; an in-stream failure is answered as `429` (capacity), `401` (authentication), `400` (request) or `502`, so the non-streaming failover handles it. `POST /v1/responses/compact` goes to the Codex backend's `/responses/compact`, as a native Codex sends it, unchanged.

Each account's Codex `auth.json` is its only credential, read for the request credential, account metadata and routing eligibility. The Codex CLI (during device auth) or the pool's own refresh may rewrite that file while requests are selecting accounts, so Pool must use bounded retry when a read sees invalid or incomplete auth content. A missing auth file for a staged or unauthenticated slot must classify quickly as unavailable instead of retrying under the global state lock; a transient partial write must not make all device-auth slots look missing and produce a false `503 no eligible account` response.

#### 2.3.1 Shutdown and deploys

A stop signal must not cut in-flight work. Requests routinely stream for one to
two minutes, and killing the process outright, as every deploy used to, made
remote Codex clients report error responses for each open stream.

- On `SIGTERM` or `SIGINT` the pool closes its listener, lets in-flight provider
  requests (responses, compact, chat completions; streams included) finish for
  up to `CODEX_POOL_SHUTDOWN_GRACE`, saves state, and exits. A request still
  running when the grace expires is cut.
- The container's supervisor `exec`s the pool, so Docker's signal reaches it
  directly; there is no helper process to keep alive for the drain. Every
  open connection finishes the request it is serving and closes, idle
  keep-alive connections at once, and new connections are refused because
  the listener is closed.
- `compose.yaml` sets `stop_grace_period` above the grace so Docker does not
  kill the drain.
- Docker stops the old container before starting the new one, so a drain
  cannot accept new requests and the port is closed until it ends. Deploys
  therefore go through `scripts/deploy.sh`, which builds first, waits until the
  in-flight count is zero (up to `CODEX_POOL_DEPLOY_IDLE_WAIT`, default 600s),
  and only then recreates the container. The drain is the backstop for a
  request that starts in between.
- The in-flight count is served at `GET /internal/inflight` to loopback callers
  only; the deploy script reads it from inside the container. It reveals current
  usage and must never be served to the network.

The service should warn when:

1. `/data` has overly permissive permissions.
2. Debug logs are enabled.
3. Remote admin is explicitly enabled.
4. HTTP is used on a public bind address without TLS/reverse proxy.

#### 2.3.2 Codex wire conformance

The pool must be indistinguishable from a native Codex of the pinned release (the tag in `upstream/Cargo.toml`) in both directions, because that is what lets the backend serve pool traffic the way it serves Codex:

- **Send.** What reaches upstream equals a native Codex for the same turn: every TLS ClientHello (JA4) and ALPN the pool sends is one Codex sends to that server, and the HTTP/2 SETTINGS, request order and protocol, header names, order and values, body encoding, and WebSocket handshake equal a native Codex's, apart from values minted per run. The body is the one Codex gave the pool, forwarded unchanged apart from the installation id (below). `scripts/conformance/wire-capture.sh` measures all of this against the npm release of the pinned Codex and fails on any difference the pool introduces; it also runs the pool's own calls (a token refresh against a native Codex's refresh, usage, account check and reset credits against Codex's backend client) and a quota prime by the bundled CLI.
- **Client gap.** Codex itself sends a custom provider — which is how Codex reaches the pool — a smaller body than it sends its own backend, and the capture reports that separately because forwarding cannot repair it. Measured at `rust-v0.163.0`: the custom-provider body lacks the MCP resource tools and `image_gen`, `client_metadata.mcp_attribution` and `client_metadata.guardian_credits_requested`, and `internal_chat_message_metadata_passthrough` on input items. Codex adds internal metadata only for an `https` base URL on `chatgpt.com` or `api.openai.com`, or for its built-in provider (`model-provider/src/provider.rs` `include_internal_metadata`, which cannot be set from configuration), and adds the guardian and Codex-backend fields only for its built-in `OpenAI` provider with ChatGPT auth, no bearer token, and a base URL ending in `/backend-api/codex` (`core/src/client.rs` `uses_codex_backend`, `model-provider-info` `supports_codex_backend_routes`). Closing the gap is a change to how Codex is pointed at the pool, not to forwarding; the native endpoint (2.3.3) is that change.
- **Receive.** The pool reads upstream's answers as Codex reads them: the same terminal events, the same lifecycle (non-output) events, the same error codes, and an error's `error.type` and wrapped `status` where Codex uses them. The shapes are recorded in `cmd/codex-pool/testdata/codex-upstream-failures.json`, copied from Codex's own source and tests with the file and a verbatim marker for each; the pool's tests hold its classification to them, and `scripts/conformance/codex-conformance.sh check` verifies the markers still exist in Codex and that every code Codex's error parsers name has a shape. A fake upstream in a test answers only in shapes that file records.
- **Own calls.** The pool's own upstream calls are the ones a native Codex makes for the same purpose, made the same way: through Codex's own HTTP client, to Codex's endpoint, with Codex's header set in Codex's order. The pool names the call, endpoint, the account's credential and agent, and the request is composed from Codex's source (`upstream/src/pool/own_call.rs`, each composition citing it); upstream's answer is read unchanged. Codex's own backend client cannot be called for this: it writes its headers privately and returns only its typed reading, which drops fields the pool routes on (`limit_reached`, `code_review_rate_limit`, plan names it does not know). `wire-capture.sh` holds them to a native Codex. Token refresh is Codex's (`POST auth.openai.com/oauth/token`, sorted JSON body, `originator` and `User-Agent`); usage, reset-credit listing and redemption, and account metadata are Codex's backend client's (`/wham/usage`, `/wham/rate-limit-reset-credits[/consume]`, `/wham/accounts/check`; `User-Agent`, `Authorization`, `ChatGPT-Account-Id`, `X-OpenAI-Fedramp`). Each carries the agent (`User-Agent`, `originator`) of the Codex that last used that account, else the last Codex seen at all (persisted); only before any Codex has ever connected does the pool present an agent of its own making in the bundled CLI's shape. A quota prime is one ephemeral, read-only turn of the bundled Codex CLI against a temporary home holding the account's current access and ID tokens and no refresh token, so it can never rotate the pool's credential; the CLI gets a minimal environment, and without it the prime is skipped rather than composed by the pool. The bundled CLI is the pinned release, like the pool's Codex crates.
- **Known limits.** The realtime (voice) WebSocket is not served on the native endpoint. A client that sends no routing hint (a custom provider) gets one built from the handshake's model, without a service tier, because the tier is only in the request body. The subagent headers (`x-codex-parent-thread-id`, `x-openai-subagent`) are measured: the capture's subagent scenario spawns a child over HTTP and over the WebSocket and finds the pool's requests equal to a native Codex's, header order included. The headers no capture contains — `x-oai-attestation` (the Desktop's), `x-openai-memgen-request`, `x-openai-internal-codex-responses-lite` — are relayed and placed in the pool's order from Codex's own header assembly (core `client.rs` `build_responses_options` and `build_websocket_headers`, `responses_metadata.rs` `compatibility_headers`), not from a measurement. Live Desktop traffic cannot supply that measurement: it reaches the pool through the HTTPS proxy, and neither the proxy nor the pool's HTTP server keeps the order in which headers arrived, so only a native Desktop's own request to a capture endpoint would. The native endpoint logs, by name only and once per distinct set, any client header it does not relay, so a Codex header the relay allowlist misses is visible rather than silently dropped. How often the pool makes its own calls (a quota poll per account every four to six minutes in use and, for an idle account, one just after its longest window resets; a prime per unanchored window when priming is on) is the pool's own schedule; only their shape is Codex's.
- **Installation id.** A native Codex sends the random UUID in its `CODEX_HOME/installation_id` with every Responses request, as `client_metadata["x-codex-installation-id"]` and as `installation_id` in the `x-codex-turn-metadata` JSON, in `client_metadata` and in the header of that name on HTTP and on the WebSocket handshake (core `responses_metadata.rs` `client_metadata`, `compatibility_headers`). Relayed as written, one client's id reached every account it was placed on, and each account carried the ids of every client that used it. Each pool account therefore presents one fixed id of its own, as if a single Codex installation used it: kept in the account's `CODEX_HOME/installation_id` and made as Codex makes it (core `installation_id.rs`: a lowercase v4 UUID, mode `0644`, an existing valid one kept), on every path (`/v1`, the native endpoint, its passthrough, the WebSocket handshake and each message on the account's socket) and in the quota prime's home. Only the id's own occurrences inside `client_metadata` and that header change, each to the id of the account the attempt goes to; every other byte, the conversation included, is forwarded as written. From 0.175 a native Codex also sends the id as an `x-codex-installation-id` header on its `/responses` HTTP requests and Responses WebSocket handshakes, but only with an authorization header attached and to a supported OpenAI endpoint (core `client.rs` `add_responses_installation_id`, http-client `is_openai_api_url`); a Codex pointed at the pool therefore never sends it, and the pool writes it itself under the same rule, with the id the body presents (the account's, or the client's on an account whose id the pool does not present), and never relays a client's. This is the only rewrite the native endpoint makes. If the id cannot be read or made, the request goes out as the client wrote it and the failure is logged. `wire-capture.sh` checks that every id the pool sent is one of its accounts' and that no native Codex's own id is.
- **Routing pin.** From Codex 0.166 a Guardian reviewer (`x-codex-guardian: reviewer`) opens its Responses socket with the routing cookies (`__oailb`, `__cflb`) its parent thread's socket received in its handshake, so the edge can place the review beside the response it reviews; when the parent has opened a new socket since, the reviewer opens a new one before its next request (core `client.rs` `connect_websocket`, http-client `chatgpt_routing_affinity.rs`). A Codex talking to the pool never captures those cookies (the pool is not a ChatGPT host), so the pool keeps them: every upstream socket leaves its pin under its account and `thread-id`, and a reviewer's socket on the same account carries the pin of its `x-codex-parent-thread-id`, merged into the shared jar's cookies as Codex merges it. A reviewer whose parent has a newer pin is redialed before anything is sent, or, if its socket already carried a request, closed with `1012` so Codex resends on a new socket. A pin is never carried to another account (`upstream/src/pool/routing_pin.rs`).
- **Policy.** Where the pool acts on an answer (retry, failover, cooldown, closing a socket), the Codex behavior it stands in for is cited next to the code. The pool may decide differently only where it has something Codex lacks — another account — and must say so there.

The reason this is a contract: every production failure of this kind passed tests built on what the pool assumed instead of what Codex does. A usage limit sent as `error.type` read as unknown; a stream without `Content-Type` skipped the retry window; the backend's informational WebSocket events committed the socket. Each is now a recorded shape.

A failure the pool cannot classify is counted (`unrecognizedFailureCount` in the cache window, shown as Unrecognized failures) as well as logged with `class=unknown`. It is passed through untouched, as before, but a nonzero count means upstream sent something the pool does not read the way Codex does, and the shape must be found, compared with Codex's source, and recorded. Codes Codex recognizes and handles itself (`websocket_connection_limit_reached`, `previous_response_not_found`, `flex_unavailable`) are class `passthrough`: passed through, no effect on account health, and not counted.

Account semantics are the pool's own and cannot be checked against Codex, which only ever has one account. Each such concept must have one definition shared by routing and the dashboard: routing's upstream identity and the dashboard's quota allowance draw the same line between accounts, and a test holds them together. They once diverged for a month — the dashboard counted each Business workspace member as an allowance while routing collapsed the workspace into one account — and live account data had shown the difference the whole time.

Moving to a new Codex release: `codex-conformance.sh diff <tag>` prints every change to the watched Codex files (`scripts/conformance/codex-watchlist.txt`); each change is matched in the pool or noted as not applying; then the tag, lock, fixture release and shapes are updated together (a test fails if the fixture's release differs from the pinned tag), the vendored Codex files are re-copied with `codex-vendor.sh sync`, and `check` and `wire-capture.sh` must pass before deploying.


#### 2.3.3 Native Codex endpoint

The client gap in 2.3.2 exists because Codex treats the pool as a custom provider. The native endpoint removes it: Codex keeps its built-in OpenAI provider and ChatGPT login and only moves the provider's base URL to the pool, so it sends the pool exactly the request it sends OpenAI.

```toml
# ~/.codex/config.toml — shared by the Codex CLI, Desktop and IDE extension
openai_base_url = "https://<pool-host>/k/<pool-api-key>/backend-api/codex"
```

- **Paths.** `POST .../responses`, `POST .../responses/compact` and the Responses WebSocket (`GET .../responses`) run through the same routing as `/v1` (sticky sessions, lineage binding, failover, pre-commit retry). The other Codex-backend paths Codex calls on its provider base URL — `models`, `images/generations`, `images/edits`, `memories/trace_summarize`, `alpha/search`, `realtime/calls` — are not turns, so they never create a binding or a placement. One that names its thread or session is sent upstream with the credential of the account that conversation is on (its lineage's, else its sticky session's) while that account can still serve, as a native Codex makes them with the login of the conversation they belong to; one that names none, like the models catalog, takes the account the pool would place a new session on for the default model. Either way it is answered as upstream answered (its `ETag`, never its cookies). Any other path under the prefix is `404`.
- **Authentication.** Codex's built-in provider puts its own ChatGPT login in `Authorization` and its headers cannot be configured, so the pool API key travels in the path; Codex requires only that the base URL end in `/backend-api/codex`. A path key that is not a configured client API key is `401` before anything else happens. The client's own `Authorization` and `ChatGPT-Account-ID` are removed before any handler reads the request: they are never relayed, logged, or taken for a pool key, and upstream receives the selected account's credential and account id. `X-OpenAI-Account-Routing-Override`, which Codex derives from its own login's workspace routing, is never relayed on any path.
- **Body.** A native Codex zstd-compresses its Responses requests; the pool decodes them (bounded like every request) and compresses again on the way out. The request is checked (2.3.4) and forwarded exactly as Codex wrote it, apart from the installation id (2.3.2) and a key login's completion (below): no adaptation of what the backend would reject (a native Codex's `stream_options` once went missing that way), no model alias or thinking-tier rewrite, no hosted-tool filtering (a native Codex sends its `image_gen` namespace tool to its own backend), no prompt-cache rewrite, no re-encoding. Routing reads the model and the session from it as on `/v1`. Responses on this endpoint also carry upstream's `X-Models-Etag`, because Codex refetches its catalog when it changes and its catalog here is upstream's (on `/v1` the catalog is the pool's own and the header is withheld). The passthrough paths follow the conversation's account when the request names one (its lineage, else its thread's sticky account), so a native Codex's image, memory or search call for a conversation is made with that conversation's account.
- **Key login.** A Codex signed in with an API key (`codex login --with-api-key`, which the device limit does not count) may use this endpoint too. It is recognised by its credential: a bearer key with no `ChatGPT-Account-ID`, which every ChatGPT-backed login sends (Codex `model-provider/src/bearer_auth_provider.rs`, `auth.rs`); the key is dropped like any client credential. Such a Codex leaves out what only a ChatGPT login sends, and upstream always receives a ChatGPT credential, so this is the one exception to forwarding as written: per attempt, for the account the request goes to, the pool adds what a native Codex signed in with that account sends, and nothing else (`upstream/src/pool/key_login.rs`):
  - the MCP resource helpers (`list_mcp_resources`, `list_mcp_resource_templates`, `read_mcp_resource`) right after the shell tools, which a ChatGPT login offers for its apps MCP server, with the models catalog's text for them when it has some (a catalog that gives them a schema of its own gets none of them);
  - the `image_gen` namespace before `tool_search`/`web_search`, unless the account is on the Free plan or the catalog says the model takes no images;
  - for a Responses Lite model in code mode (gpt-6.x), whose tools travel in an `additional_tools` item, the `image_gen` section of the code-mode exec description, measured from a native Codex (`key_login_tools.json` `liteExecSections`) and placed among the namespace sections by name; it is the only difference a key login's Lite request has (`wire-capture.sh`, gpt-6.1-sol);
  - `guardian_credits_requested` in `client_metadata` on a Responses request (HTTP or socket), not on a compaction or a Guardian reviewer's request.
  The tools are Codex's own bytes for the pinned release (`key_login_tools.json`, measured from a native Codex), and one the client already offers (its own MCP servers bring the helpers) is not repeated. The key-login Codex cannot run these tools and answers a call to one with `unsupported call: <name>`; the pool replaces that answer, in every request that carries it, with the answer a native Codex gives with only its apps server configured and that server listing nothing: `{"resources":[]}`, `{"resourceTemplates":[]}`, `unknown MCP server '<name>' for the selected environment`, Codex's own argument errors, and for `image_gen` Codex's `image generation returned no image data` — the user gets no image. An answer that depends on what the pool cannot know (a read from the apps server, an edit of earlier images) and an answer whose call is in neither the request nor an upstream event the pool relayed are left as the client wrote them. `wire-capture.sh` runs every phase with a key-login Codex as well and fails unless what reaches upstream equals a native Codex's, the answers to these tools included.
- **What stays with Codex.** Codex still calls `chatgpt.com` with its own login for account and workspace discovery, plugins, settings and analytics, as a native Codex does, without the pool; the local Codex must stay signed in. If the local login's workspace has a routing constraint (data residency), Codex moves its base URL to that backend and bypasses the pool; that is not supported.
- **The key is in the URL.** The pool logs no request paths and must keep it that way; a reverse proxy in front of the pool must not log `/k/` paths either. `/v1` with the key in a header remains for every other client.
- **Measured.** `wire-capture.sh` runs the same turn through this endpoint and fails unless what reaches upstream equals a native Codex outright, body included. Doing so first caught the hosted-tool filter and a TLS session resumption a native Codex never performs (the pool now builds a WebSocket connector per connection, as Codex does).

#### 2.3.4 Requests from other apps

In-house apps other than Codex share the pool, and every request the pool sends upstream must still be one a native Codex sends. A client's claim of being Codex (`originator`, `User-Agent`) is not trusted: an app may call itself Codex. So every request, on every path, is checked field by field against what Codex's source sends (`upstream/src/pool/codex_request.rs`; Codex's `ResponsesApiRequest`, `ResponseItem`, `ToolSpec`, and the `instructions` field releases up to 0.162 sent), before routing:

- **Known not to be Codex → refused.** A public API parameter no Codex sends that changes the answer (`temperature`, `top_p`, `max_output_tokens`, `max_tool_calls`, `previous_response_id`, `conversation`, `truncation`, `background`, `prompt`, `top_logprobs`, `context_management`), a hosted tool Codex never declares (`file_search`, `code_interpreter`, computer use, remote MCP, ...), an item or content type Codex never sends (`item_reference`, hosted-tool calls, `input_file`), a forced `tool_choice`, an `include` value or `text.format` Codex never asks for. The request never reaches upstream: the client gets `400` with an OpenAI-style error (`code` `non_codex_request`, `param` the field) whose message says why and how to fix it, and the pool logs `request refused before upstream` with the entry, the client key's fingerprint and the field. On a Responses WebSocket the refusal is the wrapped error event Codex reads as a `400`, which it does not retry, and the socket closes. A refusal must never be loosened into a silent removal: the app would get a different answer without knowing why.
- **Never seen → passed and logged.** A field or type the pool does not know is forwarded and logged once per distinct set (`request fields the pool does not know were passed upstream`), so a newer Codex — the Desktop after an auto-update, in the middle of a task — is never stopped. A name an app invents is one upstream does not know either, and upstream refuses it itself. When the log shows one, it is checked against Codex's source and recorded.
- **`/v1`: completed.** A `/v1` request that is not already a Codex request (Codex's identity format, `session-id` and `thread-id` headers, a `client_metadata` object — what a Codex custom-provider client sends) is completed, per attempt, into the request Codex sends a custom provider, measured by `wire-capture.sh`: Codex's field order, `stream` true (a non-streaming app gets the answer assembled from the stream), `store` false, `tool_choice` `auto`, `parallel_tool_calls`, `reasoning` and `text` from the pool's catalog when missing, `include` `reasoning.encrypted_content`; string input and string content as Codex's item and part lists, a `system` role as `developer`, Chat-style parts as Codex's, `instructions` as the leading developer message with Codex's v5 id, `web_search_preview` as `web_search`, a function tool's missing `description` and `strict` filled. For a model Codex sends with Responses Lite (its catalog entry's `use_responses_lite`, gpt-6.x), the completed request follows core `client.rs` `build_responses_request`: its tools (the `tools` field and any `additional_tools` items the app sends, as Pi does, later declarations replacing earlier ones) lead the input as one `additional_tools` item, function and custom tools in the `functions` namespace (tools `create_tools_json_for_responses_lite`), its id an `at_` v5 UUID of the tool list within the thread; there is no `tools` field; `reasoning` carries `context` `all_turns`; the `x-openai-internal-codex-responses-lite` header is set. `configuration_update` items stay only for a model with `supports_reasoning_effort_updates`, and of consecutive ones only the latest. Codex's thread identifiers are kept per app conversation (the session it names, else the start of its history): one v7 thread id used as session, thread, client request id and prompt cache key, a turn id that changes only when the user speaks, item ids (`msg_`, `fco_`) that stay the same when the history is resent, and the window, turn metadata and `client_metadata` Codex derives from them.
- **`/v1`: nothing of the app.** Every header of the app is dropped; the completed request carries the user agent, originator, beta features and the static part of the turn metadata (agent name, thread source, turn trigger, sandbox, review and analytics flags — never workspaces) of the Codex that last used the account, else the last Codex seen, else the bundled CLI's, always all from the same Codex. Identity-only fields (`user`, `metadata`, `safety_identifier`, `prompt_cache_retention`, the app's `client_metadata` and `prompt_cache_key`) are removed and logged; they do not change the answer. The conversation's own text is the app's and is not edited.
- **Native endpoint and sockets: only checked.** The native endpoint forwards Codex's request exactly (2.3.3), so it completes and removes nothing: a client not in Codex's identity format, an identity-only field, a missing required field (`model`, `stream`, `input`, `tool_choice`, `parallel_tool_calls`, `reasoning`, `store`, `include`), or anything `/v1` would complete (`stream` false, `store` true, string input or content, a `system` role) is refused there. A missing field passes and is logged only when the client's user agent names a Codex newer than the pinned release. A Responses WebSocket carries Codex's own messages and completes nothing, so only a client in Codex's identity format may open one, on either entry; each `response.create` is held to the native rules (on `/v1` a missing field is logged rather than refused). Compaction is Codex's alone: `/v1/responses/compact` requires Codex's identity format and is never completed.
- **Chat Completions.** `/v1/chat/completions` is checked for what its bridge cannot carry (sampling settings, output caps, tools and tool messages, `response_format`, audio, non-text parts), then converted (`reasoning_effort` and `verbosity` included) and completed like a `/v1` request.

The identity format is Codex's own: `<originator>/<version> (<os> <version>; <arch>)`, then the terminal and an optional suffix, with the `originator` header naming the same product (`login/src/auth/default_client.rs`). Passing it says nothing about who the client is; it guarantees that nothing in those headers names an app.

#### 2.3.5 Upstream switch

The upstream switch decides whether the pool may reach upstream at all, and it defaults off. The owner chose this after accounts were revoked: a pool that is started, redeployed or restored must not send anything to OpenAI until the operator opts in. The owner flips it in the Console, on a large switch at the top of the management view (red and "Closed" when off, green and "Open" when on), which asks for confirmation each way. The change takes effect at once for every send that starts after it, is logged, and is saved in `/data/config.json` as `upstreamEnabled`; a saved choice wins over `CODEX_POOL_UPSTREAM_ENABLED`, which only sets the switch until the owner first flips it. The transport starts closed and is opened at startup only if the saved choice, else the environment, allows it. While it is off:

- **No background calls.** The quota poll runs but polls nothing, so there is no quota request, token refresh or prime; accounts that came due are polled as soon as upstream opens (`upstream/src/pool/quota_refresh.rs`).
- **Clients are refused.** After a valid key, `/v1/responses` (HTTP and WebSocket), `/v1/responses/compact`, `/v1/chat/completions` and every path under the native endpoint are answered `400` with code `upstream_closed` and a message saying the pool is closed. A Codex does not retry a `400`, so the turn stops at once instead of retrying. A wrong key still gets `401`. A WebSocket already open when the switch goes off answers its next request with the wrapped error event (`status` 400, the same code) and closes; a response already under way finishes.
- **The owner's actions are refused.** Sign-in, quota refresh (one or all) and reset-credit spend answer `503` with the same code. Sign-in is the bundled Codex talking to OpenAI, and priming runs it too, so both check the switch themselves.
- **A backstop.** The transport every upstream request and socket passes through refuses to send (`upstream/src/transport.rs`, `Transports::set_upstream`), so a path that forgets to check the switch still sends nothing.
- **The dashboard says so.** A red notice says upstream is closed, on the public view too, and its figures are the last the pool had.

`/v1/models`, the dashboard and the admin API keep working: they are answered from the pool's own data. Test pools (the integration scripts and `wire-capture.sh`) set the switch on.

#### 2.3.6 Client limits

The request gate (2.3.4) checks what a request says, never how many arrive. An app stuck in a loop, or one that retries at once on every error, sends requests that each pass the gate, and upstream would see one address flooding it. So each client key is held to two limits before anything reaches upstream (`upstream/src/pool/client_limit.rs`):

- **Running at once** (`CODEX_POOL_CLIENT_MAX_IN_FLIGHT`, default 16): a Responses, compact or Chat request on `/v1`, any request on the native endpoint, and each `response.create` on a Responses WebSocket holds a slot until its response ends. A Codex session runs its main agent and up to six subagents at once (Codex `DEFAULT_AGENT_MAX_THREADS`), so the default leaves room for two full sessions on one key.
- **Started in a minute** (`CODEX_POOL_CLIENT_MAX_PER_MINUTE`, default 120): each of those requests, and each Responses WebSocket handshake (opening a socket dials upstream), counts in a sliding minute.

Over either limit the client gets `429` with `retry-after` (whole seconds: when the minute frees a slot, or 5 seconds for running requests) and an OpenAI-style error with code `client_rate_limited` and a message saying which limit and what to check. On a socket it is the wrapped error event with `status` 429 and the header in `headers`, and the socket closes. This is the answer a Codex waits on: a 429 that is not a usage limit becomes a retry after the server's delay, within the turn's retry budget (Codex `codex-api/src/api_bridge.rs`, `protocol/src/error.rs` `retry_delay`). Without `retry-after` a Codex treats the 429 as final, so it must not be dropped. The pool logs `client held back before upstream` with the entry, the key's fingerprint and the limit, at most once a minute per key. The limits are counted in memory per process, and neither can be turned off.

#### 2.3.7 Pi channel

OpenAI lets open-source coding agents use a ChatGPT plan through "Sign in with ChatGPT": each app registers its own client at sign-in and sends the public Responses API (`POST https://api.openai.com/v1/responses`) with the user's plan-usage token, never the Codex backend. Pi (`@earendil-works/pi-coding-agent`) is one of them. An app's request on `/v1` that is not a Codex request (2.3.4: not in Codex's identity format with its session and thread headers and `client_metadata`, or a Chat Completions request) goes upstream as an unmodified Pi of the pinned release sends it, instead of being completed into a Codex request. Codex requests, the native endpoint, compaction and WebSockets are unchanged. The owner chose this so the colleagues' clients, Pi with their own changes under its license, reach upstream in one known, light shape, through one entry, with no channel per client (`upstream/src/pool/pi_channel.rs`).

- **Standard.** Pi at `PI_RELEASE` (pi-ai and pi-coding-agent share it), read from its source and measured: `scripts/conformance/pi-capture.sh` runs that Pi in Docker against a recording upstream, signed in and pointed at a custom base URL, and holds `upstream/testdata/pi-reference.json` to it; a test holds the channel's headers to the reference. OpenAI's own rules for the route are its "ChatGPT plan usage" docs (registration, accounts and sessions, models and inference, preview limitations, token reference, errors and recovery), cited where they decide something.
- **Sign-in.** Each ChatGPT account signs in for the channel apart from its Codex sign-in, from the Console (`POST /admin/api/accounts/{id}/pi/login/start`, then `.../pi/login/complete` with the address the browser landed on; `.../pi/logout` forgets it). The authorize request is Pi's: the dynamic client, agent name `Pi`, the account's host id, a `127.0.0.1:1455` loopback redirect, PKCE, state and nonce; that address reaches only the owner's machine, so the owner pastes it back, as Pi's own manual path takes it. The code is exchanged as Pi exchanges it, the ID token must be present, and a grant without `chatgpt.tokens.use.direct` is not kept. The credential is stored as Pi stores its own, in the account's directory as `pi-auth.json` (mode `0600`).
- **Host id.** Each account has its own, a `urn:uuid:` of a v4 UUID made once and kept in `pi-host-id`, as each account presents its own Codex installation id (2.3.2): no id ties the accounts together. OpenAI asks only that a host id be persistent and opaque.
- **Token.** Refreshed when Pi would refresh it (its stored expiry, three minutes before the real one), with Pi's form request. Refresh tokens rotate, so a refresh once sent runs to the end in a task of its own holding the account's lock, is bounded at 45 seconds, is waited for by the shutdown drain, and writes only over the tokens it spent (the Codex credential's rule, 2.3). A token error OpenAI lists for a new sign-in (`invalid_grant`, `refresh_token_reused` and the rest) marks the account for one. No 401 retry: Pi does not refresh on a 401.
- **Request.** Pi's headers in Pi's order (the OpenAI SDK's `x-stainless-*` set, Pi's user agent, `session_id` and `x-client-request-id` from the client's session when it has one), the account's token, nothing of the Codex channel (no account id header, no installation id). The body keeps the client's bytes: `model` (the pool's alias resolved) and a model-suffix tier are written in place, `stream` is `true` and `store` `false` as Pi always sends them, `instructions` becomes the first input item as Pi's developer message, a string input Pi's user message, a `system` item a developer one, and fields are in Pi's order. A Pi pointed at the pool does not know it is signed in and sends `max_output_tokens` (measured), and on models that take the thinking level mid-conversation it sends `configuration_update` input items with `reasoning.effort` fixed at `medium`, where Pi signed in sends no such item and the level itself in `reasoning.effort` ("Sign in with ChatGPT rejects configuration_update items", pi-ai `getConfigurationUpdateEffort`; measured on gpt-6.1-sol, and the pool's tests hold the written request equal to Pi's signed-in one); the pool removes the items and writes the last one's level into `reasoning.effort`. The fields Pi leaves out on this route (`prompt_cache_retention`, `prompt_cache_options`, `max_output_tokens`, `temperature`) are removed before the request gate checks the rest, and each distinct set is logged once. Any other field that changes the answer is still refused (2.3.4). A client that asked for no stream gets the answer assembled from the stream. Each request logs the client's own name from its user agent (`pi channel request: client=... account=...`), so the owner can tell the colleagues' clients apart; upstream sees Pi's.
- **Accounts.** Only ChatGPT accounts signed in for the channel and not resting are tried; routing, stickiness and quota rules are otherwise the pool's. With none, the client gets `503` `pi_channel_unavailable`. An account may hold a Pi sign-in alone (Add account, Pi): the Pi channel's selection asks for the Pi sign-in and every other selection for the Codex one (`pi_channel::pi_selection`, a task-local set only around the Pi channel's attempt loop), so such an account never gets a Codex request; it is not quota-polled (the poll reads the plan with the Codex credential, and its auth failure would block the account), and its status does not ask for a Codex sign-in. A slot added for Pi waits out of the pool until its sign-in finishes, then joins it, with the ID token's email and plan kept for recognition.
- **Answers.** Read by OpenAI's table, never by the Codex rules, which would quarantine the account's Codex credential on a 401 or cool it down for both channels: `subscription_sharing_usage_limit_exceeded` (also mid-stream in `response.failed`) rests the account on this channel for 30 minutes (no reset time is given, and an app-specific cap may apply) and tries another; a plain `429` rests it for its `retry-after`; `subscription_sharing_user_not_eligible` and a `403` `detail` mark it refused; a `401` or `subscription_sharing_invalid_user` marks it for a new sign-in; `*_unavailable` codes, a `503` `detail` and other `5xx` retry the same account with the transport backoff, then another; `subscription_sharing_unsupported_capability`, `subscription_sharing_route_not_supported` and the `chatpass_v2_*` codes, and any other answer, go to the client as upstream sent them, with no account marked and no resend. Each mark is kept in the account's directory as `pi-state.json`, so a restart does not spend a request on an account upstream just refused or rested; an ended rest is forgotten, file included. The states are shown as the account's Pi badge (`GET /admin/api/pi-channel`).
- **Console.** One account list: each account shows a badge per sign-in it holds (Codex, Pi). Add account and each row's Repair sign-in open the same chooser: the Codex device code, or Pi's browser sign-in (the authorize link shown with a Copy button rather than opened, since the account's login is often in another browser, and a field for the pasted address, and Pi's sign-out on an existing row). Add account makes the slot only once a mode is chosen, and a slot made for a Pi sign-in that is not finished is removed when the chooser closes. With upstream closed the chooser says so and offers no sign-in. The plan's windows in the quota column are shared by both modes. OpenAI gives an app no plan-usage reading (its docs send the user to ChatGPT's Settings > Usage, where each app's weekly cap is set), so the pool counts this channel's use itself from each answer's usage, per account and hour in `pi-usage.json` (eight days kept), and shows the last five hours and seven days under the Pi badge. What upstream sends back on this route is undocumented, so each distinct set of response header names (names only) is logged once, for a usage or limit header to be found.
- **Off by default.** The owner chose (2026-11-07) to complete apps' requests into Codex requests on the Codex channel, the least to maintain, after Business workspaces turned out unable to use Pi's sign-in (`3p_delegated_access_policy_denied`; Pi issue #10953). The channel's code stays, with no Console switch; `CODEX_POOL_PI_CHANNEL=true` turns it on. The integration scripts and `wire-capture.sh` test the Codex channel and the completion path, so their pools run with it off; the Pi channel is held to a native Pi by `pi-capture.sh` and the pool's tests. The upstream switch (2.3.5) still decides whether anything is sent, sign-in included.
- **Known difference.** The pool sends with Codex's HTTP client, so the connection itself (TLS, HTTP version, `accept-encoding`) is not Node's; only the request Pi composes is matched.
---

## 3. Persistent Data Layout

All mutable and sensitive data must live under `/data`.

```text
/data/
  config.json
  accounts/
    acct-personal/
      meta.json
      .codex/
        auth.json
    acct-org-a/
      meta.json
      .codex/
        auth.json
  state/
    sticky-sessions.json
    cooldowns.json
    account-health.json
    usage-stats.json
    jobs.json
  logs/
    service.log
```

`logs/service.log` holds everything the pool logs, as Docker's log does. Each deploy recreates the container and discards Docker's log, so this copy is what lets an operator trace an event from before the last deploy (a session that moved accounts a minute after a restart once could not be traced). It rotates at 20 MiB, keeping `service.log.1` to `service.log.3`, and like the rest of `/data` it is never copied into the repository.

Never store these in the Git repository or Docker image:

```text
/data
accounts/
.codex/
auth.json
config.json
.env
logs/
*.db
*.sqlite
*.key
*.pem
*.crt
```

---

## 4. Public API Authentication

Public `/v1` APIs must accept API keys from the same places Cockpit's sidecar accepts client keys.

Supported key sources, in priority order:

1. `Authorization: Bearer <key>`
2. `Authorization: <key>`
3. `X-Goog-Api-Key: <key>`
4. `X-Api-Key: <key>`
5. URL query `?key=<key>`
6. URL query `?auth_token=<key>`

If no valid key is found, return:

```http
HTTP/1.1 401 Unauthorized
Content-Type: application/json
```

```json
{
  "error": {
    "message": "invalid or missing API key",
    "type": "invalid_request_error",
    "code": "invalid_api_key"
  }
}
```

---

## 5. Model Catalog and Thinking Tier

### 5.1 Model IDs

Expose model IDs through:

```text
GET /v1/models
```

Normal OpenAI-compatible response:

```json
{
  "object": "list",
  "data": [
    {
      "id": "gpt-5.5",
      "object": "model",
      "created": 0,
      "owned_by": "openai"
    },
    {
      "id": "gpt-5.5(high)",
      "object": "model",
      "created": 0,
      "owned_by": "openai"
    }
  ]
}
```

### 5.2 Codex client model-list mode

If the request is:

```text
GET /v1/models?client_version=...
```

Return a Codex-client-compatible model-list object. For every model Codex's own bundled catalog knows (`models-manager/models.json` at the pinned release, vendored under `upstream/vendor/codex` and checked equal by `codex-vendor.sh`), the entry is Codex's own, with `base_instructions` mirrored from its instruction template as Codex's `/models` serializer does (`serialize_model_infos_with_legacy_base`); the pool sets only `priority` (its default model first) and, for the default model, a reasoning tier the operator configured. A Codex using the pool as a custom provider then builds its requests as it does with upstream's catalog: Responses Lite, code-mode tools, multi-agent version and effort updates for gpt-6.x. The pool's hand-written entries once called every model a plain Responses model, and Codex sent gpt-6.x requests unlike a native Codex's. A model Codex does not know keeps the pool's own entry, shaped as below.

Minimum shape:

```json
{
  "models": [
    {
      "id": "gpt-5.5",
      "slug": "gpt-5.5",
      "display_name": "GPT-5.5",
      "description": "GPT-5.5",
      "default_reasoning_level": "medium",
      "supported_reasoning_levels": [
        {"effort": "low", "description": "Fast responses with lighter reasoning"},
        {"effort": "medium", "description": "Balances speed and reasoning depth for everyday tasks"},
        {"effort": "high", "description": "Greater reasoning depth for complex problems"},
        {"effort": "xhigh", "description": "Extra high reasoning depth for complex problems"}
      ],
      "shell_type": "shell_command",
      "visibility": "list",
      "supported_in_api": true,
      "priority": 0,
      "base_instructions": "You are Codex, a coding agent...",
      "supports_reasoning_summaries": true,
      "supports_reasoning_summary_parameter": true,
      "default_reasoning_summary": "none",
      "support_verbosity": true,
      "default_verbosity": "low",
      "apply_patch_tool_type": "freeform",
      "web_search_tool_type": "text_and_image",
      "truncation_policy": {"mode": "tokens", "limit": 10000},
      "supports_parallel_tool_calls": true,
      "supports_image_detail_original": true,
      "context_length": 272000,
      "context_window": 272000,
      "max_context_window": 272000,
      "effective_context_window_percent": 95,
      "experimental_supported_tools": [],
      "input_modalities": ["text", "image"],
      "additional_speed_tiers": [],
      "service_tiers": [],
      "availability_nux": null,
      "upgrade": null
    }
  ]
}
```

The response must include every non-defaulted field required by the bundled Codex client schema, even when the value is `false`, empty, or `null`. `base_instructions` must remain non-empty because remote metadata becomes authoritative after a successful refresh. Emit both `supports_reasoning_summaries` and `supports_reasoning_summary_parameter` while supported clients use both schema generations; unknown fields are ignored by the other generation.

Optional hidden models must include:

```json
{
  "visibility": "hide"
}
```

#### 5.2.1 Built-in Codex model lineup

The advertised catalog includes the current Codex lineup, the configured default model, per-account `allowedModels`, and aliases. The configured default ranks first. As of December 2026 the built-in lineup has the following order.

```text
gpt-6.3-astra
gpt-6.2-sol
gpt-6.2-astra
gpt-6-astra
gpt-6.1-sol
gpt-6-sol
gpt-6-luna
gpt-5.6-sol
gpt-6.1-terra
gpt-5.6-terra
gpt-5.6-luna
gpt-5.5
```

Codex 0.177.1 discovers GPT-6.3 Astra through a remote catalog. The generic `/v1/models` list and the Codex picker for clients 0.177.1 or newer include `gpt-6.3-astra`. Older Codex clients receive their previous lineup so they can still decode the entire response. The Codex picker receives the published entry from `rust-v0.177.3` (`codex-rs/models-manager/models.json`), including its instructions, Responses Lite settings and reasoning efforts through `persistent`. When the pinned bundle includes this slug its entry takes precedence. The native endpoint continues to return the serving account's upstream catalog.

`gpt-6-sol` and `gpt-6-luna` (released 2026-09-22) succeed their `gpt-5.6` counterparts and rank above them; the `gpt-5.6` models remain listed while upstream still serves them. There is no `gpt-6-terra`. `gpt-6.1-sol` (released 2026-09-29) upgrades `gpt-6-sol` and ranks directly under `gpt-6-astra`; `gpt-6-sol` stays listed while upstream still serves it. There is no `gpt-6.1-astra`. Only models upstream still serves are listed: `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.3-codex-spark` and `gpt-5.2-codex` are retired and must not be advertised.

This keeps a stock Codex client from falling back to bundled model metadata (with its startup warning and conflicting-tool behavior, see 6.4.2) when the user selects a current model this pool was not explicitly configured for. Advertising a model is not an access grant: per-account model filters, the model-meter routing rule below, and upstream plan enforcement still apply.

##### Model-meter routing

Some models are sold as a separate allowance on top of the subscription, and
upstream advertises that allowance as a per-model entry in `additionalRateLimits`
on the accounts entitled to it. A meter identifies its model by sanitized token
match on either the limit id or the limit display name, because upstream puts an
internal codename in the id (`codex_bengalfox`) and the model in the name
(`GPT-5.3-Codex-Spark`); comparing the id alone ignores every meter upstream
actually sends.

When any enabled in-pool account reports a meter for the requested model, only
accounts reporting that meter are eligible for it. Routing the model elsewhere
would spend an attempt on a request upstream refuses while the entitled
account's allowance goes unused. The restriction is evidence-driven, never a
hardcoded plan rule: a model that no account meters, which is every ordinary
subscription model, stays unrestricted, and a pool whose quota refresh is failing
reports no meters at all and falls back to plain selection rather than failing
closed. An exhausted meter blocks its own model on that account by the same name
match, and never blocks any other model. Catalog `priority` ranks the configured default model first, then the lineup above, then operator-configured extras.

Reasoning levels are per model family: the `gpt-6`, `gpt-6.1`, `gpt-6.2` and `gpt-5.6` families additionally advertise `max` and `ultra`, with two exceptions that advertise `max` only: `gpt-6-luna`, which upstream documents up to `max` but not `ultra`, and the `gpt-6.1` family, whose `ultra` support upstream lists as coming later. A point release such as `gpt-6.1` is its own family, not a member of `gpt-6`. Older families must stay at `low`–`xhigh` so the client cannot submit an effort upstream rejects. The extended tiers are gated by family membership rather than an exact slug list, so a new sibling in a documented family is covered without a code change while any other family stays conservative. Membership requires a family boundary: the family slug itself, or a slug continuing with a hyphen. A bare textual prefix is not membership, or an unrelated slug such as `gpt-60-legacy` would inherit capabilities its upstream never promised.

### 5.3 Thinking tier model suffix

Support Cockpit-style model suffixes:

```text
<model>(<thinking-tier>)
```

Examples:

```text
gpt-5.5(low)
gpt-5.5(medium)
gpt-5.5(high)
gpt-5.5(none)
```

Supported tiers:

```text
none
auto
minimal
low
medium
high
xhigh
max
ultra
persistent (gpt-6.3-astra)
```

`max` and `ultra` are only advertised as catalog capability for the families listed in 5.2.1, but remain accepted as request-input suffixes for any model; upstream is the authority on whether the effort is valid.

For Codex/OpenAI Responses requests, translate suffix into nested `reasoning.effort`:

Input:

```json
{
  "model": "gpt-5.5(high)",
  "input": "..."
}
```

Upstream body:

```json
{
  "model": "gpt-5.5",
  "reasoning": {
    "effort": "high"
  },
  "input": "..."
}
```

If suffix is `none`, remove or omit `reasoning.effort` unless upstream explicitly accepts `none`.

### 5.4 Model aliases

Support aliases:

```json
{
  "sourceModel": "gpt-5.5",
  "alias": "deep",
  "fork": false
}
```

Alias behavior:

```text
deep          -> gpt-5.5
deep(high)    -> gpt-5.5 + reasoning.effort=high
```

---

## 6. Request Routing

### 6.1 Default strategy

Default must be:

```text
sticky_balanced
```

Do not round-robin individual requests.

Reason: both quota distribution and prompt-cache locality are important. New
Codex sessions should be spread across healthy accounts so one credential does
not exhaust early and force several long-running sessions to restart cold on a
different account. Requests for the same Codex thread or fallback
project/session/model identity must continue using the same account until that
account becomes unavailable or enters cooldown.

For an unbound route, `sticky_balanced` must use a deterministic rendezvous-style
score derived from `(sticky key, upstream account identity)`. This is session
balancing, not mutable request round-robin:

1. Concurrent first requests for the same sticky key choose the same account
   even before the first successful response persists a binding.
2. Different sticky keys spread their consumption across the eligible accounts
   so no single allowance drains early and every account's remote KV cache
   stays in use, while an account already carrying a session keeps its
   remaining allowance for it. A new session goes to an idle account when there
   is one, weighted by remaining allowance (the tighter quota window) times the
   plan's weekly multiplier; only when every account is busy does it share one,
   weighted by that product divided by the square of one plus the sessions the
   account carries. A session counts against its account from the request that
   placed it (not its first success) until 30 minutes after its last request,
   and follows it across a failover, so an account whose window just reset
   takes one new session and the next goes elsewhere. Accounts holding an
   available reset credit that expires within seven days (the dashboard's red
   outline) form a tier of their own, applied before the idle-first rule:
   while one of them can take the session it goes to one of them, even a busy
   one over an idle ordinary account, so their owners can spend the credit
   before it is lost. Among them the weight is multiplied by 2 at seven days
   out rising to 7 at expiry, so the credit lost soonest draws the most. As a
   weight alone (the earlier rule) red-outlined accounts still lost about one
   new session in six, which strict binding then kept elsewhere. The tier comes
   first, above the 5h limit first tiers and the priority comparison, because
   an unspent credit is lost whatever the account's windows; 5h limit first and
   priority still order the red-outlined accounts among themselves. It also
   moves bound sessions: one on an account without a red outline moves to a
   red-outlined account (6.4), and spending the credit stays the owner's
   decision.
   The score is a weighted rendezvous hash of the balance key and the
   upstream identity.
3. Existing TTL-live sticky bindings remain authoritative and are never
   rebalanced merely because another account becomes available, apart from
   the two exceptions in 6.4 (5h limit first, red outline), and a
   session leaving an account that is spending credits (9.7).
4. Selection balances only within the highest-priority eligible tier, preserving
   explicitly configured lower-priority standby accounts.
5. When `fiveHourFirst` is enabled (the default), the accounts whose last quota
   read has a five-hour window form the preferred tier before the priority
   comparison, the others (a weekly window only, or no read yet) after them
   (6.4). The red-outline tier (item 2) is applied before it.
6. Duplicate local slots for one upstream identity remain one balancing target.
   The hash identity must use the upstream identity when known so changing its
   healthy local representative does not create artificial capacity.
7. Failover excludes the failed upstream identity and deterministically chooses
   the next eligible candidate; success then persists the replacement sticky
   binding through the normal path.

`sticky_failover` remains an operator rollback mode. It preserves the former
strict priority/ID ordering for new sessions while retaining the same sticky,
quota, cooldown, duplicate-identity, parent-affinity, and failover contracts.

Sticky bindings have an idle TTL controlled by `CODEX_POOL_SESSION_AFFINITY_TTL_MS`. A successful request refreshes the binding expiry. Expired bindings are pruned and the next request selects a fresh account.

### 6.2 Sticky key derivation

Normalize Codex request identity from these sources, accepting both snake-case and compatible camel-case fields:

1. `client_metadata["x-codex-turn-metadata"]`
2. flat `client_metadata`
3. recognized compatibility headers and `X-Codex-Turn-Metadata`
4. top-level request fields

Malformed or absent metadata must be ignored rather than rejecting an otherwise valid Responses request. The routing source order is:

1. a live `previous_response_id` binding;
2. normalized Codex `thread_id`;
3. `X-Codex-Pool-Session`;
4. `X-Codex-Pool-Project`;
5. client `prompt_cache_key`;
6. `conversation`, `session_id`, or `conversation_id`;
7. an unbound `previous_response_id` hash;
8. hash of `(apiKeyId + model + normalized prompt prefix)`.

A live response binding is authoritative so a continuation cannot move to a different thread/account because of metadata version skew. Codex thread keys use:

```text
<model>:thread:<thread-id>
```

Final sticky key format:

```text
<model>:<stable-session-id>
```

Example:

```text
gpt-5.5:repo-main-worktree
```

### 6.2.1 Parent lineage and cache-key identity

Sticky routing identity, parent/child lineage, history inheritance, and the upstream cache key are separate contracts:

```text
sticky routing identity = thread_id
parent/child relationship = parent_thread_id + lineage_root_id
history inheritance = fork_turns, executed by Codex runtime
backend KV/prompt-cache behavior = upstream prompt prefix + prompt_cache_key
```

Lineage affinity is controlled by the admin Console `Keep subagents together` switch (`lineageAffinity`) and is on by default. When on, binding is strict: a main agent and all of its subagents (the whole lineage, across models) always use one account, and the operator accepts that moving the lineage re-prefills the main agent on the new account. Subagents often use a different model than the main agent, so parent lookup must also fall back to the parent's binding under another model.

Persist a TTL-bounded lineage binding keyed by lineage root with the pinned account. Without a live binding, seed it from the member thread that most recently succeeded under any model, so existing sessions keep their current account. Every request for a lineage thread — unbound or bound, main or child — uses the lineage account, re-read on every selection attempt so a retry joins a move a sibling already made. The thread's own sticky binding is never a fallback for a lineage thread.

The lineage account must pass the same enabled, in-pool, authentication, quota, model, cooldown, duplicate-identity, and Pro-preservation checks as normal selection; strict binding must never send traffic to an unusable account. If the lineage account is completing sign-in repair, return the same retryable error as a live sticky session instead of moving the lineage. If it is otherwise unusable for the request or fails, choose the replacement by deterministic assignment seeded by the lineage root, among accounts usable for every model the lineage has a live thread binding for; only when no account serves every lineage model may the replacement consider the request's model alone. The other members follow on their next request (`lineage_follow`); a request already in flight on the old account finishes there.

Move the lineage binding only on a deliberate move: a request that observed the current binding on its last selection attempt and succeeded on another account. A success on another account by a request that observed an older binding was in flight during a sibling's move and must not move the lineage back; it only extends the binding's TTL. Lineage bindings are pruned with the sticky TTL and removed with their account. Each thread still keeps its own sticky key, thread binding, and response chain; only the account is shared.

When the switch is off, the legacy contract applies: only a child thread with no usable sticky route of its own softly prefers its parent's account (behind its own sticky route, without holding for sign-in repair), deterministic assignment is seeded per thread, and a bound child keeps its own account even after the parent moves. `lineage_follow` is never reported in this mode.

Persist TTL-bounded thread bindings with thread, session, parent, lineage root, subagent kind, model, account, sticky key, upstream cache key, and activity timestamps. Reuse the sticky TTL and pruning lifecycle. Nested children inherit the known root; when only an immediate parent is known, use it as the temporary root and update the child binding after fuller parent state becomes available.

`CODEX_POOL_PROMPT_CACHE_KEY_POLICY` controls only the upstream key:

- `preserve`: retain a supplied client key. If absent, use `CODEX_POOL_PROMPT_CACHE_KEY_MODE` and `CODEX_POOL_PROMPT_CACHE_KEY_SCOPE` compatibility behavior.
- `lineage`: explicitly replace the client key with a hashed lineage-root key plus bucket.
- `project`: explicitly replace it with a hashed project key plus bucket, falling back to the user fingerprint when no project is supplied.
- `user`: explicitly replace it with a hashed API-key/user fingerprint plus bucket.

`preserve` is the compatibility default. No client key may be overwritten unless an explicit alternate policy is configured. Cache-key grouping must not alter sticky routing, lineage, or history inheritance.

### 6.2.2 MultiAgent tool and metadata forwarding

Pool is transparent to Codex MultiAgent V2 tool semantics. A `spawn_agent` schema containing `fork_turns` must reach upstream unchanged, and streamed or non-streamed tool-call arguments must return unchanged for `none`, positive integer strings, `all`, and omitted values. Codex decides whether to spawn and constructs the child history; Pool must not choose a fork tier, summarize history, or rewrite child input.

Relay the Codex client's request headers that match this allowlist, by name or by a Codex-owned prefix:

```text
Session-Id, Session_id, Thread-Id, X-Client-Request-Id, Originator, User-Agent,
OpenAI-Beta, Version, Traceparent, Tracestate
X-Codex-*, X-OpenAI-*, X-Responsesapi-*
```

Never relay the pool-only `X-Codex-Pool-*` headers, the pool-only compatibility headers `X-Codex-Thread-ID`, `X-Codex-Session-ID`, `X-Codex-Lineage-Root-ID`, `X-Codex-Thread-Source` and `X-Codex-Forked-From-Thread-ID`, or a client-supplied `X-OpenAI-Fedramp`, which Pool sets from the selected credential. The prefixes cover the headers Codex adds for specific paths (for example `X-OpenAI-Memgen-Request`, `X-Codex-Guardian`, `X-OpenAI-Subagent`, `X-Codex-Parent-Thread-ID`, `X-Codex-Turn-Metadata`, `X-Codex-Window-ID`, `X-Codex-Beta-Features`) and any header a newer Codex adds under them.

In direct mode Pool also sets what a native Codex signed in with ChatGPT sends to the Codex backend and a custom-provider client cannot: `Authorization` with the account's access token, `ChatGPT-Account-ID`, `X-OpenAI-Fedramp` for FedRAMP accounts, and `X-Codex-Routing-Hint` (`model=<model>`, plus `;tier=<service_tier>` when set; omitted for `X-Codex-Guardian: reviewer` requests and when the client sent its own hint).

When Pool did not change the request (no model suffix or alias, no prompt-cache or hosted-tool edit), it forwards the client's body bytes unchanged. A decoded and re-encoded body sorts object keys, including tool parameter schemas, and rewrites numbers, so it would no longer be the bytes Codex sent.

`X-Codex-Turn-State` is the token upstream issues so the follow-up requests of one turn stay on the backend that holds the turn's state. A native Codex presents it only to the account that issued it, so Pool relays it only when the attempt goes to the account that served the route's last successful response (its sticky session); after a failover or lineage move, or with no known issuer, Pool withholds it and the attempt starts the turn fresh as a native request would. Routing events record the disposition as `clientTurnState` (`relayed` or `withheld`).

Relay back to Codex only this upstream response-header allowlist: `Content-Type`, `Cache-Control`, `X-Request-Id`, `X-Codex-Turn-State`, `OpenAI-Model`, `X-Reasoning-Included`. Do not relay `X-Models-Etag`, because Pool serves its own model catalog and an upstream etag would make Codex refetch it, or per-account rate-limit headers, which describe one pooled account. Headers cannot be added after early SSE headers are sent; upstream's `response.metadata` event carries the same values inside the stream.

These are the headers a native Codex CLI request carries; relaying them keeps the upstream request shape the same as Codex calling upstream directly.

Do not forward client authorization, API keys, hop-by-hop headers, or unrelated client-controlled headers.

Routing events also record, for local diagnostics only, which client sent each request: `clientOriginator` (the `Originator` header), `clientUserAgent` (only the `User-Agent` product token, such as `codex_exec/0.163.0`), `clientRequestKind` (`request_kind` from the turn metadata), and `clientEntry` (how the request reached the pool: `native/http`, `native/ws`, `v1/http` or `v1/ws`, telling a Codex on the native endpoint from one on a custom provider). Each is reduced to at most 64 token characters. They exist to attribute identity-less traffic that can only be routed by prompt hash. They are read from the inbound request and never added to the upstream request: upstream receives the client's own headers and body fields verbatim, with no pool diagnostic field.

### 6.3 Failover rules

Switch account only on:

```text
usage_limit_reached
rate_limit_exhausted
account_model_cooldown
account_disabled
missing_auth
refresh_failed
repeated_upstream_5xx
```

Do not switch on:

```text
normal access-token refresh
client 400 error
model_not_found
context_length_exceeded
single transient timeout
```

Every successful request must classify the final routing result as exactly one
of:

```text
sticky_reuse
new_route_assignment
parent_affinity
parent_affinity_fallback
lineage_follow
quota_failover
rate_limit_failover
stream_capacity_failover
stream_transient_failover
auth_failover
transport_failover
repeated_5xx_failover
```

The first five describe selection without an upstream retry. `lineage_follow` means an already-bound thread moved to the lineage account because its main agent or a sibling subagent now lives there. A `*_failover`
outcome identifies why the successful request moved away from the prior or
failed account. Routing counters and request diagnostics must use these stable
values so operators can distinguish healthy distribution from cache-breaking
failover. `stream_capacity_failover` specifically means an upstream
`response.failed` capacity event was detected and discarded before any SSE
bytes became client-visible, then a different upstream identity completed the
same client request. `stream_transient_failover` is the same mechanism for an
upstream server fault (`server_error`, `internal_server_error`) and must be
reported under its own name: an operator scanning outcomes must not be sent
looking at quota for a request that moved because upstream faulted.

### 6.4 Failback behavior

Do not automatically fail back existing sticky sessions when the original account cooldown expires.

Use:

```text
failback = new_session_only
```

A session that failed over from `acct-a` to `acct-b` should remain on `acct-b` until it ends, unless `acct-b` also fails.

Optional exception: when `fiveHourFirst` is enabled from the admin Console (the default, the owner's choice of 2026-11-08, replacing Use Pro last), accounts are spent in two tiers: those whose last quota read has a five-hour window first, then the others (a weekly window only, or no read yet). A five-hour window comes back within hours, so the allowance that resets only weekly is kept for later. A new session uses the first tier with an eligible account. If a sticky or lineage account sits in the second tier while a first-tier account is eligible, select the first-tier account and rewrite the binding on success. The saved `preserveProQuota` of Use Pro last is kept in `config.json` and no longer read.

Red-outline exception: a reset credit not spent before it expires is lost, so the owner treats accounts holding one that expires within seven days (the dashboard's red outline) as a special case. A sticky or lineage session on an account without a red outline moves, on its next request, to a red-outlined account when one is eligible, a weekly-only account included: the red outline ranks above 5h limit first, since an unspent credit is lost whatever the account's windows. 5h limit first then orders the red-outlined accounts among themselves, and never moves a session off a red outline onto an account without one. The binding is rewritten on success; under strict lineage binding the whole lineage follows and the main agent re-prefills once. On a WebSocket the pool closes the client socket (1012) before sending anything, and Codex reconnects and resends in full. Every move goes towards a red outline or down a plan tier, so a session cannot oscillate. Placing only new sessions there was not enough: a transient overload and a one-minute `429` moved running sessions off red-outlined accounts for good while those accounts sat idle.

Use credits exception (9.7): credits are real money and the last resort. A sticky or lineage session on an account that serves only by spending its credits moves, on its next request, to an account with included allowance left as soon as one is eligible, red outline or not, and no session ever moves onto an account spending credits. The move is rewritten like the others; it goes only away from credits, so it cannot oscillate.

A request that cannot reach upstream at all (the connection fails or drops before any answer) is retried on the same account twice, after 0.5 s and 1 s, before it fails over with `transport_failover`. A WebSocket that cannot be opened gets the same retries, and a socket that drops mid-response records the failure but sets no cooldown, so Codex's reconnect returns to the same account. A failed connection is no evidence against the account, and under strict lineage binding a move is permanent and costs a full prefill: two connection failures right after a restart once moved a session off the expiring-credit accounts it had been placed on. A revoked credential still fails over at once.

On upstream quota exhaustion or rate limiting (`429`), mark the account/model in cooldown and retry the next eligible account in the same request. By default, the retry budget scales with the configured account count; `CODEX_POOL_MAX_RETRY_ACCOUNTS` can cap it.

When no distinct eligible identity remains, a `429` that arrives before any byte
reaches the caller is a transient refusal like any other capacity class, and it
must spend a round of the same capacity retry budget on the same account rather
than ending the request. Excluding the only identity and reporting "all eligible
upstream accounts failed" without ever waiting gives a single-account pool no
retry at all. As on the streaming path, the retried round records the failure but
sets no cooldown — one would make the account unselectable for its own retry —
and does not consume the per-account attempt budget. A pool that still has a
distinct eligible identity fails over on the first refusal instead and pays no
wait, because another identity is always cheaper than a delay.

Upstream's `Retry-After` decides whether waiting is honest. A header longer than
the configured per-round cap describes a drained window rather than congestion,
so that refusal is surfaced immediately with the advertised cooldown recorded
instead of being waited out inside the caller's request. An absent header is not
evidence of a long wait and does not block the retry; the backoff paces those
rounds. When a header within the cap is present, the round waits at least that
long, since retrying before a wait upstream just named would spend an attempt on
a refusal it already promised.

Quota polling is advisory and must not become an inference availability gate for transient usage-endpoint failures. A quota refresh timeout, transport error, decode error, or upstream `5xx` may be retained for diagnostics, but it must not make an otherwise authenticated account ineligible. Only an explicit credential failure such as `401`, `403`, `invalid_token`, or a failed OAuth refresh that is classified as an auth failure may block routing. A request refused with `invalid_workspace_selected` or `codex_workspace_access_denied` (Codex 0.169 WorkspaceAccessDenied) holds the account the same way, so later requests do not each meet the same `403` first; the next successful usage read clears it. A `403` naming `access_program_not_enabled` (the request's access program) or `inference_hook_denied` (the workspace's own inference hook) refuses the request, not the credential: over HTTP and at the WebSocket handshake the client gets upstream's answer as it came, no other account is tried, and no account is marked, as a native Codex ends the turn on either without retrying. This distinction is required so exhaustion of a non-Pro account can still fail over to a healthy Pro account instead of returning a false initial `503`.

Per-slot quota protection is a separate opt-in exception based on positive quota
evidence, not on polling availability. It is disabled by default and is
supported only for Codex device-auth slots. Select an explicitly reported
300-minute base window first, otherwise an explicitly reported 10,080-minute
base window; no other duration or additional/model-specific limit is a
proactive reserve signal. `remaining <= threshold` blocks selection. A
confirmed violation may remain blocked until an above-threshold refresh or its
observed reset time, but after reset expiry it fails open. Missing, stale,
timeout, transport, decode, and upstream `5xx` telemetry never create a new
block and do not weaken the advisory-polling contract above. The guarantee is
the latest stored snapshot at selection time, not an in-flight quota
reservation.

If at least one upstream account has already been selected and then failed in a request, exhausting the remaining failover candidates is an upstream failure (`502 bad_gateway`), not initial pool exhaustion (`503 no eligible account`). Initial `503 no eligible account` is reserved for the strict case where no account can be selected before any upstream attempt.

Recording a cooldown also drops that account's expired entries. Selection
already ignores an expired cooldown, so retaining one changes no routing
decision, but nothing removed it either and the list grew for the life of the
data volume. Pruning happens on write rather than through a sweeper, and only
entries whose retry time has passed are dropped: an active cooldown is evidence
still in force and must survive.

A transient upstream `5xx` without `Retry-After` must preserve sticky account locality for KV cache hit rate. Do not cool down or fail over the selected account on the first isolated `5xx`; return `502` for that request and let the next request retry the same sticky account. Only recent repeated `5xx` failures may cool down that account and move the sticky route to another upstream identity.

### 6.4.1 Codex model catalog compatibility

When Codex requests `/v1/models` with `client_version`, return the current Codex remote-model catalog shape rather than the generic OpenAI model-list shape. Every model record must include structured `supported_reasoning_levels` entries and a `default_reasoning_level`. Legacy reasoning aliases such as `model(high)` may remain accepted as request inputs, but the Codex catalog must collapse them into one canonical base model and advertise reasoning effort as capability metadata. Missing required model fields cause Codex's model manager to retry during app-server startup and must not be allowed to destabilize unrelated MCP client initialization.

The generic `/v1/models` response without `client_version` remains OpenAI-compatible and may continue exposing configured request aliases for non-Codex clients.

The advertised catalog must carry only models that can actually be routed.
Two rules enforce that. The built-in lineup lists only models upstream still
serves: upstream's own catalog at `GET /backend-api/codex/models` is
authoritative, and a model absent from it at every client version is retired and
must be removed rather than left listed. The lineup is then filtered against the
models the local gateway reports, because the two lists drift — this pool's is
compiled in, the gateway's comes from its own catalog — and a model in one but
not the other is exactly how a client picks one whose every request dies at the
gateway. Filtering covers the built-in lineup alone: the configured default
model, per-account `allowedModels` and aliases are operator statements about the
deployment, and silently dropping one would hide a misconfiguration instead of
reporting it. A gateway that cannot be reached never empties the catalog; the
unfiltered lineup stands, because a client with no models at all is worse off
than one that can still pick something routable.

A gateway that has no provider for a requested model answers with a `5xx` whose
body names the model. That is a fact about the request, not about the account
that happened to be selected: no other identity can serve a model the gateway
does not know. It must be reported to the caller as `model_not_found`, must not
mark account health, must not set a cooldown, and must not sweep the pool.
Treating it as an upstream failure marked healthy accounts unhealthy, spent the
failover budget, and told the caller its account had failed, for a request that
could never succeed. The match is on the gateway's own wording and nothing
broader: a loose test on `5xx` bodies would swallow genuine upstream failures and
suppress the failover they require.

### 6.4.2 Hosted tool namespace conflicts

The ChatGPT Codex backend reserves the `image_gen` tool namespace implicitly: for current models it attaches its hosted image generation twin server-side even when the request declares no hosted tool. A Codex client running experimental features (multi-agent, image generation) or bundled fallback metadata can declare a client-side twin — verified against the live backend (2026-07), a `namespace` tool named `image_gen` inside an `additional_tools` input item is flattened upstream to `image_gen.imagegen` and the whole request is rejected with `Invalid Value: 'tools'. Function 'image_gen.imagegen' conflicts with a hosted tool in the same request.`

Before forwarding, the pool must drop client-declared tools whose name equals, or is namespaced under, a reserved namespace. Reserved namespaces are `image_gen` always, plus the namespace of any hosted tool declared in the same request (`image_generation`/`image_gen` reserves `image_gen`; `web_search`/`web_search_preview` reserves `web_search` — a bare `web_search` function without the hosted twin must pass through). Filtering must cover both places Codex declares tools — the top-level `tools` array and `additional_tools` items inside `input` (Codex 0.144+) — and both shapes: flat `function`/`custom` tools and `namespace` tools whose flattened `namespace.function` names collide. Hosted tools themselves are kept because upstream owns the namespace either way. Non-tool input items must pass through unmodified.

This sanitization is a compatibility guard for client behavior the end user cannot fix; it is not a substitute for catalog coverage (5.2.1), which keeps well-behaved clients from attaching conflicting tools in the first place.

### 6.5 Candidate account filter

A selectable account must satisfy:

```text
enabled == true
inPool == true
authStatus == ready
account.status not in disabled/missing_auth/auth_error
model allowed by account
model allowed by API key
not in account-level cooldown
not in model-level cooldown for requested model
```

Dashboard availability must mirror the same active routing gates. Historical health fields such as `LastFailureReason` and `ConsecutiveFailure` are diagnostic after their cooldown expires; they must not keep a slot labeled unavailable when auth, quota metadata, pool membership, model filters, and cooldown state are otherwise eligible.

When that filter selects nothing, a transient upstream-overload cooldown may be
softened as a last resort rather than failing the request with
`all_accounts_cooling_down`. Such a cooldown (`server_is_overloaded`,
`policy_capacity_unavailable`, `slow_down`, `upstream_5xx`) is a probabilistic hint, not proof the account will
refuse again, so the account whose overload cooldown expires soonest is retried.

This path is reached only after normal selection found nothing, and it relaxes
nothing else: enabled, in-pool, authentication, quota, model filters,
duplicate-identity, and per-request exclusions all still apply. A `rate_limited`
or authentication cooldown is never softened, because those carry an upstream
instruction to wait and retrying early can deepen the limit. An account whose
active cooldowns mix an overload entry with any non-overload entry stays
blocked; the strictest entry decides.

---

## 7. Account Lifecycle

### 7.1 Account object

```json
{
  "id": "acct-org-a",
  "label": "us***er@example.com",
  "displayName": "us***er@example.com",
  "email": "us***er@example.com",
  "authType": "codex_device_auth",
  "enabled": true,
  "inPool": true,
  "priority": 100,
  "allowedModels": [],
  "excludedModels": [],
  "planType": "plus",
  "planRank": 200,
  "remainingQuota": 82,
  "subscriptionExpiryMs": null,
  "createdAt": 1781930000000,
  "updatedAt": 1781930000000,
  "lastUsedAt": 1781930500000,
  "lastLoginAt": 1781930000000
}
```

Notes:

- `remainingQuota` is an integer routing hint. Treat it as a percentage or normalized score, not an exact token count.
- Actual consumed tokens are tracked in usage stats.
- Absolute remaining Codex token quota may not be available from upstream. Display both quota-window percentages and token usage counters.
- Quota progress colors are an operational warning scale: healthy capacity uses the cool Jade/Wasabi range, then becomes amber, Persimmon, and finally red as remaining capacity approaches zero. Do not use one neutral color for all values or make a near-zero bar appear healthy.
- The dashboard uses a playful light layout: a floating navigation rail (a
  top bar on narrow screens) whose section links hide on the unlock screen, a
  hero banner holding the page title and operator controls, bento summary
  tiles, pill-shaped capacity tracks, and card sections. Motion (entrance,
  hover lift, background blobs) is decorative and stops under
  `prefers-reduced-motion`.
- It offers five light, readable themes: Sunrise (the default warm coral and
  violet), Lagoon, Meadow, Orchid, and Citrus. A theme saved before this set
  falls back to Sunrise. Management mode exposes the selector, and the selected
  theme is browser-local presentation state persisted in `localStorage`; it
  must not change routing, authentication, account state, or server-side pool
  configuration. Themes change only the surrounding atmosphere: the semantic
  status and quota warning palette is the same in every theme. Preserve
  labels, shapes, text, and that palette so status is never communicated by
  color alone.
- The account summary cards must partition every configured slot into exactly
  one of Ready, Low/Limited, Cooling down, Out of pool, Duplicate, or
  Unavailable, so those cards always add up to Total accounts. Duplicate means
  an otherwise healthy in-pool copy of an upstream identity and must never be
  counted as Out of pool. A proven credential failure requiring repair takes
  precedence over Duplicate and is counted as Unavailable.
- Admin API account responses must not expose full email addresses, upstream account IDs, upstream URLs, API keys, `codexHome`, or auth file paths. A device-auth credential slot is the primary local identity. Email, plan, upstream account ID, and organization values are descriptive credential metadata; browser-facing account labels may use masked email for recognition, but routing, storage, and management actions must use the local credential slot ID.

### 7.2 Add account

```http
POST /admin/api/accounts
Content-Type: application/json
```

Request:

```json
{}
```

The admin UI sends no user-entered account fields. It creates an empty Codex device-auth credential slot, keeps it disabled and out of the pool while login is pending, immediately starts device auth, and shows only the verification URL, user code, local copy controls for those two values, and a 15 minute countdown. The slot is enabled and added to the pool only after device auth succeeds and quota/account metadata refresh has run. Failed or cancelled login leaves the slot disabled and out of the pool. `id` and `label` are local slot identifiers and are not derived from email, plan, or upstream account metadata. `email`, `planType`, `planRank`, upstream account ID, organization, and model access are resolved after device auth from the authenticated Codex credential as metadata; routing treats an empty `allowedModels` list as no per-account model restriction.

Response:

```json
{
  "ok": true,
  "account": {
    "id": "acct-org-a",
    "label": "acct-org-a",
    "email": "",
    "planType": "",
    "enabled": false,
    "inPool": false
  }
}
```

### 7.3 Start device-auth login

```http
POST /admin/api/accounts/{accountId}/login
```

Behavior:

1. Run Codex login with `CODEX_HOME=/data/accounts/{accountId}/.codex`.
2. Use device-auth flow.
3. Create a login job.
4. Return job ID immediately.
5. While the job is running, mark the slot `authenticating` and exclude it
   from new request selection without disabling it, removing it from the pool,
   or deleting its sticky, response, or thread bindings.
   - Persist this verification gate before starting Codex. A restart, failed
     finalization, or cancellation must leave the slot non-routable and
     retryable as `missing_auth` until a later repair completes.
   - Existing sticky requests for that slot return retryable HTTP `503` with
     code `account_authenticating`; they must not cold-fail over and rewrite
     the binding. Unbound work may continue on other eligible accounts.
   - Pool participation changes are rejected while the gate is set.
6. For an existing slot, compare the newly authenticated upstream account ID
   with the durable ID from the previous successful login:
   - freeze that previous ID when the routing gate is created and retain it
     across retries, restarts, and partial config/runtime saves;
   - exact match: preserve prompt-cache counters/baselines, cache/affinity
     history, sticky/thread/response bindings, and routing diagnostics;
   - different or missing ID: purge all identity-scoped history and bindings
     before the slot becomes routable again.
   - persist runtime identity/history changes before clearing the gate in
     config, so a partial final save stays blocked rather than releasing stale
     history under a new identity.
7. Email and organization display names must never substitute for the upstream
   account ID during this check. One user can access multiple ChatGPT
   workspaces, so a legacy slot without a verifiable prior upstream ID resets
   once on repair rather than inheriting history across an account boundary.
8. Device-auth execution is process-wide single-flight. The management health
   response exposes the active job so an admin-page reload can recover its
   verification URL/code instead of orphaning a live login.
9. The unauthenticated repair endpoint may start or resume only a job marked as
   public repair for that same opaque account reference. It must reject
   admin-originated login jobs, accounts outside the pool, provider API-key
   accounts, healthy credentials, and slots without a previously verified
   upstream account ID.
10. Public repair requires an exact upstream account-ID match both immediately
    after Codex writes `auth.json` and after quota/subscription metadata
    enrichment. A mismatch fails closed with the durable routing gate still set
    and must not replace the slot, purge its history, or expose internal job
    output.

This preserves Pool's local cache/affinity observations and route continuity;
it does not copy or directly write upstream KV cache contents. Continued
upstream cache reuse still depends on the same prompt-cache key/prefix and on
the upstream cache remaining alive.

Response:

```json
{
  "ok": true,
  "jobId": "job-login-acct-org-a-1781930000",
  "status": "running"
}
```

### 7.4 Poll login job

```http
GET /admin/api/jobs/{jobId}
POST /admin/api/jobs/{jobId}/cancel
```

Waiting for user:

```json
{
  "ok": true,
  "jobId": "job-login-acct-org-a-1781930000",
  "type": "account_login",
  "status": "waiting_for_user",
  "accountId": "acct-org-a",
  "verificationUrl": "https://auth.openai.com/activate",
  "userCode": "ABCD-EFGH",
  "codeExpiresAt": "2026-06-20T16:15:00Z",
  "message": "Open the verification URL and enter the code."
}
```

Unauthenticated same-identity repair uses the opaque `poolRef` returned by the
public dashboard:

```http
POST /admin/api/public-dashboard/accounts/{poolRef}/repair
GET  /admin/api/public-dashboard/accounts/{poolRef}/repair
```

The public response contains only `status`, `reauthentication`,
`historyReset`, the verification URL/code and expiry, and optional timestamps.
It must not contain the local account ID, upstream account ID, raw job ID,
internal error text, CLI output, or messages. Closing the browser dialog stops
only local polling; selecting **Repair** again resumes the same public job.

Completed:

```json
{
  "ok": true,
  "jobId": "job-login-acct-org-a-1781930000",
  "type": "account_login",
  "status": "completed",
  "accountId": "acct-org-a"
}
```

Failed:

```json
{
  "ok": false,
  "jobId": "job-login-acct-org-a-1781930000",
  "type": "account_login",
  "status": "failed",
  "error": {
    "code": "login_failed",
    "message": "device auth failed or timed out"
  }
}
```

### 7.5 Enable/disable account

```http
POST /admin/api/accounts/{accountId}/enable
POST /admin/api/accounts/{accountId}/disable
```

Disable must also remove the account from pool and clear sticky sessions bound to that account.

### 7.6 Add/remove from pool

Public trusted-user endpoints:

```http
POST /admin/api/public-dashboard/accounts/{poolRef}/pool-add
POST /admin/api/public-dashboard/accounts/{poolRef}/pool-remove
POST /admin/api/public-dashboard/accounts/{poolRef}/note
```

`poolRef` is an opaque per-process account reference returned by the public dashboard. The public dashboard may return a partially masked email for account recognition, but must not expose full email addresses, account IDs, upstream URLs, API keys, sticky session keys, traffic details, quota error codes, or upstream error bodies.

`note` accepts `{"ownerNote":"..."}`. The value is public plain text, collapses
whitespace, rejects non-whitespace control characters, is limited to 80 Unicode
characters, and persists with the local slot. It is intentionally editable
without admin authentication; users must not store secrets in it.

Legacy authenticated owner endpoints:

```http
POST /admin/api/accounts/{accountId}/pool-add
POST /admin/api/accounts/{accountId}/pool-remove
POST /admin/api/accounts/{accountId}/note
```

`pool-remove` keeps credentials but prevents scheduler selection. It should also clear sticky sessions bound to the account.

### 7.7 Soft delete and purge

```http
DELETE /admin/api/accounts/{accountId}
POST   /admin/api/accounts/{accountId}/purge
```

Soft delete behavior:

```text
/data/accounts/acct-org-a -> /data/accounts/.trash/acct-org-a-<timestamp>
```

Purge permanently deletes trashed credential data.

---

## 8. Account Health and Cooldown

### 8.1 Health object

```json
{
  "accountId": "acct-org-a",
  "email": "us***er@example.com",
  "available": true,
  "consecutiveFailures": 0,
  "lastSuccessAt": 1781930500000,
  "lastFailureAt": null,
  "lastFailureStatus": null,
  "lastFailureCategory": null,
  "lastFailureMessage": null,
  "imageGenerationStatus": "available",
  "imageGenerationCheckedAt": 1781930400000,
  "cooldowns": []
}
```

### 8.2 Cooldown object

```json
{
  "modelId": "gpt-5.5",
  "nextRetryAt": 1781934000000,
  "remainingMs": 3500000,
  "reason": "usage_limit_reached"
}
```

### 8.3 Health endpoint

```http
GET /admin/api/accounts/health
```

Response:

```json
{
  "ok": true,
  "accounts": [
    {
      "accountId": "acct-org-a",
      "email": "us***er@example.com",
      "available": false,
      "consecutiveFailures": 1,
      "lastSuccessAt": 1781930000000,
      "lastFailureAt": 1781930500000,
      "lastFailureStatus": 429,
      "lastFailureCategory": "usage_limit_reached",
      "lastFailureMessage": "usage limit reached",
      "imageGenerationStatus": "unknown",
      "imageGenerationCheckedAt": null,
      "cooldowns": [
        {
          "modelId": "gpt-5.5",
          "nextRetryAt": 1781934000000,
          "remainingMs": 3500000,
          "reason": "usage_limit_reached"
        }
      ]
    }
  ]
}
```

### 8.4 Clear cooldown

```http
POST /admin/api/accounts/{accountId}/cooldowns/clear
```

Optional request:

```json
{
  "modelId": "gpt-5.5"
}
```

---

## 9. Quota Refresh and Display

### 9.1 Upstream quota source

For Codex OAuth accounts, query:

```text
GET https://chatgpt.com/backend-api/wham/usage
```

Headers, in this order, as Codex's backend client sends them (section 2.3.2,
own calls): `User-Agent` (a Codex agent), `Authorization: Bearer
<access_token>`, `ChatGPT-Account-Id: <account-id-if-known>`, and
`X-OpenAI-Fedramp` when the account is FedRAMP.

Plan and organization metadata may be enriched from Codex's own account check,
`GET /backend-api/wham/accounts/check` with the same headers, which returns
every workspace the login may act as (a workspace's `name` is its organization
name; a personal account carries none). The ChatGPT web app's
`accounts/check/v4-2023-04-27` and `/subscriptions`, once read with a browser's
headers, are not called: no native Codex calls them. One login can hold both a
personal subscription and one or more Team/Business workspaces, so a record may
only be applied to a credential slot when it is positively identified:

- a record matching the slot's known upstream account ID is used;
- otherwise, a response describing exactly one accessible workspace is used,
  including when it differs from the slot's previous ID, which the device-auth
  identity check treats as an upstream identity change (section 7);
- otherwise the lookup reports nothing.

An arbitrary or default-ordered record must never be selected. Labeling a Team
slot with the login's personal `Pro` entitlement is a visible defect, and the
selected record's account ID is persisted as the slot's upstream identity, which
routing uses for the duplicate-identity guard (section 9.1 Duplicate upstream
identity guard).

Account metadata keeps these concepts separate:

- `rawPlanType`: sanitized upstream wire value;
- `planFamily`: explicit normalized display family;
- `seatType`: authoritative Business `standard`/`premium`, if supported;
- `seatTypeRaw`: sanitized unknown authoritative seat value, display-only;
- `seatTypeInferred`: marks a `seatType` this pool derived rather than read;
- `planLimit`: exact reported `5x`, `10x`, `20x`, or `25x` multiplier only;
- `quotaPolicy`: explicit policy such as `no_five_hour_cap`.

Plan names follow OpenAI's September 2026 naming and Codex's own labels: raw
`prolite` displays as `Pro 100`, raw `pro` as `Pro 200`, raw `promax` as
`Pro 500`, and a Pro account with a reported multiplier displays its tier with
the multiplier beside it (`5x` → `Pro 100`, `10x`/`20x` → `Pro 200`, `25x` →
`Pro 500`). The multiplier stays visible because the mapping is not one-to-one:
existing Pro 200 subscribers keep `20x` until 2026-10-29, new ones get `10x`.
Labels generated under the earlier names (`Pro Lite`, `Pro 20x`) still count as
metadata-derived.

For the pinned Codex client, raw `team`,
`self_serve_business_usage_based` and `self_serve_business_prolite` map to the
Business family (the last appeared in ID-token claims in September 2026 on seats
inferred as Premium; it is a family mapping only, not seat evidence), while raw
`business` and `enterprise_cbp_usage_based` map to Enterprise. These mappings
do not prove a Business seat. No endpoint this pool calls carries a
Standard/Premium field, and the pinned `AccountsCheckResponse` has none either,
so no authoritative seat mapping is available. Workspace name, default account,
record order, plan name, and absence of Premium metadata are never seat
evidence. Generic Pro does not imply `20x`, and plan text containing a supported
substring is not multiplier evidence.

One derived signal is permitted, because it rests on reported quota shape rather
than on missing metadata. OpenAI documents that a Business Premium seat carries
no five-hour usage limit. A Business account whose refresh reports at least one
quota window, none of which is the 300-minute window, is therefore inferred to be
`premium`, and one that still reports that window is inferred to be `standard`.
The inference additionally records `no_five_hour_cap` in `quotaPolicy` for a
premium result. Requiring at least one reported window keeps a sparse or failed
refresh from promoting a Standard seat.

Any seat derived this way must set `seatTypeInferred` and be labeled as inferred
wherever it is shown; it must never appear as the entitlement headline. The seat
tier is shown on both the management view and the public dashboard, in each case
on its own line beside the plan detail rather than folded into the plan name, so
a derived tier is never read as part of what upstream reported. An
authoritative upstream seat value always wins and is never overwritten by the
inference. A derived seat is display evidence only: it must never grant models,
capacity, routing preference, or any change in selection order. When a refresh
reports no window at all, the previous inference is retained rather than cleared,
so one sparse refresh cannot make the displayed seat flap.

### 9.2 Upstream usage response shape

Expected upstream fields:

```json
{
  "plan_type": "plus",
  "credits": {
    "has_credits": true,
    "unlimited": false,
    "balance": "12.50"
  },
  "spend_control": {
    "reached": false,
    "individual_limit": {
      "limit": "25000",
      "used": "8000",
      "remaining": "17000",
      "remaining_percent": 68,
      "reset_at": 1782016800
    }
  },
  "rate_limit_reached_type": {
    "type": "workspace_member_credits_depleted"
  },
  "rate_limit": {
    "allowed": true,
    "limit_reached": false,
    "primary_window": {
      "used_percent": 20,
      "limit_window_seconds": 18000,
      "reset_after_seconds": 3600,
      "reset_at": 1781934000
    },
    "secondary_window": {
      "used_percent": 50,
      "limit_window_seconds": 604800,
      "reset_after_seconds": 86400,
      "reset_at": 1782016800
    }
  },
  "additional_rate_limits": [{
    "limit_name": "Code review",
    "metered_feature": "code_review",
    "rate_limit": {
      "allowed": true,
      "limit_reached": false,
      "primary_window": null,
      "secondary_window": null
    }
  }],
  "rate_limit_reset_credits": {"available_count": 2}
}
```

The usage response reports only the reset-credit count. When
`available_count` is positive, the optional display-only expiry comes from one
authenticated `GET /wham/rate-limit-reset-credits` details response:

```json
{
  "available_count": 2,
  "credits": [
    {"status": "available", "expires_at": "2026-09-20T17:16:00-07:00"},
    {"status": "used", "expires_at": "2026-09-27T17:16:00-07:00"}
  ]
}
```

Normalize only the earliest future `expires_at` whose status is `available`.
This date supplies the dashboard warning, its routing priority, and the expiry
worker's wake-up time. Only a fresh listing can authorize an automatic spend.
A details lookup failure leaves the quota refresh successful. Cache a
successful details lookup for six hours while the available count is unchanged and the saved expiry is still
future. Query immediately when no cached details exist, the count changes, or
the saved expiry passes. A transient details failure retains a still-future
known date and retries through the ordinary background quota poll; it must
not create another polling loop.

### 9.3 Normalized quota object

Compute:

```text
remaining percentage = 100 - used_percent
reset time = reset_at if present, otherwise now + reset_after_seconds
window minutes = ceil(limit_window_seconds / 60)
```

A window has percentage evidence only when `used_percent` is an explicit JSON
number. Missing, null, or invalid values remain `Not reported`; explicitly
numeric values are clamped to 0–100 before computing remaining percentage.
Primary and secondary are positional identities, not semantic duration names.
The visible label comes from actual duration: 300 minutes is `5h`, 10,080
minutes is `Week`, and all other durations use a truthful generic label.

`limit_reached`, `allowed=false`, reached type, and reached spend control are
separate exhaustion state. They must never fabricate a zero-percent 5h window.
The reached type (an upstream enum that names why a limit was last reached)
and a reached spend control (the workspace's credit limit) are workspace
stops: they say the credits that carry an account past its included allowance
are spent, not that the allowance itself is gone (Standard and Premium seats
use their included allowance first; OpenAI Help, "Managing credits and spend
controls in ChatGPT Business"). Upstream keeps reporting both after the windows
reset, so they drive exhaustion only without evidence that the included
allowance is open: that evidence is `allowed=true` together with at least one
reported window. With it the windows decide, through the same check that
routing and the dashboard share; `limit_reached`, `allowed=false`, a spent
window, a model meter, the reserve floor and an upstream refusal still block
(the owner's reports, 2026-11-12 and 2026-11-13: member accounts with spent
workspace credits or a reached spend control stayed Exhausted with their
windows back). Codex never holds a request back on either; it shows a
workspace banner and re-reads usage. The spend control stays visible in the
Console's quota details. The exhaustion reason
reaches the operator through the account status reason, shown as the status
badge's tooltip. The public page never carries the raw reason; its row carries
`statusHint`, the reason for exhausted, protected, low and out-of-pool (the
pool's own sentences and the exhaustion token the quota already shows) and a
fixed sentence otherwise, so no upstream error code or other slot's name
reaches it. The quota cell must not render it as
its own row: repeating the identifier there names a condition without saying
what to do about it, and costs a row in the cell operators scan.
Credits-scoped `unlimited=true` means only flexible credits are unlimited; it
does not mean unlimited runtime rate, model access, spend, or policy.

Response object:

```json
{
  "accountId": "acct-org-a",
  "rawPlanType": "plus",
  "planFamily": "plus",
  "planType": "plus",
  "quota": {
    "limitId": "codex",
    "primary": {
      "role": "primary",
      "label": "5h",
      "usedPercent": 20,
      "remainingPercent": 80,
      "resetAt": 1781934000,
      "windowMinutes": 300,
      "observed": true,
      "present": true
    },
    "secondary": {
      "role": "secondary",
      "label": "Week",
      "usedPercent": 50,
      "remainingPercent": 50,
      "resetAt": 1782016800,
      "windowMinutes": 10080,
      "observed": true,
      "present": true
    },
    "windows": [],
    "credits": {
      "hasCredits": true,
      "unlimited": false,
      "balance": "12.50"
    },
    "individualLimit": {},
    "additionalLimits": [],
    "resetCredits": {
      "availableCount": 2,
      "expiresAt": 1789949760
    },
    "exhausted": false,
    "provenance": "chatgpt_wham_usage",
    "hourly": {
      "percentage": 80,
      "resetAt": 1781934000,
      "windowMinutes": 300,
      "present": true
    },
    "weekly": {
      "percentage": 50,
      "resetAt": 1782016800,
      "windowMinutes": 10080,
      "present": true
    }
  },
  "lastSuccessfulRefreshAt": "2026-06-21T12:30:00Z",
  "freshness": "fresh",
  "provenance": "chatgpt_wham_usage",
  "usageUpdatedAt": "2026-06-21T12:30:00Z",
  "quotaError": null
}
```

`hourly` and `weekly` are compatibility aliases only. They are populated from
actual 300-minute and 10,080-minute base windows; new code and the UI consume
`primary`/`secondary` or `windows`. One window must never borrow another
window's percentage or reset.

Successful sparse updates retain previously verified credits, individual
spend-control, reset-credit, additional-limit, and plan metadata when the
corresponding optional field is omitted/null. The server derives freshness with
a deterministic 10-minute interval: `fresh`, `stale`, `not_reported`, or
`refresh_unavailable`. Freshness is presentation evidence and is not itself a
routing gate.

### 9.4 Refresh one account quota

```http
POST /admin/api/accounts/{accountId}/quota/refresh
```

Response:

```json
{
  "ok": true,
  "accountId": "acct-org-a",
  "planType": "plus",
  "quota": {
    "hourly": {
      "percentage": 80,
      "resetAt": 1781934000,
      "windowMinutes": 300,
      "present": true
    },
    "weekly": {
      "percentage": 50,
      "resetAt": 1782016800,
      "windowMinutes": 10080,
      "present": true
    }
  },
  "usageUpdatedAt": "2026-06-21T12:30:00Z"
}
```

### 9.5 Refresh all quotas

```http
POST /admin/api/accounts/quota/refresh-all
```

Response:

```json
{
  "ok": true,
  "results": [
    {
      "accountId": "acct-org-a",
      "ok": true,
      "quota": {}
    },
    {
      "accountId": "acct-org-b",
      "ok": false,
      "error": {
        "code": "quota_refresh_failed",
        "message": "API returned 401 [error_code:invalid_token]"
      }
    }
  ]
}
```

#### Quota window priming

A quota window that has reset but has seen no usage reports a reset instant a
full window ahead that slides forward with the wall clock rather than counting
down. Such a window never elapses, so an idle credential's quota never cycles
back into usable capacity. While the Console's `Prime idle accounts` switch is
on (`quotaPrime`, initial value `CODEX_POOL_QUOTA_PRIME`, default off, the
owner's choice: a prime is a model request no person sent, real work for
upstream), after each refresh the pool detects this state on the
account's longest reported window and spends a minimal amount of quota against
that account to anchor it. A prime is a request no native Codex sends, made for
the pool's capacity rather than for a user; with the switch off a window anchors
on its first real use, as it does for a native Codex. So a window is not primed
as soon as it is seen unanchored: its user gets a random 30 to 120
minute grace to start it with a real request, which anchors it with no prime.
The pool polls the account again when the grace ends and primes only a window
still untouched; a request in between anchors the window and the next poll drops
the wait. The grace is kept in memory, so a restart starts a new one.
`CODEX_POOL_QUOTA_PRIME_GRACE` fixes the grace to one duration for tests.

The window is unanchored when it is present, reports a window duration and a
reset instant, has full remaining percentage, and its reset sits no closer than
one full window minus a slack allowance. The slack must exceed the age of the
snapshot it is judged on, because a reported reset is only as fresh as the
snapshot carrying it; the pool judges a snapshot as soon as its poll returns, so
the longer interval of an idle account does not age it.
The longest window is chosen because it is the account's budget rather than its
burst limit, and one request counts against every window at once.

Priming is pool bookkeeping, not a client request. It must not create sticky or
thread affinity, response bindings, prompt-cache statistics, throughput results,
or routing events, and must not change account health or client request
counters. It bypasses the proxy handler, not the account's transport: the request
travels the upstream path that slot normally routes over, with the slot's own
credential, because any other path would not charge the identity being primed. It applies to any enabled slot that owns its upstream identity, is not awaiting
auth verification, is not cooling down for the chosen model, and whose refresh
succeeded. Pool membership is not a condition: a slot held out of the pool still
owns a window that must start counting down, or that window is still pinned when
the slot is put back into rotation. Where several slots hold credentials for one
upstream workspace only one of them may prime it, so one workspace is never
charged twice for the same window; that owner is chosen independently of the
routing duplicate guard, which considers only in-pool slots. The model named must be one the
slot is allowed to route. Attempts are recorded and floored to at most one per
account per hour, and the attempt is recorded before it is made so a failing
account cannot be retried on every sweep.

Quota refresh must not block normal `/v1` request handling. Run refresh jobs in background with bounded concurrency. The service refreshes Codex quotas once after a successful device-auth login, and in the background reads every account on a native Codex's cadence (the owner's choice, 2026-11-11): the next read is due its interval after the last read was sent, 60 seconds while every `codex` window has under 75% used, 30 from 75%, 15 from 90% and 5 from 99%, and no read is sent while the account's last one is pending (tui `chatwidget/rate_limits.rs` `rate_limit_refresh_interval`, `app/rate_limit_refresh.rs` `poll_deadline`). Codex also watches the selected model's own meter; the pool serves many models at once, so only the ordinary windows set the pace. An account the quota reserve (9.7) or its own protection (9.6) already holds out of routing is read every 60 seconds instead of every 15 or 5 until its reset, since nothing is sent to it on what those reads would show (the owner's choice). In-use and idle accounts are read alike: an account this pool is not using may be spent by another pool (9.9). The pool once read in-use accounts every four to six minutes at random and idle ones sparsely (every hour and a half at random from 2026-11-09, not at all between resets from 2026-10-27); two pools' readings of one account then drifted ten points apart (2026-11-10). A usage read made just before a request is sent to an account (9.9) counts as that account's read. Quota telemetry reads as fresh for 35 minutes after the later of the last usage read and the last response that reported the account's windows (9.9). The first round after a start is spread over two minutes, and only one account is asked at a time, with a random pause of three to twelve seconds after each read before the next account's. Polling every account together in one sweep, as the pool once did, ties the accounts to each other; it must not come back. An account whose credentials upstream refused for good is skipped until it logs in again (2.3, credential refresh). `remainingQuota` is a routing hint derived from the lowest present quota window.

API-key provider accounts are `api_metered`; they do not receive ChatGPT
subscription windows, Business seat semantics, or per-slot ChatGPT quota
protection. Runtime HTTP `429`/`Retry-After` behavior remains authoritative.

### 9.6 Per-slot quota protection

`quotaProtectionEnabled` defaults to false.
`quotaProtectionThreshold` (the five-hour window's) and
`quotaProtectionWeeklyThreshold` (the weekly window's) are integers 0–100. The
slot stops being selected once either window has at most its threshold left
(the owner's choice, 2026-11-02; protection once read one window with one
threshold). A slot saved before then has no weekly threshold and holds both
windows to its one threshold. The evidence rules are the global reserve's
(9.7). The authenticated management action is:

```http
POST /admin/api/accounts/{accountId}/quota-protection/set
Content-Type: application/json

{"enabled": true, "threshold": 20, "weeklyThreshold": 10}
```

A body without `weeklyThreshold` sets both windows to `threshold`; a value
outside 0–100 is `400` and changes nothing.

The policy belongs to the local credential slot. Duplicate slots can have
different settings but still share upstream capacity and remain subject to the
same-request duplicate suppression rule. Blocking does not delete existing
sticky bindings; the next request reselects normally. A slot with its own
protection on is judged by it alone; the global reserve (9.7) does not apply
to it.

### 9.7 Global quota reserve

ChatGPT and Codex are to share one allowance per account, so what the pool
spends is what the account's owner can no longer use in ChatGPT. The global
reserve keeps part of every account's allowance for its owner: the pool stops
selecting an account once its five-hour window has at most `fiveHour` percent
left, or its weekly window at most `weekly` percent. The two thresholds are
set apart (each an integer 0–100; 10 for the five-hour window and 3 for the
week by default, the week lowered from 10 by the owner on 2026-11-10, since
10% of a week held back far more than the owner's own use needs) and share one switch,
on by default (`CODEX_POOL_QUOTA_RESERVE`, the owner's choice, 2026-11-02).

- It applies to every Codex device-auth slot whose own protection (9.6) is
  off; a slot with its own protection on is judged by that alone.
- **Use to the end** (the owner's choice, 2026-11-11). The public page offers
  each Codex device-auth row a switch beside Leave pool, and as open as it:
  **Use to the end** (`POST /admin/api/public-dashboard/accounts/<ref>/use-all`)
  saves `useAllQuota` on the slot, and **Keep reserve** (`.../keep-reserve`)
  clears it. While it is set, neither the global reserve nor the slot's own
  protection holds the slot out, since both keep a part for that same user,
  who has given it up; the pool may then use the account until upstream
  itself refuses it as spent (the 1% quota floor and `usage_limit_reached`
  still apply, the floor only until Use credits, below). The decision is made in one place, the protection status
  (`source` `user`, state `waived`), which routing, the quota poll's cadence
  (9.5) and the dashboard all read. The public row carries `useAllQuota` and
  `reserveAction` (`use-all`, `keep-reserve`, or empty for an API-key account
  or a pending sign-in), and shows a short "No reserve" line under its pool
  state (its own line, the explanation in its tooltip); the Console's
  protection panel shows `Waived`. An API-key slot
  is refused with `409 reserve_unsupported`.
- **Use credits** (the owner's choice, 2026-12-08). Past its included
  allowance upstream bills an account's flexible credits, real money, which
  the quota floor (16.2) declines by default. On top of Use to the
  end, the public row offers a second switch, as open as it: **Use credits**
  (`POST .../use-credits`) saves `useCredits` on the slot, **Stop credits**
  (`.../stop-credits`) clears it, and **Keep reserve** clears it too, since
  spending credits goes past the reserve and the two would conflict. The row
  carries `useCredits` and `creditsAction` (`use-credits`, `stop-credits`, or
  empty): the switch is offered only while Use to the end is on and the latest
  usage reading reports credits (`credits.has_credits` or `unlimited`), and
  one already on stays offered so it can be turned off. Use credits without
  Use to the end is refused with `409 reserve_kept`, and a flag left saved
  with the reserve back on has no effect (`credits_chosen`). The page asks
  for confirmation and shows a short "Uses credits" line under the pool
  state. While it is on and credits are reported, the included windows, the
  floor and `limit_reached` no longer hold the account (`quota_blocks_routing`,
  the one test routing, the account status and the failover reason share):
  it is sent to as a native Codex is, and upstream decides. `allowed: false`,
  a workspace stop, credits no longer reported, and upstream refusing a
  request (`usage_limit_reached`, its cooldown) still stop it. Such an account
  is the last resort: placement takes it only when no account with included
  allowance left can serve (filtered before every tier, the red outline
  included), and a bound session on it moves to free allowance as soon as
  there is some (6.4). Its status is `credits`, a badge of its own, violet,
  "Using credits" (the owner's ask, 2026-12-08: spending money must not pass
  for an ordinary Limited account), with "Spending credits: ..." as its
  tooltip; the summary cards count it with Limited, so they still add up to
  the total. That
  upstream keeps `allowed: true` once the allowance is spent and credits are
  billed is the reading of a Pro account at 99% (2026-12-08), still to be
  confirmed past 100%.
- Both windows are read, each against its own threshold, as a slot's own
  protection reads them. Only a reported window counts, missing, stale or failed telemetry never blocks,
  and a window seen at or below its threshold stays evidence until its
  observed reset time, after which it fails open.
- A blocked account is out of selection like any protected slot: an existing
  sticky binding is not deleted, and the next request reselects. When every
  account is held back, the client gets the pool's usual no-account answer.
- The Console shows it as a card with its switch and both thresholds, and
  each account's protection panel shows `Global` while it applies.
- The public page shows the weekly threshold read-only while the reserve is
  on (`quotaReserve.enabled` and `quotaReserve.weekly` in the public payload,
  never the five-hour one), so users know an account's week ends for them at
  the reserve, not at 0% (the owner's request, 2026-11-09).

```http
POST /admin/api/settings
Content-Type: application/json

{"quotaReserve": true, "quotaReserveFiveHour": 10, "quotaReserveWeekly": 10}
```

### 9.8 Capacity watch

The pool records every answer in which upstream says it is short of capacity
(`server_is_overloaded`, `policy_capacity_unavailable`, `slow_down`, the codes
Codex reads as an overload), whether it came in an HTTP error body, a stream
or a WebSocket, retried or final: the time, the account, the model and the
code. A spent allowance, a server fault or any other failure is not recorded.
The watch keeps 7 days, at most 1000 answers, in the runtime state, and is
display only: routing, retries, cooldowns and failover never read it (the
owner's choice, 2026-11-02, to see when and where upstream runs short before
deciding anything about it).

The admin state carries it as `capacityWatch`: `lastDay` and `lastWeek`
counts, `accounts` (per account: label, hashed ref, `lastDay`, `lastWeek`,
`lastAt`, and a count per code, most answers first) and `recent` (the latest
50, newest first). The Console shows it as the `Upstream capacity` section.
Account ids leave the pool only as labels and hashed refs.

### 9.8.1 Upstream busy gate

When upstream answers that a model is busy (`server_is_overloaded` or
`policy_capacity_unavailable`, the two answers Codex reads as an overload and
retries alike, codex-api `sse/responses_error.rs`), the pool marks that model
busy and holds every request for it in the pool instead of sending it, on HTTP
and on the Responses WebSocket alike (`upstream_busy.rs`). The Pi channel is
not held.

- Waiting: the first wait is 6 s, or upstream's own retry advice when that is
  longer (read as Codex reads it, the verdict's `server_retry_delay`), plus up to
  2 s of random jitter. When it has passed, exactly one held request goes
  upstream as the probe; the others keep waiting. A probe refused as busy
  doubles the wait, up to 2 minutes (the owner's choice, 2026-11-23), but a
  wait is never shorter than upstream's advice, even past the cap. A refusal of
  a request that was already in flight when the spell began does not grow the
  wait. A probe that ends without a verdict (the client left, the connection
  failed, a refusal for another reason) goes back, and the next held request
  probes at once.
- Ending: the first answer that is not busy (content, or any other failure)
  ends the spell. The requests held during it then leave one at a time, 0.5 s
  apart, so the backlog never reaches upstream as a burst; later traffic is not
  paced.
- The client stays connected meanwhile: an HTTP stream gets its early headers
  and keepalive comments (stream.rs `EarlyStreamWriter`), a WebSocket the
  pool's pings, and its own messages are still read. The gate never answers a
  request itself. Codex's own limits still apply: its stream idle timeout (300 s
  by default, `stream_idle_timeout_ms`) is not reset by comments or pings, so
  after it Codex gives the attempt up and resends, and the resend waits at the
  gate again; after `stream_max_retries` (5 by default) Codex ends the turn.
  The pool never forges an event to keep a turn alive.
- Why: a native Codex retries an overload a few times and then stops the
  turn, so an agent left unattended sits idle until someone restarts it, and
  nobody can tell when upstream is free again. Holding here keeps the turn
  alive through a short spell, and upstream sees one probe per wait per model
  instead of every request retrying on its own or sweeping the other accounts.
- Visibility: the log has one line when a spell begins (`upstream busy:
  model=… code=… advised=… wait=…`), one per refused probe (`upstream still
  busy: …`) and one when it ends (`upstream ready again: model=… busy_for=…
  overloads=… probes=… most_waiting=…`). The admin state and the public
  dashboard carry `upstreamBusy`: `models` (each busy model: `since`, `code`,
  `advisedMs`, `waitSeconds`, `nextProbeInSeconds`, `probing`, `waiting`,
  `overloads`, `probes`) and `recent` (the last 20 finished spells, newest
  first: `since`, `ended`, `seconds`, `code`, `overloads`, `probes`,
  `mostWaiting`). Both pages show a banner while a model is busy; the
  Console's `Upstream capacity` section lists the finished spells. It names
  models and times only, never an account, and lives in memory: a restart
  forgets it.

### 9.9 Accounts shared with other clients

An account can serve more than one pool at once (one person on two projects) as well as its owner's own Codex. What those clients spend reaches this pool only through upstream's figures, so a reading taken before they spent it is wrong without anything here noticing. Routing on such a reading sent new sessions to an account another pool had drained, and only upstream's `usage_limit_reached` refusal moved them on. The pool keeps an account's figures current three ways (`upstream/src/pool/quota_observed.rs`):

- **Every response.** A Codex backend response carries the serving account's windows: the `x-codex-*` rate-limit headers on HTTP (Codex reads them on every response, codex-api `sse/responses.rs` `parse_all_rate_limits`) and the `codex.rate_limits` event on the Responses WebSocket (`endpoint/responses_websocket.rs` `parse_rate_limit_event`). The pool parses them with Codex's own vendored parser and merges them into the account's snapshot: a window is matched by its length (by its role only when a length is missing) and replaced, a per-model meter is matched by its id, credits are replaced when reported, and everything a response does not report (plan, reset credits, spend control, allowed and limit-reached flags, windows and meters it does not mention) keeps the usage endpoint's last reading. The figures and the freshness instant are updated in memory only; they reach the state file with the write the response's own outcome already makes (a success or failure record), so reading them adds no write per response. The Pi channel's answers are not read this way: they come from another route and say nothing about the Codex windows. This costs no request and adds none.
- **Before sending to a stale account.** When routing picks an account for a request (HTTP or WebSocket, a new placement or a bound session) and that account's figures are older than five minutes (or were never read), the pool reads its usage first (the usage call of 2.3.2, own calls) and selects again on what came back, so a drained account is passed over before any turn reaches it. The request waits for the read at most five seconds and then goes on with the figures it has; the read itself is never cut off, since it may be rotating the account's token. Five minutes, not the 35-minute freshness window: with two pools on one account, each saw the other's spending only after 35 minutes, and their readings of one account drifted ten points apart, enough to send turns into the reserve (the owner, 2026-11-09). An account this pool is serving is refreshed by every response and never gets five minutes old, so these reads fall on an account picked again after a pause. A request reads at most two accounts this way. An account read this way is not read this way again within five minutes, so an account whose usage endpoint fails is asked at most that often rather than on every request (a last read that failed does not exempt it), and a failed read never blocks the account (9.4). Only an account the background poll would read is read: a Codex sign-in, not a Pi-only slot, not an account whose credential upstream refused for good, and not while upstream is closed. The read counts as the account's background poll.
- **Every account, on Codex's cadence.** The background poll reads every account, in use or not, as often as a native Codex reads its own (9.5), so routing and the dashboard see what other clients spent within about a minute even on accounts this pool is not using.

Freshness, the dashboard and quota protection read one instant: the later of the last usage read and the last response that reported the account's windows (`quota_observed_at`).

### 9.1 Duplicate upstream identity guard

Device-auth slots are local management records, not proof of separate upstream capacity. If multiple enabled, in-pool slots resolve to the same upstream ChatGPT/Codex account identity, routing must treat only one local slot as the representative for that identity at a time. Duplicate slots must be shown as duplicate/standby in the dashboard and must not be selected as same-request failover capacity after the representative slot fails. This protects the pool from reusing the same upstream account through multiple local device-auth sessions from the same host/IP, which can amplify shared quota, refresh-token revocation, and team-workspace policy failures.

The upstream identity is the workspace member: the upstream account id together with the member's email. For a Business or Team seat the account id is the workspace's and every member shares it, but each member holds their own allowance. Keyed on the account id alone, routing let one member of a workspace serve at a time, excluded every member after one member's failure, and gave them all one placement draw, so a pool of five Business seats in two workspaces routed as two accounts. Two slots from one login share an email and remain one identity; a slot whose email is unknown keeps the account-id identity, because nothing proves it is a different member.

The representative is chosen from currently usable local credential copies, not permanently fixed to the highest-priority slot. ChatGPT/Codex device-auth copies for the same visible upstream identity can carry different quota snapshots or session-scoped rate limits. If the current representative has zero quota, an active cooldown, or a persisted auth/quota metadata error, a healthy duplicate credential slot may become the single representative for a later request. This avoids unnecessary fallback to Pro when a non-Pro identity still has a usable local credential copy.

Quota hints for duplicate slots participate only in representative selection for later requests. They must not allow another same-identity slot to be used as an immediate retry target within the same request after a 429, upstream 5xx, or auth failure from the representative.

A duplicate slot with a persisted auth/quota metadata error must not provide quota evidence for another same-identity representative. Manual or stale quota hints from that errored slot are not reliable capacity; otherwise a zero-quota representative can remain selectable and repeatedly return 429/503 instead of falling through to Pro or another upstream identity.

---

## 10. Usage Statistics

Prompt-cache aggregates must distinguish `main` and `subagent` traffic at
account + model + agent-kind granularity. Store request count,
usage-observed-request count, input tokens, cached tokens, cache-hit-request
count, cache-eligible-request count, cold starts, cache-write tokens,
cache-write input tokens, and cache-write-observed-request count for both
kinds, plus parent-affinity hits, parent-affinity fallbacks, lineage failovers,
and all routing failovers.

Metric definitions:

```text
token read hit rate = cached tokens / input tokens
request hit rate = cache-hit requests / usage-observed requests
cache write rate = cache-write tokens / input tokens for write-observed requests
cold eligible rate = cold requests / cache-eligible requests
cache eligible = input tokens >= 1024
```

An absent upstream cache-write field is unavailable data, not a confirmed zero.
The parser must accept nested and top-level compatible cache-read and
cache-write field names and preserve an explicitly observed streaming write
value if a later usage summary omits it.

Dashboard lifetime and reset-window views must expose these values. For
request-level diagnosis, persist a rolling list of successful routing/cache
events bounded to 500 entries and 24 hours. Raw request, response, thread,
lineage, sticky, and prompt-cache identifiers must be domain-separated hashes
before persistence. Prompt/input content, tool arguments, credentials, email,
and upstream account identities must never be stored in this event list. The
authenticated management projection must omit local/upstream account IDs, use
masked display labels plus opaque hashes, return newest first, and expose at
most the newest 50 events. The unauthenticated public dashboard must not return
this request-level event list because traffic timing, account selection, and
failover correlation are management diagnostics. This bounded event list is
operational correlation data, not a durable token ledger.

Throughput observability is a separate product contract. The provider must
count one client request regardless of how many upstream accounts that request
attempts during failover. It keeps bounded one-minute aggregates in process
memory for 48 hours, capped at 100,000 account buckets, and projects 10-minute
chart points. New throughput history must not be written to `runtime.json`; an
upgrade may import the previous persisted short window once, then must clear the
legacy JSON field. The buckets must not contain prompts, response content, raw
request/response/thread/route identifiers, API keys, credential metadata, model
IDs, or agent-kind attribution. Account disable or temporary pool removal may
clear active routes but must not erase the in-process rolling view. Account
deletion or a verified upstream identity change must remove that account's
attributed buckets.

The pool-wide current projection exposes request/success/failure/cancellation
counts, request rate, input/cached/output token rate, aggregate output-token
throughput, KV cache hit rate, and end-to-end latency. The 48-hour series is
deliberately narrower: each point exposes only its timestamp/window duration,
output tokens/second, and KV cache hit rate. Historical token-flow, request-rate,
and latency fields must not be shipped to the browser because the correlation
chart is intentionally limited to output throughput versus cache reuse. Output
token counts come from compatible upstream usage fields; output tokens/second
is calculated over the chart bucket's wall-clock duration and is unavailable
when no output usage was observed. KV cache hit rate is cached input divided by
input on the same bucket, clamped to 0–100%; it supports correlation analysis
but does not claim that cache reuse causes a throughput change. Approximate
p50/p95 current and per-account latency values come from bounded fixed
histograms rather than request logs. TTFB and TTFT are not collected or
projected by throughput telemetry. The active-request count is in-memory only.
The unauthenticated public dashboard receives this pool-wide aggregate so
routine traffic can be monitored without login. It must not receive raw
throughput buckets or per-account throughput. Per-account management rows use a
compact five-minute window.

Dashboard metric presentation is a product contract. The top cache window
shows Pool-observed counters and actionable calculated read/request/cold rates
as separate labeled groups. It does not display cache-write telemetry because
automatic prompt caching can work when the compatible upstream write field is
zero or unavailable. Per-account cache cells are source-neutral and use one
green treatment for their cache-read token values and ratio. The backend must
continue preserving an absent upstream cache-write field as unavailable rather
than a confirmed zero. Exact token counters advance only after compatible
upstream usage is observed, normally when a response completes; the dashboard
must not invent an in-progress token estimate that can disagree with or
double-count the terminal usage. Automatic dashboard refresh remains on a
low-frequency 30-second cadence, and scheduled refreshes must wait for the prior
refresh to finish rather than overlap. Loading/reloading the page and the
management Refresh action must issue a new no-store dashboard query so the
latest recorded usage appears immediately without increasing background
polling. Dashboard reads use current provider state and must not trigger an
upstream quota or inference request.

### 10.1 Usage stats object

```json
{
  "requestCount": 10,
  "successCount": 9,
  "failureCount": 1,
  "clientCanceledCount": 0,
  "upstreamResponseFailedCount": 0,
  "streamIncompleteCount": 0,
  "totalLatencyMs": 12345,
  "textRequestCount": 8,
  "imageRequestCount": 2,
  "imageGenerationRequestCount": 1,
  "imageEditRequestCount": 1,
  "imageGenerationCapabilityFailureCount": 0,
  "inputTokens": 100000,
  "outputTokens": 20000,
  "totalTokens": 120000,
  "cachedTokens": 70000,
  "reasoningTokens": 5000,
  "estimatedCostUsd": 1.23
}
```

### 10.2 Stats windows

Expose all-time, daily, weekly, and monthly windows:

```json
{
  "since": 1781900000000,
  "updatedAt": 1781930500000,
  "totals": {},
  "accounts": [
    {
      "accountId": "acct-org-a",
      "email": "us***er@example.com",
      "usage": {},
      "updatedAt": 1781930500000
    }
  ],
  "models": [
    {
      "modelId": "gpt-5.5",
      "usage": {},
      "updatedAt": 1781930500000
    }
  ],
  "apiKeys": [
    {
      "apiKeyId": "default",
      "label": "Default",
      "usage": {},
      "updatedAt": 1781930500000
    }
  ]
}
```

### 10.3 Full stats response

```http
GET /admin/api/stats
```

Response:

```json
{
  "ok": true,
  "stats": {
    "since": 1781900000000,
    "updatedAt": 1781930500000,
    "totals": {},
    "accounts": [],
    "models": [],
    "apiKeys": [],
    "daily": {},
    "weekly": {},
    "monthly": {},
    "events": []
  }
}
```

### 10.4 Usage event object

```json
{
  "timestamp": 1781930500000,
  "requestId": "req_xxx",
  "accountId": "acct-org-a",
  "email": "us***er@example.com",
  "apiKeyId": "default",
  "apiKeyLabel": "Default",
  "modelId": "gpt-5.5",
  "gatewayMode": "direct",
  "requestKind": "text",
  "success": true,
  "httpStatus": 200,
  "errorCategory": "",
  "errorMessage": "",
  "latencyMs": 1200,
  "inputTokens": 1000,
  "outputTokens": 200,
  "totalTokens": 1200,
  "cachedTokens": 800,
  "reasoningTokens": 50,
  "estimatedCostUsd": 0.01,
  "inputUsdPerMillion": 1.25,
  "outputUsdPerMillion": 10,
  "cachedInputUsdPerMillion": 0.125
}
```

### 10.5 Usage event pagination

```http
GET /admin/api/usage-events?page=1&pageSize=50
```

Response:

```json
{
  "ok": true,
  "events": [],
  "total": 123,
  "page": 1,
  "pageSize": 50,
  "totalPages": 3
}
```

---

## 11. Runtime State Endpoint

```http
GET /admin/api/state
```

Response:

```json
{
  "ok": true,
  "state": {
    "collection": {
      "enabled": true,
      "port": 8317,
      "apiKey": "redacted",
      "apiKeys": [],
      "accessScope": "lan",
      "clientBaseUrlHost": "localhost",
      "imageGenerationMode": "enabled",
      "gatewayMode": "direct",
      "upstreamProxyUrl": null,
      "routingStrategy": "sticky_balanced",
      "fiveHourFirst": true,
      "customRoutingRules": [],
      "accountModelRules": [],
      "modelAliases": [],
      "modelPricings": [],
      "excludedModels": [],
      "sessionAffinity": true,
      "sessionAffinityTtlMs": 86400000,
      "maxRetryCredentials": 3,
      "maxRetryIntervalMs": 3000,
      "timeouts": {},
      "activeTimeoutPresetId": "long_wait",
      "timeoutPresets": [],
      "disableCooling": false,
      "restrictFreeAccounts": true,
      "debugLogs": false,
      "boundOauthAccountId": null,
      "accountIds": ["acct-org-a"],
      "createdAt": 1781930000000,
      "updatedAt": 1781930000000
    },
    "running": true,
    "defaultProfile": null,
    "apiPortUrl": "http://127.0.0.1:8317/v1",
    "baseUrl": "http://localhost:8317/v1",
    "lanBaseUrl": "http://<lan-host>:<api-port>/v1",
    "modelIds": ["gpt-5.5", "gpt-5.5(high)"],
    "modelPricingPresets": [],
    "lastError": null,
    "memberCount": 2,
    "stats": {},
    "accountHealth": []
  }
}
```

All secrets must be redacted in state responses.

### 11.1 Runtime Settings

```http
POST /admin/api/settings
Content-Type: application/json
```

Request:

```json
{
  "fiveHourFirst": true,
  "lineageAffinity": true,
  "quotaPrime": false,
  "upstreamEnabled": false,
  "quotaReserve": true,
  "quotaReserveFiveHour": 10,
  "quotaReserveWeekly": 10
}
```

At least one field is required; an omitted field leaves that setting unchanged, so each Console switch posts only its own field. `fiveHourFirst` backs the `5h limit first` switch, `lineageAffinity` backs the `Keep subagents together` switch (default on), `quotaPrime` backs the `Prime idle accounts` switch (default off), `upstreamEnabled` backs the large `Upstream` switch (section 2.3.5; default off, takes effect at once, logged), and `quotaReserve`, `quotaReserveFiveHour` and `quotaReserveWeekly` back the global quota reserve card (section 9.7; on, 10 and 10 by default; a threshold outside 0–100 is `400` and changes nothing). All are persisted in `/data/config.json` and returned in the admin state.

---

## 12. Public `/v1` Request Handling

### 12.1 `/v1/responses`

Accept OpenAI Responses-style JSON.

Required behavior:

1. Authenticate client API key.
2. Parse model and thinking suffix.
3. Resolve alias.
4. Normalize Codex thread/parent identity and derive an independent sticky route and upstream cache key.
5. Pick account using sticky failover, preferring the shared lineage account for main and child threads.
6. Refresh access token if expired.
7. Send the upstream request with only allowlisted Codex compatibility headers.
8. Stream SSE if request asks for stream without rewriting tool-call arguments.
9. Track usage, main/subagent cache metrics, thread/response bindings, and emit a usage event.
10. On quota exhaustion, mark account/model cooldown and retry the next available account.

### 12.2 `/v1/chat/completions`

Accept OpenAI Chat Completions-style JSON.

If upstream requires Responses format, translate request.

If using provider gateway with `wireApi=chat_completions`, forward as Chat Completions.

### 12.3 Streaming

For streaming responses:

- Preserve `text/event-stream` semantics.
- Flush complete SSE blocks immediately after the response becomes
  client-visible.
- Before the first client-visible byte, Pool may buffer only a bounded
  lifecycle-only preamble consisting of `response.created`,
  `response.in_progress`, `response.queued`, `response.metadata` (sent by
  upstream before any output; it describes the response and is forwarded when
  the window commits), the empty shell announcements
  `response.output_item.added`, `response.content_part.added` and
  `response.reasoning_summary_part.added`, a bare `error` event, named
  `keepalive`/`ping` events, and SSE comment/reconnection metadata. The buffer is limited to 64 KiB plus the size
  of the inbound request body, and to 64 complete lifecycle SSE blocks. The byte
  bound scales with the request because upstream's first lifecycle event echoes
  the request back (instructions, tool definitions, input); a fixed bound closes
  the retry window on that single block for any large context. The echo is not
  verbatim, since upstream expands tool schemas and injects instructions, so the
  margin is a multiple of the request rather than a one-to-one allowance, capped
  at the maximum request size. The client's payload is already held in memory for
  the attempt, so the scaled bound stays the same order and adds no new memory
  class. Keepalive comments, named `keepalive`/`ping` events,
  and reconnection metadata count toward the byte limit but never toward the
  block limit, because they carry no upstream state and must not spend the
  budget that keeps the retry window open; upstream holds a stream waiting for
  capacity open with them, and an unlisted keepalive committed a real stream
  three blocks in. Reaching either limit, receiving an unknown event/data block, or
  receiving any output, reasoning, tool, hosted-tool, or other semantic event
  commits the buffered prefix immediately. The block limit must stay well above
  the number of lifecycle events upstream sends while a request waits for
  capacity; when it does not, the window closes on its own bound before the
  terminal failure arrives and the retry contract below becomes unreachable.
- The shell announcements are buffered rather than committed because they
  announce an output item, a content part or a reasoning summary part without
  carrying any of its text, arguments or reasoning. The bar this path enforces is
  that nothing client-visible has been written, not that no semantic event has
  arrived, and a shell clears that bar. Upstream regularly begins a stream and
  only then falls over, so committing on a shell closes the window one block
  before the failure behind it can be retried; in production that accounted for
  three quarters of every client-visible terminal failure. The first event
  carrying content still commits, because a retry after it would have to
  duplicate what the caller has already seen.
- A bare `error` event is buffered rather than committed because the Codex
  backend emits it immediately before the `response.failed` that classifies the
  refusal. Committing on the `error` event would close the retry window one
  block before the failure could be recognised and make the retry paths below
  unreachable. The `error` event is never dropped on its own: if the stream
  ends, or any event other than a retryable terminal failure follows, the
  buffered prefix including the `error` event is forwarded verbatim. The event
  is also a terminal-failure signal in its own right: if no later successful
  terminal event supersedes it, the request must not be recorded as successful.
  A standalone capacity-class `error` may use the same bounded pre-commit retry
  path after EOF proves that no later classifying event follows.
- Parse complete SSE event blocks and retain terminal
  `error`, `response.completed`, `response.failed`, and `response.incomplete`
  state.
- HTTP `200` plus a terminal `error`, `response.failed`, or
  `response.incomplete` is a failed client request. Preserve reported usage, but
  do not record success, clear consecutive failures, refresh sticky/thread
  affinity, or create a response binding. The one exception is a
  `response.incomplete` whose `incomplete_details.reason` is `interrupted`:
  upstream ends a turn that way when Codex steers or preempts it, and Codex
  reads it as the turn's normal completion (codex-api `sse/responses.rs`), so
  the pool records it as `response.completed`. The service log names the
  reason of every other incomplete response. A Responses WebSocket ended by
  `websocket_connection_limit_reached` (upstream closes each socket after 60
  minutes; Codex reconnects and resends the request) records no outcome at
  all: no success, failure, cancellation or routing event, only its log line,
  so the hourly reconnect does not lower the dashboard's success rate.
- Capacity/retryable terminal failures may set cooldown; authentication
  failures may quarantine the credential. Context length, invalid prompt, and
  policy failures do not penalize account health. Unknown codes remain a
  sanitized generic failure instead of being guessed as quota/auth.
- The classes follow Codex's own parsers (2.3.2). Codex's quota codes
  (`credit_balance_exhausted`, `api_key_spend_limit_exceeded` (from 0.172),
  `organization_spend_limit_exceeded`, `project_spend_limit_exceeded`,
  `organization_usage_limit_exceeded`) are `capacity` like
  `insufficient_quota`; `bio_policy`,
  `misalignment_policy_violation` and `invalid_request_error` are `request`;
  `websocket_connection_limit_reached`, `previous_response_not_found` and
  `flex_unavailable` are `passthrough`. The codes Codex 0.169 ends a turn on
  without retrying are `request`: `budget_reached` (the session's budget),
  `inference_hook_denied` (the workspace's own inference hook refused it),
  `invalid_access_program`, `unsupported_access_program` and
  `access_program_not_enabled` (the request names an access program the model
  or the account does not have). None is the account's health, and none goes to
  another account, which would step around the workspace's hook or the access
  program's grant. `invalid_workspace_selected` and
  `codex_workspace_access_denied` (Codex's WorkspaceAccessDenied: the account
  cannot use Codex in its workspace, for instance a member removed from it) are
  `authentication`. A wrapped WebSocket error whose code is
  not recognized is classified by its `status` as the same HTTP answer would be
  (`429` capacity, `401` authentication, `5xx` transient, other `4xx` request).
- Two classes of terminal failure are retryable: `capacity`
  (`rate_limit_exceeded`, `insufficient_quota`, `usage_not_included`,
  `usage_limit_reached`, `server_is_overloaded`, `policy_capacity_unavailable`, `slow_down`) and `transient` (`server_error`,
  `internal_server_error`). Both describe a server-side condition another
  attempt or another identity can serve, and both take the same pre-commit
  retry path and the same bounded retry budget. Recognizing the two transient
  codes is not the guessing that `unknown` exists to prevent: they are
  documented and unambiguous, and while they were unclassified the pool handed
  the caller a hard failure even though the identical fault reported as an HTTP
  `5xx` earned a cooldown and a fallback — one condition with two opposite
  outcomes, decided only by where upstream reported it. An unrecognized code is
  still not retried and still does not touch account health.
- An error's code is its `code`, or its `type` when it has no code. The Codex
  backend reports a spent allowance by type alone — on a Responses WebSocket as
  `{"type":"error","status":429,"error":{"type":"usage_limit_reached",...}}`,
  the shape Codex itself parses — and read by code only it was `unknown`,
  handed to Codex as final while the lineage stayed on the spent account. A
  spent allowance (`usage_limit_reached`, `usage_not_included`,
  `insufficient_quota`) cools the account for one quota refresh interval, so new
  sessions do not land on it before the refresh records the spent window.
- Every upstream terminal failure is logged with the account, model, terminal
  event, sanitized class and code, the request's operational id, whether the
  attempt was retried or final, and upstream's own message bounded and stripped
  of control characters. The message is the only place the upstream request id
  that support asks for appears, and the caller is shown that message and
  nothing else, so without this line an operator holding a request id cannot
  tell which identity produced it, nor one account faulting from a whole pool
  faulting. Retried attempts log too: a request that failed after ten attempts
  on one account is a different diagnosis from one that failed once. The message
  stays in the service log — it must never enter runtime state, a routing event,
  or any admin or client response, which keeps the sanitized-code contract for
  every surface intact.
- A request that ends without an answer is logged once as `request interrupted`
  with the account, model, elapsed time and a reason: the client closed while
  the pool waited for upstream or between same-account retries, the upstream
  socket closed, a pre-content failure was handed to Codex's reconnect, or an
  HTTP stream stopped before a terminal event. Before this line such a request
  only raised the dashboard's cancelled count, and a turn that broke off left
  nothing to trace. The line carries no request content.
- Beside the pool's own class, each such line carries Codex's verdict on the
  same failure, `codex=<kind>/<api> retry=yes|no` (and `codex_skips` when Codex
  itself does not act on that message, leaving the stream's end to decide). An
  upstream HTTP refusal the request path handles (401/403, 429, 5xx) gets a line
  of its own, `upstream http failure: account=… model=… status=… pool=<the
  pool's reason> code=…` with the same verdict. The verdict comes from
  Codex's own vendored code, called in process (2.3), which reads the failure: the event exactly as upstream sent it, on SSE or the
  Responses WebSocket, or the HTTP status, headers and body. It is shadow
  information only: no retry, failover or cooldown depends on it, and a
  failure Codex cannot read only leaves the field out. Its purpose is to show, on real
  traffic, where the pool's table and Codex's own reading disagree before the
  pool relies on Codex's. The event text is held only in memory for that call
  and is never logged, persisted or returned.
- A retryable terminal failure that describes a server needing a moment
  (`server_is_overloaded`, `policy_capacity_unavailable`, `slow_down`,
  `server_error`, `internal_server_error`) takes the longer upstream-`5xx` cooldown; a drained
  allowance takes the shorter default. A retry round may clear the former,
  because that is the condition it is waiting out, but never a `rate_limited`
  cooldown, which records evidence that an allowance is spent.
- A capacity-class `response.failed` received entirely inside the bounded
  lifecycle-only preamble may be discarded and retried only when another
  eligible account with a different upstream identity and another configured
  proxy attempt are available. The failed attempt updates upstream
  failure/cooldown counters but does not create a client failure, sticky/thread
  binding, response binding, or request-level throughput result. The eventual
  successful response is classified as `stream_capacity_failover`, or
  `stream_transient_failover` when the discarded failure was a server fault.
- An answer that upstream itself is busy (`server_is_overloaded`,
  `policy_capacity_unavailable`), before content, sends the request back to
  the busy gate (9.8.1) and nothing below applies to it: no other account is
  tried, no cooldown is set, no attempt is spent, and the same account serves
  the request once the gate lets it out. Those two codes are the model's state,
  not the account's, so another account only sent upstream one more request it
  had just refused (the owner's choice, 2026-11-23).
- Any other upstream overload (`slow_down`) or server fault
  (`server_error`, `internal_server_error`) is the server's condition, not the
  account's allowance, so it is first retried on the same account, as a native
  Codex with its one account does (a server fault falls to Codex's default
  `ApiError::Retryable`, `codex-api/src/sse/responses_error.rs`): up to three
  times per request, after 6 s to 8 s each, with no cooldown, so the main
  agent and its subagents stay on one account and keep its KV cache. The wait
  is never under 6 s because that is the retry delay the Codex backend advises
  with its overloads (Codex reads them as `ServerOverloaded` with a 5999 ms or
  6999 ms retry, as the pool's verdict log shows); the earlier 1 s, 2 s and 4 s
  retried sooner than upstream asked. Each wait adds a fresh random share of up
  to 2 s, so requests overloaded together do not all return at the same
  instant; Codex jitters its own retries the same way
  (`codex-client/src/retry.rs` `backoff`). Moving on
  the first `server_error` once carried a session off the expiring-credit
  accounts it had been placed on. Only a fault that outlasts that schedule, or
  any account-allowance failure (`rate_limit_exceeded`, `usage_not_included`,
  `usage_limit_reached`, `insufficient_quota`), proceeds to the sweep below, and a success there moves the whole
  lineage. On a Responses WebSocket the same schedule runs inside the pool,
  because a native Codex does not retry an overload that carries no retry
  advice: it shows "Selected model is at capacity" and stops the turn.
- The order of recovery after that is itself the contract, and it is: sweep
  every other available identity first with no wait at all; only once every one of them has refused, wait
  out a single backoff round, restore all of them, and sweep the whole set again
  from the top; each round waits longer than the last, up to the cap. The
  sequence ends when both the identities and the schedule are spent, and only
  then does the caller see the refusal. It must not be reorganized into a
  wait-per-account loop: that spends the schedule once per identity instead of
  once per sweep, and it makes a pool with a healthy backup sit through a delay
  for a refusal it could have routed around immediately.
- If no distinct fallback is available, the pool waits and sweeps again rather
  than surfacing the refusal. Each round restores every identity that refused
  for capacity, clears the capacity cooldowns those refusals recorded for this
  model, and waits a backoff that doubles from a first delay to a cap across a
  bounded retry budget; the default schedule runs eight rounds from one second
  to a twenty second cap, roughly ninety seconds in total. All three are
  operator-tunable, because waiting trades caller latency against an interrupted
  task and only the operator knows which their clients tolerate. An invalid
  setting is a startup error, never a silent fallback, and a cap below the first
  delay is raised to it so the schedule cannot shrink instead of escalate. Restoring only the last account tried, or
  honouring cooldowns recorded moments earlier, would pin the remaining budget
  on whichever account happened not to be cooled and starve identities that may
  already have recovered. Cooldowns recorded for any other reason still stand.
  A capacity refusal is transient on the order of seconds, so a budget measured
  in milliseconds gives up before the condition can clear. Upstream capacity is a transient model-level condition
  rather than proof that the account is unhealthy, and nothing client-visible
  has been written yet. These in-place retries must not set a cooldown on the
  account being retried, or it would become unselectable for its own retry, and
  they must not consume the per-account attempt budget: a round returns the
  attempts it spent, or a pool would exhaust its attempts while still waiting for
  the blip to clear, and a single-account pool could never retry at all. Each failed upstream attempt still counts as an upstream
  failure. A pool that still has a distinct eligible identity fails over instead
  and must not pay this backoff. The same budget, schedule, and restore rules
  cover an HTTP `429` with no distinct fallback (section 6.4): the two paths share
  one bounded budget per client request, so a request cannot spend the schedule
  twice by meeting a refusal in both forms.
- Once that retry budget is spent, preserve and forward the original buffered
  upstream failure instead of replacing it with a synthetic pool error. The
  final terminal failure owns the client failure record and the account
  cooldown.
- The routing event records whether the pre-commit window was still open when
  the stream ended (`precommitCommitted`) and, when it had closed, the SSE event
  type that closed it or `bounds` for the size/block limits
  (`precommitCloseReason`), together with how many lifecycle blocks and bytes
  the window held when it closed (`precommitBlocks`, `precommitBytes`). A
  committed stream can never be retried, so without these fields a terminal
  capacity failure that was never eligible for retry is indistinguishable in
  diagnostics from one that had no eligible fallback, a `bounds` closure is
  indistinguishable from a bound set too low, and the block bound is
  indistinguishable from the byte bound. All are bounded operational metadata: an
  event type, `bounds`, or a count, never upstream payload text.
- The window must not keep the client silent. It withholds the response, and
  a reasoning model is silent from its first lifecycle events until its first
  reasoning item ends, which can be minutes. Two earlier designs failed:
  unbounded, the client got no byte at all, headers included (27s against 1s
  straight to upstream in one measurement), remote clients were cut while
  waiting for headers, Codex reported `error sending request` and resent the
  whole turn; bounded by committing after 5s, capacity refusals that upstream
  sends after queueing for longer reached the client, because a committed
  stream can never be retried, and every capacity failure became final.
- For a streaming Responses request the two jobs are therefore separate. When
  nothing has been written after `CODEX_POOL_PRECOMMIT_MAX_HOLD_MS` (default
  1000), the pool sends `200` SSE headers and an SSE comment (`: keepalive`),
  which Codex ignores, while the pre-commit window stays open: a late capacity
  refusal is still retried on another identity, and capacity backoff waits are
  covered too. Because a status can no longer be sent, an error response
  written after that point (a pool error or an upstream non-2xx) is emitted as
  an SSE `response.failed` event with the same `code` and `message`.
- A streaming SSE response must never go 1.5s without a byte, for its whole
  life and not only before the first output. This is not a Codex client
  requirement: Codex CLI 0.130.0, 0.141.0 and 0.162.1 were measured waiting
  120s without headers and 60s of mid-stream silence on a direct connection
  without failing, so a reported ~5s Codex idle cut-off did not reproduce. It
  keeps the connection active against idle timeouts on the path between remote
  clients and the pool (router NAT, ISP, corporate proxies, VPNs), which remote
  `error sending request` reports point to. A reasoning model goes silent
  mid-stream for as long as it thinks, so the pool writes `: keepalive`
  whenever the stream has been silent for 1.5s. A comment is written only into
  a successful SSE response and only between whole writes; every streaming
  write is one complete SSE block, so a comment never lands inside an event.
- Writers other than this one (chat-completion streams) cannot send headers
  early without committing, so they keep a timed commit after 5s with close
  reason `hold_timeout`. The routing event records the hold in
  `precommitHoldMs`.
- Once any SSE bytes are committed downstream, never retry another account or
  splice a second response stream. In particular, never retry after any output,
  reasoning, tool, hosted-tool, unknown semantic event, or a preamble forced to
  commit by its bounds; doing so could duplicate work or side effects and
  corrupt response IDs and SSE ordering.
- Detect stream idle timeout.
- On stream error, emit SSE `error` event where possible.
- Track incomplete streams separately.

### 12.4 Error response shape

Use OpenAI-style error envelope:

```json
{
  "error": {
    "message": "model gpt-x is not available",
    "type": "invalid_request_error",
    "code": "model_not_available"
  }
}
```

Common error codes:

```text
invalid_api_key
model_not_available
not_found
bad_gateway
upstream_timeout
usage_limit_reached
all_accounts_cooling_down
account_auth_failed
streaming_not_supported
invalid_request
```

---

## 13. Request Diagnostics and Events

Expose admin SSE stream:

```http
GET /admin/api/events
```

### 13.1 Startup event

```json
{
  "type": "startup",
  "stage": "runtime_started"
}
```

### 13.2 Request started event

```json
{
  "type": "request_started",
  "requestId": "req_xxx",
  "method": "POST",
  "path": "/v1/responses",
  "requestKind": "text",
  "model": "gpt-5.5",
  "apiKeyId": "default",
  "apiKeyLabel": "Default",
  "transport": "sse",
  "startedAtMs": 1781930500000
}
```

### 13.3 Request completed event

```json
{
  "type": "request_completed",
  "requestId": "req_xxx",
  "method": "POST",
  "path": "/v1/responses",
  "requestKind": "text",
  "model": "gpt-5.5",
  "apiKeyId": "default",
  "apiKeyLabel": "Default",
  "transport": "sse",
  "status": 200,
  "latencyMs": 1200,
  "completedAtMs": 1781930501200,
  "aborted": false,
  "errorMessage": ""
}
```

### 13.4 Usage event

```json
{
  "type": "usage",
  "requestId": "req_xxx",
  "provider": "codex",
  "model": "gpt-5.5",
  "alias": "deep",
  "accountId": "acct-org-a",
  "accountEmail": "us***er@example.com",
  "authId": "acct-org-a",
  "apiKeyId": "default",
  "apiKeyLabel": "Default",
  "requestKind": "text",
  "success": true,
  "status": 200,
  "errorCategory": "",
  "errorMessage": "",
  "latencyMs": 1200,
  "usage": {
    "inputTokens": 1000,
    "outputTokens": 200,
    "reasoningTokens": 50,
    "cachedTokens": 800,
    "totalTokens": 1200
  },
  "requestedAtMs": 1781930501200
}
```

---

## 14. Provider Gateway Support

Support API-key-based upstream providers in addition to Codex OAuth accounts.

Provider gateway object:

```json
{
  "baseUrl": "https://provider.example.com/v1",
  "apiKey": "redacted",
  "upstreamModel": "provider-model",
  "upstreamModels": ["provider-model", "provider-model-large"],
  "wireApi": "responses",
  "supportsVision": true,
  "modelCapabilities": {
    "provider-model": {
      "supportsVision": true
    }
  },
  "visionRoutingModel": "provider-model-vision"
}
```

Supported `wireApi` values:

```text
responses
chat_completions
```

Aliases accepted for `chat_completions`:

```text
chat_completions
chat-completions
openai_chat
openai-chat
chat
```

Everything else defaults to `responses`.

---

## 15. Manifest Compatibility

Internally support a Cockpit-like manifest shape for config export/import.

```json
{
  "apiKeys": [
    {
      "id": "default",
      "label": "Default",
      "key": "redacted",
      "providerGateway": null,
      "modelPrefix": null,
      "allowedModels": ["gpt-5.5"],
      "excludedModels": [],
      "enabled": true
    }
  ],
  "accounts": [
    {
      "id": "acct-org-a",
      "email": "us***er@example.com",
      "authId": "acct-org-a",
      "upstreamApiKey": null,
      "planRank": 100,
      "remainingQuota": 80,
      "subscriptionExpiryMs": null
    }
  ],
  "modelIds": ["gpt-5.5", "gpt-5.5(high)"],
  "modelAliases": [
    {
      "sourceModel": "gpt-5.5",
      "alias": "deep",
      "fork": false
    }
  ],
  "excludedModels": [],
  "routingStrategy": "sticky_balanced",
  "customRoutingRules": [
    {
      "accountId": "acct-org-a",
      "priority": 100,
      "weight": 1
    }
  ],
  "debugLogs": false
}
```

---

## 16. Dashboard And Admin UI Requirements

Build a minimal web UI on the unified provider/control port.

### 16.1 Pages

Single-page dashboard is enough. `/` and `/admin` on the unified port serve the
same page. Public mode is visible without admin login and may show pool status,
join/leave pool controls, owner notes, and strict repair for invalid in-pool
credentials. While such a credential needs repair, **Repair** (or
**Continue repair** for an active public job) replaces **Leave pool**.
Management mode is unlocked with the admin password and is reserved for
account creation, deletion, unrestricted owner-started device-auth repair, and
sticky-session inspection.

The footer version must be injected from git-derived build metadata. Keep the HTML source as a placeholder and build local images through `scripts/build-local-image.sh` or an equivalent command that passes `CODEX_POOL_VERSION` and `CODEX_POOL_COMMIT`. Do not manually edit the footer string for releases; that has already caused deployed fixes to be indistinguishable from stale builds.

Sections:

1. Service status
2. Account pool
3. Account health/cooldowns and quota hints
4. Pool-wide cache reset window
5. Rolling throughput and latency windows in management mode
6. Recent routing/cache diagnostics in management mode
7. Sticky sessions in management mode

### 16.2 Account table columns

```text
Account
Status
Quota
Routing / Pool
Main cache
Subagent cache
Affinity/Fallback
Throughput (5m, management mode)
Last activity (management mode)
Actions
```

Main and subagent cache cells must show one Read row for cached/input tokens
with a calculated ratio. The column headers must not show OPENAI/CALC badges,
and the available token value and ratio use the same green treatment.
Cache-write telemetry must not appear in the account table, top cache summary,
or recent-routing table. Request and cold counts belong in the diagnostic
tooltip rather than the visible cell. Affinity/Fallback is the compact
Pool-observed `hit/fallback` count. Per-account routing-failover totals remain
available in backend state but must not appear as a separate account-table
column.

The quota cell must keep every upstream-reported subscription quota window
visible as its own labeled progress bar in the primary view. Distinct
subscription, Pro, and additional limit windows must not be merged or
treated as duplicate renderings. The one exception is a per-model meter that
names a retired model (`gpt-5.4`, `gpt-5.4-mini`, `gpt-5.3-codex-spark`,
`gpt-5.2-codex`): it is dropped when quota is ingested, including from a prior
snapshot carried over by a sparse refresh, because the model can no longer be
requested. Upstream kept reporting a `GPT-5.3-Codex-Spark` meter on Pro
accounts after the model was retired. Additional limits are model- or feature-scoped
meters rather than the account-wide subscription allowance, so their group stays
behind the same disclosure control as the other secondary facts; each one is
still rendered individually with its own windows and reached state, never
summarised away.
Out-of-pool accounts keep the same quota values and independent windows, but
each bar mixes its own green/gold/orange/red health gradient toward a neutral
gray and uses a dusty-pink dashed frame. Do not replace every health level with
one pink fill: a muted healthy bar must remain distinguishable from a muted
critical bar, while the dashed membership frame keeps an out-of-pool 0% track
distinct from the solid dark-red exhausted track of a routable account. This
styling communicates pool membership only and is driven by explicit membership,
not by a status badge or presentation tone. Duplicate slots remain in-pool and
retain their normal quota health styling unless that local slot is independently
out of pool; Duplicate must never imply that an operator manually removed the
slot. It must not alter quota percentages or routing semantics.
Reported quota windows are AND-gated: an account is routable only while every
present window has headroom. When one or more reported windows are at zero and
their reported reset time has not passed, each such window carries a compact red
`Exhausted` annotation beside its existing label. Every other present window is
unavailable: its bar is muted and its existing label carries one compact inline
red note naming the exhausted reported window or windows. Both inline notes use
the alert color because a held window is currently unusable even when its own
bar has headroom. A zero-percent observation whose reset time has passed no
longer constrains routing and must not mute a sibling or retain the active
exhaustion annotation, matching the server's evidence expiry rule. Do not add a
separate red `Blocked`/`blocking` sentence below the bars; the inline annotations
identify the decisive relationship without adding another row. Do not infer
semantic roles such as `Rate gate` or `Budget` merely from a window's duration,
order, or primary/secondary position; upstream-reported duration labels are the
evidence available. Only a window upstream actually reported may constrain a
sibling, so an absent or unreported window never mutes a healthy one. These
markers must not change quota percentages, window ordering, or routing
semantics.
Supporting text belongs below the bars in compact labeled facts: reset
countdowns pair a `Reset` label with the remaining time. The primary view must
use flat, aligned rows rather than a nested card for every fact; additional
limits, credits, spend control, reset credits, telemetry freshness, and
protection controls are secondary context and stay behind a compact disclosure
control by default. The `Reset credits` fact shows its count and, when reported,
one visible local `Expires` date and time (hour and minute) for the earliest
currently available credit. A credit lapses at an exact moment, so a date
without a time would suggest it stays usable until local midnight. Do not
render every credit, a countdown, or quota-window reset times in that fact; the
full timestamp may remain in its tooltip. The status badge's expiring-credit
tooltip shows the same date and time. When the exact expiry
is still future but strictly less than seven 24-hour days away, render the
`Expires` date in bold alert red. An expiry exactly seven days away retains the
normal secondary-text treatment.

The same seven-day window also outlines the account's status badge in alert
red, on both the management and public tables. The `Expires` warning alone is
not enough: it lives behind the quota cell's disclosure, and a collapsed row —
which is every row after a refresh — hides it completely, so an operator learns
that a credit lapsed only after it has. The badge is the one part of the row
that is always visible. The outline takes the border only and never the badge's
colour or background, because the account's status is still the status: a Ready
account holding a credit about to expire is still Ready. A row with no available
credit is never outlined; there is then nothing to lose and nothing to act on.
A reported quota window counts as consumed at or below a reserved floor, one
percent remaining by default, not at zero. Upstream no longer stops when an
included allowance runs out: it bills the overage against the account's
flexible credits automatically, so the last sliver of a window buys nothing and
the request after it spends money the operator never chose to spend. Declining
that is only possible from this side, by holding the floor back.
An account whose user chose Use credits (9.7) is the one exception: there the
spending was chosen, so the floor gives way for it alone.

The floor must apply everywhere at once — routing eligibility, account status,
and the pool capacity bars — because a window that blocks routing while the
page still calls it healthy sends an operator looking for why a "low" account
takes no traffic. It covers model-specific meters on the same reasoning. The
capacity bars report held-back share as zero rather than as a sliver, since
promising capacity routing refuses to spend is worse than reporting none. The
dashboard reads the floor from the server instead of restating it, so the two
can never mark a different set of windows. The floor is operator-tunable
because how much headroom is worth reserving is a billing decision, and zero
restores spending a window to the last token. It is distinct from per-slot
quota protection, which stays an opt-in reserve with its own threshold on top
of this pool-wide floor.

Quota exhaustion is represented by the zero/critical bar, percentage, account
status, and compact inline red markers on the exhausted window and any siblings
it makes unavailable; do not repeat it as a separate red `Blocked: ...`
sentence below the bars.
Quota-protection blocked/unavailable state remains visible in its compact
control without opening the disclosure.
Exact reset and refresh timestamps may remain in tooltips so the table stays
scannable without discarding diagnostic detail.

##### Spending a reset credit

An earned reset credit clears an account's eligible rate-limit windows. When
upstream reports at least one available, the management quota cell offers a
control to spend one, which posts to the account's `quota/reset-credit` action.

The manual Spend action requires an authenticated management session and its
usual CSRF check. It spends real entitlement and stays on the management page. The
control is offered only while a credit is reported. The service refuses the call
outright when the account has none rather than letting upstream decline it,
since a refused call still tells the operator something happened. The browser
confirms before posting.

The deployment owner may enable `CODEX_POOL_AUTO_SPEND_EXPIRING_RESETS` to spend
earned reset credits automatically. For every enabled Codex account, including
an account outside routing, the stored expiry schedules a check at expiry minus
30 minutes. Startup during the window schedules an immediate check. With
upstream open, a fresh Codex listing must identify an available credit with a
nonempty ID and an expiry strictly in the future and at most 30 minutes away.
Failed listings, unknown or invalid dates, and expired entries authorize no
spend. The worker names that specific credit in the ordinary Codex consume call.
It respects disabled or unusable credentials and shares the manual action's
per-identity spend lock and retry key. After a confirmed spend it refreshes
quota and checks for another due credit. It retries an unconfirmed spend or a
`nothing_to_reset` response about once per minute while time remains. This
setting concerns earned reset credits only. Paid overage remains governed by
section 9.7.

Each attempt carries a `redeem_request_id`, which upstream requires and which
makes a retried attempt unable to spend a second credit. The name matters: the
Codex client calls the same value an idempotency key on its own JSON-RPC
surface and renames it for the wire, so `idempotency_key` and `idempotencyKey`
both leave the required field absent and earn a 400. The id is a UUID: one
upstream rejects would be indistinguishable from one it never saw, and the retry
would spend again.

The spend is the one a native Codex makes from its `/usage` picker (tui
`chatwidget/usage.rs`, `reset_credits.rs`; app-server
`account_processor/rate_limit_resets.rs`). The service first lists the
account's credits (`GET /wham/rate-limit-reset-credits`, five seconds) and
names, as `credit_id`, the credit the picker selects first: the available
credits sorted by expiry, one without an expiry last, ties in upstream's order.
That is the credit nearest to being lost, the one a red outline marks. For a manual Spend,
when the listing fails, a timestamp in it does not parse, or it offers no
available credit, `credit_id` is left out, as in Codex's picker fallback. The body
keeps Codex's field order (`redeem_request_id`, then `credit_id`), and the
consume call has Codex's ten-second bound. The credit id is upstream's
identifier and goes no further than the request: it never enters runtime state,
a log line or a response.

An attempt that fails without an upstream verdict (a transport error, a
timeout, a non-success status) is kept in memory, and the next press on that
account within ten minutes resends it unchanged, same key and same credit, as
Codex's "Try again" does; a spend whose answer was lost then comes back
`already_redeemed` instead of spending a second credit. Any verdict ends the
attempt, and the next press lists the credits again under a fresh key.

Upstream answers with a `code`. `reset` spent a credit, and `already_redeemed`
reports that the resent attempt's earlier send did (Codex reports both as a
reset); `nothing_to_reset` and `no_credit` explain why nothing was spent, and
`no_credit` for a named credit means that credit is no longer available, as
Codex's picker tells its user. That field is `code` and its values are snake_case for the same
reason: `outcome` and the camelCase spellings belong to the client's JSON-RPC
rename, and reading those names here leaves every verdict empty. Verdicts are
matched case-insensitively because this pool sanitizes upstream metadata to
lowercase, and the response must report what upstream actually returned rather
than assume success, or a refusal reads as a credit having been used. An
unrecognized verdict is surfaced as such and never counted as a spend. The
account's quota is refreshed after every attempt, including a refused one: a
successful reset changes the windows the dashboard shows, and a refusal means
the local snapshot is the stale half of the disagreement.

An upstream failure surfaces only a sanitized status and error code to the
browser, never the raw response body. The service log additionally keeps
upstream's own explanation, bounded and stripped of control characters, because
a bare status cannot say which part of a request upstream refused: without it a
wrong body field is indistinguishable from a stale token or a wrong endpoint.

The outcome must be reported beside the control that triggered it, and must
survive the refresh that follows. Reporting it only through the shared status
line is not enough: that line sits in the page header, far from an expanded
quota cell, and the next poll overwrites it, so a rejected request is
indistinguishable from a button that did nothing. The control must also show
that the request is in flight, because the upstream call and the quota refresh
behind it take long enough for an unchanged button to read as no response.

Because both the control and its notice live behind the quota cell's disclosure,
an expanded cell must stay expanded across a re-render. The account table is
rebuilt from markup on every poll, so an expanded state held only in the DOM is
lost every thirty seconds and, worse, in the refresh that follows a spend: the
panel closes over the outcome it was supposed to report.

Above the account table, separately from the status cards that count accounts,
the page must show pool capacity per quota window as a stacked bar. Two windows
are read: the five-hour burst limit and the weekly budget. A window no routable
account reports is omitted entirely rather than drawn against nothing, which
would read as total exhaustion instead of absent evidence.

Both readings divide by the same denominator: the pool's whole weighted
allowance, counting every enabled account whether or not routing can reach it.
The solid fill is the share routing can spend right now, and the hollow dashed
run continues from where the fill ends, so the two together are what the pool
would hold at full reach. The scale is a fixed 0 to 100 and the pair must never
overrun it. Dividing by only the routable part instead would leave the reading
unchanged when an account is parked, hiding exactly the loss the bar exists to
show.

Spendable means routing would select it: in the pool and not held back by the
duplicate guard. The verdict must be read from routing rather than
reimplemented, so an account routing refuses never inflates the solid fill with
capacity the pool cannot reach. Everything else enabled and reporting the window
is recoverable, and the dashed run must stay hollow: filling it would read as
capacity already available, when reaching it takes an explicit action.
Recoverable capacity has two kinds and the reading must name them apart, because
the action that recovers each differs: an account parked outside the pool needs
putting back, while an account already in the pool and held back by routing is a
different problem. Neither kind is dropped; the allowance is real and stays
counted.

##### Weekly tier weighting

Both bars are weighted by plan multiplier, which corrects a real difference: a
20x Pro account at half capacity holds ten base allowances where a Plus account
at half holds half of one, and averaging them as equals understates the pool by
an order of magnitude.

A five-hour allowance has no published size to weigh against a weekly one, so
the five-hour reading borrows the weekly weights and applies two rules of its
own:

- An account with no five-hour cap can never be held back by one, so on that
  axis it is fully available and contributes its whole weight. Dropping it would
  remove the accounts most able to absorb a burst from the very reading meant to
  measure burst capacity. This applies only to an account that reported
  something; a refresh that reported nothing is absent evidence and is excluded,
  never read as an uncapped account sitting full.
- An account whose weekly budget is spent cannot serve at all, whatever its
  five-hour window reports. Upstream keeps reporting a five-hour figure for such
  an account, and taking it at face value would promise burst capacity every
  request would be refused. A weekly reading of zero therefore forces that
  account's five-hour share to zero. A weekly reading merely low does not: the
  account can still serve now, which is what the five-hour reading measures.

Multipliers come from evidence of two different strengths, and the difference
must remain visible:

- A Pro slot reports its own multiplier through `planLimit`, so `5x`, `10x`,
  `20x` and `25x` are authoritative. A Pro account with no reported multiplier
  weighs its tier's published ratio, marked as assumed. The raw plan names the
  tier, exactly as Codex labels it (`tui/src/subscription.rs`): `prolite` is
  Pro 100 (`5x`), `pro` is Pro 200 (`10x`; Pro 200 subscribers from before
  2026-09-29 keep `20x` until 2026-10-29, which the plan cannot tell apart, so
  until then such an account reads low), and `promax` is Pro 500 (`25x`). An
  unmapped `promax` once weighed one base allowance. The assumption never
  becomes a `planLimit`.
  On each quota refresh the multiplier comes from the usage response, then the
  freshly fetched account metadata. The multiplier this pool previously stored
  is never evidence while metadata
  answered: it is used only when the metadata lookup could not run, so a tier
  change upstream (Pro 200 going from `20x` to `10x`) replaces it, and a
  metadata answer with no multiplier clears it.
- Raw plan `prolite` is the Pro 100 tier, which OpenAI prices at 5x Plus. It
  reports no multiplier, so like a Premium seat it weighs the published ratio
  and every reading it contributes to is marked as assumed. This is not a
  generic-Pro guess: the raw plan names the tier exactly.
- A Business Premium seat reports no multiplier at all. The ratio is an
  assumption read from public pricing, not telemetry, so it must be
  operator-tunable through `CODEX_POOL_PREMIUM_SEAT_MULTIPLIER` without a
  rebuild, and an invalid setting is a startup error rather than a silent
  fallback because a wrong multiplier distorts every reading it touches.
- Every other plan weighs one base allowance. Absent evidence an account counts
  once and is never guessed upward.

Any reading an assumed multiplier contributed to must be marked as such and must
explain where the assumption came from and how to correct it. It must never be
presented with the authority of a reported multiplier.

The pool-wide cache window must show the total request count since reset and
must group and visibly label Pool-observed counters separately from calculated
read, request-hit, and cold rates. It must not show an upstream raw-token group
or a cache-write rate. The Pool group must not duplicate the per-account
parent-affinity hit/fallback metric; it shows Requests, Cold requests,
Lineage failovers, and Unrecognized failures (terminal failures the pool could
not classify, highlighted when nonzero; see 2.3.2). The cold count is Pool-observed; its rate is calculated and
must not share one mixed-source value. Main/subagent rates in this top summary
must not append per-kind request counts; the request total is the single
pool-wide Requests metric.

The management-only recent routing/cache table must show time, agent kind,
masked account label, routing outcome, cache read, and input
tokens. It may expose domain-separated identifier hashes in authenticated UI
affordances, but never raw identifiers or account IDs. Public mode must neither
render nor receive request-level routing/cache events.

The throughput panel must be visible in both public and management modes. It
shows a current 10-minute summary and one 48-hour line chart comparing output
tokens/second against KV cache hit rate. It must not add separate historical
token-flow, request-rate, or latency charts. The panel also shows the current
in-memory active request count and clearly states that history resets when the
provider restarts. Until enough observations exist to fill 48 hours, the chart
must use the smallest 1-, 6-, 12-, 24-, or 48-hour window containing all
observed history. This is a visual crop of the real 10-minute time grid, not
even redistribution of sparse points. A single observation must remain visible
through a point marker, while mature histories may reduce marker density to
avoid overlap. It must not show TTFB or TTFT. Only authenticated account rows
show their five-minute request rate, rolling output-token throughput, and p95
latency. Labels must make clear these are provider-calculated rates over
upstream usage and provider timing, not raw upstream quota fields.

### 16.3 Account actions

Public mode:

```text
Add to pool
Remove from pool
```

Duplicate upstream accounts:

```text
Duplicate
```

Management mode:

```text
Add account
Repair sign-in in the same credential slot
Delete account and purge credentials
Clear sticky session
```

### 16.4 Sticky session table

Management-mode Active routes must show enough information for the owner to identify each sticky session. The visible row must include the model, assigned account label, last-used time, expiry, and a masked route key. Do not regress this to model-only rows: without a route key, multiple active sessions for the same model become indistinguishable. Do not render the full route key as visible text because it may include project names, client session IDs, or prompt-derived routing hints; use the full key only for authenticated management actions such as clearing the route.

```json
{
  "key": "gpt-5.5:repo-main",
  "modelId": "gpt-5.5",
  "accountId": "acct-org-a",
  "createdAt": 1781930000000,
  "lastSuccessAt": 1781930500000,
  "expiresAt": 1782016900000,
  "failoverFrom": null
}
```

Endpoints:

```http
GET    /admin/api/sticky-sessions
DELETE /admin/api/sticky-sessions/{key}
POST   /admin/api/sticky-sessions/{key}/move
```

Move request:

```json
{
  "accountId": "acct-org-b"
}
```

---

## 17. Security Requirements

### 17.1 Repository safety

The public GitLab repo must include:

```text
Dockerfile
README.md
SPEC.md
.env.example
.gitignore
.dockerignore
examples/
```

The repo must not include:

```text
.env
config.json
auth.json
/data
accounts/
.codex/
logs/
state/
```

### 17.2 Secret redaction

Always redact these in logs and admin responses:

```text
Authorization
X-Api-Key
X-Goog-Api-Key
access_token
refresh_token
id_token
auth.json
apiKey
CODEX_POOL_API_KEY
CODEX_POOL_ADMIN_PASSWORD_HASH
```

Redacted value format:

```text
[REDACTED]
```

### 17.3 Admin session

Admin UI must use:

1. Password verification against hash.
2. HttpOnly session cookie.
3. SameSite cookie.
4. CSRF token for mutating methods.
5. Login rate limit.
6. No token display in UI.

---

## 18. Implementation Phases

### Phase 1 — MVP

Required:

1. Docker image.
2. `docker run` env-based config.
3. `/v1/models`.
4. `/v1/responses` streaming passthrough.
5. `/v1/chat/completions` basic passthrough/translation.
6. Account CRUD in admin UI.
7. Device-auth login jobs.
8. Sticky failover scheduler.
9. Account health and cooldown state.
10. Quota refresh from `wham/usage`.
11. Usage stats counters.
12. Secret redaction.

### Phase 2 — Cockpit compatibility expansion

Add:

1. `/v1/responses/compact`
2. `/v1/images/generations`
3. `/v1/images/edits`
4. Anthropic messages bridge
5. Gemini bridge
6. Ollama bridge
7. Provider gateway
8. Model pricing presets
9. Usage event pagination
10. Admin SSE events

### Phase 3 — Hardening

Add:

1. Export/import manifest.
2. Account profile backup/restore.
3. SQLite storage option.
4. Reverse proxy TLS examples.
5. Secret-scanning CI.
6. Integration tests against mock upstream.
7. Chaos tests for cooldown/failover.

---

## 19. Acceptance Criteria

The implementation is acceptable when:

1. `docker run` starts the service without Compose.
2. No secrets are present in the image or repo.
3. `/v1/models` returns OpenAI-compatible model list.
4. `/v1/models?client_version=x` returns Codex-client-compatible model list.
5. `gpt-5.5(high)` is translated to `model=gpt-5.5` plus `reasoning.effort=high`.
6. Multiple accounts can be added through admin UI.
7. Each account can complete device-auth login into its own `CODEX_HOME`.
8. Accounts can be enabled, disabled, added to pool, removed from pool, soft-deleted, and purged.
9. Sticky sessions keep using the same account across requests.
10. Quota exhaustion triggers account/model cooldown and failover.
11. Token expiration is refreshed with the account's own credential on the same account, not treated as quota exhaustion or failover.
12. Admin UI displays account health, cooldown until time, quota windows, token usage stats, and recent errors.
13. Logs do not expose tokens, API keys, or auth files.
14. Public `/v1` API is protected by configured API key.
15. Admin UI is protected by password and defaults to loopback-only binding.
16. Main, child, and sibling Codex threads retain distinct sticky and response chains.
17. Eligible children softly prefer the parent account without bypassing routing safeguards.
18. Sticky routing and upstream prompt-cache keys remain independent; `preserve` never rewrites a client key.
19. Explicit `lineage`, `project`, and `user` policies generate deterministic hashed/bucketed keys.
20. MultiAgent `fork_turns` schema, arguments, and Codex-assembled child history pass through unchanged.
21. Thread/lineage bindings are TTL-pruned and main/subagent cache and affinity metrics are observable.
22. Unbound session keys distribute across equal-priority healthy accounts, while concurrent first requests for one key select the same account before persistence.
23. Existing sticky sessions never move solely for balancing, and `sticky_failover` remains available as an immediate rollback mode.
24. Cache observability distinguishes token-read hit rate, request-hit rate, cache-write availability/rate, and cold eligible rate; a missing write field is never treated as zero.
25. Successful requests expose stable routing outcomes for assignment, sticky/parent reuse, and quota/rate-limit/auth/transport/repeated-5xx failover.
26. Request-level routing/cache diagnostics are limited to 500 entries and 24 hours, persist only hashed operational identifiers, omit account IDs from authenticated browser responses, render only the newest 50 rows, and are absent from the unauthenticated public dashboard.
27. Same-slot sign-in repair pauses routing without deleting affinity; an exact
    upstream account-ID match preserves cache/affinity history and bindings,
    while a changed or unverifiable identity purges them before reuse.
28. The repair routing gate survives restart and every failed/cancelled
    finalization; sticky traffic receives a retryable 503, active device-auth is
    globally single-flight and recoverable after UI reload, and pool membership
    cannot change until verification completes.
29. Unauthenticated repair uses only an opaque account reference and a redacted
    job projection, cannot expose or resume an owner-started job, and cannot
    replace the slot: the final upstream account ID must exactly match the
    durable pre-repair identity.
30. Account owner notes are public, editable without login, normalized as plain
    text, limited to 80 Unicode characters, persisted with the local slot, and
    never used as credential, routing, or identity keys.
31. Throughput counts client requests rather than upstream attempts, keeps
    bounded one-minute buckets in memory for 48 hours, emits 10-minute chart
    points, never persists new history, keeps temporary pool removal from
    erasing the in-process view, and removes attribution on identity purge.
    Public mode receives only pool-wide rolling aggregates; per-account
    attribution and raw buckets remain management-only.

---

## 20. Important Behavioral Notes

1. Do not treat OAuth access-token expiration as quota exhaustion.
2. Balance new sessions, never individual requests; existing sticky sessions must not move solely for utilization balancing.
3. Do not fail back existing sessions automatically after cooldown expires.
4. Do not block live `/v1` requests while refreshing quota for all accounts.
5. Do not expose absolute remaining token quota unless upstream provides it reliably.
6. Show both quota-window percentages and actual token usage counters.
7. Keep account/model cooldowns separate.
8. Keep account credentials isolated by `CODEX_HOME` directory.
9. Use per-account locks when refreshing credentials.
10. Never print raw upstream error bodies if they may contain secrets.
11. Never preserve identity-scoped history after sign-in repair unless the
    durable upstream account ID matches exactly.
