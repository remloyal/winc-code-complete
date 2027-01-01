# Changelog

## Unreleased

### All non-secret settings moved into tabbed panel settings; mode toggle moved to the composer
- **Mode toggle moved down**: the header now shows only the model label; the `Mode: Chat/Agent` switch lives in the composer bottom toolbar (with an explanatory tooltip: Chat = plain conversation without tools; Agent = file edits/commands/MCP with approvals, or external ACP when configured).
- **Tabbed settings**: the in-page settings view uses five tabs (`settings_tab:0..4`): **Model & service**, **Inline completion** (FIM template, context size, multiline, debounce, candidates, disabled languages, terminal/clipboard context), **Embeddings** (embedding model/base URL), **Agent & context** (Agent backend/ACP fields, approval policy, always-allow tools, autoContext, context window override), and **Project rules** (`rulesFile`). The active tab resets to Model & service when settings opens.
- **Provider & model profiles**: **Model & service** now uses deepseek-harness-style service cards (`prof:<i>:*`, `model:<i>:<j>:*`): add/delete/activate provider profiles; each card has a service name, provider type (DeepSeek/Codestral/Ollama/Custom/Anthropic), API base URL, chat model select, FIM completion model select, and a model list (model id, display name, context window, max output tokens, input-type Text/Image checkboxes, a Reasoning levels toggle with per-tier rows that pair a tier dropdown (`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`) with an editable API parameter value plus delete, add-level button and supported parameters field). Per-card buttons add/remove models and **Fetch available models** (calls `/models`, Anthropic `/v1/models`, or Ollama `/api/tags`, then opens a **Select models** floating popup over the settings card (Winc `box.float="above"`, so the settings tabs/card stay visible behind it; search box, select all/clear all, checkboxes pre-checked for models already in the profile, Cancel and **Update list** which replaces the profile model list with the checked models; search/filter and checkbox updates refresh via `winc/update` without stealing focus). **Update list also backfills model metadata from the `/models` response**: `display_name`/`name`, `context_window`/`context_length`/`max_input_tokens`, `max_output_tokens`/`max_completion_tokens` (including `top_provider`), and `modalities.input` (plus OpenAI/OpenRouter `architecture` modality/input arrays) for text/image support, plus `reasoning_levels` / `supported_reasoning_levels[].effort` (normalized into tier + API-value rows with `reasoning` toggle; legacy string arrays still load) and `supported_parameters`. **Composer reasoning selector**: when the active model has reasoning enabled, the bottom chat toolbar shows a `reasoning_effort` dropdown with **Reasoning: default** plus the configured tiers; selecting a tier persists it on the model (`reasoning_selected`) and sends `reasoning_effort` with the tier's API value (OpenAI-compatible providers; Anthropic uses `output_config.effort`; Ollama uses `think`), default omits the field, disabled while streaming. Existing custom display names and image flags are preserved, fields the provider omits keep their previous values, and programmatic backfill updates visible inputs through `winc/setInput`. The active profile drives Chat, Agent and FIM provider/base URL/models/context window (a model's non-zero context window overrides the global override); existing flat panel settings migrate automatically into a single profile; new panel settings store `provider_profiles` + `active_profile` and reload them. API keys still come from the Winc credential store per provider type (custom profiles share `customApiKey`).
- **Model metadata wiring**: the active model's `max_output_tokens` now caps/limits requests (`max_tokens` for OpenAI-compatible + Anthropic, `options.num_predict` for Ollama, capped FIM token budget); attached images and text-only sends are gated by the saved model's `input_image` / `input_text`; built-in Agent mode refuses models whose `supported_parameters` lacks `"tools"` and otherwise strips tool schemas; model `reasoning_selected` is persisted in panel settings and restored on startup/rebuild; FIM chat fallback uses the selected reasoning API value instead of hardcoded `low` (default remains `low` when none selected).
- **Composer quick model switch**: when more than one profile model exists, the bottom toolbar gains a `quick_model` dropdown with grouped model labels (`Display name · model id`, grouped by service); selecting a model switches the active provider profile/chat model (and completion model when it followed chat), saves panel settings, rebuilds config and updates the reasoning selector.
- **Agent parallel read tools + subagents**: auto-approved read-only tools (`read_file`, `list_dir`, `grep_search`, `file_glob`) now run concurrently in `spawn_blocking` workers with a cloned document snapshot and per-worker privacy matcher; completion results are collected by call id and the agent advances only when all in-flight reads finish (mutating/approval tools remain serial). New auto-approved `spawn_subagent` tool runs an independent read-only research loop (only the four read tools; max 8 steps, default 4) in its own model context and returns a concise summary to the parent agent.
- **ACP integration polish**: prompt blocks now include attached images (converted to ACP image blocks, replaced with an explanatory text block if the agent does not advertise image prompt capability); boolean `configOptions` render as checkboxes and send JSON booleans via `session/set_config_option`; ACP slash commands appear as clickable buttons in the composer and are prioritized in the `/` palette; tool call updates render real diff previews, terminal output/exit code and status with replacement of prior tool results instead of duplicates; permission cards include tool content (diff/terminal output); resource_link/resource/image content blocks get readable text fallbacks; replayed user message chunks coalesce; usage cost display handles cost-only reports with adaptive precision and optional currency; when an ACP agent exits unexpectedly, the last session snapshot is kept and the next message reconnects and calls `session/resume` (when advertised) instead of starting a fresh session, falling back to `session/new` if resume fails.
- **`+` menu agent quick switch**: the top-right `+` menu now lists an **Agent backend** group regardless of the active backend — **Built-in Agent**, **Claude Code**, **Codex**, **Gemini CLI**, **Cline**, **Qwen Code**, and **Custom ACP** — with a `current` marker on the active choice. Picking one persists the `agentBackend`/`acpAgent` panel overrides, rebuilds config, enters Agent mode and starts a fresh conversation (resetting ACP and tracked terminals); picking Custom ACP without a command opens the **Agent & context** settings tab to fill it in. Selecting Built-in Agent removes the ACP override when it matches the Winc base settings.
- **Expanded ACP agent presets**: added registry-style presets **GitHub Copilot** (`copilot --acp` / `npx -y @github/copilot --acp`), **Cursor** (`cursor-agent acp`), **OpenCode** (`opencode acp` when installed, otherwise `npx -y opencode-ai acp`), **pi** (`pi-acp` when installed, otherwise `npx -y pi-acp`), **Kimi Code** (`kimi acp` / `npx -y @moonshot-ai/kimi-code acp`), **goose** (`goose acp`), **Amp** (`amp-acp`), **Auggie CLI** (`auggie --acp` / `npx -y @augmentcode/auggie --acp`), **Kilo** (`kilo acp` / `npx -y @kilocode/cli acp`), and **Google Antigravity** (`agy acp --process-per-session`), alongside Claude Code, Codex, Gemini CLI, Cline, Qwen Code and Custom ACP. Presets prefer a locally installed CLI on `PATH` (Gemini/Cline/Qwen/OpenCode/Kimi/etc.) before falling back to `npx`; registry ids and aliases such as `pi-acp`, `opencode-v2`, `kimi-code`, `antigravity-acp`, `github-copilot-cli` normalize to the canonical preset. All presets appear in the `+` Agent backend menu and the Agent & context settings selector.
- **ACP auth auto-retry**: the prompt blocks of the in-flight ACP turn are kept while waiting for the agent; when the prompt fails with an authentication error they are stored, and a successful `authenticate` starts a fresh streaming turn with the same original prompt automatically (no need to resend manually). The completion notice appends `— retrying the last prompt…`, the previous error clears, and the retry is cancelled by Stop, New/Clear, session switches and resets.
- **Background commands card**: tracked terminals started by `run_background_command` appear in a **Background commands** card at the top of the chat view (`background_terminals_card`), showing `#id command` plus **Show** / **Kill** / **Close** buttons wired to `winc/showTerminal`, `winc/killTerminal` and `winc/closeTerminal`; closing removes the entry from the list and errors/notices are surfaced in the composer footer.
- **Settings notices**: connection/fetch results are now also shown in the settings header card (errors in red), not only in the chat composer footer.
- **Winc plugin settings page minimized to API keys**: `contributes.settings` now declares only the four `secret` fields (`deepseekApiKey`, `codestralApiKey`, `customApiKey`, `anthropicApiKey`). Winc's protocol only allows reading secrets declared in the manifest and provides no API to write secrets from a plugin, so API keys stay in the Winc credential store; everything else is saved in `%APPDATA%\winc-complete\panel-settings.json`. Existing panel-settings files keep working unchanged.
- **Config loading order**: effective config now applies Winc settings → saved panel settings → config-file role, so setting `configFile` from the panel takes effect immediately; changing FIM/embedding settings from the panel cancels in-flight completions, clears cache/ghost and refreshes embeddings/status, and config-file changes start the file watcher.
- No version number change for this commit (version stays 0.0.20; versions will only change on actual releases).
- Tests: 190 unit + 53 e2e = 243 passing.

## 0.0.20

### Clearer mode tooltip and focused in-page settings
- **Mode tooltip**: the `Mode: Chat/Agent` button now explains the difference explicitly — Chat is a plain conversation without tools, Agent can read/edit files, run commands and use MCP (with approvals; or an external ACP agent when `agentBackend=acp`).
- **Focused in-page settings**: removed 12 inline-completion-only controls from the chat panel settings view (`model`, `embeddingModel`, `embeddingBaseUrl`, `configFile`, `template`, `contextSize`, `multiline`, `debounceMs`, `candidates`, `disabledLanguages`, `terminalContext`, `clipboardContext`). They remain available in Winc → Settings → Plugins → Winc Complete, and any previously saved panel overrides are still applied (saved drafts preserve them). The panel now focuses on Chat/Agent settings: provider, `chatModel` (+ Pick), Base URL, `contextWindow`, approval policy, always-allow tools, `autoContext`, Agent backend/ACP fields, and rules file.
- Tests: 182 unit + 50 e2e = 232 passing.

## 0.0.19

### Background commands, terminal output tool and in-conversation search
- **Agent `run_background_command` tool** (requires approval): starts a long-running command in a Winc terminal via `winc/openTerminal` (`cmd.exe /C` on Windows, `sh -lc` elsewhere) with workspace-bounded `cwd` and privacy checks; approval preview shows `bg "<command>"` and the command/cwd; tracked background terminals are capped at 8 and reset on new/clear/mode/conversation/workspace switches.
- **Agent `read_terminal_output` tool** (auto-approved): reads output from a tracked background terminal (`id` optional = latest, `limit` default 8000 clamped 100–20000) through `winc/terminalOutput`, formats `Terminal {id} output...` with truncation marker and exit status, and rejects ids not started by `run_background_command`.
- **In-conversation search**: the chat header gains a search icon (`find`) that opens a `chat_search` input (`find_close` to close); typing filters the visible messages in place via `winc/update` on `chat_root` (no focus/caret loss), shows `Showing N matching messages for "query".` / `No messages match "query".`, matches message content and tool-call names/arguments, and clears on new/clear/page close.
- Tests: 182 unit + 50 e2e (6 ACP, 17 Agent, 21 Chat, 6 protocol) = 232 passing.

## 0.0.18

### MCP prompts, global always-allow, HTML export and ACP polish
- **MCP prompts in the `/` palette**: MCP servers' `prompts/list` entries are shown in the slash palette and `/help` as `/mcp:<server>:<name>` (with descriptions); clicking inserts the command. Sending `/mcp:<server>:<name> [key=value ...] [extra text]` runs `prompts/get` (quoted `key=value` values supported, single-argument shorthand, required-argument validation) and sends the rendered prompt text as the user message; `--mcp-mock` now exposes a `greet` prompt.
- **Global always-allow**: a new `alwaysAllowTools` setting (comma-separated tool names) and in-page **Always-allow tools** field persist a cross-conversation allow list; clicking **Always allow** on an approval card now saves the tool globally (panel-settings override) and skips approval in new conversations. `"Always allowing … in all conversations."` is shown when saved.
- **HTML export**: `/export html` and `/export md` export the current conversation; History view adds **Export all (HTML)**. HTML output is a self-contained, escaped document with light/dark styles, headings, code blocks, tables-free safe Markdown subset, tool calls and usage lines (`export::conversation_html` / `history_html`). First-message conversation titles now use `session::title_from_user_text` to strip slash-command/mention noise.
- **ACP polish**: `session/update` `user_message_chunk` is parsed and replayed as user messages before assistant replay text on `session/load`; auth-related `session/new`/load/prompt errors show an actionable notice (`ACP agent requires sign-in — open + → Sign in to ACP agent.`), preserve the original error, keep auth methods from `initialize` even when session creation fails, and allow creating the session again after sign-in. The `+` menu adds **Load more ACP sessions** when `session/list` returns a next cursor.
- Tests: 180 unit + 48 e2e (6 ACP, 16 Agent, 20 Chat, 6 protocol) = 228 passing.

## 0.0.17

### ACP header menu, mention palette, complete page settings and multi-file patches
- **ACP in the top-right `+` menu**: the header `+` control is now a menu (`new_menu`) with **New chat** plus ACP entries when the ACP backend is selected: **New ACP conversation**, **Refresh ACP sessions** (from `session/list`), stored sessions to load/resume, **Close** / **Delete current ACP session**, and **Sign in to ACP agent** (single method or `winc/showPick`; `authenticate`). ACP runtime errors are surfaced as panel notices.
- **ACP MCP forwarding & usage**: workspace `.winc-complete/mcp.json` (fallback `.mcp.json`) servers are forwarded as `mcpServers` on `session/new`, `session/load` and `session/resume` (stdio + HTTP/SSE entries). ACP `usage_update` notifications are parsed into `AcpUsage` and shown in the footer as `ACP usage: used / size tokens (pct%)` with optional cost.
- **ACP session controls**: `session/list` stores sessions and pagination cursor; `session/load`/`resume` clear old messages before the request, keep replayed `session/update` messages, update modes/config options, reset usage, and restore the previous session/messages on failure; `session/close`/`delete` clear the active session state and delete removes it from the list.
- **`@` mention palette**: typing an `@` token shows an inline suggestion card above the composer with built-in mentions (`@file:`, `@symbol:`, `@image:`, `@prompt:`, `@codebase`, `@terminal`, `@clipboard`), saved prompts from `.winc-complete/prompts/*.md`, and workspace files (gitignore-aware, privacy-filtered, up to 50); clicking inserts the mention into the draft.
- **Complete in-page settings**: the settings view now edits all plugin settings — embedding model/base URL, config file, FIM template, context size, multiline mode, debounce, candidates, disabled languages, context window override, terminal/clipboard context — and persists only differences from Winc settings.
- **Dynamic model picker**: **Pick** in settings queries the provider's model list (`GET /models` for OpenAI-compatible/Anthropic, `/api/tags` for Ollama) and falls back to the built-in list with a notice on failure.
- **Context budget**: new `contextWindow` override (0 = model-name heuristic) drives the footer context hint and trims old non-system turns before sending (reserving 20% for the reply, keeping system/summary messages and tool-call groups intact).
- **Multi-file `apply_patch`**: patch blocks may contain multiple `*** Update File:`, `*** Add File:`, `*** Delete File:` and `*** Update File:` + `*** Move to:` sections (up to 20 files/512 KB); updates/adds are staged sequentially with one combined tool result, deletes/moves apply directly, and approval summaries list the affected paths.
- **FIM quality & clipboard context**: stronger post-processing strips FIM sentinels/placeholders and markdown fences, collapses repeated trailing lines/paragraphs and trailing blank lines; optional `clipboardContext` (default off) appends sanitized clipboard text (`// Clipboard:`, 2000 chars) to FIM context alongside terminal output.
- Tests: 170 unit + 45 e2e (5 ACP, 15 Agent, 19 Chat, 6 protocol) = 215 passing.

## 0.0.16

### Prompt files, Agent semantic search and ACP modes/config options
- **`@prompt:name` mentions**: attach reusable prompt Markdown files from `<workspace>/.winc-complete/prompts/<name>.md` (or an explicit workspace-relative `.md` path) as `<code label="prompt:name">` context; missing/empty/escaping files show a notice and files are capped at 8000 chars.
- **Agent `search_codebase` tool** (auto-approved): embeds the query and returns the top `top_k` (1–10, default 5) semantic chunks from the workspace embedding index; when no `embeddingModel`/index is configured it falls back to a case-insensitive workspace text search and says so in the result.
- **ACP modes, config options and richer updates**: parse `initialize` capabilities/authMethods and `session/new` `modes`/`configOptions`; ACP Agent mode shows a mode selector (`acp_mode`) and select config options (including model selection via `acp_config:<id>`) that call `session/set_mode` / `session/set_config_option`; `agent_thought_chunk` renders as muted thought text, `available_commands_update` displays the agent's slash commands, and `config_option_update` / `current_mode_update` update the panel. Client helpers cover `session/list`, `session/load`, `session/resume`, `session/close`, `session/delete` and `authenticate` when advertised.
- Tests: 137 unit + 39 e2e (4 ACP, 14 Agent, 16 Chat, 5 protocol) covering prompt files, `search_codebase` fallback, embeddings semantic FIM context, and ACP modes/config/commands/thought plus session control methods.

## 0.0.15

### Chat, MCP, FIM and Winc protocol completion pass
- **Chat slash palette & `/help`**: typing `/` updates an inline command palette (built-in + workspace custom commands with descriptions); `/help` shows a help card with commands and mention syntax (`@file`, `@symbol`, `@image`, `@codebase`, `@terminal`, `@clipboard`), clicking a command inserts it into the composer.
- **Pins, branches and history import**: conversations and individual messages can be pinned/unpinned; pinned conversations sort first in history, pinned messages appear in a **Pinned messages** card; any non-tool message can start a **Branch** conversation from that point; history view can import exported JSON via `winc/chooseFile` (`Import JSON`, supports `{"conversations":[...]}` or an array); history JSON writes now use a cross-process lock file plus temp-file rename.
- **`@codebase` embeddings & semantic FIM**: new `embeddingModel` / `embeddingBaseUrl` settings build a cached workspace embedding index (OpenAI-compatible `/embeddings` or Ollama `/api/embed`, incremental by file stamp, privacy-filtered, max 2000 chunks); `@codebase` embeds the query and injects top-5 matching chunks as context, and FIM requests append top-4 semantic matches to the completion context when the index is ready.
- **Terminal & clipboard context**: `@terminal` attaches recent approved `run_command` output or live output from a Winc terminal opened from the composer (new terminal button via `winc/openTerminal` + `winc/listTerminals`/`winc/terminalOutput` polling, terminated by `winc/terminalExited`); `terminalContext` also appends recent terminal output to FIM context. `@clipboard` reads the OS clipboard (max 20k chars) on explicit mention.
- **Multi-candidate completions**: `candidates` setting (1–4) requests `n` candidates for OpenAI-compatible completions/chat gateways (dropping `n` automatically if a gateway rejects HTTP 400); `Alt+]` / `Alt+[` (actions `next-candidate` / `prev-candidate`) cycle between cleaned candidates while the ghost suggestion is active.
- **Next Edit**: `Alt+N` (action `next-edit`) asks the chat model for a single `*** Begin Patch` next edit based on the active file, cursor and recent terminal output; the patch is applied to the document text, staged through `winc/writeFile`, and shown in `winc/showDiff` with the normal hunk review card (keep/undo). Stale results are discarded when the document changed.
- **Winc protocol coverage**:
  - `winc/openFile`: tool results containing `path:line[:column]` references gain clickable **Open** buttons (new `path_links` parser) that jump to the file/position.
  - `winc/reveal`: scrolls the chat page to the approval card (`approval_card`) and the `/help` palette (`slash_panel`).
  - `winc/showPick`: settings view **Pick** button lists common chat models and applies the selected `chatModel`; `winc/chooseFile` powers image attach and history import.
  - `winc/setDiagnostics`: LSP diagnostics fetched for FIM context are also published to Winc diagnostics (and cleared on document close).
  - `winc/setDecorations` / `winc/setLineMarks`: active ghost suggestions mark the cursor line (`AI` decoration, cleared when ghost is cleared); staged Agent edits send line marks for added/modified/deleted hunks (cleared on keep/undo/reject and refreshed on hunk undo/redo).
  - `winc/openTerminal` / `winc/listTerminals` / `winc/terminalOutput` / `winc/terminalExited`: composer terminal button and polling as above.
  - `winc/runCommand` / `winc/sendKeys`: new approval-gated Agent tools `run_editor_command` and `send_editor_keys`.
  - `main.formatting` + `winc/format`: new formatting provider (`src/host/format.rs`) runs language-appropriate external formatters (rustfmt, ruff/black, prettier, gofmt, clang-format, or `WINC_COMPLETE_FORMATTER` override) and returns a whole-document replacement edit (empty edits when no formatter is available or text is unchanged).
  - `winc/completion` `transform: true`: manifest enables completion transform mode; plugin returns `keep` indices filtering out LSP items whose `insertText` duplicates the active ghost suggestion, while automatic triggers keep all LSP items untouched.
  - Manifest now declares `commands` and `terminals` permissions plus `main.formatting`; **Winc will ask to re-approve the plugin permissions/activation signature after upgrading**.
- **MCP enhancements**: legacy HTTP+SSE (`type: "sse"`) transport in addition to Streamable HTTP; synthetic `list_resources` / `read_resource` / `list_prompts` / `get_prompt` tools for servers advertising resources/prompts; server-initiated `ping`/`roots/list`/method-not-found replies across stdio/HTTP/SSE; tools/resources `list_changed` polling with reconnect/refresh; OAuth 2.1 for remote MCP servers (`auth: "oauth"` / `oauth: true` / `oauth: {clientId, clientSecret, authorizationUrl, tokenUrl, registrationUrl, scopes, redirectPort}`) with metadata discovery, dynamic client registration, PKCE S256, localhost callback, token exchange/refresh, in-memory + `%APPDATA%/winc-complete/mcp-tokens.json` cache (override `WINC_COMPLETE_MCP_TOKENS`), and 401 retry.
- **Tests**: 134 unit + 2 ACP + 13 Agent + 15 Chat + 4 protocol e2e passing; new tests cover OAuth/PKCE/token persistence, legacy SSE/resources/prompts, embedding index/search, slash help, pins/branch/import/locked saves, image/Anthropic/parallel/Ollama/editor tools, multi-candidate cycling/transform completion, `@codebase` + Winc terminal polling, next-edit staging, model picker and `winc/format`.

## 0.0.14

### Agent protocols, multimodal input, MCP transports and cost hints
- **Anthropic Claude provider**: new `anthropic` provider (`anthropicApiKey` secret, default `https://api.anthropic.com/v1`, model `claude-sonnet-4-5`) using the native Messages API (`/v1/messages`, `x-api-key`, `anthropic-version: 2023-06-01`) for Chat, Agent, connection tests and inline completion fallback: system extraction, assistant `tool_use` blocks, `tool_result` message merging, OpenAI-style tool schema conversion, SSE streaming (`text_delta`/`input_json_delta`, multiple tool calls) and non-streaming JSON, cache usage parsing and HTTP error mapping.
- **Multimodal image input**: attach images from the composer (`attach_image` button via `winc/chooseFile`) or reference them with `@image:path` (workspace-bounded, privacy-checked, png/jpg/jpeg/gif/webp, ≤5 MB, up to 4 per message); images are persisted with the user message and sent as OpenAI `image_url` content parts or Anthropic base64 image blocks. The composer shows image chips with remove buttons.
- **New Agent file tools**: `delete_file` and `move_file` (`path`/`to`, optional `overwrite`) with approval cards, workspace path validation, privacy checks and cross-volume copy fallback; direct filesystem operations are explicitly noted as not reviewable in the staged diff card.
- **Parallel tool calls**: a single assistant message can request multiple tool calls; all calls are queued and executed in order before the follow-up model request (tests cover OpenAI multi-tool SSE and Ollama native tool calls). Added e2e verification for Ollama `/api/chat` NDJSON tool calling via a local mock (no Ollama binary installed on this machine).
- **Per-hunk redo**: undone hunks stay visible in the review card marked `↺` with a **Redo hunk** button; redo re-applies the hunk via `winc/writeFile`, and failed undo/redo requests restore the previous state.
- **ACP terminal client capabilities**: `initialize` now advertises `terminal: true` and handles `terminal/create`, `terminal/output`, `terminal/wait_for_exit` (non-blocking delayed response), `terminal/kill` and `terminal/release` with workspace-bounded cwd, env filtering, output byte limits and cleanup on reset/stop; terminal tool content is displayed. `$/cancel_request` withdraws a pending permission card and answers `cancelled`.
- **MCP transport and discovery upgrades**: legacy HTTP+SSE transport (`type: "sse"`) in addition to Streamable HTTP; synthetic `list_resources`/`read_resource`/`list_prompts`/`get_prompt` tools when the server advertises resources/prompts capabilities; server-initiated request replies (`ping`, `roots/list`, method-not-found) over stdio/HTTP/SSE; change flags for `tools/list_changed`/`resources/list_changed` with refresh/reconnect helpers.
- **Chat cost/context hints**: per-reply and conversation estimated USD cost from built-in approximate prices (overridable via `<workspace>/.winc-complete/pricing.json`), plus a context-window usage hint (`Context: 12.3k / 128k tokens (10%)`) in the composer footer.
- **Inline completion for Anthropic**: falls back to the Messages API with a code-continuation prompt when the provider is Anthropic.
- Tests: 120 unit tests + 2 ACP + 12 Agent + 12 Chat + 3 protocol e2e passing; clippy clean; includes new e2e for Anthropic SSE chat, image picker/multimodal wire, parallel tool calls, Ollama-style tool calling and move/delete tools.

## 0.0.13

### Per-hunk undo for staged Agent / ACP edits
- Staged files in the **Modified files (pending review)** card now list each contiguous change hunk (unified-style header + preview, e.g. `@@ -2,1 +2,1 @@ +let x = 10;`) with an **Undo hunk** button, up to 12 hunks shown per file.
- Undoing one hunk rebuilds the staged content from the original file with only the remaining active hunks applied and re-stages it via `winc/writeFile`, so the **Diff** view and the final **Keep changes** reflect the partial revert. When the last remaining hunk is undone, the file is unstaged with `winc/rejectChanges` and removed from the review card.
- Hunks are computed with a line-level LCS diff that preserves original line endings/final newline and falls back to a single hunk for very large changed regions; failed undo requests restore the hunk and show an error. Works for built-in Agent writes/patches, ACP writes and newly created files (undoing the only hunk rejects the new file).
- Tests: unit tests for multi-hunk splitting/rebuilding, insertions/deletions/new files and CRLF/missing final newline; page test checks hunk row/undo button; new e2e covering a two-hunk `apply_patch`, undo of the first hunk (partial `winc/writeFile`), then undo of the last hunk (`winc/rejectChanges`) and removal from the review card.

## 0.0.12

### Streamable HTTP MCP transport
- MCP configs in `.winc-complete/mcp.json` (or `.mcp.json`) now accept remote Streamable HTTP servers with `url` (or `serverUrl`) and optional `headers` (`type: "http"` optional); stdio `command` entries continue to work as before.
- The HTTP transport runs on a dedicated worker thread and speaks MCP Streamable HTTP: JSON-RPC POSTs with `Content-Type: application/json` and `Accept: application/json, text/event-stream`, captures `Mcp-Session-Id` from responses and sends it (plus `MCP-Protocol-Version` after initialize) on later requests, and accepts both `application/json` replies and `text/event-stream` responses (ignoring unrelated SSE events until the matching JSON-RPC id). Notifications such as `notifications/initialized` are POSTed and expected to return 2xx (e.g. 202).
- Workspace connection logs now include the transport (`initialized (http)` / `initialized (stdio)`).
- Legacy HTTP+SSE-only servers (GET stream handshake) are still not supported; invalid/non-http URLs are ignored or reported as connection warnings.
- Tests: config parsing tests for `url`/`serverUrl`/`headers`/invalid scheme; new async unit test with a local mock Streamable HTTP server covering initialize over JSON + session id, initialized notification, `tools/list` over SSE (with an unrelated SSE event first), and `tools/call`.

## 0.0.11

### Line-range file mentions and per-reply token details
- `@file:path:start-end` and `@file:path:line` (also `@path/to/file:start-end`) mentions now attach only the inclusive 1-based line range (end clamped to the file length, output clipped to 12k chars); context chips and `<code label="path:start-end">` use the resolved range. Invalid or out-of-range starts show a panel notice instead of silently dropping the mention, and mention notices now survive turn preparation so `@file`/`@symbol` errors stay visible.
- Each assistant reply stores the token usage reported by the model and shows a per-message line under the reply (`Tokens: N in / M out · cache H hit / X miss`, localized), persisted with chat history and included in Markdown/JSON exports; it is never sent back to the model.
- Chat streaming usage parsing now reads prompt-cache details (`prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` and `prompt_tokens_details.cached_tokens`) instead of treating all prompt tokens as misses.
- Composer tip documents `@file:path:10-20`.
- Tests: unit tests for range parsing/slicing/errors, per-message usage persistence/wire omission, page/export rendering, and cache usage parsing; new e2e covering range slicing into the model request, per-reply cache usage line, and out-of-range notice.

## 0.0.10

### `@symbol:` mentions resolved through the language server
- When the active editor has an attached LSP, `@symbol:name` mentions in Chat/Agent prompts now resolve via `textDocument/documentSymbol` instead of workspace grep: the plugin parses nested `DocumentSymbol[]` children and `SymbolInformation[]` replies (exact name match first, then case-insensitive substring), converts the LSP range to document characters respecting the attached UTF-8/UTF-16/UTF-32 encoding, and attaches the full symbol source as context (`path:start-end` or `path:line`).
- Falls back to the previous workspace grep behavior when no LSP is attached, the symbol is missing from the reply, the range is invalid, or the lookup does not return within 8 seconds; pending lookups are cleared on new/clear/conversation or mode switch.
- The send button shows a `Resolving symbols: …` notice while the lookup is in flight.
- Tests: unit tests for nested/`SymbolInformation` parsing and UTF-16/UTF-8 range extraction (including emoji); new e2e verifying the `textDocument/documentSymbol` request, extracted `<code label="src/main.rs:1-3">` context without grep fallback.

## 0.0.9

### MCP tool support for the built-in Agent
- New stdio Model Context Protocol (MCP) client (`src/mcp.rs`): loads server configs from `<workspace>/.winc-complete/mcp.json` (falling back to `<workspace>/.mcp.json`) `mcpServers` entries with `command`, `args`, `env`; HTTP/SSE-only entries are ignored.
- On initialize/workspace change the plugin connects configured servers (JSON-RPC 2.0 line-delimited stdio), runs `initialize` + `notifications/initialized` + paginated `tools/list`, and caches their tools. Connections are stopped on workspace change/plugin exit; a server leaving a turn unanswered times out after 30s.
- MCP tools are exposed to the Agent as `mcp__<server>__<tool>` (sanitized, max 64 chars) with their `inputSchema` and description; calls always require approval (approval card shows `mcp <server>/<tool>` and the JSON arguments) and run through `tools/call` in a blocking worker; text/resource results (or structured content) are fed back to the model, `isError` results are reported as errors.
- Added hidden `--mcp-mock` server mode for tests.
- Tests: unit tests for config parsing, tool-name sanitization, schema conversion and result formatting; new e2e covering workspace MCP config, handshake/tools-list, tool schemas sent to the model, approval card, `tools/call` execution and model follow-up.

## 0.0.8

### Chat compaction and history export
- Long conversations can be compacted into a local summary of earlier user requests and tools used: `/compact` summarizes older turns while keeping the last 2 user turns (with all their replies/tool messages); automatic compaction triggers when the conversation exceeds 40 messages or 80,000 characters (keeping the last 4 user turns).
- The summary is stored per conversation (persisted in history), injected as a system message (`Summary of earlier conversation (compacted): …`) in Chat/Agent model requests, rendered as a **Conversation summary** card at the top of the chat, included in exports, and cleared by Clear/New.
- Chat export: header **export** icon writes the current conversation as Markdown (`winc-complete-chat-<slug>-<timestamp>.md`) or, in History view, all conversations as Markdown (`winc-complete-history-<timestamp>.md`); History view also has **Export all (Markdown)** and **Export JSON** buttons (`winc-complete-history-<timestamp>.json`). Files are written to the workspace root through `winc/writeFile` + `winc/keepChanges`, with success/error notices in the panel.
- Composer placeholder/hints list `/compact`.
- Tests: unit tests for compaction/summary injection/persistence, auto-compaction threshold, Markdown/JSON export formatting and slugs, page summary card/export buttons; new e2e covering three turns → `/compact` → summary system message in the next model call → Markdown export (`writeFile` + `keepChanges`) → JSON export from History.

## 0.0.7

### Custom gateway FIM fallback to chat completions
- Custom OpenAI-compatible endpoints that only serve `/v1/chat/completions` (for example Magpie-style gateways returning 404 for `/v1/completions`) now work for inline completion: when the legacy `/completions` request fails with 404/405/501 or returns an HTML page, the plugin automatically retries against `{base}/chat/completions`.
- The chat fallback asks the model to continue the code at the cursor (system + user message with file path, bounded cross-file context, code before/after cursor, and `stop`), streams `choices[0].delta.content` (ignoring `reasoning_content`) and parses non-streaming `choices[0].message.content` too; existing post-processing/FIM limits still apply.
- Reasoning models behind a gateway (e.g. `group/deepseek-flash` on Magpie) are handled with `reasoning_effort: "low"` and a minimum 512-token output budget so hidden reasoning does not consume the whole completion; if a gateway rejects `reasoning_effort` with HTTP 400 the request is retried once without it.
- A custom Base URL that already ends in `/chat/completions` uses the chat path directly; `.../v1/completions` maps to `.../v1/chat/completions`.
- Tests: unit tests for chat endpoint mapping and chat SSE/JSON extraction; new e2e where `/v1/completions` returns 404 and the ghost suggestion is produced from the `/v1/chat/completions` SSE fallback.

## 0.0.6

### Agent web fetch and task list
- New `fetch_url` agent tool: fetches an absolute `http://` or `https://` URL (GET, 20s timeout, max 512 KB download, max 20k output chars), strips HTML scripts/styles/tags into readable text with `<title>`, and returns `URL / Status / Content-Type` plus the content. Requires user approval (approval card shows `GET <url>`); blocked hosts include cloud metadata endpoints (`169.254.169.254`, `metadata.google.internal`).
- New `update_todo` agent tool (auto-approved): sets/replaces the visible task list (`pending` / `in_progress` / `completed`, up to 30 items). The chat panel renders a **Todo** card with progress (`1/3`), status symbols (`✓` / `◐` / `○`), and a **Clear** button; lists reset on new/clear/conversation switch/mode switch/settings or workspace change.
- ACP `plan` updates now populate the same Todo card instead of being ignored.
- Agent system prompt documents both new tools; tool schemas, argument summaries and approval previews include them.
- Tests: unit tests for URL validation, HTML-to-text conversion, local fetch success/HTTP errors, todo parsing/summaries and tool flags; new e2e covering `update_todo` -> `fetch_url` approval -> fetched text fed back to the model -> todo card clear.

## 0.0.5

### Connection test in page settings
- Added a **Test connection** button to the in-page settings view. It sends a minimal non-streaming chat request (`max_tokens: 1`, `"ping"`) using the values currently in the form, including unsaved edits (provider, `chatModel`, Base URL, model, API key from the Winc credential store).
- Success shows a green status line with HTTP status, resolved model and latency (e.g. `Connection OK: HTTP 200 · model mock-chat · 120 ms`).
- Failures show a red status line with details: missing API key (for providers that require one), empty base URL/model, invalid URL, connection/timeout errors, and HTTP errors with provider message plus hints for 401/403 (API key), 404 (base URL/model) and 429 (rate limit/quota). Non-JSON 200 responses are also reported.
- Results clear when settings fields are edited, settings are closed/saved/reset, or a new test starts; the button is disabled while a test is in flight. Works for DeepSeek, Codestral, Ollama native `/api/chat`, and custom OpenAI-compatible endpoints.
- Tests: new e2e covering success request shape/auth header, 401 error display, and missing-key error without network call.

## 0.0.4

### Redesigned panel UI and in-page settings
- Chat panel header redesigned with compact icon buttons (`new`, `history`, `settings`, `clear`) and a bold view title; mode toggle + model label shown in a second row.
- Composer redesigned with a tip banner, attached-context chips, multiline input, and a bottom toolbar: attach (`+`) / open-files icons, `Mode: Chat/Agent` toggle, approval-policy dropdown (`bar_policy`), Regenerate, and Send/Stop. Approval dropdown is hidden when Agent mode uses an external ACP backend.
- History view redesigned into session cards showing title, last-message preview, relative timestamp (`刚刚` / `8 个月前` etc.), rename/delete actions, live search, and "More (N)" pagination (8 per page, +20 on demand).
- New in-page settings view (gear button): provider, `chatModel`, model override, Base URL, API key status + help, approval policy, `autoContext` checkbox, Agent backend + ACP agent preset/command, and rules file. Save/Reset/Cancel actions at the top; ACP fields appear only when the backend is ACP.
- Page settings persist as JSON overrides in `%APPDATA%\winc-complete\panel-settings.json` (or `WINC_COMPLETE_PANEL_SETTINGS`); only values that differ from Winc plugin settings are stored. Overrides are applied over Winc settings on load/change and can be cleared with **Reset to Winc**. API keys remain exclusively in the Winc credential store.
- Tests: unit tests for override diffing/persistence/apply and page rendering (settings view, relative time); new e2e covering settings open/change/save/reset, override file contents, and toolbar approval-policy persistence; e2e hosts isolate `WINC_COMPLETE_PANEL_SETTINGS`.

## 0.0.3

### Chat context, custom commands, scoped rules and history search
- New `autoContext` setting (boolean, default `true`): when sending a Chat/Agent message with no attached context, automatically attach the active editor selection (with its range as the apply target) or the whole active file. Sensitive files and `.winc-completeignore` matches are skipped.
- Custom slash commands: `.winc-complete/commands/<name>.md` defines `/name` with optional frontmatter `description:` and `$ARGUMENTS` placeholder (arguments are appended when the placeholder is absent). Built-in commands take precedence; invalid or empty command files are ignored; custom commands appear in the empty-chat hint and composer placeholder.
- Rule globs: rule files support frontmatter `globs` (JSON array, comma-separated, or YAML list) and `always: true`; auto-load combines `AGENTS.md`, `.winc-complete/rules.md`, and sorted `.winc-complete/rules/*.md`, filtering glob-scoped rules by the active editor file's workspace-relative path. Explicit `rulesFile` also respects globs; combined rules are capped at 6000 chars.
- History view search: a search input above the conversation list filters conversations by title or message content case-insensitively and updates the list in place (`winc/update`), with a "No matching conversations" empty state. The query clears when leaving history.
- Tests: unit tests for command loading/expansion, glob-scoped rules, conversation search and `autoContext` parsing; new e2e covering auto selection/file context, custom command expansion, rust/web rule glob filtering and history search.

## 0.0.2

### External ACP agent backend
- New `agentBackend` setting: `builtin` (default tool-calling loop) or `acp` (external Agent Client Protocol v1 agent over line-delimited JSON-RPC on stdio). Chat mode and FIM completion are unchanged.
- `acpAgent` presets launched via `npx` (`claude`, `codex`, `gemini`, `cline`, `qwen`) and `acpCommand` for a custom command line. The panel header shows `ACP · <agent>`.
- ACP session lifecycle: lazy start on the first Agent prompt, `initialize` (advertising `fs/readTextFile`/`fs/writeTextFile`, not terminal), `session/new` (workspace cwd), reused `session/prompt` across turns, `session/cancel` on Stop, reset on New/Clear/conversation or mode switch/settings or workspace change/agent exit.
- Streaming `session/update` rendering: `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`.
- `session/request_permission` maps onto the existing approval card (Allow once / Always allow / Deny → matching `allow_once` / `allow_always` / `reject_*` option, `cancelled` when unavailable).
- Client file methods: `fs/read_text_file` prefers open editor buffers and respects sensitive/ignored files; `fs/write_text_file` is workspace-bounded, privacy-checked, and staged through `winc/writeFile` with Diff / Keep changes / Undo changes review. Terminal and unknown methods return `method not found`.
- Tests: ACP payload parser/command-line unit tests, hidden `--acp-mock` agent mode, and `tests/e2e_acp.rs` covering streaming, permission approval, fs read, staged write + Keep review, and that no chat API key is requested during an ACP turn.

## 0.0.1

Initial preview of Winc Complete (`remloyal.winc-complete`): FIM autocomplete, Continue-style Chat panel, and built-in tool-calling Agent.

### Autocomplete (FIM)
- Inline ghost text via `winc/setGhostText` (`Tab` accepts, `Esc` dismisses), manual trigger `Alt+\`, pause toggle `Alt+Shift+I`, debounced typing with fast triggers and LSP popup yielding.
- Providers: DeepSeek FIM, Codestral, Ollama local, custom OpenAI-compatible `/completions`.
- Continue-derived FIM templates: qwen-coder, deepseek, codestral, starcoder, codellama, codegemma, granite4, seed-coder, hole-filler (auto-selected from the model name) with multi-file prompt injection.
- Cross-file context: recent edits, open tabs, workspace-bounded imports, BM25 snippets, LSP definitions/hover and nearby **diagnostics**, assembled into a KV-cache-friendly pinned header (16-line bucket / 45s TTL); LRU completion cache; `.winc-completeignore`.
- Continue-style `configFile` (`models` + `roles`; `baseUrl`/`apiBase`), such as an `autocomplete` role overriding provider/model/base URL/template/secret key name.
- `main.completion` + `winc/completion`: manual invoke returns the active ghost suggestion as a list item; automatic triggers return no items so the list never competes with ghost text.
- API keys stored in Winc's credential store (`winc/getSecret`), status bar states with error cooldowns, sensitive-file protection.

### Chat panel
- Side panel page opened via `Ctrl+Alt+C`, the tab-bar chat button, or the selection menu; streaming Markdown replies (`winc/update`), slash commands `/explain /fix /test /doc /refactor /clear`, Stop, Apply code (`winc/applyEdit`).
- Context: attach selection/file, attach open files, `@file:path` / `@path/to/file` / `@symbol:name` mentions, project rules (`rulesFile`, auto-loads `AGENTS.md` or `.winc-complete/rules.md`).
- Message controls: Edit & resend on user messages, Retry on assistant replies, footer Regenerate, selection quick actions `Explain Selection` / `Fix Selection`.
- Conversation management: local JSON history (up to 20 conversations), rename (`winc/showInput`), two-step delete, cumulative token usage footer.
- Models: `chat` role in `configFile` > `chatModel` setting > provider default; OpenAI-compatible SSE and Ollama NDJSON streaming; DeepSeek `deepseek-flash` with automatic `deepseek-chat` fallback.

### Agent mode
- `Mode: Agent` toggle runs a Continue-style tool-calling loop (up to 12 model steps per turn) with 11 tools: `read_file`, `list_dir`, `grep_search`, `file_glob`, `edit_file`, `create_file`, `run_command`, `apply_patch` (single-file `*** Begin Patch`), `get_diagnostics`, `get_symbols`, `find_references`.
- Workspace-bounded paths and sensitive/ignored file protection for every tool.
- Approvals: readable previews (old/new lines, content, command + timeout) with Allow once / Always allow / Deny; `approvalPolicy` setting (`ask`, `edits`, `auto`).
- Staged writes via `winc/writeFile`; modified-files review card with **Diff** (`winc/showDiff`), Keep/Undo (`winc/keepChanges` / `winc/rejectChanges`), and repair of interrupted tool-call history.

### Compatibility
- Requires Winc >= 0.4.0. `winc/showPage` is only requested when advertised in `initialize.capabilities.requests`; on Winc 0.4.0 (protocol revision 47) quick actions still attach context and run, showing a notice to open the panel from the tab bar.
