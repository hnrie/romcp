# romcp

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/brand/marks/wordmark-on-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/brand/marks/wordmark-on-light.svg">
  <img src="docs/brand/marks/wordmark-on-light.svg" width="242" height="64" alt="romcp: an open book with a signal dot beside the project name">
</picture>

Look up Roblox APIs and guides from an MCP client without opening Studio. `romcp` is an independent, read-only Rust [Model Context Protocol](https://modelcontextprotocol.io) server. It reads the [official Creator Docs](https://create.roblox.com/docs) and the [community Roblox API Reference](https://robloxapi.github.io/ref/) on demand. It does not run Luau, edit places, or require a Roblox account.

[Brand assets and usage](docs/brand/README.md)

## Quickstart: local stdio

1. Download the archive for your OS and CPU from [Releases](https://github.com/hnrie/romcp/releases), check its [checksum](#prebuilt-binaries-github-releases), and extract it. Run the extracted executable with `--version` (for example, `./romcp --version` or `.\romcp.exe --version` in PowerShell).
2. Point your MCP client at the **absolute path to the extracted executable**. For OpenCode V2, for example:

   ```sh
   opencode mcp add romcp -- "/absolute/path/to/romcp"
   opencode mcp list
   ```

   The client starts the local process and should list `romcp` as connected. Other clients: [stdio configuration examples](#1-stdio-default--local-mcp-clients). No port or API key is needed.
3. Ask your client: **“Use romcp to look up TweenService:Create and show its parameters.”** The corresponding tool is `roblox_lookup` with `{"symbol":"TweenService:Create"}`. Catalog discovery works without the upstream sites; retrieving the documentation needs outbound HTTPS.

If the executable seems to hang when launched alone, that is expected: the default stdio server waits for MCP messages from a client. Use `--help` for the CLI options, not an interactive prompt.

## Supported MCP Transports

| Mode (`--transport`) | Protocol / Spec | Endpoints / Wire Format | Use Case |
| --- | --- | --- | --- |
| `stdio` *(default)* | Standard local MCP | Newline-delimited JSON-RPC over `stdin`/`stdout` | Local MCP clients (OpenCode, Claude Code, Claude Desktop, IDEs) |
| `streamable-http` | Official MCP `2025-03-26`–`2026-07-28` | `POST`/`GET`/`DELETE /mcp`, `GET /health` | Modern remote/networked MCP clients; stateful sessions (`Mcp-Session-Id`) or `--stateless` / `--json-response` |
| `sse` | Legacy MCP `2024-11-05` HTTP+SSE | `GET /sse`, `POST /message?sessionId=<id>`, `GET /health` | Older MCP clients requiring the legacy dual-endpoint SSE transport |
| `ws` | Bidirectional MCP over WebSocket | `GET /ws` (`mcp` subprotocol negotiation), `GET /health` | Persistent full-duplex browser or service clients |
| `http` | Combined all-in-one HTTP server | `/mcp`, `/sse` + `/message`, `/ws`, and `/health` on one port | Serving Streamable HTTP, legacy SSE, and WebSocket clients simultaneously |
| `tcp` | Raw TCP JSON-RPC | Multi-client newline-delimited JSON-RPC over TCP | Lightweight LAN/container IPC without HTTP overhead |
| `unix` *(Unix only)* | Unix domain socket JSON-RPC | Multi-client newline-delimited JSON-RPC over local socket | Fast local multi-client IPC on Linux/macOS |

All HTTP modes (`streamable-http`, `sse`, `ws`, `http`) also expose `GET /health`, returning JSON with the active mode and enabled endpoint paths, and support graceful shutdown on interrupt (and `SIGTERM` on Unix).

## Prebuilt Binaries (GitHub Releases)

Cross-platform release archives and `SHA256SUMS.txt` checksums are built and published automatically on tagged releases (`v*`) via [`.github/workflows/release.yml`](.github/workflows/release.yml):

- Linux glibc (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`) — `.tar.gz`
- Linux static musl (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`) — `.tar.gz`
- macOS (`aarch64-apple-darwin`, `x86_64-apple-darwin`) — `.tar.gz`
- Windows (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`) — `.zip`

Download the archive **and its matching `.sha256` file** from the same release. In the download directory, validate the archive before extracting it (substitute your exact filename):

```sh
# Example: v0.1.0, Linux x86_64 glibc. On macOS use shasum -a 256 -c instead.
sha256sum -c romcp-v0.1.0-x86_64-unknown-linux-gnu.tar.gz.sha256
```

On Windows, calculate the digest with `Get-FileHash .\archive.zip -Algorithm SHA256` in PowerShell and compare it with the first field in the matching `.zip.sha256` file. A mismatch means you should not run the download.

## Build & Run

Build from a checkout with the current stable Rust toolchain (the toolchain used in CI).

```bash
cargo build --release --locked
```

This produces the standalone MCP server binary at:

```text
target/release/romcp
```

Run it with the default `stdio` transport (MCP JSON-RPC messages over `stdin`/`stdout`):

```bash
./target/release/romcp
```

Or inspect all CLI options:

```bash
./target/release/romcp --help
```

### Logging

Control log verbosity with `RUST_LOG` (default: `warn,romcp=info`):

```bash
RUST_LOG=romcp=debug ./target/release/romcp
```

> **Note:** MCP `stdio` owns `stdout` exclusively. All tracing output is written strictly to `stderr` with ANSI colors disabled so it never corrupts JSON-RPC frames.

## CLI Flags & Environment Variables

Run `romcp --transport http --check-config` to validate the selected transport's flags and environment without binding a socket or fetching documentation. This checks configuration syntax, not port availability or upstream connectivity. `--check-config` is available when building this revision from source; older release binaries may not have it.

The reference below describes the source revision. For prebuilt binaries, use the README included in the archive for version-specific behavior. Transport options can also be set via the corresponding `ROMCP_*` environment variables.

| Flag | Environment Variable | Default | Description |
| --- | --- | --- | --- |
| `-t, --transport <TRANSPORT>` | `ROMCP_TRANSPORT` | `stdio` | Transport mode: `stdio`, `streamable-http`, `sse`, `ws`, `http`, `tcp`, or `unix` (Unix only). |
| `-b, --bind <BIND>` | `ROMCP_BIND` | `127.0.0.1:8080` | Bind address (`IP:port`) for `streamable-http`, `sse`, `ws`, `http`, and `tcp` transports. |
| `--socket <SOCKET>` | `ROMCP_SOCKET` | `/tmp/romcp.sock` | Socket file path for `--transport unix`. The server refuses to replace an existing path. See the [Unix socket example](#unix-domain-socket-linux--macos). |
| `--mcp-path <MCP_PATH>` | `ROMCP_MCP_PATH` | `/mcp` | Mount path for the Streamable HTTP endpoint. |
| `--sse-path <SSE_PATH>` | `ROMCP_SSE_PATH` | `/sse` | Mount path for the legacy HTTP+SSE event stream endpoint. |
| `--message-path <MESSAGE_PATH>` | `ROMCP_MESSAGE_PATH` | `/message` | Mount path for the legacy HTTP+SSE client `POST` message endpoint. |
| `--ws-path <WS_PATH>` | `ROMCP_WS_PATH` | `/ws` | Mount path for the WebSocket MCP endpoint. |
| `--stateless` | `ROMCP_STATELESS` | `false` | Run Streamable HTTP in pure stateless mode (disables `Mcp-Session-Id` legacy session mode). |
| `--json-response` | `ROMCP_JSON_RESPONSE` | `false` | Prefer `application/json` responses instead of SSE when running stateless Streamable HTTP. |
| `--allowed-hosts <ALLOWED_HOSTS>` | `ROMCP_ALLOWED_HOSTS` | *(none)* | Additional allowed `Host` headers for Streamable HTTP DNS-rebinding protection (comma-separated). `localhost`, `127.0.0.1`, `::1`, and the `--bind` IP are always allowed by default. |
| `--allow-all-hosts` | `ROMCP_ALLOW_ALL_HOSTS` | `false` | Disable `Host` header validation on Streamable HTTP. Prefer an explicit allowlist. |
| `--allowed-origins <ALLOWED_ORIGINS>` | `ROMCP_ALLOWED_ORIGINS` | *(none)* | Comma-separated browser origins for CORS and Streamable HTTP Origin checks. Use an exact origin without a path; include the port if non-default (for example, `http://localhost:5173`). When unset, CORS allows any origin. |
| `--sse-keep-alive-secs <SECS>` | `ROMCP_SSE_KEEP_ALIVE_SECS` | `15` | Interval for SSE keep-alive comments on Streamable HTTP and legacy SSE (`0` disables comments). |

## Launch & Client Configuration Examples

Replace `/absolute/path/to/romcp/target/release/romcp` with your actual binary path.

### 1. Stdio (Default — Local MCP Clients)

#### OpenCode V2 (`opencode.json`)

[OpenCode V2](https://opencode.ai/docs/mcp-servers/) expects server entries under `mcp.servers`; it connects by default.

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "romcp": {
        "type": "local",
        "command": ["/absolute/path/to/romcp/target/release/romcp"]
      }
    }
  }
}
```

#### Claude Code

Register via the CLI:

```bash
claude mcp add romcp -- /absolute/path/to/romcp/target/release/romcp
```

Or add to `.mcp.json` in your project root:

```json
{
  "mcpServers": {
    "romcp": {
      "command": "/absolute/path/to/romcp/target/release/romcp",
      "env": {
        "RUST_LOG": "warn,romcp=info"
      }
    }
  }
}
```

#### Claude Desktop & Generic Stdio MCP Clients

Add to `claude_desktop_config.json` (or any standard MCP client config):

```json
{
  "mcpServers": {
    "romcp": {
      "command": "/absolute/path/to/romcp/target/release/romcp",
      "args": [],
      "env": {
        "RUST_LOG": "warn,romcp=info"
      }
    }
  }
}
```

### 2. Streamable HTTP (`streamable-http`)

Official MCP `2025-03-26`–`2026-07-28` transport mounted at `POST`/`GET`/`DELETE /mcp` (with `GET /health`).

Start in stateful session mode (`Mcp-Session-Id`):

```bash
./target/release/romcp --transport streamable-http --bind 127.0.0.1:8080
```

Or start in stateless JSON response mode (no session state, returns `application/json` instead of SSE streams):

```bash
./target/release/romcp --transport streamable-http --bind 127.0.0.1:8080 --stateless --json-response
```

#### OpenCode V2 (`opencode.json`) — Remote Streamable HTTP

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "romcp": {
        "type": "remote",
        "url": "http://127.0.0.1:8080/mcp"
      }
    }
  }
}
```

#### Claude Code — Remote Streamable HTTP

Register via the CLI:

```bash
claude mcp add --transport http romcp http://127.0.0.1:8080/mcp
```

Or add to `.mcp.json`:

```json
{
  "mcpServers": {
    "romcp": {
      "type": "http",
      "url": "http://127.0.0.1:8080/mcp"
    }
  }
}
```

### 3. Combined HTTP All-in-One (`http`)

Expose Streamable HTTP (`/mcp`), legacy HTTP+SSE (`/sse` + `/message`), WebSocket (`/ws`), and `/health` simultaneously on a single port, sharing one in-memory cache across all sessions:

```bash
./target/release/romcp --transport http --bind 127.0.0.1:8080
```

Verify active endpoints via `GET /health`:

```bash
curl -s http://127.0.0.1:8080/health
```

```json
{
  "status": "ok",
  "server": "romcp",
  "version": "0.1.0",
  "mode": "http",
  "endpoints": {
    "streamable_http": "/mcp",
    "sse": "/sse",
    "sse_message": "/message",
    "websocket": "/ws"
  }
}
```

### 4. Legacy HTTP+SSE (`sse`)

Legacy MCP `2024-11-05` transport. Clients connect to `GET /sse`, receive an initial `event: endpoint` pointing to `/message?sessionId=<id>` (the server also accepts `session_id`), and `POST` JSON-RPC requests there while receiving responses as `event: message` frames on the SSE stream.

```bash
./target/release/romcp --transport sse --bind 127.0.0.1:8080
```

#### Claude Code — Legacy SSE

```bash
claude mcp add --transport sse romcp http://127.0.0.1:8080/sse
```

Or in `.mcp.json`:

```json
{
  "mcpServers": {
    "romcp": {
      "type": "sse",
      "url": "http://127.0.0.1:8080/sse"
    }
  }
}
```

### 5. WebSocket (`ws`)

Bidirectional MCP over WebSocket at `GET /ws`. Negotiates the `mcp` WebSocket subprotocol (`Sec-WebSocket-Protocol: mcp`) when offered by the client and accepts text or binary JSON-RPC frames.

```bash
./target/release/romcp --transport ws --bind 127.0.0.1:8080
```

Connect from any MCP WebSocket client to `ws://127.0.0.1:8080/ws` (with optional subprotocol `mcp`).

### 6. Raw TCP & Unix Domain Socket (`tcp`, `unix`)

Both socket transports accept multiple concurrent clients using newline-delimited JSON-RPC framing—each connection gets its own MCP session sharing the server's cache.

#### TCP Socket

```bash
./target/release/romcp --transport tcp --bind 127.0.0.1:9000
```

#### Unix Domain Socket (Linux / macOS)

```bash
./target/release/romcp --transport unix --socket /tmp/romcp.sock
```

If startup reports that the path exists, use a different `--socket` path, or stop the process that owns that socket. After an unclean exit, remove the socket only after confirming it is stale and no server is listening there. For shared machines, choose a path in a private, user-owned directory.

You can test or bridge a socket endpoint locally with `socat`, for example:

```bash
socat STDIO UNIX-CONNECT:/tmp/romcp.sock
```

### 7. Docker & Reverse Proxy Notes

- **Network access:** Use stdio or keep the listener on loopback for local clients. There is no built-in user authentication: if you expose it beyond the machine, restrict access with an authenticated TLS reverse proxy or a private network. Do not expose the raw TCP socket publicly.
- **Host validation:** For Streamable HTTP behind a proxy, allowlist the hostname it forwards (`--allowed-hosts mcp.example.com`). Neither a Host allowlist nor CORS authenticates a client.
- **CORS & `Origin` validation:** All HTTP modes attach a CORS layer allowing `GET`, `POST`, `DELETE`, and `OPTIONS`, allowing `Accept`, `Authorization`, `Content-Type`, `Mcp-Session-Id`, `Mcp-Protocol-Version`, `Mcp-Method`, `Mcp-Name`, and `Last-Event-Id`, and exposing `Mcp-Session-Id` and `Mcp-Protocol-Version` so browser-based MCP clients can read the session ID. Restrict origins in production with `--allowed-origins`:
  ```bash
  ./target/release/romcp --transport http --bind 0.0.0.0:8080 \
    --allowed-hosts mcp.example.com \
    --allowed-origins https://app.example.com,https://studio.example.com
  ```
- **Reverse proxy streaming:** For `/mcp` and `/sse`, disable proxy response buffering (e.g. `proxy_buffering off;` in Nginx) and configure WebSocket upgrade headers (`Upgrade` / `Connection`) for `/ws`.

## MCP Tools Reference

### Unified Tools (2)

| Tool | Description | Key Arguments |
| --- | --- | --- |
| `roblox_lookup` | Cross-source lookup for any Roblox symbol, class, member, enum, datatype, Luau library, or topic (e.g. `Humanoid`, `BasePart.AssemblyLinearVelocity`, `TweenService:Create`, `Enum.Material`, `Vector3`, `task.spawn`). Queries both sources concurrently. | `symbol` *(required)*, `include_inherited`, `include_ref_html_docs`, `max_docs_chars` (default `16000`) |
| `roblox_fetch_url` | Fetch any live URL on `https://create.roblox.com/docs/...` or `https://robloxapi.github.io/ref/...` with clean Markdown conversion (or raw HTML/JSON/XML/text) and pagination. | `url` *(required)*, `raw_html`, `offset`, `max_chars` (default `20000`), `force_refresh` |

### Creator Docs Tools (6)

| Tool | Description | Key Arguments |
| --- | --- | --- |
| `docs_search` | Search official Creator Docs (guides, Engine API, Open Cloud API, DevForum, videos) via Roblox's live search API with automatic fallback. | `query` *(required)*, `content_type` (`LuaApi`, `Article`, `CloudApi`, `DevForum`, `Video`, `CreatorHub`), `sub_type`, `limit` (default `10`, max `100`), `is_fuzzy_match`, `include_deprecated` |
| `docs_get_page` | Fetch any Creator Docs page as clean Markdown (direct `.md` endpoint with HTML-to-Markdown fallback), including frontmatter, heading outline, section extraction, and pagination. | `path_or_url` *(required)*, `section`, `offset`, `max_chars` (default `24000`), `force_refresh` |
| `docs_list_index` | Browse, filter, and paginate official Creator Docs indexes (`llms.txt` and `deprecated.md`). | `kind` (`all`, `engine`, `cloud`, `deprecated`; default `all`), `category`, `query`, `offset`, `limit` (default `50`, max `500`), `force_refresh` |
| `docs_latest_features` | Fetch and filter the Creator Docs [best practices feed](https://create.roblox.com/docs/best-practices.json) for selected modern APIs, beta features, and migration guidance. | `status` (e.g. `stable` or `beta`), `area` (e.g. `networking` or `audio`), `query`, `force_refresh` |
| `docs_get_navigation` | Fetch the live Creator Docs navigation tree (`menuData`, `navigationContent`, and `breadcrumbs`) via Next.js `_next/data`. | `section_path` (default `scripting/events/remote`), `force_refresh` |
| `docs_get_structured` | Fetch raw structured Next.js `pageProps.data` JSON for a Creator Docs page (including full `apiReference` objects for Engine API pages). | `path_or_url` *(required)*, `force_refresh` |

The `docs_latest_features` status filter matches values from the feed case-insensitively. Use `stable`, not `Released`, for stable entries.

### Roblox API Reference Tools (7)

| Tool | Description | Key Arguments |
| --- | --- | --- |
| `ref_search` | Search and filter all 17,000+ live Engine API entities from `/ref/search.db` by name, kind, class, enum, tags, security, thread safety, or value type. | `query`, `kinds` (`Class`, `Property`, `Function`, `Event`, `Callback`, `Enum`, `EnumItem`, `Type`), `class_name`, `enum_name`, `tags`, `exclude_tags`, `security`, `thread_safety`, `value_type`, `include_removed`, `offset`, `limit` (default `30`, max `200`) |
| `ref_get_class` | Get structured Roblox Class metadata and members (properties, functions, events, callbacks) from `/ref/search.db`, with optional inherited members, filtering, and live HTML docs/samples/history. | `name` *(required)*, `include_inherited`, `member_filter`, `include_docs`, `include_history`, `include_removed` |
| `ref_get_enum` | Get Roblox Enum metadata and all `EnumItem` entries (numeric values, tags, legacy names) from `/ref/search.db`, with optional live HTML docs and history. | `name` *(required)*, `include_docs`, `include_history`, `include_removed` |
| `ref_get_type_usage` | Find all Roblox class members (properties, function parameters/returns, events, callbacks) that reference a given Type, Class, or Enum. | `type_name` *(required)*, `kinds` (`Property`, `Function`, `Event`, `Callback`), `include_removed`, `offset`, `limit` (default `50`, max `200`) |
| `ref_get_hierarchy` | Inspect the Roblox Class inheritance tree, ancestors, sibling classes, or list all Roblox Services from `/ref/search.db`. | `class_name`, `max_depth` (default `3`, range `1..=10`), `services_only`, `include_removed` |
| `ref_get_updates` | Fetch live Engine API update changelogs and diffs from `robloxapi.github.io/ref/updates` (recent RSS/HTML or 2011–2026 archives), filterable by version, entity, and action. | `year` (`2011..=2026`), `version`, `entity`, `action` (e.g. `Added`, `Removed`, `Changed`), `include_diffs`, `limit` (default `10`, max `200`), `max_changes_per_update` (default `50`) |
| `ref_stats` | Return live entity counts and known vocabularies (tags, security levels, thread safety levels, value categories) from `/ref/search.db`. | `force_refresh` |

`ref_search` also accepts a qualified enum name (for example, `Enum.Material`) or item (`Enum.Material.Plastic`), case-insensitively. A `roblox_lookup` partial result can identify the parent class or enum without confirming the requested member; check `resolved_as` and `notes` before using it as evidence that a member exists.

When a Creator Docs page has repeated headings, use the anchor returned in its outline (for example, `#usage-1`) as the `docs_get_page` section to select that occurrence.

## MCP Resources Reference

### Static Resources (6)

| URI | MIME Type | Description |
| --- | --- | --- |
| `roblox://docs/llms.txt` | `text/markdown` | Official Creator Docs master `llms.txt` index (guides, reference, and cloud docs). |
| `roblox://docs/reference/engine/llms.txt` | `text/markdown` | Official Creator Docs Engine API `llms.txt` index (classes, enums, datatypes, libraries). |
| `roblox://docs/cloud/llms.txt` | `text/markdown` | Official Creator Docs Open Cloud `llms.txt` index. |
| `roblox://docs/reference/engine/deprecated.md` | `text/markdown` | Official table of deprecated Engine APIs and recommended replacements. |
| `roblox://docs/latest-features.json` | `application/json` | Raw Creator Docs best practices JSON. The resource URI retains its original name for existing clients. |
| `roblox://ref/stats` | `application/json` | Live counts and vocabularies from `robloxapi.github.io/ref/search.db`. |

### Resource Templates (4)

| URI Template | MIME Type | Description |
| --- | --- | --- |
| `roblox://docs/{path}` | `text/markdown` | Any Creator Docs page as clean Markdown (e.g. `roblox://docs/scripting/events/remote`, `roblox://docs/reference/engine/classes/Part`). |
| `roblox://ref/class/{name}` | `application/json` | Structured Roblox Class metadata, members, live HTML docs, and history (e.g. `roblox://ref/class/Humanoid`). |
| `roblox://ref/enum/{name}` | `application/json` | Structured Roblox Enum metadata, items, live HTML docs, and history (e.g. `roblox://ref/enum/Material`). |
| `roblox://ref/updates/{year}` | `application/json` | Engine API update changelogs and diffs for a calendar year `2011–2026` (e.g. `roblox://ref/updates/2026`). |

## Technical Highlights

- **Direct `.md` Creator Docs endpoints:** Fetches raw `.md` pages from `create.roblox.com/docs/...` first (with automatic HTML-to-Markdown fallback), bypassing HTTP 502 SSR size limits that frequently affect huge HTML pages such as `Humanoid` and Open Cloud reference docs.
- **Dual live search API with fallback:** `docs_search` queries Roblox's primary `apis.roblox.com/creator-resources-search-api/v1/search` POST endpoint and automatically falls back to `create.roblox.com/docs/api/search` on errors.
- **Exact binary `/ref/search.db` parser:** Parses the compact binary database served by `robloxapi.github.io/ref/search.db` in memory with lowercase lookup indices, covering 17,000+ present and removed Engine API entities without scraping individual pages.
- **Chroma code-block cleaning:** Strips Hugo/Chroma (`div._chroma`) line-number table cells when parsing HTML docs from `robloxapi.github.io/ref`, producing clean copyable Luau code samples.
- **ETag / `304 Not Modified` conditional caching:** Uses an in-memory `moka` cache with TTL freshness checks and HTTP conditional revalidation (`If-None-Match` / `If-Modified-Since`) to minimize upstream bandwidth while staying up to date—shared across all concurrent sessions on networked transports.
- **Strict domain & path allowlist:** URL fetching is strictly restricted to `https://create.roblox.com/docs` and `https://robloxapi.github.io/ref` (upgrading `http://` to `https://` and rejecting all other hosts or paths).

## Running Tests

Run the default unit, CLI, and local MCP protocol tests:

```sh
cargo test --locked
```

This starts real local processes and loopback listeners, but does not contact Roblox. Cargo may need to download locked dependencies on the first build; after `cargo fetch --locked`, use `cargo test --locked --offline` to disable registry access too.

To also check current upstream content across tools, resources, and transports, run the explicitly ignored live tests:

```sh
cargo test --locked --test integration_live --test transports_live -- --ignored
```

The live tests exercise both `docs_latest_features` and `roblox://docs/latest-features.json` against the Creator Docs best practices feed. Older builds may still request the former upstream `/docs/latest-features.json` URL and receive HTTP 404. The MCP tool name and resource URI are unchanged. For release history rather than curated guidance, see the [Creator Docs release notes index](https://create.roblox.com/docs/release-notes/llms.txt).

The live suite needs HTTPS access to Roblox's documentation/search endpoints and the community API Reference. A site outage or changed upstream data can fail that suite independently of local MCP behavior. CI runs the default checks on Linux, macOS, and Windows, and the live suite separately on Ubuntu.
